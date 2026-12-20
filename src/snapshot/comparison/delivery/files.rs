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
use std::path::{Component, Path};
use std::time::Instant;

const FLAGS: OFlag = OFlag::O_NOFOLLOW
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NONBLOCK);
const DIRECTORY: OFlag = FLAGS.union(OFlag::O_RDONLY).union(OFlag::O_DIRECTORY);

fn parent(root: &Path, path: &str) -> Result<Dir> {
    parent_at(Dir::open(root, DIRECTORY, Mode::empty())?, path)
}

fn parent_at(mut dir: Dir, path: &str) -> Result<Dir> {
    let mut parts = path.split('/');
    parts.next_back();
    for part in parts {
        dir = Dir::openat(Some(dir.as_raw_fd()), part, DIRECTORY, Mode::empty())?;
    }
    Ok(dir)
}

fn lesson_root(root: &Path) -> Result<(Dir, [u64; 2])> {
    let relative = root
        .strip_prefix("/")
        .context("Expected absolute workspace path")?;
    // Resolve only the system temp aliases. O_NOFOLLOW must cover every
    // workspace ancestor, not just the final directory.
    #[cfg(target_os = "macos")]
    let anchor = if root.starts_with("/var") || root.starts_with("/tmp") {
        "/private"
    } else {
        "/"
    };
    #[cfg(not(target_os = "macos"))]
    let anchor = "/";
    let mut dir = Dir::open(anchor, DIRECTORY, Mode::empty())?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            anyhow::bail!("Invalid workspace ancestor");
        };
        dir = Dir::openat(
            Some(dir.as_raw_fd()),
            Path::new(name),
            DIRECTORY,
            Mode::empty(),
        )?;
    }
    let stat = fstat(dir.as_raw_fd())?;
    Ok((dir, [stat.st_dev as u64, stat.st_ino]))
}

pub(crate) fn lesson_root_id(root: &Path, deadline: Instant) -> Result<[u64; 2]> {
    let root = root.to_owned();
    super::super::bounded_read(deadline, move || Ok(lesson_root(&root)?.1))
}

fn open_regular_candidate(dir: &Dir, name: &str) -> Result<Option<File>> {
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
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

pub(crate) fn lesson_file_matches(
    root: &Path,
    path: &str,
    proof: &crate::ledger::LessonFile,
    deadline: Instant,
    expected_root: [u64; 2],
) -> Result<bool> {
    use super::super::{bounded_read, remaining, valid_saved_path, TEXT_LIMIT};

    remaining(deadline)?;
    if !valid_saved_path(path) || proof.size > TEXT_LIMIT {
        return Ok(false);
    }
    let (root, path, proof) = (root.to_owned(), path.to_owned(), proof.clone());
    bounded_read(deadline, move || {
        matches_at(&root, &path, &proof, deadline, expected_root)
    })
}

fn matches_at(
    root: &Path,
    path: &str,
    proof: &crate::ledger::LessonFile,
    deadline: Instant,
    expected_root: [u64; 2],
) -> Result<bool> {
    use super::super::remaining;
    use sha2::{Digest, Sha256};

    let name = path.rsplit('/').next().context("Missing lesson filename")?;
    let open = || {
        let (dir, identity) = lesson_root(root)?;
        if identity != expected_root {
            return Ok(None);
        }
        open_regular_candidate(&parent_at(dir, path)?, name)
    };
    let Some(mut file) = open()? else {
        return Ok(false);
    };
    let before = file.metadata()?;
    if !before.is_file()
        || before.nlink() != 1
        || before.len() != proof.size
        || before.mode() != proof.mode
    {
        return Ok(false);
    }
    remaining(deadline)?;
    let mut data = Vec::with_capacity(proof.size as usize);
    (&mut file).take(proof.size).read_to_end(&mut data)?;
    if data.len() as u64 != proof.size || hex::encode(Sha256::digest(data)) != proof.hash {
        return Ok(false);
    }
    remaining(deadline)?;
    let unchanged = |m: &std::fs::Metadata| {
        m.dev() == before.dev()
            && m.ino() == before.ino()
            && m.nlink() == 1
            && m.len() == before.len()
            && m.mode() == before.mode()
            && m.ctime() == before.ctime()
            && m.ctime_nsec() == before.ctime_nsec()
            && m.mtime() == before.mtime()
            && m.mtime_nsec() == before.mtime_nsec()
    };
    // Resolve from the root again to catch a replaced ancestor or leaf.
    let Some(current) = open()? else {
        return Ok(false);
    };
    Ok(unchanged(&file.metadata()?) && unchanged(&current.metadata()?))
}

fn read(dir: &Dir, name: &str) -> Result<Option<Vec<u8>>> {
    let Some(file) = open_regular_candidate(dir, name)? else {
        return Ok(None);
    };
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
