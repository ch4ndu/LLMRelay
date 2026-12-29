use super::{checkpoint, Checkpoint, Observation, Seal, Verdict};
use crate::{
    delivery::publication_history::{self, Rule},
    store::json_hash,
};
use anyhow::Result;
use rusqlite::{params, Connection};

// The checkpoint keeps the actual remote head. Only a separate replacement
// can use a confirmed PR that still points to the previous accepted revision.
pub(in crate::delivery::target) fn matches_remote(
    db: &Connection,
    point: &Checkpoint,
) -> Result<bool> {
    let s = &point.source;
    let Some(remote) = &point.target.remote else {
        return Ok(false);
    };
    if !matches!(&remote.target, Observation::Commit(id) if id == &point.target.local) {
        return Ok(false);
    }
    let mut statement = checkpoint::publication_history(db)?;
    let mut rows = statement.query([&s.task_id])?;
    let latest = checkpoint::next_publication(&mut rows)?;
    if latest.as_ref().is_some_and(|r| r.pending()) {
        return Ok(false);
    }
    let Some(record) = latest.as_ref().filter(|r| r.state == "rework") else {
        return Ok(match &remote.head {
            Observation::Absent => latest.as_ref().is_none_or(|r| r.proven_unpublished()),
            Observation::Commit(head) => head == &s.head,
            Observation::Unknown => false,
        });
    };
    if !matches!(&remote.head, Observation::Commit(id) if id == &record.head)
        || s.cleared
        || s.review
            .as_ref()
            .is_none_or(|r| r.verdict != Verdict::Approved)
        || record.number.is_none()
        || record.pr_node.is_none()
        || record.registration != point.target.registration
        || record.repository != remote.repository
        || record.target_branch != point.target.branch
        || record.selected_input.as_ref().map(json_hash).transpose()? != point.selected_input_hash
        || !record.reviewed_source(db, s)?
        || checkpoint::seal(db, s)? != Some(Seal::Accepted)
    {
        return Ok(false);
    }
    let Some(history) =
        publication_history::trace(db, record, &s.attempt_id, Rule::Replacement, || {
            checkpoint::next_publication(&mut rows)
        })?
    else {
        return Ok(false);
    };
    // reviewed_source already proved the successful retry's child.
    if history.len() > 1 && publication_history::children(db, &record.target.attempt_id)? != 1 {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_repositories d
             WHERE d.project_id=?1 AND d.registration=?2 AND d.repository=?3)",
        params![
            record.target.project_id,
            record.registration,
            record.repository
        ],
        |row| row.get::<_, bool>(0),
    )?)
}

pub(in crate::delivery::target) fn acknowledged(
    point: &Checkpoint,
    changed_scope: bool,
    revisions: &[String],
) -> bool {
    match point.target.remote.as_ref().map(|r| &r.head) {
        Some(Observation::Commit(head)) if head != &point.source.head => {
            changed_scope && revisions.contains(head)
        }
        _ => true,
    }
}
