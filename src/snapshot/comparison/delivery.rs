//! Historical lesson evidence and the shared publication lock.
use super::Request;
use anyhow::{Context, Result};
use fs2::FileExt;
use rusqlite::Connection;
use std::{
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{Duration, Instant},
};

mod files;
pub(crate) use files::{lesson_file_matches, lesson_root_id, move_exclusive, move_index};

// None withholds delivery. Original-folder results need no Apply ID.
pub(crate) fn lesson_delivery(
    db: &Connection,
    target: &crate::ledger::LessonTarget,
) -> Result<Option<Option<String>>> {
    let Some((repository, original)) = super::lesson_row(db, target, true, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?.is_some(),
        ))
    })?
    else {
        return Ok(None);
    };
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity=?1 OR repository_identity IS NULL)",
        [&repository],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    if original {
        return Ok(Some(None));
    }
    let request = Request {
        project_id: Some(target.source.project_id.clone()),
        task_id: target.source.task_id.clone(),
        attempt_id: target.source.attempt_id.clone(),
        snapshot_id: target.snapshot_id.clone(),
        candidate_hash: target.candidate_hash.clone(),
        index: None,
    };
    crate::delivery::dependencies::lesson(db, &request)
}

// A concurrently launched child may briefly inherit a duplicate descriptor
// before exec. Release the lock at the end of this operation even in that case.
pub(crate) struct DeliveryLock(std::fs::File);
impl Drop for DeliveryLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

pub(crate) fn repository_lock(common: &Path) -> Result<DeliveryLock> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(common)?;
    file.try_lock_exclusive()
        .context("Another Git operation owns this repository. Refresh after it finishes.")?;
    let lock = DeliveryLock(file);
    let pinned = lock.0.metadata()?;
    let current = std::fs::symlink_metadata(common)?;
    anyhow::ensure!(
        current.is_dir() && pinned.dev() == current.dev() && pinned.ino() == current.ino(),
        "The Git directory changed. Verify the repository."
    );
    Ok(lock)
}

pub(crate) fn acquire(artifacts: &Path) -> Result<DeliveryLock> {
    lock_journal(artifacts, Duration::ZERO)
}

pub(crate) fn acquire_for_outcome(artifacts: &Path) -> Result<DeliveryLock> {
    lock_journal(artifacts, Duration::from_millis(500))
}

#[cfg(all(test, target_os = "macos"))]
thread_local! {
    pub(crate) static RELEASE_ON_CONTENTION: std::cell::Cell<Option<DeliveryLock>> = const { std::cell::Cell::new(None) };
}

fn lock_journal(artifacts: &Path, wait: Duration) -> Result<DeliveryLock> {
    let path = artifacts.join("delivery.lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&path)?;
    let deadline = Instant::now() + wait;
    while let Err(error) = lock.try_lock_exclusive() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if error.kind() != std::io::ErrorKind::WouldBlock || remaining.is_zero() {
            return Err(error).context("Another delivery is still running.");
        }
        #[cfg(all(test, target_os = "macos"))]
        drop(RELEASE_ON_CONTENTION.take());
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
    let lock = DeliveryLock(lock);
    let pinned = lock.0.metadata()?;
    let current = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(
        current.is_file() && pinned.dev() == current.dev() && pinned.ino() == current.ino(),
        "The delivery lock changed. Refresh the review."
    );
    Ok(lock)
}
