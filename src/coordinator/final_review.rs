use anyhow::{ensure, Result};
use rusqlite::{params, Transaction};
use uuid::Uuid;

/// Called after the checks and retained repair evidence have passed in this transaction.
pub(crate) fn advance(
    tx: &Transaction<'_>,
    attempt: &str,
    task: &str,
    candidate: &str,
    round: i64,
    now: &str,
) -> Result<bool> {
    if tx.execute(
        "UPDATE attempts SET phase='final_review',updated_at=?1
         WHERE id=?2 AND phase='checks' AND status='running' AND candidate_hash=?3
           AND task_id=?4 AND final_repair_round=?5",
        params![now, attempt, candidate, task, round],
    )? != 1
        || tx.execute(
            "UPDATE tasks SET version=version+1,updated_at=?1
             WHERE id=?2 AND attention='none' AND archived_at IS NULL",
            params![now, task],
        )? != 1
    {
        return Ok(false);
    }
    if round > 0 && issue_followup(tx, attempt, candidate, now)? {
        return Ok(true);
    }
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.phase.changed','attempt',?3,json_object('phase','final_review'),?4)",
        params![
            Uuid::new_v4().to_string(),
            Uuid::new_v4().to_string(),
            attempt,
            now
        ],
    )?;
    Ok(true)
}

fn issue_followup(tx: &Transaction<'_>, attempt: &str, candidate: &str, now: &str) -> Result<bool> {
    // A return to checks can precede even the first reservation. The phase receipt
    // and the corresponding budget version must commit together exactly once.
    let issued = tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         SELECT 'final-followup:'||f.review_request_id,f.operation_id,'service','attempt.phase.changed',
            'attempt',f.attempt_id,json_object('phase','final_review','cycle',f.cycle,
                'request_id',f.review_request_id,'candidate_hash',f.candidate_hash,
                'budget_id',b.id,'budget_version',b.version+1,'increment',1),?3
         FROM trip_final_recheck_receipts f JOIN review_budgets b ON b.attempt_id=f.attempt_id
         WHERE f.attempt_id=?1 AND f.candidate_hash=?2 AND f.current_recheck AND f.pending
           AND b.review_kind='final' AND b.initial_allowance+b.extension_allowance<9223372036854775807
           AND b.version<9223372036854775807
           AND NOT EXISTS(SELECT 1 FROM review_requests r WHERE r.attempt_id=f.attempt_id
             AND r.review_kind='final' AND r.rowid>f.ordinal)",
        params![attempt, candidate, now],
    )?;
    if issued == 0 {
        return Ok(false);
    }
    ensure!(
        issued == 1
            && tx.execute(
                "UPDATE review_budgets SET extension_allowance=extension_allowance+1,version=version+1
                 WHERE attempt_id=?1 AND review_kind='final'",
                [attempt],
            )? == 1,
        "Refresh the final review budget before continuing."
    );
    Ok(true)
}
