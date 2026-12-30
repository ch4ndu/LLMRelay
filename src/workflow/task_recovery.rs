use super::{
    bump_task, require_current_unfinished_attempt, require_quiescent_session_boundary, result,
    UNCONFIRMED_GUIDANCE_STATES, UNRECORDED_LIVE_PROCESSES,
};
use crate::domain::{
    OperationResult, RestartCandidateResult, StaleRestartCandidateCancellation,
    UnconfirmedGuidanceAbandonment,
};
use crate::store::{ResumeHold, Store};
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

/// The attempt's external-effect reservations whose outcome is not yet
/// observed. Every process start, resume, signal, terminal write, check,
/// snapshot capture and rework materialization is reserved in one of these
/// states before it begins and leaves them only on an observed outcome, so no
/// row means positive settlement.
const UNSETTLED_EFFECTS: &str = "
    SELECT 'an open recovery item' FROM recovery_records
     WHERE attempt_id=?1 AND state='attention_required'
       AND COALESCE(json_extract(detail_json,'$.kind'),'')!='coordinator_failure'
    UNION SELECT 'an agent start, resume or stop whose outcome is not recorded' FROM sessions s
      JOIN role_generations rg ON rg.id=s.role_generation_id
     WHERE rg.attempt_id=?1 AND s.status IN ('launch_reserved','interrupt_requested','recovery_required')
    UNION SELECT 'guidance whose delivery is unconfirmed' FROM guidance_messages
     WHERE attempt_id=?1 AND state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown')
    UNION SELECT 'a review whose delivery is not confirmed' FROM review_requests
     WHERE attempt_id=?1 AND delivery_state IN ('launching','ambiguous')
    UNION SELECT 'a check whose start is not recorded' FROM check_runs
     WHERE attempt_id=?1 AND status IN ('launch_reserved','launch_ambiguous','recovery_required')
    UNION SELECT 'a snapshot capture that has not finished' FROM freeze_intents
     WHERE attempt_id=?1 AND state IN ('reserved','capturing','recovery_required')
    UNION SELECT 'a session restart whose outcome is not recorded' FROM restart_candidates
     WHERE attempt_id=?1 AND state IN ('admitting','pending_reconciliation')
    UNION SELECT 'rework setup that needs recovery' FROM rework_intents
     WHERE new_attempt_id=?1 AND state='recovery_required'
    UNION SELECT 'rework setup that is still underway' FROM rework_intents
     WHERE new_attempt_id=?1 AND state='materializing' AND id IS NOT ?2";

pub(crate) fn unsettled_effects(connection: &Connection, attempt_id: &str) -> Result<Vec<String>> {
    effect_blockers(connection, attempt_id, None)
}

