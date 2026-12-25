//! Historical lesson evidence and the shared publication lock.
use super::Request;
use anyhow::{Context, Result};
use fs2::FileExt;
use rusqlite::Connection;
use std::{os::unix::fs::OpenOptionsExt, path::Path};

mod files;
pub(crate) use files::{lesson_file_matches, lesson_root_id, move_index};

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
        "SELECT EXISTS(SELECT 1 FROM operation_receipts
          WHERE actor_key=?1 AND operation_kind='taskdeck_delivery_pending')",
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

pub(crate) fn acquire(artifacts: &Path) -> Result<DeliveryLock> {
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(artifacts.join("delivery.lock"))?;
    lock.try_lock_exclusive()
        .context("Another delivery is still running.")?;
    Ok(DeliveryLock(lock))
}
