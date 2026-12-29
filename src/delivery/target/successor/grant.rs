use super::{checkpoint, history, Checkpoint, Decision, OperationState};
use crate::{store::json_hash, workflow::task_access};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

const REVIEW: &str = "Check the original task’s access and the linked replacement on the Mac.";

#[derive(serde::Serialize)]
struct Expiry {
    grant_id: String,
    successor_task_id: String,
    binding: String,
}

// At dispatch the immutable proposal supplies the same identity without
// loading the complete comparison and replay under the writer.
pub(in crate::delivery::target) struct Identity {
    pub task_id: String,
    pub attempt_id: String,
    pub workspace_id: String,
    pub checkpoint_hash: String,
}

impl Identity {
    pub fn from_point(point: &Checkpoint) -> Result<Self> {
        let s = &point.source;
        Ok(Self {
            task_id: s.task_id.clone(),
            attempt_id: s.attempt_id.clone(),
            workspace_id: s.workspace_id.clone(),
            checkpoint_hash: point.identity()?,
        })
    }
}

// The receipt, replay and access expiry all commit together.
fn proof(db: &Connection, s: &Identity, link: &str) -> Result<Expiry> {
    let receipt = history::load(db, link)?.context(REVIEW)?.receipt;
    let request = &receipt.request;
    ensure!(
        receipt.state == OperationState::Applied
            && matches!(request.decision, Decision::Link { .. })
            && request.target.task_id == s.task_id
            && request.target.attempt_id.as_ref() == Some(&s.attempt_id),
        REVIEW
    );
    let (grant_id, successor_task_id, facts): (String, String, String) = db.query_row(
        "SELECT g.id,l.successor_task_id,json_array(g.folder,g.created_at,c.digest,e.digest,e.restore_id)
         FROM target_links l JOIN tasks t ON t.id=l.source_task_id
         JOIN target_latest_comparisons o ON o.operation_id=l.proposal_id AND o.state='applied'
           AND o.task_id=t.id
         JOIN target_evidence c ON c.operation_id=o.operation_id AND c.proposal_id=l.proposal_id
         JOIN target_evidence e ON e.operation_id=l.link_id AND e.proposal_id=l.proposal_id
           AND e.checkpoint_hash=c.checkpoint_hash AND e.restore_id IS c.restore_id
         JOIN task_access_grants g ON g.task_id=t.id AND g.attempt_id=o.attempt_id
         WHERE l.link_id=?1 AND l.proposal_id=?2 AND l.disposition IN ('held','consumed')
           AND t.id=?3 AND t.lifecycle='in_progress' AND t.archived_at IS NULL
           AND o.attempt_id=?4 AND g.reserved_attempt=?4 AND g.state='expired'
           AND e.checkpoint_hash=?5
           AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=t.id AND state IN ('active','queued'))
           AND e.restore_id IS (SELECT json_extract(detail_json,'$.operation_id')
             FROM recovery_records WHERE id='database-restore-hold')
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold'
             AND (state!='resolved_quiescent' OR json_type(detail_json,'$.operation_id') IS NOT 'text'))",
        params![link, request.proposal_id, s.task_id, s.attempt_id, s.checkpoint_hash],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).context(REVIEW)?;
    let scope = task_access::expired_child_binding(db, &s.attempt_id, &s.workspace_id)?;
    Ok(Expiry {
        grant_id,
        successor_task_id,
        binding: json_hash(&(request.request_hash()?, facts, scope))?,
    })
}

pub(in crate::delivery::target) fn end(
    tx: &Transaction<'_>,
    link: &str,
    point: &Checkpoint,
) -> Result<()> {
    let attempt = &point.source.attempt_id;
    let grant = task_access::end_for_replacement_in(tx, attempt)?;
    let detail = proof(tx, &Identity::from_point(point)?, link)?;
    ensure!(detail.grant_id == grant, REVIEW);
    let now = chrono::Utc::now().to_rfc3339();
    ensure!(
        tx.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES('target-link-access:'||?1,?2,'service','target.link.access_expired','attempt',?1,?3,?4)",
            params![attempt, link, serde_json::to_string(&detail)?, now],
        )? == 1,
        REVIEW
    );
    Ok(())
}

pub(in crate::delivery::target) fn retained(
    db: &Connection,
    point: &Checkpoint,
) -> Result<(Option<String>, bool)> {
    retained_for(db, &Identity::from_point(point)?, None)
}

pub(in crate::delivery::target) fn retained_for(
    db: &Connection,
    s: &Identity,
    expected_link: Option<&str>,
) -> Result<(Option<String>, bool)> {
    let event: Option<(String, String, bool)> = db
        .query_row(
            "SELECT operation_id,detail_json,actor_kind='service' AND actor_id IS NULL
               AND event_code='target.link.access_expired' AND entity_kind='attempt' AND entity_id=?1
             FROM audit_events WHERE id='target-link-access:'||?1",
            [&s.attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((link, detail, valid)) = event {
        ensure!(
            valid
                && expected_link.is_none_or(|expected| expected == link)
                && serde_json::to_string(&proof(db, s, &link)?)? == detail,
            REVIEW
        );
        return Ok((Some(detail), false));
    }
    let running = db.query_row(
        "SELECT lifecycle='in_progress' FROM tasks WHERE id=?1",
        [&s.task_id],
        |row| row.get(0),
    )?;
    let access = checkpoint::access(db, &s.attempt_id, running)?;
    let active = access.is_some();
    Ok((access, active))
}