fn effect_blockers(
    connection: &Connection,
    attempt: &str,
    rolled_back_intent: Option<&str>,
) -> Result<Vec<String>> {
    let mut statement = connection.prepare(UNSETTLED_EFFECTS)?;
    let effects = statement
        .query_map(params![attempt, rolled_back_intent], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(effects)
}

// The synchronous policy call returned before its failure record rolled back.
// Only the same reservation may re-enter prepare_rework to verify existing bytes.
pub(super) fn retry_blockers(
    connection: &Connection,
    attempt: &str,
    recovery: &str,
) -> Result<Vec<String>> {
    let binding: Option<String> = connection
        .query_row(
            "SELECT json_extract(detail_json,'$.causal_identity.policy_write_rollback')
             FROM recovery_records WHERE id=?1 AND attempt_id=?2 AND state='attention_required'
               AND json_extract(detail_json,'$.kind')='coordinator_failure'
               AND json_extract(detail_json,'$.operation')='rework_materialization'",
            params![recovery, attempt],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if let Some(binding) = binding {
        let binding: serde_json::Value = serde_json::from_str(&binding)?;
        if crate::operations::policy_failure_owned(connection, attempt, &binding)? {
            return effect_blockers(connection, attempt, binding["intent"].as_str());
        }
        return Ok(vec!["the rework reservation or its owner changed".into()]);
    }
    unsettled_effects(connection, attempt)
}

/// A failed step carries no process proof, so cancelling through it needs every effect settled.
pub(super) fn require_settled_for_exact_cancel(
    connection: &Connection,
    attempt_id: &str,
    failed_step: bool,
) -> Result<()> {
    if Store::resume_conflicts(connection, attempt_id, None)?
        .iter()
        .any(|conflict| matches!(conflict.state, ResumeHold::Unbound))
    {
        bail!("The attempt has an unmatched resume recovery record.")
    }
    let mut statement = connection.prepare(UNRECORDED_LIVE_PROCESSES)?;
    let mut unsettled = statement
        .query_map(params![attempt_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if failed_step {
        unsettled.extend(unsettled_effects(connection, attempt_id)?);
    }
    if !unsettled.is_empty() {
        bail!(
            "cancelling now would release the task while it still has {}; use Cancel, which stops that work before releasing the task",
            unsettled.join(", ")
        )
    }
    Ok(())
}

/// Why a failed step would fail again for a known, unchanged cause. A failed
/// guidance delivery cannot succeed while the attempt's reviewed instruction
/// files are still not ready, so that prerequisite blocks Retry in the
/// projection, the handler and automatic release alike. Restoring or
/// reauthorizing the files removes it; other causes stay retryable.
pub(crate) fn failed_step_prerequisite(
    connection: &Connection,
    attempt_id: &str,
    operation: Option<&str>,
) -> Option<String> {
    if operation != Some("guidance_delivery") {
        return None;
    }
    crate::trip::require_attempt_ready(connection, attempt_id, None)
        .err()
        .map(|error| format!("{error:#}"))
}

/// Releases one failed automatic step so a later tick re-evaluates its attempt
/// from current state. Nothing is repeated here and no other hold changes. A
/// step that may have started an external effect stays held until every
/// effect reservation of the attempt has an observed outcome.
#[allow(clippy::too_many_arguments)]
pub(super) fn release_failed_step(
    transaction: &Transaction<'_>,
    operation_id: &str,
    task_id: &str,
    attempt_id: &str,
    recovery_id: &str,
    expected_version: i64,
    evidence: &str,
    now: &str,
) -> Result<OperationResult> {
    let (effect, operation): (Option<String>, Option<String>) = transaction
        .query_row(
            "SELECT json_extract(detail_json,'$.effect_certainty'),json_extract(detail_json,'$.operation')
             FROM recovery_records
             WHERE id=?1 AND attempt_id=?2 AND session_id IS NULL AND state='attention_required'
               AND json_extract(detail_json,'$.kind')='coordinator_failure'",
            params![recovery_id, attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| {
            anyhow!("only a failed automatic step can be released with retry_failed_step")
        })?;
    if let Some(cause) = failed_step_prerequisite(transaction, attempt_id, operation.as_deref()) {
        bail!(
            "retrying would fail the same way because the task's reviewed instruction files are not ready ({cause}); restore them to their approved content or approve the change under Review changed instruction files first"
        )
    }
    if effect.as_deref() != Some("none") {
        let unsettled = retry_blockers(transaction, attempt_id, recovery_id)?;
        if !unsettled.is_empty() {
            bail!(
                "the failed step may have started an agent action, so it cannot be retried until these have a known outcome: {}",
                unsettled.join(", ")
            )
        }
    }
    transaction.execute(
        "UPDATE recovery_records SET state='resolved_retry',resolved_at=?1,updated_at=?1,
                detail_json=json_set(detail_json,'$.resolution',json_object(
                  'decision','retry_failed_step','operation_id',?2,'human_annotation',?3))
         WHERE id=?4 AND state='attention_required'",
        params![now, operation_id, evidence, recovery_id],
    )?;
    bump_task(transaction, task_id, expected_version, now)?;
    Ok(result(
        operation_id,
        "attempt",
        attempt_id.to_owned(),
        Some(expected_version + 1),
        "failed_step_released",
    ))
}

/// Marks one unconfirmed guidance delivery abandoned after re-deriving every
/// supplied binding from stored state. Body, delivery identity and timestamps
/// are kept; the replaced state and reason are preserved in the audit detail.
/// Task hold, attention and review accounting are untouched.
pub(super) fn abandon_unconfirmed_guidance(
    transaction: &Transaction<'_>,
    operation_id: &str,
    delivery: &UnconfirmedGuidanceAbandonment,
    quiescence: &serde_json::Value,
    now: &str,
) -> Result<serde_json::Value> {
    const ABANDONED_REASON: &str = "human_abandoned_unconfirmed_delivery";
    if !UNCONFIRMED_GUIDANCE_STATES.contains(&delivery.expected_state.as_str()) {
        bail!(
            "expected_state must be delivery_reserved, written_awaiting_submit or delivery_unknown"
        )
    }
    let reason = delivery.reason.trim();
    if reason.is_empty() || reason.len() > 4096 {
        bail!("a reason of at most 4096 bytes is required to abandon guidance")
    }
    require_current_unfinished_attempt(
        transaction,
        &delivery.task_id,
        &delivery.attempt_id,
        delivery.expected_version,
    )?;
    let previous: String = transaction
        .query_row(
            "SELECT json_object('id',id,'attempt_id',attempt_id,'role_generation_id',role_generation_id,
                'body',body,'state',state,'reason',reason,'created_at',created_at,
                'written_at',written_at,'submitted_at',submitted_at,'acknowledged_at',acknowledged_at,
                'delivery_session_id',delivery_session_id,
                'delivery_transcript_epoch',delivery_transcript_epoch,
                'delivery_resume_invocation_id',delivery_resume_invocation_id)
             FROM guidance_messages WHERE id=?1",
            params![delivery.guidance_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| anyhow!("guidance {} does not exist", delivery.guidance_id))?;
    let previous: serde_json::Value = serde_json::from_str(&previous)?;
    let mismatched = [
        ("attempt_id", Some(delivery.attempt_id.as_str())),
        (
            "role_generation_id",
            Some(delivery.role_generation_id.as_str()),
        ),
        (
            "delivery_session_id",
            Some(delivery.delivery_session_id.as_str()),
        ),
        (
            "delivery_transcript_epoch",
            Some(delivery.delivery_transcript_epoch.as_str()),
        ),
        (
            "delivery_resume_invocation_id",
            delivery.delivery_resume_invocation_id.as_deref(),
        ),
        ("state", Some(delivery.expected_state.as_str())),
    ]
    .into_iter()
    .filter(|(field, supplied)| previous[*field].as_str() != *supplied)
    .map(|(field, _)| field)
    .collect::<Vec<_>>();
    if !mismatched.is_empty() {
        bail!(
            "guidance {} does not match the supplied delivery binding: {}",
            delivery.guidance_id,
            mismatched.join(", ")
        )
    }
    let (generation_bound, session_bound, invocation_bound): (bool, bool, bool) = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM role_generations WHERE id=?1 AND attempt_id=?2),
                    EXISTS(SELECT 1 FROM sessions WHERE id=?3 AND role_generation_id=?1),
                    ?5 IS NULL OR EXISTS(SELECT 1 FROM resume_invocations
                      WHERE id=?5 AND session_id=?3 AND transcript_epoch=?4)",
            params![
                delivery.role_generation_id,
                delivery.attempt_id,
                delivery.delivery_session_id,
                delivery.delivery_transcript_epoch,
                delivery.delivery_resume_invocation_id
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
    if !generation_bound {
        bail!("the guidance role generation does not belong to the attempt")
    }
    if !session_bound {
        bail!("the delivery session does not belong to the guidance role generation")
    }
    if !invocation_bound {
        bail!("the delivery resume invocation does not belong to the delivery session and transcript epoch")
    }
    require_quiescent_session_boundary(
        transaction,
        &delivery.delivery_session_id,
        &delivery.attempt_id,
        quiescence,
        "guidance cannot be abandoned",
    )?;
    let changed = transaction.execute(
        "UPDATE guidance_messages SET state='abandoned',reason=?1
         WHERE id=?2 AND state=?3 AND attempt_id=?4 AND role_generation_id=?5
           AND delivery_session_id=?6 AND delivery_transcript_epoch=?7
           AND delivery_resume_invocation_id IS ?8",
        params![
            ABANDONED_REASON,
            delivery.guidance_id,
            delivery.expected_state,
            delivery.attempt_id,
            delivery.role_generation_id,
            delivery.delivery_session_id,
            delivery.delivery_transcript_epoch,
            delivery.delivery_resume_invocation_id
        ],
    )?;
    if changed != 1 {
        bail!(
            "guidance {} changed before it could be abandoned",
            delivery.guidance_id
        )
    }
    let detail = serde_json::json!({
        "guidance_id":delivery.guidance_id,"task_id":delivery.task_id,
        "attempt_id":delivery.attempt_id,"state":"abandoned","reason":ABANDONED_REASON,
        "human_reason":reason,"delivery_outcome":"unconfirmed","previous":previous,
        "quiescence":quiescence,
    });
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,old_version,new_version,detail_json,created_at)
         VALUES(?1,?2,'human','guidance.delivery.abandoned','guidance_message',?3,?4,?5,?6,?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            delivery.guidance_id,
            delivery.expected_version,
            delivery.expected_version + 1,
            detail.to_string(),
            now
        ],
    )?;
    Ok(detail)
}

/// Moves one exactly identified skipped restart candidate to the existing
/// terminal `cancelled` disposition. `result_json`, `source` and `requested_by`
/// are kept; the replaced state, reason and timestamp are preserved in the
/// audit detail. Task hold, attention and review accounting are untouched.
pub(super) fn cancel_stale_restart_candidate(
    transaction: &Transaction<'_>,
    operation_id: &str,
    candidate: &StaleRestartCandidateCancellation,
    quiescence: &serde_json::Value,
    now: &str,
) -> Result<serde_json::Value> {
    const CANCELLED_REASON: &str = "explicit user cancellation of a stale skipped restart candidate; no native resume or fresh dispatch was implied";
    // Queued, admitting, parked and failed candidates still carry restart
    // authority and keep their own recovery routes.
    if candidate.expected_state != "skipped" {
        bail!("only a skipped restart candidate can be cancelled; expected_state must be skipped")
    }
    let reason = candidate.reason.trim();
    if reason.is_empty() || reason.len() > 4096 {
        bail!("a reason of at most 4096 bytes is required to cancel a restart candidate")
    }
    require_current_unfinished_attempt(
        transaction,
        &candidate.task_id,
        &candidate.attempt_id,
        candidate.expected_version,
    )?;
    let (previous, result_json): (String, String) = transaction
        .query_row(
            "SELECT json_object('session_id',rc.session_id,'attempt_id',rc.attempt_id,
                'task_id',rc.task_id,'source',rc.source,'state',rc.state,'reason',rc.reason,
                'requested_by',rc.requested_by,'result_json',rc.result_json,
                'created_at',rc.created_at,'updated_at',rc.updated_at,
                'role_generation_id',s.role_generation_id,
                'generation_attempt_id',rg.attempt_id),rc.result_json
             FROM restart_candidates rc JOIN sessions s ON s.id=rc.session_id
             JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rc.session_id=?1",
            params![candidate.session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| {
            anyhow!(
                "no restart candidate exists for session {}",
                candidate.session_id
            )
        })?;
    let previous: serde_json::Value = serde_json::from_str(&previous)?;
    let result_sha256 = hex::encode(Sha256::digest(result_json.as_bytes()));
    let mut mismatched = [
        ("attempt_id", Some(candidate.attempt_id.as_str())),
        ("generation_attempt_id", Some(candidate.attempt_id.as_str())),
        ("task_id", Some(candidate.task_id.as_str())),
        (
            "role_generation_id",
            Some(candidate.role_generation_id.as_str()),
        ),
        ("state", Some(candidate.expected_state.as_str())),
        ("source", Some(candidate.expected_source.as_str())),
        ("requested_by", candidate.expected_requested_by.as_deref()),
        ("updated_at", Some(candidate.expected_updated_at.as_str())),
    ]
    .into_iter()
    .filter(|(field, supplied)| previous[*field].as_str() != *supplied)
    .map(|(field, _)| field)
    .collect::<Vec<_>>();
    if result_sha256 != candidate.expected_result_sha256 {
        mismatched.push("result_sha256");
    }
    if !mismatched.is_empty() {
        bail!(
            "restart candidate for session {} does not match the supplied binding: {}",
            candidate.session_id,
            mismatched.join(", ")
        )
    }
    let result = RestartCandidateResult::parse(&result_json)?;
    result.validate_candidate_state("skipped", &candidate.session_id)?;
    if result.restart.admission.is_some()
        || result.restart.active_batch().is_some()
        || result.restart.next_due_at.is_some()
    {
        bail!("the restart candidate still carries admission, batch or scheduled resume authority")
    }
    let (desired_running, attempt_admission): (bool, bool) = transaction.query_row(
        "SELECT (SELECT desired_running FROM sessions WHERE id=?1),
                EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=?2
                  AND state IN ('admitting','pending_reconciliation'))",
        params![candidate.session_id, candidate.attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    // Startup re-prepares desired-running sessions and would overwrite the cancellation.
    if desired_running {
        bail!("the restart candidate cannot be cancelled while its session is still marked to be restored at startup")
    }
    if attempt_admission {
        bail!("the restart candidate cannot be cancelled while a restart admission or reconciliation is pending for the attempt")
    }
    require_quiescent_session_boundary(
        transaction,
        &candidate.session_id,
        &candidate.attempt_id,
        quiescence,
        "the restart candidate cannot be cancelled",
    )?;
    let changed = transaction.execute(
        "UPDATE restart_candidates SET state='cancelled',reason=?1,updated_at=?2
         WHERE session_id=?3 AND state='skipped' AND attempt_id=?4 AND task_id=?5
           AND source=?6 AND requested_by IS ?7 AND updated_at=?8 AND result_json=?9",
        params![
            CANCELLED_REASON,
            now,
            candidate.session_id,
            candidate.attempt_id,
            candidate.task_id,
            candidate.expected_source,
            candidate.expected_requested_by,
            candidate.expected_updated_at,
            result_json
        ],
    )?;
    if changed != 1 {
        bail!(
            "restart candidate for session {} changed before it could be cancelled",
            candidate.session_id
        )
    }
    let detail = serde_json::json!({
        "session_id":candidate.session_id,"task_id":candidate.task_id,
        "attempt_id":candidate.attempt_id,"state":"cancelled","reason":CANCELLED_REASON,
        "human_reason":reason,"native_resume_implied":false,"fresh_dispatch_implied":false,
        "previous":previous,"quiescence":quiescence,
    });
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,old_version,new_version,detail_json,created_at)
         VALUES(?1,?2,'human','restart.candidate.cancelled','session',?3,?4,?5,?6,?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            candidate.session_id,
            candidate.expected_version,
            candidate.expected_version + 1,
            detail.to_string(),
            now
        ],
    )?;
    Ok(detail)
}

pub(super) fn park_resolved_admission(
    transaction: &rusqlite::Transaction<'_>,
    session: &str,
    attempt: &str,
    recovery_id: &str,
    now: &str,
) -> Result<()> {
    let row: Option<(String, String, String)> = transaction
        .query_row(
            "SELECT rc.state,rc.result_json,s.role_generation_id FROM restart_candidates rc
         JOIN sessions s ON s.id=rc.session_id WHERE rc.session_id=?1 AND rc.attempt_id=?2",
            params![session, attempt],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((state, raw, generation)) = row else {
        return Ok(());
    };
    if matches!(
        state.as_str(),
        "resumed" | "released_fresh_dispatch" | "cancelled"
    ) {
        return Ok(());
    }
    if state == "admitting" && Store::resume_conflicts(transaction, attempt, Some(session))?
        .iter()
        .any(|conflict| matches!(&conflict.state, ResumeHold::Confirmed(id) if id == recovery_id))
    {
        return Ok(());
    }
    let mut result = RestartCandidateResult::parse(&raw)?;
    result.validate_candidate_state(&state, session)?;
    let incident = result.get("startup_admission_reconciliation");
    if !incident.is_some_and(|value| {
        value["recovery_id"] == recovery_id && value["role_generation_id"] == generation
    }) {
        return Ok(());
    }
    let stale = incident.is_some_and(|value| value["authority"] == "stale");
    let capped = result.restart.replacement_failures >= 3;
    result.set("native_resume_forbidden", serde_json::Value::Bool(true));
    result.set(
        "fresh_dispatch_requires_explicit_continue",
        serde_json::Value::Bool(true),
    );
    let next_state = if stale || capped { "blocked" } else { "parked" };
    transaction.execute("UPDATE restart_candidates SET state=?1,reason='verified interrupted admission is parked until explicit Continue',result_json=?2,updated_at=?3 WHERE session_id=?4 AND state=?5",
        params![next_state,result.encode()?,now,session,state])?;
    Ok(())
}
