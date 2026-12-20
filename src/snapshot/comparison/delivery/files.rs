//! Open every directory relative to an already checked descriptor. Never use
//! overwrite-by-rename. If another writer wins a race their file stays intact.
use super::{Edit, Plan};
use anyhow::{ensure, Context, Result};
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{openat, OFlag};
use nix::sys::stat::{fstat, mkdirat, Mode};
use nix::unistd::fsync;
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const FLAGS: OFlag = OFlag::O_NOFOLLOW
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NONBLOCK);
const DIRECTORY: OFlag = FLAGS.union(OFlag::O_RDONLY).union(OFlag::O_DIRECTORY);

fn parent(root: &Path, path: &str) -> Result<Dir> {
    let mut dir = Dir::open(root, DIRECTORY, Mode::empty())?;
    let mut parts = path.split('/');
    parts.next_back();
    for part in parts {
        dir = Dir::openat(Some(dir.as_raw_fd()), part, DIRECTORY, Mode::empty())?;
    }
    Ok(dir)
}

fn read(dir: &Dir, name: &str) -> Result<Option<Vec<u8>>> {
    let fd = match openat(
        Some(dir.as_raw_fd()),
        name,
        FLAGS | OFlag::O_RDONLY,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::ENOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // SAFETY: openat returned an owned descriptor which is transferred once.
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.mode() & 0o7777 == 0o644
            && metadata.len() <= super::super::TEXT_LIMIT,
        "Unsupported file type or permissions"
    );
    let mut bytes = Vec::new();
    file.take(super::super::TEXT_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == metadata.len(),
        "File changed while reading"
    );
    Ok(Some(bytes))
}

fn stage(dir: &Dir, name: &str, data: &[u8]) -> Result<()> {
    let fd = openat(
        Some(dir.as_raw_fd()),
        name,
        FLAGS | OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL,
        Mode::from_bits_truncate(0o600),
    )?;
    // SAFETY: openat returned a fresh owned descriptor, now owned by File.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(data)?;
    nix::sys::stat::fchmod(fd, Mode::from_bits_truncate(0o644))?;
    file.sync_all()?;
    Ok(())
}

