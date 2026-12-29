use super::{checkpoint, Checkpoint, Observation, Seal, Verdict};
use crate::{delivery::journal::Record, store::json_hash};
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
    let mut history = checkpoint::publication_history(db)?;
    let mut rows = history.query([&s.task_id])?;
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
    Ok(confirmed_open(db, &mut rows, record, &s.attempt_id)?
        && db.query_row(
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

fn confirmed_open(
    db: &Connection,
    rows: &mut rusqlite::Rows<'_>,
    rework: &Record,
    current: &str,
) -> Result<bool> {
    let mut failed = None;
    while let Some(prior) = checkpoint::next_publication(rows)? {
        // Sequence is global. The prior ID identifies the adjacent request for this task.
        let next = failed.as_ref().unwrap_or(rework);
        if next.prior.as_ref() != Some(&prior.id)
            || prior.sequence >= next.sequence
            || !prior.precedes(db, next, current)?
        {
            return Ok(false);
        }
        let retried = failed.is_some() || prior.state != "open";
        if retried
            && (rework.repository_identity.is_none()
                || prior.instance != rework.instance
                || prior.repository_identity != rework.repository_identity
                || prior.target_head != rework.target_head
                || prior.text_hash != rework.text_hash
                || prior.pr_id != rework.pr_id
                || prior.published != rework.published)
        {
            return Ok(false);
        }
        match (prior.state.as_str(), prior.action.as_str()) {
            ("open", "create" | "open" | "update" | "refresh" | "merge") => {
                // reviewed_source already proved the successful retry's child.
                return Ok(failed.is_none()
                    || db.query_row(
                        "SELECT count(*)=1 FROM attempts WHERE parent_attempt_id=?1",
                        [&rework.target.attempt_id],
                        |row| row.get::<_, bool>(0),
                    )?);
            }
            ("failed", "rework") if no_local_effect(db, &prior)? => failed = Some(prior),
            _ => return Ok(false),
        }
    }
    Ok(false)
}

fn no_local_effect(db: &Connection, failed: &Record) -> Result<bool> {
    Ok(failed.integration.is_none()
        && failed.combined.is_none()
        && failed.hook_session.is_none()
        && failed.unpublished_target.is_none()
        && failed.recovered_create.is_none()
        && db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM rework_intents WHERE operation_id=?1)
             AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1
                AND (operation_kind!='pull_request_v5' OR actor_key!=?2))",
            params![failed.id, failed.target.task_id],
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
