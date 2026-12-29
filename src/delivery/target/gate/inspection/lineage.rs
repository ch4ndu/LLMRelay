use super::{unchanged_since, Local, Seal};
use crate::delivery::{
    oid,
    target::{
        model::{Checkpoint, Source},
        source_row,
    },
};
use anyhow::Result;
use rusqlite::{params, Connection};

// A repair may clear attempts.candidate_hash before the next seal. Bind the
// saved proposal to the current owner independently of the verdict projection.
pub(super) fn anchor(
    db: &Connection,
    point: &Checkpoint,
    id: &str,
    checkpoint: &str,
) -> Result<Option<String>> {
    let source = &point.source;
    let mut stmt = db.prepare(
        "SELECT p.*,c.created_at FROM target_proposals p
         JOIN target_latest_comparisons c ON c.operation_id=p.proposal_id AND c.state='applied'
         JOIN attempts a ON a.id=p.attempt_id AND a.base_revision=p.base_revision
         JOIN task_workspace_plans q ON q.task_id=p.task_id AND q.branch=p.target_branch
         JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=p.task_id AND o.state='owned'
           AND o.workspace_id=p.workspace_id AND o.branch=p.branch AND o.generation=p.branch_generation
         JOIN delivery_workspaces w ON w.workspace_id=o.workspace_id AND w.generation=p.workspace_generation
         WHERE p.proposal_id=?1 AND p.checkpoint_hash=?2 AND p.target_oid=?3
           AND NOT EXISTS(SELECT 1 FROM delivery_blocked_attempts WHERE attempt_id=a.id)",
    )?;
    let mut rows = stmt.query(params![id, checkpoint, point.target.local])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    if source_row(db, row, source.prior_hold.clone())? != *source {
        return Ok(None);
    }
    Ok(Some(row.get("created_at")?))
}

pub(super) fn seals(
    db: &Connection,
    local: &Local,
    source: &Source,
    created: &str,
) -> Result<Option<Vec<Seal>>> {
    let mut stmt = db.prepare(
        "SELECT f.id,r.snapshot_id,r.parent,r.commit_oid,r.tree,r.candidate_hash,r.proof,
                f.created_at,f.updated_at,v.id IS NOT NULL AS sealed,r.rowid,
                f.rowid=(SELECT max(rowid) FROM freeze_intents WHERE attempt_id=?1 AND kind='candidate'),
                f.source_role_generation_id
         FROM freeze_intents f
         LEFT JOIN local_review_rounds r ON r.freeze_id=f.id AND r.attempt_id=f.attempt_id
         LEFT JOIN snapshots v ON v.id=r.snapshot_id AND v.attempt_id=f.attempt_id
           AND f.state='complete' AND f.result_snapshot_id=r.snapshot_id
           AND (f.source_role_generation_id IS NULL OR EXISTS(SELECT 1 FROM role_generations g
             WHERE g.id=f.source_role_generation_id AND g.attempt_id=f.attempt_id))
           AND r.changed=(r.parent<>r.commit_oid) AND v.complete=1 AND v.kind='candidate'
           AND v.workspace_id=?3 AND v.original_base=?4 AND v.snapshot_base=r.commit_oid
           AND v.candidate_head=r.commit_oid AND v.manifest_hash=r.candidate_hash AND v.workspace_hash=r.candidate_hash
         WHERE f.attempt_id=?1 AND f.kind='candidate'
           AND f.rowid>=(SELECT rowid FROM freeze_intents WHERE id=?2)
           AND (f.state='complete' OR r.freeze_id IS NOT NULL)
         ORDER BY f.rowid LIMIT 66",
    )?;
    let mut rows = stmt.query(params![
        source.attempt_id,
        source.round_id,
        source.workspace_id,
        source.base
    ])?;
    let mut seals = Vec::new();
    let mut previous = None;
    let mut latest = false;
    while let Some(row) = rows.next()? {
        if !row.get::<_, bool>("sealed")? || seals.len() == 65 {
            return Ok(None);
        }
        let seal = Seal {
            freeze: row.get(0)?,
            snapshot: row.get(1)?,
            parent: row.get(2)?,
            commit: row.get(3)?,
            tree: row.get(4)?,
            hash: row.get(5)?,
            proof: row.get(6)?,
            started: row.get(7)?,
            completed: row.get(8)?,
            generation: row.get(12)?,
        };
        let ordinal: i64 = row.get(10)?;
        if !oid(&seal.commit) || !oid(&seal.tree) || previous.is_some_and(|n| n >= ordinal) {
            return Ok(None);
        }
        previous = Some(ordinal);
        latest = row.get(11)?;
        seals.push(seal);
    }
    let (Some(first), Some(last)) = (seals.first(), seals.last()) else {
        return Ok(None);
    };
    if !latest
        || first.freeze != source.round_id
        || first.snapshot != source.snapshot_id
        || first.commit != source.head
        || first.hash != source.candidate_hash
        || last.commit != local.head.oid
        || Some(&last.snapshot) != local.round.as_ref()
        || local
            .candidate
            .as_ref()
            .is_some_and(|hash| hash != &last.hash)
        || seals
            .windows(2)
            .any(|pair| pair[0].commit != pair[1].parent)
        || !db.query_row(
            "SELECT count(*)=?3 FROM local_review_rounds WHERE attempt_id=?1
             AND rowid>=(SELECT rowid FROM local_review_rounds WHERE freeze_id=?2)",
            params![source.attempt_id, source.round_id, seals.len() as i64],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    // A later no-op seal must never extend the window for a ref rewrite.
    let promotion = seals[1..].iter().rev().find(|s| s.commit != s.parent);
    let unchanged = unchanged_since(&local.head, created)?;
    if let Some(change) = promotion {
        if unchanged
            || unchanged_since(&local.head, &change.started)?
            || !unchanged_since(&local.head, &change.completed)?
        {
            return Ok(None);
        }
    } else if !unchanged {
        return Ok(None);
    }
    Ok(Some(seals))
}