fn move_exclusive(from: &Dir, source: &str, to: &Dir, destination: &str) -> Result<()> {
    let source = CString::new(source)?;
    let destination = CString::new(destination)?;
    // SAFETY: both open directory descriptors and NUL-terminated single
    // components remain valid throughout this no-replace system call.
    let result = unsafe {
        #[cfg(target_os = "macos")]
        {
            libc::renameatx_np(
                from.as_raw_fd(),
                source.as_ptr(),
                to.as_raw_fd(),
                destination.as_ptr(),
                libc::RENAME_EXCL,
            )
        }
        #[cfg(target_os = "linux")]
        {
            libc::renameat2(
                from.as_raw_fd(),
                source.as_ptr(),
                to.as_raw_fd(),
                destination.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        }
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    fsync(to.as_raw_fd())?;
    fsync(from.as_raw_fd())?;
    Ok(())
}

fn vault(artifacts: &Path, operation: &str, create: bool) -> Result<Dir> {
    ensure!(
        uuid::Uuid::parse_str(operation)?.to_string() == operation,
        "Invalid transfer ID"
    );
    let root = Dir::open(artifacts, DIRECTORY, Mode::empty())?;
    let name = format!("delivery-{operation}");
    if create {
        mkdirat(
            Some(root.as_raw_fd()),
            name.as_str(),
            Mode::from_bits_truncate(0o700),
        )?;
        fsync(root.as_raw_fd())?;
    }
    let dir = Dir::openat(
        Some(root.as_raw_fd()),
        name.as_str(),
        DIRECTORY,
        Mode::empty(),
    )?;
    ensure!(
        fstat(dir.as_raw_fd())?.st_mode & 0o077 == 0,
        "The saved copy must be private"
    );
    Ok(dir)
}

enum Transfer {
    Complete,
    SaveOriginal,
    Publish,
}

impl Edit {
    // Validate every reachable interruption point, including the gap
    // between moving the original aside and publishing its replacement.
    fn state(&self, dir: &Dir, backup: &Dir, index: usize, undo: bool) -> Result<Transfer> {
        let (expected, desired) = self.sides(undo);
        ensure!(
            fstat(dir.as_raw_fd())?.st_dev == fstat(backup.as_raw_fd())?.st_dev
                && read(backup, &format!("before-{index}"))?.as_deref() == expected,
            "The private backup or destination volume changed"
        );
        let saved = read(backup, &format!("old-{index}"))?;
        let staged = read(backup, &format!("new-{index}"))?;
        let current = read(dir, self.name()?)?;
        if saved.as_deref() == expected && staged.is_none() && current.as_deref() == desired {
            return Ok(Transfer::Complete);
        }
        ensure!(staged.as_deref() == desired, "Staged file changed");
        if saved.is_none() && expected.is_some() {
            ensure!(
                current.as_deref() == expected,
                "File changed before delivery"
            );
            Ok(Transfer::SaveOriginal)
        } else {
            ensure!(
                saved.as_deref() == expected && current.is_none(),
                "File changed after backup"
            );
            Ok(Transfer::Publish)
        }
    }

    fn name(&self) -> Result<&str> {
        self.path.rsplit('/').next().context("Missing name")
    }
    fn sides(&self, undo: bool) -> (Option<&[u8]>, Option<&[u8]>) {
        let (original, applied) = (self.original.as_deref(), self.applied.as_deref());
        if undo {
            (applied, original)
        } else {
            (original, applied)
        }
    }
}

impl Plan {
    pub(super) fn verify(&self, applied: bool, artifacts: &Path) -> Result<()> {
        let device = artifacts.metadata()?.dev();
        for edit in &self.edits {
            let dir = parent(&self.root, &edit.path)?;
            ensure!(
                fstat(dir.as_raw_fd())?.st_dev as u64 == device,
                "Delivery needs the same volume as the private backup."
            );
            ensure!(
                read(&dir, edit.name()?)?.as_deref() == edit.sides(applied).0,
                "Checkout has changed"
            );
        }
        Ok(())
    }

    pub(super) fn stage(&self, artifacts: &Path, operation: &str, undo: bool) -> Result<()> {
        let dir = vault(artifacts, operation, true)?;
        let paths: Vec<_> = self.edits.iter().map(|edit| &edit.path).collect();
        stage(&dir, "files.json", &serde_json::to_vec_pretty(&paths)?)?;
        for (index, edit) in self.edits.iter().enumerate() {
            if let Some(original) = edit.sides(undo).0 {
                stage(&dir, &format!("before-{index}"), original)?;
            }
            if let Some(target) = edit.sides(undo).1 {
                stage(&dir, &format!("new-{index}"), target)?;
            }
        }
        fsync(dir.as_raw_fd())?;
        Ok(())
    }

    // Never resume into a conflict already visible on a later path.
    pub(super) fn verify_pending(
        &self,
        artifacts: &Path,
        operation: &str,
        undo: bool,
    ) -> Result<()> {
        let backup = vault(artifacts, operation, false)?;
        let paths: Vec<_> = self.edits.iter().map(|edit| &edit.path).collect();
        ensure!(
            read(&backup, "files.json")? == Some(serde_json::to_vec_pretty(&paths)?),
            "The saved file list changed"
        );
        for (index, edit) in self.edits.iter().enumerate() {
            let dir = parent(&self.root, &edit.path)?;
            edit.state(&dir, &backup, index, undo)?;
        }
        Ok(())
    }

    pub(super) fn transfer(&self, artifacts: &Path, operation: &str, undo: bool) -> Result<()> {
        let backup = vault(artifacts, operation, false)?;
        for (index, edit) in self.edits.iter().enumerate() {
            let (expected, desired) = edit.sides(undo);
            let dir = parent(&self.root, &edit.path)?;
            let name = edit.name()?;
            let (old, new) = (format!("old-{index}"), format!("new-{index}"));
            match edit.state(&dir, &backup, index, undo)? {
                Transfer::Complete => continue,
                Transfer::Publish => (),
                Transfer::SaveOriginal => {
                    move_exclusive(&dir, name, &backup, &old)?;
                    if !matches!(read(&backup,&old),Ok(Some(bytes)) if Some(bytes.as_slice())==expected)
                    {
                        move_exclusive(&backup, &old, &dir, name)?;
                        anyhow::bail!("File changed during delivery");
                    }
                }
            }
            if desired.is_some() {
                move_exclusive(&backup, &new, &dir, name)?;
            }
        }
        self.verify(!undo, artifacts)
    }
}
