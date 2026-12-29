//! Open every directory relative to an already checked descriptor. Never use
//! overwrite-by-rename. If another writer wins a race their file stays intact.
use anyhow::{ensure, Context, Result};
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{openat, OFlag};
use nix::sys::stat::{fstat, Mode};
use nix::unistd::fsync;
use std::ffi::CString;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
use std::time::Instant;

const FLAGS: OFlag = OFlag::O_NOFOLLOW
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NONBLOCK);
const DIRECTORY: OFlag = FLAGS.union(OFlag::O_RDONLY).union(OFlag::O_DIRECTORY);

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

pub(crate) fn move_index(from: &Path, source: &str, to: &Path, destination: &str) -> Result<()> {
    ensure!(
        from.canonicalize()? == from && to.canonicalize()? == to,
        "Index storage changed."
    );
    move_exclusive(
        &Dir::open(from, DIRECTORY, Mode::empty())?,
        source,
        &Dir::open(to, DIRECTORY, Mode::empty())?,
        destination,
    )
}

pub(crate) fn move_exclusive(from: &Dir, source: &str, to: &Dir, destination: &str) -> Result<()> {
    for part in [source, destination] {
        ensure!(
            !matches!(part, "" | "." | "..") && !part.contains('/'),
            "Expected a single file name."
        );
    }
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
