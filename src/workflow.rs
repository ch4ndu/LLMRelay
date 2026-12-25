use crate::domain::{
    AppStateDto, AttentionActionKind, AttentionCategory, AttentionItem, AttentionTarget,
    ContinuationAction, ContinuationActionKind, CurrentInputSourceDto, CurrentInputSourceState,
    CurrentInputUnavailableReason, DecisionActionBinding, DecisionControlPolicy,
    DecisionDisposition, DecisionEvidenceState, DecisionExplanation, DecisionNextAction,
    DecisionObservedRevision, DecisionOwner, DecisionOwnership, DecisionPrerequisite,
    DecisionSubject, FailedSessionStopBinding, HumanCommand, NativePromptDismissal,
    NativePromptDto, NativePromptKind, NativeTurnDto, NativeTurnFailureDto, NativeTurnFailureKind,
    OperationResult, PermissionRequestDto, ProjectDto, ProviderFailureHoldDto,
    RestartCandidateResult, RoleKind, StaleRestartCandidateCancellation, TaskAttentionTarget,
    TaskDto, UnacceptedInputDto, UnacceptedInputKind, UnconfirmedGuidanceAbandonment,
};
use crate::ledger::{LessonBinding, LessonFile, LessonTarget};
use crate::store::{json_hash, ObservationKind, OpenObservation, Store};
use crate::supervisor::GRACEFUL_STOP_SECONDS;
use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::time::{Duration, Instant};

pub(crate) mod end;
mod history_reads;
mod ideas;
pub(crate) mod progression;
pub(crate) mod project_setup;
pub(crate) mod start;
pub(crate) mod task_access;

pub(crate) use history_reads::{
    comparison_observed_usage, history_cursor, history_read_position, usage_workflow_family,
    HistoryDateRange,
};
pub use history_reads::{historical_source, history_search, task_activity, usage_comparisons};

// Callers bind c to the control; internal aliases must not capture a caller's session.
pub(crate) const SETTLED_FAILED_MAIN_VERIFICATION_SQL: &str = "CASE
    WHEN c.kind='main_checkout_verify' AND c.state='failed' AND json_valid(c.payload_json)
    THEN COALESCE(json_type(c.payload_json)='object'
      AND (json_extract(c.payload_json,'$.actor') IN
        ('manager','explorer','plan_reviewer','implementer','code_reviewer','final_verifier')
        OR (json_extract(c.payload_json,'$.actor')='single_agent'
            AND json_type(c.payload_json,'$.local_writer_check')='true'
            AND json_extract(c.payload_json,'$.max_turns')=0
            AND json_extract(c.payload_json,'$.launch_disposition')='not_started'
            AND json_type(c.payload_json,'$.session_id') IS NULL))
      AND (
        EXISTS(SELECT 1 FROM sessions settled_session
          JOIN role_generations settled_generation ON settled_generation.id=settled_session.role_generation_id
          WHERE json_type(c.payload_json,'$.session_id')='text'
            AND json_type(c.payload_json,'$.role_generation_id')='text'
            AND settled_session.id=json_extract(c.payload_json,'$.session_id')
            AND settled_generation.id=json_extract(c.payload_json,'$.role_generation_id')
            AND settled_generation.attempt_id=c.attempt_id
            AND settled_generation.role=json_extract(c.payload_json,'$.actor')
            AND (json_type(c.payload_json,'$.transcript_epoch') IS NULL
              OR (json_type(c.payload_json,'$.transcript_epoch')='text'
                AND settled_session.transcript_epoch=json_extract(c.payload_json,'$.transcript_epoch')))
            AND ((settled_session.status='exited' AND CASE WHEN json_valid(settled_session.exit_json)
                    THEN json_extract(settled_session.exit_json,'$.process_group_quiescent')=1 ELSE 0 END)
              OR (settled_session.status='launch_failed' AND settled_session.launch_state='failed'
                AND settled_session.process_identity_json IS NULL))
            AND settled_generation.status IN ('exited','launch_failed','replaced')
            AND NOT EXISTS(SELECT 1 FROM resume_invocations settled_resume
              WHERE settled_resume.session_id=settled_session.id AND settled_resume.state NOT IN ('exited','proven_nondelivery'))
            AND NOT EXISTS(SELECT 1 FROM recovery_records settled_recovery
              WHERE settled_recovery.session_id=settled_session.id AND settled_recovery.state!='resolved_quiescent')
            AND NOT EXISTS(SELECT 1 FROM restart_candidates settled_restart
              WHERE settled_restart.session_id=settled_session.id
                AND settled_restart.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
            AND NOT EXISTS(SELECT 1 FROM input_leases settled_lease
              WHERE settled_lease.session_id=settled_session.id AND settled_lease.revoked_at IS NULL
                AND julianday(settled_lease.expires_at)>julianday('now')))
        OR (json_extract(c.payload_json,'$.launch_disposition')='not_started'
          AND COALESCE(json_type(c.payload_json,'$.turns_reserved'),'null') IN ('null','integer')
          AND COALESCE(json_extract(c.payload_json,'$.turns_reserved'),0)=0
          AND json_extract(c.payload_json,'$.session_id') IS NULL
          AND COALESCE(json_type(c.payload_json,'$.launch_reservation'),'object')='object'
          AND json_extract(c.payload_json,'$.launch_reservation.session_id') IS NULL
          AND NOT EXISTS(SELECT 1 FROM launch_permits settled_permit
            WHERE settled_permit.attempt_id=c.attempt_id AND settled_permit.role=json_extract(c.payload_json,'$.actor')
              AND settled_permit.state='issued' AND settled_permit.created_at>=c.created_at)
          AND NOT EXISTS(SELECT 1 FROM role_generations settled_owner
            WHERE settled_owner.attempt_id=c.attempt_id AND settled_owner.role=json_extract(c.payload_json,'$.actor')
              AND settled_owner.status IN ('launch_reserved','running','stopping') AND settled_owner.created_at>=c.created_at))
      ),0)
    ELSE 0 END";

// A reserved route keeps its captured authority but has already moved reviewer and Explorer ownership.
const FRESH_ROUTE_AUTHORITY: &str = "SELECT EXISTS(
                            SELECT 1 FROM audit_events event
                            JOIN sessions session ON session.id=event.entity_id
                            JOIN role_generations generation ON generation.id=session.role_generation_id
                            JOIN attempts current_attempt ON current_attempt.id=generation.attempt_id
                            WHERE event.event_code='session.resume.rejected'
                              AND event.id=?1 AND session.id=?2 AND generation.id=?3
                              AND session.transcript_epoch=?4 AND session.resume_count=?5
                              AND generation.attempt_id=?6 AND session.status='exited'
                              AND json_extract(event.detail_json,'$.session_id')=session.id
                              AND json_extract(event.detail_json,'$.transcript_epoch')=session.transcript_epoch
                              AND CAST(json_extract(event.detail_json,'$.resume_count') AS INTEGER)=session.resume_count
                              AND json_extract(event.detail_json,'$.role_generation_id')=generation.id
                              AND json_extract(event.detail_json,'$.category') IN (
                                'frozen_runtime_identity_changed',
                                'native_history_unavailable',
                                'provider_compatibility_unsupported',
                                'provider_compatibility_contract_changed')
                              AND (json_extract(event.detail_json,'$.category')!='native_history_unavailable'
                                   OR (generation.role IN ('plan_reviewer','code_reviewer')
                                       AND session.native_session_id IS NULL))
                              AND json_extract(event.detail_json,'$.same_profile_authority')=1
                              AND current_attempt.id=(SELECT latest.id FROM attempts latest
                                WHERE latest.task_id=current_attempt.task_id
                                ORDER BY latest.created_at DESC LIMIT 1)
                              AND current_attempt.phase IS json_extract(event.detail_json,'$.attempt_phase')
                              AND current_attempt.candidate_hash IS json_extract(event.detail_json,'$.candidate_hash')
                              AND current_attempt.plan_hash IS json_extract(event.detail_json,'$.plan_hash')
                              AND json_type(event.detail_json,'$.frozen_capability_key')='text'
                              AND json_type(event.detail_json,'$.observed_capability_key')='text'
                              AND (json_extract(event.detail_json,'$.category')='native_history_unavailable'
                                   OR json_extract(event.detail_json,'$.frozen_capability_key') IS NOT
                                      json_extract(event.detail_json,'$.observed_capability_key'))
                              AND json_type(event.detail_json,'$.observed_identity')='object'
                              AND json_extract(event.detail_json,'$.observed_identity.provider')=session.provider
                              AND json_extract(event.detail_json,'$.observed_identity.role')=generation.role
                              AND json_extract(event.detail_json,'$.observed_identity.mode')='interactive_pty'
                              AND json_extract(event.detail_json,'$.observed_identity.executable_version')!=''
                              AND json_extract(event.detail_json,'$.observed_identity.model')!=''
                              AND json_extract(event.detail_json,'$.observed_identity.effort')!=''
                              AND EXISTS(SELECT 1 FROM capabilities current_capability
                                WHERE current_capability.provider=session.provider
                                  AND current_capability.executable_version=json_extract(event.detail_json,'$.observed_identity.executable_version')
                                  AND current_capability.role=generation.role
                                  AND current_capability.mode='interactive_pty'
                                  AND current_capability.status='supported'
                                  AND current_capability.proof_json!='{}'
                                  AND current_capability.config_hash=json_extract(event.detail_json,'$.observed_capability_key')
                                  AND COALESCE(json_extract(current_capability.proof_json,'$.qualification_contract'),'legacy')
                                    =COALESCE(json_extract(event.detail_json,'$.observed_identity.qualification_contract'),'legacy')
                                  AND (json_extract(event.detail_json,'$.category') IN ('frozen_runtime_identity_changed','native_history_unavailable')
                                    OR (json_type(current_capability.proof_json,'$.compatibility')='object'
                                      AND json_extract(current_capability.proof_json,'$.compatibility.effective_hash')=
                                        json_extract(event.detail_json,'$.observed_identity.compatibility_hash'))))
                              AND EXISTS(SELECT 1 FROM role_settings profile
                                   WHERE profile.task_id=?7 AND profile.role=generation.role
                                     AND profile.revision=generation.config_revision
                                     AND json_extract(profile.config_json,'$.provider')=
                                         json_extract(event.detail_json,'$.observed_identity.provider')
                                     AND json_extract(profile.config_json,'$.model')=
                                         json_extract(event.detail_json,'$.observed_identity.model')
                                     AND json_extract(profile.config_json,'$.effort')=
                                         json_extract(event.detail_json,'$.observed_identity.effort'))
                              AND (EXISTS(SELECT 1 FROM role_settings setting
                                   WHERE setting.task_id=?7 AND setting.role=generation.role
                                     AND setting.revision=generation.config_revision
                                     AND setting.effective_generation_id=generation.id)
                                   OR (generation.role='implementer' AND generation.lane_id!='default'
                                     AND EXISTS(SELECT 1 FROM lane_generations lane
                                       WHERE lane.lane_id=generation.lane_id
                                         AND lane.effective_generation_id=generation.id)))
                              AND generation.role!='final_verifier'
                              AND (generation.role NOT IN ('plan_reviewer','code_reviewer')
                                   OR EXISTS(SELECT 1 FROM review_requests review
                                     JOIN review_budgets budget
                                       ON budget.attempt_id=review.attempt_id
                                      AND budget.review_kind=review.review_kind
                                    WHERE review.id=json_extract(event.detail_json,'$.review_request_id')
                                      AND review.attempt_id=current_attempt.id
                                      AND review.role_generation_id=generation.id
                                      AND NOT EXISTS(SELECT 1 FROM final_repair_rechecks f WHERE f.review_request_id=review.id)
                                      AND review.session_id=session.id
                                      AND review.delivery_state=CASE WHEN ?8 IS NULL THEN 'delivered' ELSE 'superseded_after_rejected_resume' END
                                      AND review.review_kind=CASE generation.role
                                        WHEN 'plan_reviewer' THEN 'plan' ELSE 'code' END
                                      AND review.candidate_hash IS CASE review.review_kind
                                        WHEN 'plan' THEN current_attempt.plan_hash
                                        ELSE current_attempt.candidate_hash END
                                      AND budget.spent < budget.initial_allowance+budget.extension_allowance))
                              AND (generation.role!='explorer' OR EXISTS(
                                    SELECT 1 FROM trip_explorer_decisions decision
                                     WHERE decision.attempt_id=current_attempt.id
                                       AND decision.activated=1
                                       AND decision.outcome_json IS NULL
                                       AND ((?8 IS NULL AND decision.role_generation_id=generation.id) OR (?8 IS NOT NULL AND decision.role_generation_id IS NULL))
                                       AND (?8 IS NULL OR decision.id=(
                                         SELECT json_extract(route.detail_json,'$.explorer_decision_id')
                                         FROM audit_events route WHERE route.operation_id=?8
                                           AND route.event_code='session.resume.fresh_route.reserved'))
                                       AND decision.candidate_hash IS current_attempt.candidate_hash))
                              AND NOT EXISTS(SELECT 1 FROM recovery_records recovery
                                WHERE recovery.session_id=session.id
                                  AND recovery.state='attention_required')
                              AND NOT EXISTS(SELECT 1 FROM role_generations newer
                                WHERE newer.attempt_id=generation.attempt_id
                                  AND newer.role=generation.role
                                  AND newer.lane_id=generation.lane_id
                                  AND newer.generation>generation.generation)
                              AND ((?8 IS NULL AND NOT EXISTS(SELECT 1 FROM audit_events consumed
                                WHERE consumed.event_code='session.resume.fresh_route.reserved'
                                  AND json_extract(consumed.detail_json,'$.rejection_event_id')=event.id))
                                OR (?8 IS NOT NULL AND EXISTS(SELECT 1 FROM audit_events reserved
                                  WHERE reserved.event_code='session.resume.fresh_route.reserved'
                                    AND reserved.operation_id=?8 AND reserved.entity_id=session.id
                                    AND json_extract(reserved.detail_json,'$.rejection_event_id')=event.id
                                    AND json_extract(reserved.detail_json,'$.role_generation_id')=generation.id
                                    AND json_extract(reserved.detail_json,'$.transcript_epoch')=session.transcript_epoch
                                    AND CAST(json_extract(reserved.detail_json,'$.resume_count') AS INTEGER)=session.resume_count
                                    AND json_extract(reserved.detail_json,'$.attempt_id')=current_attempt.id)))
                        )";

pub(crate) fn fresh_route_authorized(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    rejection_event_id: &str,
    session_id: &str,
    generation_id: &str,
    transcript_epoch: &str,
    resume_count: i64,
    attempt_id: &str,
    task_id: &str,
    reserved_operation_id: Option<&str>,
) -> Result<bool> {
    let allowed: bool = connection.query_row(
        FRESH_ROUTE_AUTHORITY,
        params![
            rejection_event_id,
            session_id,
            generation_id,
            transcript_epoch,
            resume_count,
            attempt_id,
            task_id,
            reserved_operation_id
        ],
        |row| row.get(0),
    )?;
    if !allowed {
        return Ok(false);
    }
    if connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_generations WHERE id=?1 AND role='explorer')",
        [generation_id],
        |row| row.get::<_, bool>(0),
    )? {
        let Some((decision, owner)) = progression::pending_explorer(connection, attempt_id)? else {
            return Ok(false);
        };
        if let Some(operation) = reserved_operation_id {
            if owner.is_some()
                || !connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audit_events WHERE operation_id=?1
                 AND event_code='session.resume.fresh_route.reserved'
                 AND json_extract(detail_json,'$.explorer_decision_id')=?2)",
                    params![operation, decision],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(false);
            }
        } else if owner.as_deref() != Some(generation_id) {
            return Ok(false);
        }
    }
    if !progression::has_capacity(connection,attempt_id,1)? && connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_generations WHERE id=?1 AND role IN ('code_reviewer','plan_reviewer'))",
        [generation_id],|r|r.get::<_,bool>(0))? {
        return Ok(false);
    }
    let (capability, key): (String, String) = connection.query_row(
        "SELECT c.id,c.config_hash FROM audit_events event JOIN capabilities c
           ON c.config_hash=json_extract(event.detail_json,'$.observed_capability_key')
           AND c.provider=json_extract(event.detail_json,'$.observed_identity.provider')
           AND c.executable_version=json_extract(event.detail_json,'$.observed_identity.executable_version')
           AND c.role=json_extract(event.detail_json,'$.observed_identity.role')
           AND c.mode=json_extract(event.detail_json,'$.observed_identity.mode')
         WHERE event.id=?1 AND c.status='supported'",
        params![rejection_event_id], |row| Ok((row.get(0)?,row.get(1)?)),
    )?;
    Ok(
        crate::store::require_capability_record_contract_in(connection, &capability, &key)
            .and_then(|identity| crate::providers::require_recorded_profile(bundles, &identity))
            .is_ok(),
    )
}

pub(crate) fn ordinary_control_allowed(
    lifecycle: &str,
    attention: &str,
    attempt_status: Option<&str>,
    attempt_phase: Option<&str>,
    rework: Option<(&str, bool)>,
    manager_control_active: bool,
    action: &str,
) -> bool {
    if manager_control_active || matches!(lifecycle, "done" | "cancelled" | "backlog") {
        return false;
    }
    if lifecycle == "ready" {
        return action == "run_next";
    }
    let Some(status) = attempt_status else {
        return false;
    };
    if matches!(attempt_phase, Some("needs_input" | "exception_review")) {
        return matches!(action, "cancel" | "pause_now" | "pause_after_role")
            && !matches!(status, "done" | "failed" | "cancelled")
            && rework.is_none();
    }
    if matches!(attempt_phase, Some("awaiting_review" | "review_running")) {
        if rework.is_some()
            || !matches!(lifecycle, "in_progress" | "awaiting_review")
            || matches!(status, "done" | "cancelled" | "failed")
        {
            return false;
        }
        return match action {
            "pause_now" | "pause_after_role" | "cancel" => true,
            // Only an undelivered review can continue; callers also check its
            // exact database evidence before offering or releasing this hold.
            "continue" => {
                attempt_phase == Some("awaiting_review")
                    && lifecycle == "in_progress"
                    && attention == "paused"
                    && status == "held"
            }
            _ => false,
        };
    }
    // Single agent resume and result decisions have typed commands. Initial
    // Continue after preparation also requires the database-backed check below.
    if matches!(
        attempt_phase,
        Some("agent_execution" | "result_submitted" | "awaiting_checks" | "awaiting_human")
    ) {
        return action == "cancel"
            && !rework.is_some_and(|(_, cancellation_pending)| cancellation_pending)
            && !matches!(status, "done" | "cancelled" | "failed");
    }
    if !matches!(
        attempt_phase,
        Some(
            "planning"
                | "plan_review"
                | "awaiting_plan_approval"
                | "awaiting_implementation_authorization"
                | "implementation"
                | "code_review"
                | "checks"
                | "final_review"
                | "manager_handoff"
                | "awaiting_human_review"
        )
    ) {
        return false;
    }
    if let Some((state, cancellation_pending)) = rework {
        if cancellation_pending {
            return false;
        }
        let permitted = match state {
            "reserved" | "materializing" => {
                matches!(action, "pause_now" | "pause_after_role" | "cancel")
            }
            "paused" | "recovery_required" => matches!(
                action,
                "continue" | "pause_now" | "pause_after_role" | "cancel"
            ),
            _ => false,
        };
        return permitted && !matches!(status, "done" | "cancelled" | "failed");
    }
    if matches!(status, "done" | "cancelled" | "failed") {
        return action == "retry" && rework.is_none();
    }
    match action {
        "pause_now" | "pause_after_role" | "cancel" => true,
        "continue" => {
            (attention == "paused"
                || (attention == "none" && status == "running")
                || (attention == "needs_input"
                    && status == "running"
                    && attempt_phase == Some("planning")))
                && lifecycle != "awaiting_review"
                && !matches!(
                    attempt_phase,
                    Some(
                        "awaiting_plan_approval"
                            | "awaiting_implementation_authorization"
                            | "plan_review"
                            | "code_review"
                            | "final_review"
                    )
                )
        }
        "retry" => attention == "needs_input" && lifecycle != "awaiting_review",
        "run_next" => attention == "paused" && lifecycle != "awaiting_review",
        _ => false,
    }
}

pub(crate) fn single_agent_review_continue_allowed(
    _connection: &Connection,
    _attempt_id: &str,
    _except_control_id: Option<&str>,
) -> Result<bool> {
    Ok(false)
}

pub(crate) fn restart_hold_continue_allowed(
    connection: &Connection,
    task_id: &str,
    attempt_id: &str,
    lifecycle: &str,
    attention: &str,
    attempt_status: &str,
    attempt_phase: &str,
    rework: Option<(&str, bool)>,
    manager_control_active: bool,
) -> Result<bool> {
    // A parked restart uses ordinary Continue's phase and human gates; its
    // process and candidate safety checks remain at hold release.
    if attention != "restart_parked"
        || attempt_status != "restart_parked"
        || rework.is_some()
        || !ordinary_control_allowed(
            lifecycle,
            "paused",
            Some("running"),
            Some(attempt_phase),
            None,
            manager_control_active,
            "continue",
        )
    {
        return Ok(false);
    }
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM restart_candidates
             WHERE task_id=?1 AND attempt_id=?2
               AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))",
            params![task_id, attempt_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

pub(crate) fn pending_continue(
    connection: &Connection,
    attempt_id: &str,
    except_control_id: Option<&str>,
) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1 AND kind='continue'
             AND state NOT IN ('rejected','finished','cancelled','superseded')
             AND (?2 IS NULL OR id!=?2))",
            params![attempt_id, except_control_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

/// The generic Continue action cannot restart a writer conversation. It may
/// release a paused decision or check, which will pass through its normal
/// coordinator gates again. A started writer uses the typed Resume action.
pub(crate) fn task_pause_control_allowed(
    connection: &Connection,
    attempt: &str,
    action: &str,
) -> Result<bool> {
    if !matches!(action, "pause_now" | "continue") {
        return Ok(false);
    }
    let eligible: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants g
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE a.id=?1 AND t.id=g.task_id AND g.state IN ('active','revoked')
           AND t.lifecycle='in_progress' AND t.archived_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM controls WHERE attempt_id=a.id
             AND kind IN ('pause_now','cancel','manager_stop','manager_change')
             AND state NOT IN ('finished','cancelled','superseded','rejected'))
           AND ((?2='pause_now' AND a.status='running'
                 AND a.phase IN ('agent_execution','result_submitted','awaiting_checks'))
             OR (?2='continue' AND a.status='held' AND a.phase IN
                 ('result_submitted','awaiting_checks','awaiting_plan_approval',
                  'awaiting_implementation_authorization','plan_review','code_review','final_review')
                 AND (t.attention='paused' OR (t.attention='none' AND EXISTS(
                    SELECT 1 FROM controls WHERE attempt_id=a.id AND kind='continue' AND state='requested'))))))",
        params![attempt,action], |row| row.get(0),
    )?;
    Ok(eligible
        && (action == "pause_now"
            || task_access::restart_allowed_in(connection, attempt, false)? == Some(true)))
}

fn prepared_single_agent_continue_allowed(
    connection: &Connection,
    task_id: &str,
    attempt_id: &str,
) -> Result<bool> {
    if task_execution_retirement_problem(connection, task_id)?.is_some() {
        return Ok(false);
    }
    let definition = connection.query_row("SELECT definition_id FROM workflow_run_bindings WHERE attempt_id=?1 AND family='single_agent'",[attempt_id],|row|row.get::<_,String>(0)).optional()?;
    let Some(definition) = definition else {
        return Ok(false);
    };
    if probe_refused(connection, attempt_id)? {
        return Ok(false);
    }
    let definition = crate::workflow_resources::single_agent_definition(
        crate::workflow_resources::preset_for_definition(&definition)?,
    )?;
    // A held workspace is not resume authority. Only a never-started run with
    // its exact ready workspace and known claim can take this initial start.
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             JOIN workflow_run_profiles rp ON rp.attempt_id=a.id AND rp.slot_key=?3
             JOIN profile_admissions pa ON pa.id=rp.admission_id
             JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
             JOIN claims claim ON claim.attempt_id=a.id AND claim.task_id=t.id
               AND claim.repository_identity=w.repository_identity AND claim.state='running'
             WHERE t.id=?1 AND a.id=?2 AND t.archived_at IS NULL
               AND t.lifecycle='in_progress' AND t.attention='paused'
               AND a.status='held' AND a.phase='agent_execution'
               AND a.candidate_hash IS NULL AND a.accepted_snapshot_id IS NULL
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)
               AND b.definition_state='available' AND b.definition_hash=?4
               AND pa.profile_revision_id=rp.profile_revision_id
               AND pa.execution_config_revision_id=b.execution_config_revision_id
               AND (pa.state='activated' OR (pa.state='pending' AND pa.probe_task_id=t.id))
               AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM execution_bindings WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM workflow_result_bindings WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM claims WHERE attempt_id=a.id AND state!='running')
               AND NOT EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=a.id AND state!='ready')
               AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id
                 AND state NOT IN ('finished','cancelled','superseded','rejected'))
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
               AND NOT EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=a.id
                 AND state NOT IN ('completed','cancelled'))
               AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id
                 AND state NOT IN ('resumed','released_fresh_dispatch','cancelled')))",
            params![
                task_id,
                attempt_id,
                SINGLE_AGENT_SLOT,
                definition.hash()
            ],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceDispatchIntent {
    PrepareOnly,
    Automatic,
}

pub(crate) fn record_workspace_dispatch_intent(
    connection: &Connection,
    attempt_id: &str,
    intent: WorkspaceDispatchIntent,
    operation_id: &str,
    now: &str,
) -> Result<()> {
    // The reservation must retain this authority even when TRIP replaces its
    // policy document or the service exits before workspace publication.
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','workspace.dispatch_intent','attempt',?3,?4,?5)",
        params![uuid::Uuid::new_v4().to_string(), operation_id, attempt_id,
            serde_json::json!({"intent":intent}).to_string(), now],
    )?;
    Ok(())
}

pub(crate) fn workspace_automatic_dispatch_allowed(
    connection: &Connection,
    attempt_id: &str,
) -> Result<bool> {
    if end::blocks_attempt(connection, attempt_id)? {
        return Ok(false);
    }
    let intent: Option<Option<String>> = connection
        .query_row(
            "SELECT json_extract(detail_json,'$.intent') FROM audit_events
         WHERE event_code='workspace.dispatch_intent' AND entity_kind='attempt' AND entity_id=?1
         ORDER BY rowid DESC LIMIT 1",
            params![attempt_id],
            |row| row.get(0),
        )
        .optional()?;
    // A legacy reservation has no durable evidence of automatic-start intent.
    Ok(intent.flatten().as_deref() == Some("automatic"))
}

pub(crate) fn ordinary_control_policy(
    connection: &Connection,
    task_id: &str,
    attempt_id: Option<&str>,
) -> Result<Vec<String>> {
    let task: Option<(String, String, bool)> = connection
        .query_row(
            "SELECT lifecycle,attention,archived_at IS NOT NULL FROM tasks WHERE id=?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((lifecycle, attention, archived)) = task else {
        return Ok(Vec::new());
    };
    if archived
        || lifecycle == "ending"
        || (lifecycle == "ready"
            && (task_access::has_grant(connection, task_id)?
                || start::pending(connection, task_id)?))
    {
        return Ok(Vec::new());
    }
    let (status, phase, rework, manager_control_active) = if let Some(attempt_id) = attempt_id {
        let current: Option<(String, String)> = connection
            .query_row(
                "SELECT status,phase FROM attempts WHERE id=?1 AND task_id=?2
             AND id=(SELECT id FROM attempts WHERE task_id=?2 ORDER BY created_at DESC LIMIT 1)",
                params![attempt_id, task_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let rework = connection.query_row(
            "SELECT state,COALESCE(json_extract(result_json,'$.cancellation_pending'),0)
             FROM rework_intents WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
            params![attempt_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        ).optional()?;
        let manager_control_active: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
             AND kind IN ('manager_stop','manager_change')
             AND state NOT IN ('finished','cancelled','superseded','rejected'))",
            params![attempt_id],
            |row| row.get(0),
        )?;
        (
            current.as_ref().map(|(status, _)| status.clone()),
            current.map(|(_, phase)| phase),
            rework,
            manager_control_active,
        )
    } else {
        (None, None, None, false)
    };
    let mut controls: Vec<String> = [
        "continue",
        "run_next",
        "pause_after_role",
        "pause_now",
        "retry",
        "cancel",
    ]
    .into_iter()
    .filter(|action| {
        ordinary_control_allowed(
            &lifecycle,
            &attention,
            status.as_deref(),
            phase.as_deref(),
            rework
                .as_ref()
                .map(|(state, pending)| (state.as_str(), *pending)),
            manager_control_active,
            action,
        )
    })
    .map(str::to_owned)
    .collect();
    if attention == "restart_parked"
        && status.as_deref() == Some("restart_parked")
        && rework.is_none()
    {
        controls.retain(|control| control != "continue");
    }
    if let (Some(attempt_id), Some(status), Some(phase)) =
        (attempt_id, status.as_deref(), phase.as_deref())
    {
        if restart_hold_continue_allowed(
            connection,
            task_id,
            attempt_id,
            &lifecycle,
            &attention,
            status,
            phase,
            rework
                .as_ref()
                .map(|(state, pending)| (state.as_str(), *pending)),
            manager_control_active,
        )? {
            controls.push("continue".to_owned());
        }
    }
    if let Some(attempt_id) = attempt_id {
        if matches!(phase.as_deref(), Some("awaiting_review" | "review_running"))
            && !single_agent_review_continue_allowed(connection, attempt_id, None)?
        {
            controls.retain(|control| control != "continue");
        }
        if prepared_single_agent_continue_allowed(connection, task_id, attempt_id)? {
            controls.push("continue".to_owned());
        }
        if rework.is_none() && !manager_control_active {
            for action in ["pause_now", "continue"] {
                if !controls.iter().any(|c| c == action)
                    && task_pause_control_allowed(connection, attempt_id, action)?
                {
                    controls.push(action.to_owned());
                }
            }
        }
        if attention == "resume_failed"
            && lifecycle == "in_progress"
            && task_family(connection, task_id)? == crate::domain::WorkflowFamily::Trip
            && task_workspace_mode(connection, task_id)?
                == crate::domain::WorkspaceMode::MainCheckout
            && resume_failure_has_current_replacement_authority(connection, task_id, attempt_id)?
        {
            controls.push("continue".to_owned());
        }
        if crate::store::failure_stop_fence(connection, attempt_id)? == Some(false) {
            controls.retain(|control| !matches!(control.as_str(), "continue" | "run_next"));
        }
        if phase.as_deref() == Some("agent_execution") && probe_refused(connection, attempt_id)? {
            controls
                .retain(|control| !matches!(control.as_str(), "continue" | "run_next" | "retry"));
        }
        if pending_continue(connection, attempt_id, None)? {
            controls.retain(|control| control != "continue");
        }
        if crate::review::ordinary_code_review_cap_reached(connection, attempt_id)?
            || crate::review::unanswered_ordinary_review(connection, attempt_id)?.is_some()
        {
            controls
                .retain(|control| !matches!(control.as_str(), "continue" | "run_next" | "retry"));
        }
        if crate::store::provider_failure_hold_in_attempt(connection, attempt_id)?.is_some() {
            controls.retain(|control| control != "retry");
        }
    }
    if task_execution_retirement_problem(connection, task_id)?.is_some() {
        controls.retain(|control| {
            matches!(
                control.as_str(),
                "cancel" | "pause_now" | "pause_after_role"
            )
        });
    }
    Ok(controls)
}

fn nondelivery_recovery_identity_current(
    connection: &Connection,
    session: &str,
    identity: &str,
) -> Result<bool> {
    let recorded: serde_json::Value = match serde_json::from_str(identity) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    let invocation: Option<String> = connection
        .query_row(
            "SELECT ri.process_identity_json FROM resume_invocations ri
         JOIN sessions s ON s.id=ri.session_id AND s.transcript_epoch=ri.transcript_epoch
         WHERE ri.session_id=?1 AND ri.state='proven_nondelivery_cleanup_unknown'
         ORDER BY ri.resume_ordinal DESC LIMIT 1",
            params![session],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    if invocation
        .as_deref()
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
        .as_ref()
        == Some(&recorded)
    {
        return Ok(true);
    }
    let (anchor, boot, root, group): (Option<String>, Option<String>, Option<i64>, Option<i32>) =
        connection.query_row(
            "SELECT recovery_anchor_json,launch_boot_identity,recovery_root_pid,recovery_process_group_id
             FROM sessions WHERE id=?1",
            params![session],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    let mut statement = connection.prepare(
        "SELECT pid,parent_pid,process_group_id,native_start_marker FROM session_processes
         WHERE session_id=?1 ORDER BY pid,native_start_marker",
    )?;
    let members = statement
        .query_map(params![session], |row| {
            Ok(serde_json::json!({
                "pid":row.get::<_,i64>(0)?,
                "parent_pid":row.get::<_,Option<i64>>(1)?,
                "process_group_id":row.get::<_,i32>(2)?,
                "native_start_marker":row.get::<_,String>(3)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // This is the exact fallback evidence written for uncertain wrapper cleanup.
    Ok(recorded
        == serde_json::json!({
            "provider_spawned":false,
            "wrapper_anchor":anchor.and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok()),
            "launch_boot_identity":boot,
            "root_pid":root,
            "process_group_id":group,
            "observed_members":members
        }))
}

pub(crate) fn validate_recovery_identity(
    connection: &Connection,
    recovery_id: &str,
    task_id: &str,
    attempt_id: &str,
    session_id: Option<&str>,
) -> Result<()> {
    if recovery_id.is_empty() {
        bail!("recovery_id is required")
    }
    // A coordinator failure holds its attempt by the record alone, whatever the
    // attempt's status, and is never superseded by or superseding another kind.
    let record = connection
        .query_row(
            "SELECT r.session_id, json_extract(r.detail_json,'$.kind'),
                json_extract(r.detail_json,'$.check_id'),
                json_extract(r.detail_json,'$.claim_id'),
                json_extract(r.detail_json,'$.freeze_id'),
                r.process_identity_json,
                COALESCE(json_extract(r.detail_json,'$.kind'),'')!='coordinator_failure'
                AND EXISTS(SELECT 1 FROM recovery_records newer
                       WHERE newer.id!=r.id AND newer.state='attention_required'
                         AND newer.attempt_id=r.attempt_id
                         AND COALESCE(json_extract(newer.detail_json,'$.kind'),'')!='coordinator_failure'
                         AND ((newer.session_id=r.session_id AND r.session_id IS NOT NULL
                               AND COALESCE(json_extract(newer.detail_json,'$.kind'),'prior_boot_process')
                                   =COALESCE(json_extract(r.detail_json,'$.kind'),'prior_boot_process')) OR
                              (r.session_id IS NULL AND newer.session_id IS NULL AND
                               COALESCE(json_extract(newer.detail_json,'$.check_id'),
                                        json_extract(newer.detail_json,'$.claim_id'),
                                        json_extract(newer.detail_json,'$.freeze_id')) =
                               COALESCE(json_extract(r.detail_json,'$.check_id'),
                                        json_extract(r.detail_json,'$.claim_id'),
                                        json_extract(r.detail_json,'$.freeze_id'))))
                         AND (newer.created_at>r.created_at OR
                              (newer.created_at=r.created_at AND newer.rowid>r.rowid)))
         FROM recovery_records r JOIN attempts a ON a.id=r.attempt_id
         WHERE r.id=?1 AND r.attempt_id=?2 AND a.task_id=?3
           AND (a.status IN ('needs_recovery','running')
             OR json_extract(r.detail_json,'$.kind')='coordinator_failure')
           AND r.state='attention_required'",
            params![recovery_id, attempt_id, task_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, bool>(6)?,
                ))
            },
        )
        .optional()?;
    let Some(record) = record else {
        let rework: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM rework_intents ri
              JOIN attempts a ON a.id=ri.new_attempt_id
              JOIN tasks t ON t.id=a.task_id
              WHERE ri.id=?1 AND ri.new_attempt_id=?2 AND t.id=?3
                AND ri.state='recovery_required' AND a.status='needs_recovery'
                AND t.attention='needs_recovery' AND t.lifecycle='in_progress')",
            params![recovery_id, attempt_id, task_id],
            |row| row.get(0),
        )?;
        if session_id.is_none() && rework {
            return Ok(());
        }
        bail!("recovery identity is stale or does not match this task and attempt")
    };
    if record.0.as_deref() != session_id || record.6 {
        bail!("recovery record session is mismatched or superseded")
    }
    if let Some(session) = session_id {
        if matches!(
            record.1.as_deref(),
            Some("workspace_reservation" | "graceful_stop_deadline")
        ) {
            bail!("this recovery kind requires its exact dedicated action")
        }
        let current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                 WHERE s.id=?1 AND rg.attempt_id=?2 AND s.status IN ('recovery_required','exited')
                   )",
            params![session, attempt_id], |row| row.get(0),
        )?;
        let process_current: bool = connection.query_row(
            "SELECT ?2 IS NULL OR COALESCE(process_identity_json=?2,0) FROM sessions WHERE id=?1",
            params![session, record.5],
            |row| row.get(0),
        )?;
        let nondelivery_current =
            if record.1.as_deref() == Some("provider_nondelivery_cleanup_unknown") {
                match record.5.as_deref() {
                    Some(identity) if !identity.is_empty() => {
                        nondelivery_recovery_identity_current(connection, session, identity)?
                    }
                    _ => false,
                }
            } else {
                false
            };
        if !current || !(process_current || nondelivery_current) {
            bail!("recovery session no longer belongs to this attempt")
        }
    } else {
        let current: bool = match (record.1.as_deref(), record.2.as_deref(), record.3.as_deref(), record.4.as_deref()) {
            (Some("coordinator_failure"), _, _, _) => true,
            (Some("database_restore_claim"), _, Some(claim), _) => connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM claims WHERE id=?1 AND attempt_id=?2 AND state IN ('reserved','launching','running','unknown','stopping'))",
                params![claim, attempt_id], |row| row.get(0))?,
            (Some("database_restore_freeze"), _, _, Some(freeze)) => connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM freeze_intents WHERE id=?1 AND attempt_id=?2 AND state='recovery_required')",
                params![freeze, attempt_id], |row| row.get(0))?,
            (kind, Some(check), _, _) if !matches!(kind, Some("workspace_reservation" | "graceful_stop_deadline")) => connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM check_runs WHERE id=?1 AND attempt_id=?2 AND status='recovery_required')",
                params![check, attempt_id], |row| row.get(0))?,
            _ => false,
        };
        if !current {
            bail!("recovery record kind or subject is stale or unsupported")
        }
    }
    Ok(())
}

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
fn retry_blockers(connection: &Connection, attempt: &str, recovery: &str) -> Result<Vec<String>> {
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

/// Attempt processes that may run outside every unresolved process recovery record.
const UNRECORDED_LIVE_PROCESSES: &str = "
    SELECT 'an agent session that may be running' FROM sessions s
      JOIN role_generations rg ON rg.id=s.role_generation_id
     WHERE rg.attempt_id=?1
       AND (s.status IN ('launch_reserved','running','interrupt_requested')
         OR (s.status='recovery_required' AND NOT EXISTS(SELECT 1 FROM recovery_records r
               WHERE r.attempt_id=?1 AND r.session_id=s.id AND r.state='attention_required')))
    UNION SELECT 'a check that may be running' FROM check_runs cr
     WHERE cr.attempt_id=?1
       AND (cr.status IN ('launch_reserved','running','launch_ambiguous')
         OR (cr.status='recovery_required' AND NOT EXISTS(SELECT 1 FROM recovery_records r
               WHERE r.attempt_id=?1 AND r.state='attention_required'
                 AND json_extract(r.detail_json,'$.check_id')=cr.id)))";

/// A failed step carries no process proof, so cancelling through it needs every effect settled.
fn require_settled_for_exact_cancel(
    connection: &Connection,
    attempt_id: &str,
    failed_step: bool,
) -> Result<()> {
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
fn release_failed_step(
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

fn requested_manager_revision(payload: &serde_json::Value) -> Result<i64> {
    payload
        .get("settings_revision")
        .and_then(serde_json::Value::as_i64)
        .filter(|revision| *revision > 0)
        .ok_or_else(|| anyhow!("manager change requires a positive settings_revision"))
}

fn fresh_resume_rejection_binding(
    payload: &serde_json::Value,
) -> Result<(&str, &str, &str, &str, i64)> {
    let binding = payload
        .get("resume_rejection")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| anyhow!("fresh dispatch requires the projected rejected-session binding"))?;
    let required = |name: &str| {
        binding
            .get(name)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("fresh dispatch rejected-session binding is missing {name}"))
    };
    let resume_count = binding
        .get("resume_count")
        .and_then(serde_json::Value::as_i64)
        .filter(|value| *value >= 0)
        .ok_or_else(|| {
            anyhow!("fresh dispatch rejected-session binding is missing resume_count")
        })?;
    Ok((
        required("rejection_event_id")?,
        required("session_id")?,
        required("role_generation_id")?,
        required("transcript_epoch")?,
        resume_count,
    ))
}

// Immutable release receipts keep later session epochs from reopening a resolved rejection.
const RESOLVED_MAIN_REJECTIONS: &str = "
    SELECT rejection.id FROM audit_events resolution
    JOIN audit_events rejection ON rejection.id=json_extract(resolution.detail_json,'$.resume_rejection.rejection_event_id')
    JOIN controls release_control ON release_control.id=json_extract(resolution.detail_json,'$.release_control_id')
    JOIN controls verification ON verification.id=json_extract(resolution.detail_json,'$.verification.control_id')
    JOIN operation_receipts command ON command.operation_id=resolution.operation_id
      AND command.actor_key='human_control' AND command.operation_kind='human_command'
    JOIN audit_events applied ON applied.operation_id=command.operation_id
      AND applied.actor_kind='human' AND applied.event_code='human.command.applied'
      AND applied.detail_json=command.result_json
    JOIN operation_receipts publication ON publication.operation_id=json_extract(resolution.detail_json,'$.verification.proof_operation_id')
      AND publication.actor_key='human_control' AND publication.operation_kind='functional_main_proof'
    WHERE resolution.event_code='session.resume.main_verification_released'
      AND resolution.actor_kind='service' AND resolution.entity_kind='session'
      AND json_extract(resolution.detail_json,'$.task_id')=?1 AND json_extract(resolution.detail_json,'$.attempt_id')=?2
      AND rejection.event_code='session.resume.rejected' AND rejection.actor_kind='service' AND rejection.entity_kind='session'
      AND resolution.entity_id=rejection.entity_id
      AND json_extract(resolution.detail_json,'$.resume_rejection.session_id')=rejection.entity_id
      AND json_extract(resolution.detail_json,'$.resume_rejection.role_generation_id')=json_extract(rejection.detail_json,'$.role_generation_id')
      AND json_extract(resolution.detail_json,'$.resume_rejection.transcript_epoch')=json_extract(rejection.detail_json,'$.transcript_epoch')
      AND json_extract(resolution.detail_json,'$.resume_rejection.resume_count')=json_extract(rejection.detail_json,'$.resume_count')
      AND json_extract(resolution.detail_json,'$.task_id')=applied.entity_id AND applied.entity_kind='task'
      AND json_extract(resolution.detail_json,'$.attempt_id')=json_extract(rejection.detail_json,'$.attempt_id')
      AND release_control.kind='continue' AND release_control.state='finished' AND release_control.requested_operation_id=resolution.operation_id
      AND json_extract(resolution.detail_json,'$.release_operation_id')=resolution.operation_id
      AND release_control.role_generation_id=json_extract(resolution.detail_json,'$.current.role_generation_id')
      AND release_control.payload_json=resolution.detail_json AND release_control.attempt_id=json_extract(resolution.detail_json,'$.attempt_id')
      AND release_control.expected_version=resolution.old_version AND resolution.new_version=resolution.old_version+1
      AND json_extract(resolution.detail_json,'$.expected_task_version')=resolution.old_version
      AND json_extract(resolution.detail_json,'$.task_version')=resolution.new_version AND applied.new_version=resolution.new_version
      AND json_extract(command.result_json,'$.operation_id')=resolution.operation_id
      AND json_extract(command.result_json,'$.entity_kind')='task'
      AND json_extract(command.result_json,'$.entity_id')=applied.entity_id
      AND json_extract(command.result_json,'$.state')='main_resume_failure_released'
      AND json_extract(command.result_json,'$.version')=resolution.new_version
      AND json_extract(command.result_json,'$.detail')=resolution.detail_json
      AND verification.kind='main_checkout_verify' AND verification.state='finished' AND verification.attempt_id=release_control.attempt_id
      AND json_extract(verification.payload_json,'$.actor')='manager'
      AND json_extract(verification.payload_json,'$.qualification_contract')='functional-v2'
      AND json_extract(verification.payload_json,'$.admitted_under_hold')=1
      AND json_extract(verification.payload_json,'$.resume_rejection')=json_extract(resolution.detail_json,'$.resume_rejection')
      AND json_extract(verification.payload_json,'$.session_id')=json_extract(resolution.detail_json,'$.verification.session_id')
      AND json_extract(verification.payload_json,'$.role_generation_id')=json_extract(resolution.detail_json,'$.verification.role_generation_id')
      AND json_extract(verification.payload_json,'$.transcript_epoch')=json_extract(resolution.detail_json,'$.verification.transcript_epoch')
      AND json_extract(verification.payload_json,'$.capability_key')=json_extract(resolution.detail_json,'$.verification.capability_key')
      AND json_extract(verification.payload_json,'$.scope_hash')=json_extract(resolution.detail_json,'$.verification.scope_hash')
      AND json_extract(verification.payload_json,'$.actor_settings.settings_revision')=json_extract(resolution.detail_json,'$.settings_revision')
      AND json_extract(resolution.detail_json,'$.current.session_id')=json_extract(verification.payload_json,'$.session_id')
      AND json_extract(resolution.detail_json,'$.current.role_generation_id')=json_extract(verification.payload_json,'$.role_generation_id')
      AND json_extract(resolution.detail_json,'$.current.capability_key')=json_extract(verification.payload_json,'$.capability_key')
      AND json_extract(publication.result_json,'$.qualification_contract')='functional-v2'
      AND json_extract(publication.result_json,'$.status')='supported' AND json_extract(publication.result_json,'$.actor')='manager'
      AND json_extract(publication.result_json,'$.session_id')=json_extract(verification.payload_json,'$.session_id')
      AND json_extract(publication.result_json,'$.native_session_id')=json_extract(resolution.detail_json,'$.current.native_session_id')
      AND json_extract(publication.result_json,'$.config_hash')=json_extract(verification.payload_json,'$.capability_key')
      AND json_extract(publication.result_json,'$.scope_hash')=json_extract(verification.payload_json,'$.scope_hash')
      AND json_extract(publication.result_json,'$.authorization.task_id')=applied.entity_id
      AND json_extract(publication.result_json,'$.retained_observations.resume_rejection')=json_extract(resolution.detail_json,'$.resume_rejection')";

fn resume_failure_has_independent_hold(
    connection: &Connection,
    attempt_id: &str,
    verification_id: Option<&str>,
) -> Result<bool> {
    Ok(connection.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?1
             AND (?2 IS NULL OR c.id!=?2) AND c.kind!='transition_proposal'
             AND c.state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned'))
           OR EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=?1
             AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
           OR EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')
           OR EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=?1
             AND state NOT IN ('completed','cancelled','failed'))
           OR EXISTS(SELECT 1 FROM switch_intents WHERE attempt_id=?1
             AND state NOT IN {switch_non_hold})", switch_non_hold = crate::store::SWITCH_NON_HOLD_STATES_SQL),
        params![attempt_id, verification_id],
        |row| row.get(0),
    )?)
}

pub(crate) fn main_verification_resume_rejection(
    connection: &Connection,
    task_id: &str,
    attempt_id: &str,
    actor: &str,
    actor_settings: &serde_json::Value,
    verification_id: Option<&str>,
) -> Result<serde_json::Value> {
    if actor != "manager" {
        bail!(
            "Main verification under this hold is available only for the rejected Manager profile"
        )
    }
    if resume_failure_has_independent_hold(connection, attempt_id, verification_id)? {
        bail!(
            "Main verification cannot start while another hold is active; resolve that hold first"
        )
    }
    let mut statement = connection.prepare(&format!(
        "WITH resolved_main_rejections AS ({RESOLVED_MAIN_REJECTIONS})
         SELECT event.id,event.detail_json FROM audit_events event
         JOIN sessions s ON s.id=event.entity_id
         JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE event.event_code='session.resume.rejected' AND event.actor_kind='service' AND event.entity_kind='session'
           AND a.task_id=?1 AND a.id=?2 AND t.attention='resume_failed'
           AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=?1
                     ORDER BY latest.created_at DESC LIMIT 1)
           AND s.transcript_epoch=json_extract(event.detail_json,'$.transcript_epoch')
           AND s.resume_count=json_extract(event.detail_json,'$.resume_count')
           AND NOT EXISTS(SELECT 1 FROM resolved_main_rejections resolved WHERE resolved.id=event.id)
           AND NOT EXISTS(SELECT 1 FROM audit_events route
             WHERE route.event_code='session.resume.fresh_route.reserved'
               AND json_extract(route.detail_json,'$.rejection_event_id')=event.id)
           AND NOT EXISTS(SELECT 1 FROM audit_events reconciled,
             json_each(reconciled.detail_json,'$.rejection_event_ids') rejection
             WHERE reconciled.event_code='session.resume.turn_reconciled' AND rejection.value=event.id)",
    ))?;
    let events = statement
        .query_map(params![task_id, attempt_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let [(event_id, detail)] = events.as_slice() else {
        bail!("Main verification requires one exact unconsumed Manager resume rejection")
    };
    let detail: serde_json::Value = serde_json::from_str(detail)?;
    let (_, _, _, owner, operation, _) =
        permanent_resume_rejection_route(detail["category"].as_str().unwrap_or_default());
    if owner != "human"
        || operation != "replace_stale_authority"
        || detail["same_profile_authority"] != true
    {
        bail!("This resume rejection does not authorize Main verification of the same Manager profile")
    }
    let current_settings: String = connection.query_row(
        "SELECT json_set(config_json,'$.settings_revision',revision) FROM role_settings
         WHERE task_id=?1 AND role='manager' ORDER BY revision DESC LIMIT 1",
        params![task_id],
        |row| row.get(0),
    )?;
    if serde_json::from_str::<serde_json::Value>(&current_settings)? != *actor_settings {
        bail!("The selected Manager verification settings changed")
    }
    let valid: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN role_settings setting
           ON setting.task_id=a.task_id AND setting.role=g.role AND setting.revision=g.config_revision
         WHERE s.id=?1 AND g.id=?2 AND a.id=?3 AND g.role='manager' AND g.lane_id='default'
           AND s.status='exited' AND g.status='exited'
           AND json_extract(s.exit_json,'$.process_group_quiescent')=1
           AND s.transcript_epoch=?4 AND s.resume_count=?5
           AND g.config_revision=?6 AND a.phase=?7 AND a.candidate_hash IS ?8 AND a.plan_hash IS ?9
           AND setting.revision=(SELECT MAX(revision) FROM role_settings WHERE task_id=a.task_id AND role='manager')
           AND EXISTS(SELECT 1 FROM audit_events event WHERE event.id=?10 AND event.entity_id=s.id)
           AND NOT EXISTS(SELECT 1 FROM guidance_messages WHERE role_generation_id=g.id
             AND state IN ('queued','delivery_reserved','written_awaiting_submit','delivery_unknown'))
           AND NOT EXISTS(SELECT 1 FROM permission_requests WHERE role_generation_id=g.id AND state='pending')
           AND NOT EXISTS(SELECT 1 FROM input_leases WHERE session_id=s.id AND revoked_at IS NULL AND expires_at>?11)
           AND NOT EXISTS(SELECT 1 FROM sessions active JOIN role_generations owner ON owner.id=active.role_generation_id
             WHERE owner.attempt_id=a.id AND (active.status NOT IN ('exited','launch_failed')
               OR (active.status='exited' AND COALESCE(json_extract(active.exit_json,'$.process_group_quiescent'),0)!=1))))",
        params![detail["session_id"].as_str(), detail["role_generation_id"].as_str(), attempt_id,
            detail["transcript_epoch"].as_str(), detail["resume_count"].as_i64(), detail["config_revision"].as_i64(),
            detail["attempt_phase"].as_str(), detail["candidate_hash"].as_str(), detail["plan_hash"].as_str(),
            event_id, Utc::now().to_rfc3339()],
        |row| row.get(0),
    )?;
    if !valid
        || detail["attempt_id"] != attempt_id
        || detail["role"] != actor
        || detail["lane_id"] != "default"
    {
        bail!("The Manager resume rejection no longer matches its exact quiescent session, settings, or task scope")
    }
    Ok(
        serde_json::json!({"rejection_event_id":event_id,"session_id":detail["session_id"],
        "role_generation_id":detail["role_generation_id"],"transcript_epoch":detail["transcript_epoch"],
        "resume_count":detail["resume_count"]}),
    )
}

fn resume_failure_has_current_replacement_authority(
    connection: &Connection,
    task_id: &str,
    attempt_id: &str,
) -> Result<bool> {
    if resume_failure_has_independent_hold(connection, attempt_id, None)? {
        return Ok(false);
    }
    Ok(connection.query_row(&format!(
        "WITH resolved_main_rejections AS ({RESOLVED_MAIN_REJECTIONS})
         SELECT EXISTS(
            SELECT 1 FROM audit_events event
            JOIN sessions rejected_session ON rejected_session.id=event.entity_id
            JOIN role_generations rejected_generation
              ON rejected_generation.id=rejected_session.role_generation_id
            JOIN attempts rejected_attempt ON rejected_attempt.id=rejected_generation.attempt_id
            JOIN role_generations replacement
              ON replacement.attempt_id=rejected_generation.attempt_id
             AND replacement.role=rejected_generation.role
             AND replacement.lane_id=rejected_generation.lane_id
             AND replacement.generation>rejected_generation.generation
             AND replacement.status IN ('launch_reserved','running','exited','stopping')
             AND NOT EXISTS(SELECT 1 FROM controls verification JOIN sessions qualified
               ON qualified.role_generation_id=replacement.id
               WHERE verification.attempt_id=replacement.attempt_id AND verification.kind='main_checkout_verify'
                 AND (json_extract(verification.payload_json,'$.session_id')=qualified.id
                   OR json_extract(verification.payload_json,'$.launch_reservation.session_id')=qualified.id)
                 AND (verification.state!='finished'
                   OR json_extract(verification.payload_json,'$.session_id') IS NOT qualified.id
                   OR json_extract(verification.payload_json,'$.role_generation_id') IS NOT replacement.id
                   OR json_extract(verification.payload_json,'$.capability_key') IS NOT qualified.capability_key
                   OR json_extract(verification.payload_json,'$.actor') IS NOT replacement.role
                   OR (json_extract(verification.payload_json,'$.admitted_under_hold')=1
                     AND (json_extract(verification.payload_json,'$.resume_rejection.rejection_event_id') IS NOT event.id
                       OR json_extract(verification.payload_json,'$.resume_rejection.session_id') IS NOT rejected_session.id
                       OR json_extract(verification.payload_json,'$.resume_rejection.role_generation_id') IS NOT rejected_generation.id
                       OR json_extract(verification.payload_json,'$.resume_rejection.transcript_epoch') IS NOT rejected_session.transcript_epoch
                       OR json_extract(verification.payload_json,'$.resume_rejection.resume_count') IS NOT rejected_session.resume_count))))
             AND (
                EXISTS(SELECT 1 FROM role_settings setting
                        WHERE setting.task_id=?1 AND setting.role=replacement.role
                          AND setting.revision=replacement.config_revision
                          AND setting.effective_generation_id=replacement.id)
                OR (replacement.role='implementer' AND replacement.lane_id!='default'
                    AND EXISTS(SELECT 1 FROM lane_generations lane
                                WHERE lane.lane_id=replacement.lane_id
                                  AND lane.effective_generation_id=replacement.id))
             )
             WHERE event.event_code='session.resume.rejected'
               AND rejected_session.status='exited'
               AND rejected_attempt.id=?2
               AND rejected_attempt.id=(SELECT latest.id FROM attempts latest
                                         WHERE latest.task_id=?1
                                         ORDER BY latest.created_at DESC LIMIT 1)
               AND json_extract(event.detail_json,'$.attempt_id')=rejected_attempt.id
               AND json_extract(event.detail_json,'$.role_generation_id')=rejected_generation.id
               AND json_extract(event.detail_json,'$.session_id')=rejected_session.id
               AND json_extract(event.detail_json,'$.transcript_epoch')=rejected_session.transcript_epoch
               AND json_extract(event.detail_json,'$.category') IS NOT NULL
               AND rejected_session.resume_count=json_extract(event.detail_json,'$.resume_count')
               AND NOT EXISTS(SELECT 1 FROM resolved_main_rejections resolved WHERE resolved.id=event.id)
               AND NOT EXISTS(SELECT 1 FROM audit_events route
                 WHERE route.event_code='session.resume.fresh_route.reserved'
                   AND json_extract(route.detail_json,'$.rejection_event_id')=event.id)
               AND NOT EXISTS(SELECT 1 FROM audit_events reconciled,
                 json_each(reconciled.detail_json,'$.rejection_event_ids') rejection
                 WHERE reconciled.event_code='session.resume.turn_reconciled' AND rejection.value=event.id)
               AND NOT EXISTS(SELECT 1 FROM audit_events other JOIN sessions s ON s.id=other.entity_id
                 JOIN role_generations g ON g.id=s.role_generation_id
                 WHERE other.event_code='session.resume.rejected' AND g.attempt_id=?2 AND other.id!=event.id
                   AND json_extract(other.detail_json,'$.transcript_epoch')=s.transcript_epoch
                   AND json_extract(other.detail_json,'$.resume_count')=s.resume_count
                   AND NOT EXISTS(SELECT 1 FROM resolved_main_rejections resolved WHERE resolved.id=other.id)
                   AND NOT EXISTS(SELECT 1 FROM audit_events route WHERE route.event_code='session.resume.fresh_route.reserved'
                     AND json_extract(route.detail_json,'$.rejection_event_id')=other.id)
                   AND NOT EXISTS(SELECT 1 FROM audit_events reconciled,
                     json_each(reconciled.detail_json,'$.rejection_event_ids') rejection
                     WHERE reconciled.event_code='session.resume.turn_reconciled' AND rejection.value=other.id))
               AND NOT EXISTS(SELECT 1 FROM recovery_records recovery
                              WHERE recovery.attempt_id=rejected_attempt.id
                                AND recovery.state='attention_required')
        )"),
        params![task_id, attempt_id],
        |row| row.get(0),
    )?)
}

fn require_manager_replacement_authority(
    transaction: &Transaction<'_>,
    runtime: Option<&crate::trip::CapabilityRuntime>,
    task_id: &str,
    attempt_id: &str,
    settings_revision: i64,
) -> Result<String> {
    let runtime = runtime
        .ok_or_else(|| anyhow!("manager change requires current service capability preparation"))?;
    let (latest, config_json, workspace): (i64, String, String) = transaction.query_row(
        "SELECT (SELECT MAX(revision) FROM role_settings WHERE task_id=?1 AND role='manager'),
                rs.config_json,w.path
         FROM role_settings rs JOIN workspaces w ON w.attempt_id=?2 AND w.state='ready'
         WHERE rs.task_id=?1 AND rs.role='manager' AND rs.revision=?3",
        params![task_id, attempt_id, settings_revision],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if latest != settings_revision {
        bail!("manager change requires the latest requested manager revision")
    }
    let requested: crate::domain::RoleOverride = serde_json::from_str(&config_json)?;
    let prepared = crate::providers::prepare_role_launch_with_bundles(
        requested.provider,
        crate::domain::RoleKind::Manager,
        &requested.model,
        &requested.effort,
        std::path::Path::new(&workspace),
        "manager replacement eligibility only",
        &runtime.role_socket,
        "normalized-manager-change-token",
        "normalized-manager-change-generation",
        "normalized-manager-change-session",
        None,
        &runtime.hooks,
        &runtime.executable,
        &runtime.compatibility_bundles,
    )?;
    crate::trip::current_task_profile_authority_with_bundles(
        transaction,
        task_id,
        crate::domain::RoleKind::Manager,
        settings_revision,
        &prepared.config,
        &runtime.compatibility_bundles,
    )
    .map_err(|error| anyhow!(
        "requested manager replacement is pending exact capability proof or activation: {error:#}; the current manager remains effective"
    ))?;
    transaction
        .query_row(
            "SELECT rg.id FROM role_settings rs JOIN role_generations rg
             ON rg.id=rs.effective_generation_id
             WHERE rs.task_id=?1 AND rs.role='manager' AND rg.attempt_id=?2
               AND (rg.status IN ('running','exited')
                    OR (rg.status='stopping' AND EXISTS(
                      SELECT 1 FROM switch_intents si
                       WHERE si.old_generation_id=rg.id AND si.role='manager'
                         AND si.state='recovery_required'
                    )))",
            params![task_id, attempt_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| anyhow!("current manager authority is unavailable for replacement"))
}

fn manager_stop_is_quiescent(transaction: &Transaction<'_>, attempt_id: &str) -> Result<bool> {
    transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                       WHERE rg.attempt_id=?1 AND rg.role='manager')
           AND NOT EXISTS(SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                          WHERE rg.attempt_id=?1 AND rg.role='manager'
                            AND (s.status!='exited'
                              OR COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)!=1))",
        params![attempt_id],
        |row| row.get(0),
    ).map_err(Into::into)
}

fn rework_recovery(
    connection: &rusqlite::Connection,
    attempt: &str,
) -> Result<Option<(String, bool)>> {
    Ok(connection
        .query_row(
            "SELECT parent_attempt_id,COALESCE(json_extract(result_json,'$.cancellation_pending'),0)
             FROM rework_intents WHERE new_attempt_id=?1 AND state='recovery_required'",
            params![attempt],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

fn rework_recovery_ownership(
    connection: &rusqlite::Connection,
    child: &str,
    parent: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    let mut statement = connection.prepare(
        "SELECT ownership_key,attempt_id FROM (
           SELECT 'claim:' || c.id || ':' || c.state AS ownership_key,c.attempt_id
             FROM claims c WHERE c.attempt_id IN (?1,?2)
               AND c.state IN ('reserved','launching','running','unknown','stopping')
           UNION ALL
           SELECT 'session:' || s.id || ':' || s.status || ':' ||
                  COALESCE(s.process_identity_json,'') || ':' || COALESCE(s.recovery_root_pid,'') || ':' ||
                  COALESCE(s.recovery_process_group_id,'') || ':' || COALESCE(s.recovery_anchor_json,'') || ':' ||
                  COALESCE(s.launch_boot_identity,''),rg.attempt_id
             FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id IN (?1,?2) AND s.status='recovery_required'
           UNION ALL
           SELECT 'session-process:' || sp.session_id || ':' || sp.pid || ':' ||
                  sp.native_start_marker || ':' || sp.process_group_id || ':' || COALESCE(sp.parent_pid,''),
                  rg.attempt_id
             FROM session_processes sp JOIN sessions s ON s.id=sp.session_id
             JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id IN (?1,?2) AND s.status='recovery_required'
           UNION ALL
           SELECT 'check:' || cr.id || ':' || cr.status || ':' || COALESCE(cr.recovery_root_pid,'') || ':' ||
                  COALESCE(cr.recovery_process_group_id,'') || ':' || COALESCE(cr.recovery_anchor_json,'') || ':' ||
                  COALESCE(cr.launch_boot_identity,''),cr.attempt_id
             FROM check_runs cr WHERE cr.attempt_id IN (?1,?2) AND cr.status='recovery_required'
           UNION ALL
           SELECT 'check-process:' || cp.check_id || ':' || cp.pid || ':' || cp.native_start_marker || ':' ||
                  cp.process_group_id || ':' || COALESCE(cp.parent_pid,''),cr.attempt_id
             FROM check_processes cp JOIN check_runs cr ON cr.id=cp.check_id
             WHERE cr.attempt_id IN (?1,?2) AND cr.status='recovery_required'
           UNION ALL
           SELECT 'preparation:' || i.id || ':' || i.parent_attempt_id || ':' || i.snapshot_id || ':' ||
                  i.result_json,i.new_attempt_id FROM rework_intents i
             WHERE i.new_attempt_id=?1 AND i.parent_attempt_id=?2 AND i.state='recovery_required'
           UNION ALL
           SELECT 'recovery:' || r.id || ':' || COALESCE(r.session_id,'') || ':' ||
                  COALESCE(r.process_identity_json,'') || ':' || r.detail_json AS ownership_key,r.attempt_id
             FROM recovery_records r WHERE r.attempt_id IN (?1,?2)
               AND r.state='attention_required') ORDER BY ownership_key",
    )?;
    let ownership = statement
        .query_map(params![child, parent], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut process_statement = connection.prepare(
        "SELECT DISTINCT attempt_id FROM recovery_records
         WHERE attempt_id IN (?1,?2) AND state='attention_required'
           AND (session_id IS NOT NULL OR json_extract(detail_json,'$.check_id') IS NOT NULL)
         ORDER BY attempt_id",
    )?;
    let attempts = process_statement
        .query_map(params![child, parent], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((
        ownership.into_iter().map(|(key, _)| key).collect(),
        attempts,
    ))
}

fn revalidate_admission_proofs(
    connection: &Connection,
    evidence: &serde_json::Value,
) -> Result<()> {
    if let Some(proof) = evidence
        .get("admission_proof")
        .filter(|value| !value.is_null())
    {
        let session = evidence["session_id"]
            .as_str()
            .ok_or_else(|| anyhow!("admission proof has no session"))?;
        if crate::recovery::admission_proof_snapshot(connection, session)?.as_ref() != Some(proof) {
            bail!("interrupted admission proof changed during recovery verification")
        }
    }
    if let Some(items) = evidence.as_array() {
        for item in items {
            revalidate_admission_proofs(connection, item)?;
        }
    } else if let Some(object) = evidence.as_object() {
        for item in object.values() {
            revalidate_admission_proofs(connection, item)?;
        }
    }
    Ok(())
}

const UNCONFIRMED_GUIDANCE_STATES: [&str; 3] = [
    "delivery_reserved",
    "written_awaiting_submit",
    "delivery_unknown",
];

/// Facts that must be settled before a human retires state bound to an exited
/// session. `?1` is the session.
pub(crate) const EXITED_SESSION_FENCES: &[(&str, &str)] = &[
    (
        "the session has not exited",
        "SELECT NOT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND status='exited')",
    ),
    (
        "a native resume of the session is reserved or running",
        "SELECT EXISTS(SELECT 1 FROM resume_invocations WHERE session_id=?1
        AND state IN ('reserved','spawning','running'))",
    ),
    // An unfinished launch or resume outcome is settled only by a later verified-quiescent recovery.
    (
        "the session's launch or resume outcome is unresolved",
        "SELECT EXISTS(SELECT 1 FROM sessions s WHERE s.id=?1
        AND NOT (s.launch_state='finished' AND NOT EXISTS(SELECT 1 FROM resume_invocations ri
          WHERE ri.session_id=s.id AND ri.state NOT IN ('exited','proven_nondelivery')))
        AND COALESCE((SELECT r.state FROM recovery_records r WHERE r.session_id=s.id
          ORDER BY r.created_at DESC,r.rowid DESC LIMIT 1),'')!='resolved_quiescent')",
    ),
    (
        "a recovery is open for the session",
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE session_id=?1
        AND state='attention_required')",
    ),
];

/// The attempt-wide subset of the guidance reauthorization fences that bears
/// on process ownership. `?1` is the attempt.
pub(crate) const ATTEMPT_PROCESS_OWNERSHIP_FENCES: &[(&str, &str)] = &[
    ("an agent session of the attempt is starting, stopping or needs recovery",
     "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
        WHERE g.attempt_id=?1
          AND s.status IN ('launch_reserved','interrupt_requested','recovery_required'))"),
    ("someone has keyboard control of an agent of the attempt",
     "SELECT EXISTS(SELECT 1 FROM input_leases lease JOIN sessions s ON s.id=lease.session_id
        JOIN role_generations g ON g.id=s.role_generation_id
        WHERE g.attempt_id=?1 AND lease.revoked_at IS NULL
          AND julianday(lease.expires_at)>julianday('now'))"),
    ("a recovery is open for the attempt",
     "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1
        AND state='attention_required')"),
    ("the attempt's repository claim is uncertain",
     "SELECT EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1 AND state='unknown')"),
];

/// Every session fact the process verification relied on, so a change before
/// the write transaction is detected. Returns the status and fingerprint.
pub(crate) fn session_fingerprint(
    connection: &Connection,
    session: &str,
) -> Result<Option<(String, String)>> {
    Ok(connection
        .query_row(
            "SELECT s.status,json_object('status',s.status,'launch_state',s.launch_state,
                'desired_running',s.desired_running,
                'transcript_epoch',s.transcript_epoch,'resume_count',s.resume_count,
                'process_identity_json',s.process_identity_json,
                'recovery_anchor_json',s.recovery_anchor_json,'recovery_root_pid',s.recovery_root_pid,
                'recovery_process_group_id',s.recovery_process_group_id,
                'launch_boot_identity',s.launch_boot_identity,'updated_at',s.updated_at,
                'processes',(SELECT group_concat(pid || ':' || native_start_marker || ':' || process_group_id, ',')
                  FROM (SELECT pid,native_start_marker,process_group_id FROM session_processes
                        WHERE session_id=?1 ORDER BY pid,native_start_marker)),
                'resume_invocations',(SELECT group_concat(id || ':' || state, ',')
                  FROM (SELECT id,state FROM resume_invocations WHERE session_id=?1
                        ORDER BY resume_ordinal)))
             FROM sessions s WHERE s.id=?1",
            params![session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// Proves outside the write transaction that the session exited and none of
/// its recorded processes remain. Returns `None` once the operation has a
/// receipt, so an identical replay returns its stored result unchanged.
fn verify_exited_session_quiescent(
    store: &Store,
    operation_id: &str,
    session: &str,
) -> Result<Option<serde_json::Value>> {
    let fingerprint = {
        let connection = store.lock()?;
        let replay: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1
               AND actor_key='human_control' AND operation_kind='human_command')",
            params![operation_id],
            |row| row.get(0),
        )?;
        if replay {
            return Ok(None);
        }
        let (status, fingerprint) = session_fingerprint(&connection, session)?
            .ok_or_else(|| anyhow!("session {session} does not exist"))?;
        if status != "exited" {
            bail!("session {session} is {status}; this action requires the session to have exited")
        }
        fingerprint
    };
    let verification = crate::recovery::verify_session_quiescent(store, session)
        .context("session quiescence could not be proven")?;
    Ok(Some(serde_json::json!({
        "session_fingerprint":fingerprint,"verification":verification,
    })))
}

fn require_current_unfinished_attempt(
    transaction: &Transaction<'_>,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
) -> Result<()> {
    let current: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks t JOIN attempts a ON a.task_id=t.id
           WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND t.archived_at IS NULL
             AND t.lifecycle IN ('in_progress','validation')
             AND a.status IN ('running','needs_input','held')
             AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
               ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1))",
        params![task_id, attempt_id, expected_version],
        |row| row.get(0),
    )?;
    if !current {
        bail!("task version is stale, or the attempt is not the task's current unfinished attempt")
    }
    Ok(())
}

/// Rechecks inside the write transaction that the verified session is
/// unchanged and that it and its attempt are at a settled boundary.
fn require_quiescent_session_boundary(
    transaction: &Transaction<'_>,
    session: &str,
    attempt: &str,
    quiescence: &serde_json::Value,
    refusal: &str,
) -> Result<()> {
    let fingerprint =
        session_fingerprint(transaction, session)?.map(|(_, fingerprint)| fingerprint);
    if fingerprint.as_deref() != quiescence["session_fingerprint"].as_str() {
        bail!("the session changed while its quiescence was being verified")
    }
    for (blocker, sql) in EXITED_SESSION_FENCES {
        let blocked: bool = transaction.query_row(sql, params![session], |row| row.get(0))?;
        if blocked {
            bail!("{refusal} while {blocker}")
        }
    }
    for (blocker, sql) in ATTEMPT_PROCESS_OWNERSHIP_FENCES {
        let blocked: bool = transaction.query_row(sql, params![attempt], |row| row.get(0))?;
        if blocked {
            bail!("{refusal} while {blocker}")
        }
    }
    Ok(())
}

/// Marks one unconfirmed guidance delivery abandoned after re-deriving every
/// supplied binding from stored state. Body, delivery identity and timestamps
/// are kept; the replaced state and reason are preserved in the audit detail.
/// Task hold, attention and review accounting are untouched.
fn abandon_unconfirmed_guidance(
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
fn cancel_stale_restart_candidate(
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

fn park_resolved_admission(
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

fn approve_plan_in(
    transaction: &Transaction<'_>,
    operation_id: &str,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
    plan_hash: &str,
    now: &str,
) -> Result<OperationResult> {
    task_version(transaction, task_id, expected_version)?;
    crate::trip::require_attempt_ready(transaction, attempt_id, None)?;
    let approved_review: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1 AND review_kind='plan' AND candidate_hash=?2 AND verdict='approved' AND delivery_state='finished')",
                params![attempt_id, plan_hash], |row| row.get(0),
            )?;
    if !approved_review {
        bail!("The independent plan reviewer must approve the plan before you can approve it")
    }
    let structured_plan: String = transaction
        .query_row(
            "SELECT id FROM trip_structured_plans WHERE attempt_id=?1 AND plan_hash=?2
                 AND reviewed_at IS NOT NULL AND approved_at IS NULL",
            params![attempt_id, plan_hash],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            anyhow!(
                "You can approve only the exact structured plan that was independently reviewed"
            )
        })?;
    let changed = transaction.execute(
        "UPDATE attempts SET phase='awaiting_implementation_authorization',plan_approved_at=?1,
                 structured_plan_id=?5,updated_at=?1
                 WHERE id=?2 AND task_id=?3 AND phase='awaiting_plan_approval' AND plan_hash=?4
                   AND (structured_plan_id=?5 OR structured_plan_id IS NULL)",
        params![now, attempt_id, task_id, plan_hash, structured_plan],
    )?;
    if changed != 1 {
        bail!("plan approval is stale or plan hash does not match")
    }
    transaction.execute(
        "UPDATE trip_structured_plans SET approved_at=?1 WHERE id=?2 AND approved_at IS NULL",
        params![now, structured_plan],
    )?;
    bump_task(transaction, task_id, expected_version, &now)?;
    Ok(result(
        operation_id,
        "task",
        task_id.to_owned(),
        Some(expected_version + 1),
        "plan_approved",
    ))
}

pub(crate) fn execute_authorized(
    app: &crate::operations::Application,
    attempt: &str,
    command: &HumanCommand,
) -> Result<OperationResult> {
    app.store.require_execution_unheld("task access")?;
    let mut connection = app.store.admission_connection()?;
    let tx = connection.transaction()?;
    let grant = task_access::grant_id_in(&tx, attempt)?
        .context("Task access changed. Refresh the task.")?;
    let op = command.operation_id();
    let now = Utc::now().to_rfc3339();
    let result = match command {
        HumanCommand::ApprovePlan {
            task_id,
            attempt_id,
            expected_version,
            plan_hash,
            ..
        } if attempt_id == attempt => approve_plan_in(
            &tx,
            op,
            task_id,
            attempt,
            *expected_version,
            plan_hash,
            &now,
        )?,
        HumanCommand::Trip {
            action:
                crate::domain::TripHumanAction::AuthorizeImplementation {
                    task_id,
                    attempt_id,
                    expected_task_version,
                    plan_hash,
                },
            ..
        } if attempt_id == attempt => {
            if progression::waived(&tx, attempt, "plan_review", plan_hash)? {
                bail!("Allow file changes separately after waiving plan review.")
            }
            crate::trip::require_attempt_ready(&tx, attempt, None)?;
            crate::trip::authorize_implementation_in(
                &tx,
                &crate::trip::CapabilityRuntime::from_store(
                    &app.store,
                    app.hooks.clone(),
                    app.paths.role_socket.clone(),
                    app.executable_path().to_owned(),
                ),
                op,
                task_id,
                attempt,
                *expected_task_version,
                plan_hash,
                &now,
            )?
        }
        _ => bail!("This decision needs separate approval."),
    };
    tx.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,new_version,detail_json,created_at)
        VALUES(?1,?2,'service','task_access.decision','task',?3,?4,?5,?6)",
        params![uuid::Uuid::new_v4().to_string(),op,result.entity_id,result.version,
            serde_json::json!({"grant_id":grant,"attempt_id":attempt,"decision":command,"state":result.state}).to_string(),now])?;
    tx.commit()?;
    Ok(result)
}

pub fn execute(store: &Store, command: &HumanCommand) -> Result<OperationResult> {
    execute_with_runtime(store, command, None)
}

pub fn execute_with_runtime(
    store: &Store,
    command: &HumanCommand,
    runtime: Option<&crate::trip::CapabilityRuntime>,
) -> Result<OperationResult> {
    execute_in(store, command, runtime, None)
}

pub(crate) fn execute_in(
    store: &Store,
    command: &HumanCommand,
    runtime: Option<&crate::trip::CapabilityRuntime>,
    artifacts: Option<&std::path::Path>,
) -> Result<OperationResult> {
    let deferred = human_admission(command);
    execute_human_once(store, command, runtime, artifacts, deferred).or_else(|error| {
        if !deferred {
            return Err(error);
        }
        contended_receipt(
            store,
            command.operation_id(),
            "human_command",
            command,
            error,
        )
    })
}

fn contended_receipt(
    store: &Store,
    operation_id: &str,
    kind: &str,
    command: &impl serde::Serialize,
    error: anyhow::Error,
) -> Result<OperationResult> {
    if error
        .downcast_ref::<rusqlite::Error>()
        .and_then(|e| e.sqlite_error_code())
        != Some(rusqlite::ErrorCode::DatabaseBusy)
    {
        return Err(error);
    }
    let hash = json_hash(command)?;
    // The stale transaction has dropped. Wait at most the Store busy timeout for
    // the current writer, then read its receipt without replaying the command.
    let mut db = store.admission_connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let receipt = Store::operation_receipt_in(&tx, operation_id, "human_control", kind, &hash)?;
    tx.rollback()?;
    match receipt {
        Some(value) => Ok(serde_json::from_value(value)?),
        None => Err(error),
    }
}

fn rework_parent_receipt(
    store: &Store,
    attempt: &str,
    operation_id: &str,
    kind: &str,
    hash: &str,
) -> Result<Option<OperationResult>> {
    let Err(error) = crate::delivery::round::live(store, attempt) else {
        return Ok(None);
    };
    // A duplicate can observe the parent after the winner transferred its branch.
    match store.operation_receipt(operation_id, "human_control", kind, hash)? {
        Some(result) => Ok(Some(serde_json::from_value(result)?)),
        None => Err(error),
    }
}

fn human_admission(command: &HumanCommand) -> bool {
    matches!(
        command,
        HumanCommand::SetStartingBranch { .. }
            | HumanCommand::SetDeliveryRepository { .. }
            | HumanCommand::ApproveWorkspaceSetup { .. }
            | HumanCommand::StartTask { .. }
            | HumanCommand::MakeReady { .. }
            | HumanCommand::AuthorizeTaskAccess { .. }
            | HumanCommand::CreateTask { .. }
            | HumanCommand::RecordIntegration { .. }
            | HumanCommand::Progression { .. }
            | HumanCommand::ReplaceReviewer { .. }
            | HumanCommand::RequestPlanChanges { .. }
            | HumanCommand::ApprovePlan { .. }
            | HumanCommand::ReviewVerdict { .. }
            | HumanCommand::ApplyTransition { .. }
            | HumanCommand::ReplanMissingChecks { .. }
            | HumanCommand::ReplanAfterTerminalReview { .. }
            | HumanCommand::HumanReview { .. }
            | HumanCommand::AddProject { .. }
            | HumanCommand::RegisterProject { .. }
            | HumanCommand::RelinkProject { .. }
            | HumanCommand::UpsertTaskRecipe { .. }
            | HumanCommand::UpsertSingleAgentRecipe { .. }
    ) || matches!(command, HumanCommand::Control {action, ..} if action == "continue")
}

fn execute_human_once(
    store: &Store,
    command: &HumanCommand,
    runtime: Option<&crate::trip::CapabilityRuntime>,
    artifacts: Option<&std::path::Path>,
    deferred: bool,
) -> Result<OperationResult> {
    if matches!(command, HumanCommand::StopFailedSession { .. }) {
        bail!("failed-session stop requires the application runtime authority")
    }
    let request_hash = json_hash(command)?;
    let operation_id = command.operation_id();
    if operation_id.trim().is_empty() {
        bail!("operation_id is required")
    }
    if let HumanCommand::StartTask { task_id, .. }
    | HumanCommand::ApproveWorkspaceSetup { task_id, .. }
    | HumanCommand::ResumeReviewCommit { task_id, .. }
    | HumanCommand::WithdrawStart { task_id, .. }
    | HumanCommand::EndTask { task_id, .. }
    | HumanCommand::RetryEndTask { task_id, .. }
    | HumanCommand::RedirectDependency { task_id, .. } = command
    {
        if operation_id.len() > 128 || task_id.trim().is_empty() || task_id.len() > 256 {
            bail!("Choose a task and provide valid task and operation IDs.")
        }
    }
    if matches!(
        command,
        HumanCommand::SetTaskKnowledge { .. }
            | HumanCommand::PrepareNextRunKnowledge { .. }
            | HumanCommand::AuthorizeRecipeScheduleExecution { .. }
    ) && (operation_id.len() > 128
        || serde_json::to_vec(command)?.len() > crate::knowledge::PREVIEW_REQUEST_BYTES)
    {
        bail!("Shorten the input or select fewer entries; task knowledge operations are limited to 32 KiB")
    }
    if let Some(recorded) = store.operation_receipt(
        operation_id,
        "human_control",
        "human_command",
        &request_hash,
    )? {
        return Ok(serde_json::from_value(recorded)?);
    }
    if matches!(
        command,
        HumanCommand::AddProject { .. }
            | HumanCommand::ApproveWorkspaceSetup { .. }
            | HumanCommand::SetStartingBranch { .. }
            | HumanCommand::RegisterProject { .. }
            | HumanCommand::RelinkProject { .. }
    ) {
        crate::chat::check_folders(store)?;
    }
    if matches!(command, HumanCommand::PrepareNextRunKnowledge { request }
        if matches!(request.action, crate::domain::KnowledgePreparationAction::SaveAndContinueRework))
    {
        store.require_execution_unheld("prepared knowledge continuation")?;
    }
    if matches!(
        command,
        HumanCommand::AuthorizeRecipeScheduleExecution { .. }
    ) {
        store.require_execution_unheld("schedule execution authorization")?;
    }
    if matches!(command,HumanCommand::Progression {action,..}
        if matches!(action.as_str(),"review"|"repair"|"replan"|"waive"))
        || matches!(command, HumanCommand::ReplaceReviewer { .. })
    {
        store.require_execution_unheld("workflow progression")?;
    }
    if matches!(command, HumanCommand::RequestPlanChanges { .. }) {
        store.require_execution_unheld("plan revision")?;
    }
    if let HumanCommand::HumanReview {
        attempt_id,
        decision,
        ..
    } = command
    {
        if decision == "accept" {
            crate::delivery::round::live(store, attempt_id)?;
        } else if decision == "request_changes" {
            if let Some(result) = rework_parent_receipt(
                store,
                attempt_id,
                operation_id,
                "human_command",
                &request_hash,
            )? {
                return Ok(result);
            }
        }
    }
    if let HumanCommand::ReplaceReviewer { attempt_id, .. } = command {
        crate::delivery::round::live(store, attempt_id)?;
    }
    if let HumanCommand::ResumeReviewCommit {
        task_id,
        expected_version,
        preview,
        ..
    } = command
    {
        crate::delivery::round::require_retry(
            store,
            artifacts.context("Use the local service to resume review.")?,
            task_id,
            *expected_version,
            preview,
        )?;
    }
    let (prepared_lesson, checked_checkout) = match command {
        HumanCommand::HumanReview {
            attempt_id,
            decision,
            ..
        } if decision == "accept" => (
            prepare_accepted_lesson(store, attempt_id, LessonDecision::Trip)?,
            crate::workspace::check_reviewed_checkout(store, attempt_id)?,
        ),
        _ => (None, None),
    };
    if let HumanCommand::ResolveRecovery {
        recovery_id,
        task_id,
        attempt_id,
        session_id,
        ..
    } = command
    {
        let connection = store.lock()?;
        if let Some((stored_hash, stored_result)) = connection.query_row(
            "SELECT request_hash,result_json FROM operation_receipts WHERE operation_id=?1 AND actor_key='human_control' AND operation_kind='human_command'",
            params![operation_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        ).optional()? {
            if stored_hash != request_hash { bail!("operation_id was already used for another request") }
            return Ok(serde_json::from_str(&stored_result)?);
        }
        validate_recovery_identity(
            &connection,
            recovery_id,
            task_id,
            attempt_id,
            session_id.as_deref(),
        )?;
    }
    if let HumanCommand::ResolveRecovery {
        recovery_id,
        attempt_id,
        decision,
        ..
    } = command
    {
        if decision == "cancel" {
            let connection = store.lock()?;
            let workspace_recovery: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id=?1 AND attempt_id=?2
                   AND state='attention_required'
                   AND json_extract(detail_json,'$.kind')='workspace_reservation')",
                params![recovery_id, attempt_id],
                |row| row.get(0),
            )?;
            if workspace_recovery {
                bail!("workspace reservation recovery must use cancel_workspace_reservation")
            }
        }
    }
    let recovery_evidence = if let HumanCommand::ResolveRecovery {
        recovery_id,
        attempt_id,
        session_id,
        decision,
        ..
    } = command
    {
        let (process_recovery, coordinator_failure, rework) = {
            let connection = store.lock()?;
            let (process_recovery, coordinator_failure) = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id=?1 AND attempt_id=?2 AND state='attention_required' AND (session_id IS NOT NULL OR json_extract(detail_json,'$.check_id') IS NOT NULL)),
                        EXISTS(SELECT 1 FROM recovery_records WHERE id=?1 AND attempt_id=?2 AND state='attention_required' AND json_extract(detail_json,'$.kind')='coordinator_failure')",
                params![recovery_id, attempt_id], |row| Ok((row.get::<_,bool>(0)?, row.get::<_,bool>(1)?)),
            )?;
            (
                process_recovery,
                coordinator_failure,
                rework_recovery(&connection, attempt_id)?,
            )
        };
        if coordinator_failure && decision == "confirm_quiescent" {
            bail!("a failed automatic step owns no process to confirm; resolve it with retry_failed_step or cancel")
        }
        if rework.is_some() && decision == "confirm_quiescent" {
            None
        } else if coordinator_failure && decision == "retry_failed_step" {
            None
        } else if decision == "cancel" && rework.is_some() {
            if session_id.is_some() {
                bail!("rework cancellation recovery must reconcile all parent and child ownership together")
            }
            let parent = &rework.as_ref().expect("checked rework recovery").0;
            let (ownership, ownership_attempts) = {
                let connection = store.lock()?;
                rework_recovery_ownership(&connection, attempt_id, parent)?
            };
            let preparation: Option<String> = store.lock()?.query_row(
                "SELECT json_extract(result_json,'$.restore_preparation') FROM rework_intents
                 WHERE new_attempt_id=?1 AND state='recovery_required'",
                [attempt_id],
                |row| row.get(0),
            )?;
            let preparation = preparation
                .map(|value| serde_json::from_str::<serde_json::Value>(&value))
                .transpose()?;
            let verification = ownership_attempts
                .iter()
                .map(|owned_attempt| {
                    crate::recovery::verify_attempt_quiescent(store, owned_attempt)
                })
                .collect::<Result<Vec<_>>>()?;
            Some(serde_json::json!({
                "kind":"rework_cancellation",
                "preparation":preparation,
                "ownership":ownership,
                "attempt_ids":ownership_attempts,
                "verification":verification
            }))
        } else if decision == "cancel" && process_recovery {
            let (ownership, ownership_attempts) = {
                let connection = store.lock()?;
                rework_recovery_ownership(&connection, attempt_id, attempt_id)?
            };
            let verification = ownership_attempts
                .iter()
                .map(|owned_attempt| {
                    crate::recovery::verify_attempt_quiescent(store, owned_attempt)
                })
                .collect::<Result<Vec<_>>>()?;
            Some(serde_json::json!({
                "kind":"attempt_cancellation",
                "ownership":ownership,
                "attempt_ids":ownership_attempts,
                "verification":verification
            }))
        } else if decision == "confirm_quiescent" {
            Some(match session_id {
                Some(session) => crate::recovery::verify_session_quiescent(store, session)?,
                None => crate::recovery::verify_attempt_quiescent(store, attempt_id)?,
            })
        } else {
            None
        }
    } else {
        None
    };
    let session_quiescence = match command {
        HumanCommand::AbandonUnconfirmedGuidance { delivery, .. } => {
            verify_exited_session_quiescent(store, operation_id, &delivery.delivery_session_id)?
        }
        HumanCommand::CancelStaleRestartCandidate { candidate, .. } => {
            verify_exited_session_quiescent(store, operation_id, &candidate.session_id)?
        }
        _ => None,
    };
    let repository_choices = if let HumanCommand::SetDeliveryRepository { project_id, .. } = command
    {
        let reader = store.independent_reader()?;
        let db = reader.lock()?;
        Some(crate::delivery::repositories(&db, project_id)?)
    } else {
        None
    };
    let mut admission;
    let mut connection;
    let transaction = if deferred {
        admission = store.admission_connection()?;
        admission.transaction()?
    } else {
        connection = store.lock()?;
        connection.transaction_with_behavior(TransactionBehavior::Immediate)?
    };
    if let Some(verified) = recovery_evidence.as_ref() {
        revalidate_admission_proofs(&transaction, verified)?;
    }
    if let Some(verified) = session_quiescence.as_ref() {
        revalidate_admission_proofs(&transaction, &verified["verification"])?;
    }
    if let Some(result) = Store::operation_receipt_in(
        &transaction,
        operation_id,
        "human_control",
        "human_command",
        &request_hash,
    )? {
        return Ok(serde_json::from_value(result)?);
    }
    let now = Utc::now().to_rfc3339();
    let mut publication = None;
    let result = match command {
        HumanCommand::ReplaceReviewer { .. } => progression::replace_reviewer(
            &transaction,
            &store.compatibility_bundles,
            command,
            artifacts.context("Use the service to verify the candidate.")?,
            &now,
        )?,
        HumanCommand::Progression { .. } => progression::apply(
            &transaction,
            &store.compatibility_bundles,
            command,
            runtime,
            artifacts,
            &mut publication,
            &now,
        )?,
        HumanCommand::SetTaskKnowledge {
            request,
            preview_fingerprint,
            ..
        } => {
            let crate::domain::KnowledgeConsumer::Task {
                task_id,
                parent_attempt_id: None,
                continuation: None,
                parent_binding_id: None,
            } = &request.consumer
            else {
                bail!("Use Prepare next-run knowledge for an attempt continuation")
            };
            require_task_state(
                &transaction,
                task_id,
                request.expected_consumer_version,
                &["backlog", "ready"],
            )?;
            crate::knowledge::validate_task_knowledge_consumer_in(&transaction, request)?;
            let preview = crate::knowledge::knowledge_preview_in(&transaction, request)?;
            if preview.fingerprint != *preview_fingerprint {
                bail!("Knowledge preview changed; preview and confirm again")
            }
            let mut confirmed = request.clone();
            confirmed.expected_consumer_version += 1;
            let confirmation = crate::knowledge::TaskKnowledgeConfirmation {
                preview_fingerprint: crate::knowledge::knowledge_preview_in(
                    &transaction,
                    &confirmed,
                )?
                .fingerprint,
                request: confirmed,
            };
            transaction.execute("UPDATE tasks SET knowledge_selection_json=?1,version=version+1,updated_at=?2 WHERE id=?3",
                params![serde_json::to_string(&confirmation)?,now,task_id])?;
            let ready: bool = transaction.query_row(
                "SELECT lifecycle='ready' FROM tasks WHERE id=?1",
                [task_id],
                |row| row.get(0),
            )?;
            if ready
                && task_family(&transaction, task_id)? == crate::domain::WorkflowFamily::SingleAgent
            {
                require_current_single_admission(
                    &transaction,
                    task_id,
                    request.expected_consumer_version,
                )?;
                admit_single_agent_ready(
                    &transaction,
                    &store.compatibility_bundles,
                    task_id,
                    request.expected_consumer_version + 1,
                    &now,
                )?;
            }
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(request.expected_consumer_version + 1),
                "knowledge_saved",
            )
        }
        HumanCommand::PrepareNextRunKnowledge { request } => {
            prepare_next_run_knowledge(store, &transaction, request, &request_hash, &now, runtime)?
        }
        HumanCommand::UpsertProfileSet { .. }
        | HumanCommand::ArchiveProfileSet { .. }
        | HumanCommand::UpsertTaskRecipe { .. }
        | HumanCommand::UpsertSingleAgentRecipe { .. }
        | HumanCommand::ArchiveTaskRecipe { .. }
        | HumanCommand::CreateDraftFromRecipe { .. }
        | HumanCommand::AuthorizeRecipeScheduleExecution { .. }
        | HumanCommand::RequestRecipeScheduleOccurrenceStop { .. }
        | HumanCommand::StopRecipeScheduleOccurrence { .. }
        | HumanCommand::UpsertRecipeSchedule { .. }
        | HumanCommand::PauseRecipeSchedule { .. }
        | HumanCommand::ResumeRecipeSchedule { .. }
        | HumanCommand::ArchiveRecipeSchedule { .. } => crate::recipes::apply_command(
            &transaction,
            &store.compatibility_bundles,
            command,
            &now,
        )?,
        HumanCommand::Trip { .. } => {
            bail!("TRIP commands require the application runtime paths")
        }
        HumanCommand::EditGuidance {
            task_id,
            guidance_id,
            expected_revision,
            expected_version,
            ..
        }
        | HumanCommand::CancelGuidance {
            task_id,
            guidance_id,
            expected_revision,
            expected_version,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            let old: String = transaction.query_row("SELECT g.body FROM guidance_messages g JOIN role_generations rg ON rg.id=g.role_generation_id JOIN attempts a ON a.id=g.attempt_id
                WHERE g.id=?1 AND a.task_id=?2 AND g.state='queued' AND g.message_revision=?3 AND g.delivery_session_id IS NULL
                AND g.submitted_text IS NULL AND g.submitted_digest IS NULL
                AND rg.role='manager' AND rg.status='running' AND a.status='running'
                AND a.id=(SELECT id FROM attempts WHERE task_id=?2 ORDER BY created_at DESC,rowid DESC LIMIT 1)
                AND rg.generation=(SELECT MAX(generation) FROM role_generations WHERE attempt_id=a.id AND role='manager')
                AND COALESCE(g.reason,'') IN ('awaiting_supported_idle_boundary','human_guidance_edited')",
                params![guidance_id,task_id,expected_revision],|r|r.get(0)).optional()?.ok_or_else(||anyhow!("guidance changed, was reserved, or no longer belongs to the current manager; refresh before retrying"))?;
            if crate::store::is_report_reminder(&transaction, guidance_id)? {
                bail!("generated reminders cannot be edited or cancelled")
            }
            let new_body = if let HumanCommand::EditGuidance { body, .. } = command {
                if body.trim().is_empty() {
                    bail!("guidance cannot be blank")
                }
                let (provider,identity): (String,Option<String>) = transaction.query_row("SELECT s.provider,s.capability_identity_json FROM sessions s JOIN guidance_messages g ON g.role_generation_id=s.role_generation_id WHERE g.id=?1 AND s.status='running' ORDER BY s.created_at DESC LIMIT 1",params![guidance_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or_else(||anyhow!("current manager session is unavailable"))?;
                crate::roles::guidance_submission(&provider, identity.as_deref(), body)?;
                Some(body)
            } else {
                None
            };
            transaction.execute("UPDATE guidance_messages SET body=COALESCE(?1,body),state=?2,reason=?3,message_revision=message_revision+1 WHERE id=?4 AND message_revision=?5 AND state='queued'",
                params![new_body,if new_body.is_some(){"queued"}else{"cancelled"},if new_body.is_some(){"human_guidance_edited"}else{"human_guidance_cancelled"},guidance_id,expected_revision])?;
            bump_task(&transaction, task_id, *expected_version, &now)?;
            let excerpt = |body: &str| body.chars().take(2048).collect::<String>();
            let mut applied = result(
                operation_id,
                "guidance",
                guidance_id.clone(),
                Some(expected_version + 1),
                if new_body.is_some() {
                    "guidance_edited"
                } else {
                    "guidance_cancelled"
                },
            );
            applied.detail = serde_json::json!({"old_text":excerpt(&old),"old_truncated":old.chars().count()>2048,"new_text":new_body.map(|b|excerpt(b)),"new_truncated":new_body.is_some_and(|b|b.chars().count()>2048),"message_revision":expected_revision+1});
            applied
        }
        HumanCommand::AddTaskComment { task_id, body, .. } => {
            if body.trim().is_empty() || body.len() > 16 * 1024 {
                bail!("comments must contain text and fit within 16 KiB")
            }
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
                params![task_id],
                |r| r.get(0),
            )?;
            if !exists {
                bail!("task not found")
            }
            let id = uuid::Uuid::new_v4().to_string();
            transaction.execute("INSERT INTO task_comments(id,task_id,body,actor_kind,created_at) VALUES(?1,?2,?3,'human',?4)",params![id,task_id,body,now])?;
            result(operation_id, "comment", id, None, "comment_added")
        }
        HumanCommand::AddProject {
            path, display_name, ..
        }
        | HumanCommand::RegisterProject {
            path, display_name, ..
        } => {
            if display_name.trim().is_empty() {
                bail!("project display name is required")
            }
            let repository = if let HumanCommand::RegisterProject {
                expected_identity,
                expected_commit,
                ..
            } = command
            {
                let inspected = crate::workspace::inspect_for_registration(path)?;
                if inspected.root != *path
                    || inspected.identity != *expected_identity
                    || inspected.head != *expected_commit
                {
                    bail!("The project folder or commit changed. Review the folder again before adding it.")
                }
                crate::workspace::require_no_gitlinks(&inspected.root, &[&inspected.head])?;
                inspected
            } else {
                crate::workspace::inspect(path)?
            };
            let registration = crate::workspace::branch::registration_input(&repository)?;
            let id = uuid::Uuid::new_v4().to_string();
            transaction.execute(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,queue_paused,created_at,updated_at,version,settings_json)
                 VALUES(?1,?2,?3,?4,?5,1,?6,?6,1,'{}')",
                params![id, display_name.trim(), repository.root.to_string_lossy(), repository.identity, repository.head, now],
            ).map_err(|error| anyhow!("add project failed; repository may already be registered: {error}"))?;
            crate::workspace::branch::register(&transaction, &id, registration)?;
            crate::trip::register_project_state(&transaction, &id, &now)?;
            result(operation_id, "project", id, Some(1), "created")
        }
        HumanCommand::RelinkProject {
            project_id,
            path,
            expected_head,
            expected_version,
            ..
        } => {
            let (identity, active) = transaction.query_row(
                "SELECT repository_identity, EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
                  WHERE t.project_id=projects.id AND a.status NOT IN ('done','cancelled','failed','reworked')) FROM projects WHERE id=?1 AND version=?2",
                params![project_id, expected_version], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            ).optional()?.ok_or_else(|| anyhow!("project version is stale"))?;
            if active {
                bail!("project cannot be relinked while attempts are active")
            }
            let repository = crate::workspace::inspect_for_registration(path)?;
            if repository.identity != identity {
                bail!("relinked folder is a different physical repository")
            }
            if let Some(expected) = expected_head {
                if repository.head != *expected {
                    bail!("The commit changed. Review the project folder again before relinking.")
                }
                crate::workspace::require_no_gitlinks(&repository.root, &[&repository.head])?;
            }
            let registration = crate::workspace::branch::registration_input(&repository)?;
            transaction.execute("UPDATE projects SET repository_path=?1,base_revision=?2,version=version+1,updated_at=?3 WHERE id=?4",
                params![repository.root.to_string_lossy(), repository.head, now, project_id])?;
            crate::workspace::branch::register(&transaction, project_id, registration)?;
            result(
                operation_id,
                "project",
                project_id.clone(),
                Some(expected_version + 1),
                "relinked",
            )
        }
        HumanCommand::SetDeliveryRepository {
            project_id,
            expected_version,
            repository,
            ..
        } => {
            ensure!(
                !operation_id.is_empty() && operation_id.len() <= 128,
                "Choose a valid operation ID."
            );
            let version = crate::delivery::select(
                &transaction,
                project_id,
                *expected_version,
                repository,
                repository_choices.context("Refresh repository choices.")?,
            )?;
            let mut saved = result(
                operation_id,
                "delivery_repository",
                project_id.clone(),
                Some(version),
                "saved",
            );
            saved.detail = serde_json::json!({"repository":repository});
            saved
        }
        HumanCommand::SetStartingBranch {
            project_id,
            expected_version,
            branch,
            ..
        } => {
            ensure!(operation_id.len() <= 128, "Choose a valid operation ID.");
            crate::workspace::branch::set(&transaction, project_id, *expected_version, branch)?;
            let mut saved = result(
                operation_id,
                "starting_branch",
                project_id.clone(),
                Some(*expected_version + 1),
                "saved",
            );
            saved.detail = serde_json::json!({"branch":branch});
            saved
        }
        HumanCommand::CreateTask {
            starting_branch,
            project_id,
            title,
            description,
            acceptance_criteria,
            priority,
            ready,
            role_overrides,
            ..
        } => {
            validate_task(title, acceptance_criteria)?;
            let project_settings: String = transaction
                .query_row(
                    "SELECT settings_json FROM projects WHERE id=?1",
                    params![project_id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| anyhow!("unknown project {project_id}"))?;
            if *ready {
                crate::trip::require_project_ready(&transaction, project_id)?;
            }
            project_setup::require_trip_roles(
                &transaction,
                project_id,
                role_overrides,
                &store.compatibility_bundles,
            )?;
            let lifecycle = if *ready { "ready" } else { "backlog" };
            let defaults: serde_json::Value = serde_json::from_str(&project_settings)?;
            let choice = crate::workspace::branch::draft_choice(
                &transaction,
                project_id,
                starting_branch.as_deref(),
            );
            let id = new_task_id();
            let inspection = match &choice {
                Ok(selected)
                    if *ready
                        && crate::trip::baseline_problem(
                            &transaction,
                            project_id,
                            false,
                            Some(&selected.0),
                        )?
                        .is_none() =>
                {
                    crate::workspace::reservation::inspect_new_trip(
                        &transaction,
                        &id,
                        project_id,
                        selected,
                    )
                    .ok()
                }
                _ => None,
            };
            let id = insert_task_with_id(
                &transaction,
                id,
                project_id,
                title,
                description,
                acceptance_criteria,
                *priority,
                role_overrides,
                Some(&defaults),
                *ready,
                &now,
            )?;
            project_setup::pin_default_trip(&transaction, &id, &now)?;
            crate::workspace::branch::bind(&transaction, &id, starting_branch.as_deref(), choice)?;
            if *ready {
                project_setup::require_trip_choice(&transaction, project_id, &id)?;
            }
            // A task that could not start from the project's registered commit
            // is kept as a draft whose Ready decision explains why.
            let baseline_problem = *ready
                && !inspection
                    .is_some_and(|review| review.queue_new_trip(&transaction, &id).is_ok());
            let mut missing_role = None;
            let state = if baseline_problem {
                transaction.execute(
                    "UPDATE tasks SET lifecycle='backlog',attention='needs_input',ready_at=NULL WHERE id=?1",
                    params![id],
                )?;
                "start_baseline_stale"
            } else if *ready {
                match runtime.map(|runtime| {
                    crate::trip::first_task_profile_issue(&transaction, &id, runtime)
                }) {
                    Some(Ok(None)) => "ready",
                    issue => {
                        if let Some(Ok(Some((role, _)))) = issue {
                            missing_role = Some(role);
                        }
                        transaction.execute(
                            "UPDATE tasks SET lifecycle='backlog',attention='needs_input',ready_at=NULL WHERE id=?1",
                            params![id],
                        )?;
                        "profile_pending"
                    }
                }
            } else {
                lifecycle
            };
            let mut created = result(operation_id, "task", id, Some(1), state);
            if let Some(branch) = starting_branch {
                created.detail["starting_branch"] = branch.clone().into();
            }
            if let Some(role) = missing_role {
                created.detail["missing_role"] = role.into();
            }
            created
        }
        // A manual move never rewrites task content, agent settings or priority.
        // Any other edit follows normal admission invalidation below.
        HumanCommand::UpdateTask {
            task_id,
            expected_version,
            title,
            description,
            acceptance_criteria,
            priority,
            manual_order,
            role_overrides,
            ..
        } if role_overrides.is_null()
            && transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks
                 WHERE id=?1 AND version=?2 AND lifecycle='ready' AND archived_at IS NULL
                   AND title=?3 AND description=?4 AND acceptance_criteria_json=?5
                   AND priority=?6 AND manual_order<>?7)",
                params![
                    task_id,
                    expected_version,
                    title,
                    description,
                    serde_json::to_string(acceptance_criteria)?,
                    priority,
                    manual_order
                ],
                |row| row.get::<_, bool>(0),
            )? =>
        {
            require_task_editable(&transaction, task_id, *expected_version)?;
            change_queue_intent(
                &transaction,
                operation_id,
                task_id,
                *expected_version,
                Some(*manual_order),
                &now,
            )?
        }
        HumanCommand::UpdateTask {
            task_id,
            expected_version,
            title,
            description,
            acceptance_criteria,
            priority,
            manual_order,
            role_overrides,
            ..
        } => {
            validate_task(title, acceptance_criteria)?;
            require_task_editable(&transaction, task_id, *expected_version)?;
            let was_ready: bool = transaction.query_row(
                "SELECT lifecycle='ready' FROM tasks WHERE id=?1",
                params![task_id],
                |row| row.get(0),
            )?;
            if !role_overrides.is_null() && !role_overrides.is_object() {
                bail!("role_overrides must be a role-keyed JSON object")
            }
            let overrides = if role_overrides.is_null()
                || role_overrides.as_object().is_some_and(|map| map.is_empty())
            {
                transaction.query_row(
                    "SELECT role_overrides_json FROM tasks WHERE id=?1",
                    params![task_id],
                    |row| row.get::<_, String>(0),
                )?
            } else {
                serde_json::to_string(role_overrides)?
            };
            transaction.execute(
                "UPDATE tasks SET title=?1,description=?2,acceptance_criteria_json=?3,priority=?4,manual_order=?5,
                 role_overrides_json=?6,version=version+1,updated_at=?7 WHERE id=?8 AND version=?9",
                params![title.trim(), description, serde_json::to_string(acceptance_criteria)?, priority, manual_order,
                    overrides, now, task_id, expected_version],
            )?;
            let single =
                task_family(&transaction, task_id)? == crate::domain::WorkflowFamily::SingleAgent;
            if single && acceptance_criteria.is_empty() {
                fill_single_finish_line(&transaction, task_id)?;
            }
            if let Some(map) = role_overrides.as_object().filter(|map| !map.is_empty()) {
                for (role, value) in map {
                    role.parse::<crate::domain::RoleKind>()
                        .map_err(|error: String| anyhow!(error))?;
                    let config: crate::domain::RoleOverride =
                        serde_json::from_value(value.clone())?;
                    if config.model.trim().is_empty() || config.effort.trim().is_empty() {
                        bail!("role {role} model and effort are required")
                    }
                    let revision:i64=transaction.query_row("SELECT COALESCE(MAX(revision),0)+1 FROM role_settings WHERE task_id=?1 AND role=?2",params![task_id,role],|row|row.get(0))?;
                    transaction.execute("INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
                        params![uuid::Uuid::new_v4().to_string(),task_id,role,revision,serde_json::to_string(&config)?,now])?;
                }
            }
            let state = if !was_ready {
                "updated"
            } else {
                let profile_pending = if single {
                    transaction.execute(
                        "UPDATE task_workflow_selections SET admission_state='invalidated',
                         admission_reason='Task changed. Review it before adding it to To do.',
                         admitted_task_version=NULL,updated_at=?1
                         WHERE task_id=?2 AND family='single_agent' AND admission_state='admitted'",
                        params![now, task_id],
                    )?;
                    false
                } else {
                    runtime
                        .ok_or_else(|| {
                            anyhow!("Ready admission requires the service capability runtime")
                        })
                        .and_then(|runtime| {
                            crate::trip::require_task_profiles_activated(
                                &transaction,
                                task_id,
                                runtime,
                            )
                        })
                        .is_err()
                };
                // A draft must no longer occupy a place in the original-folder queue.
                transaction.execute(
                    "UPDATE tasks SET lifecycle='backlog',attention='none',ready_at=NULL WHERE id=?1",
                    [task_id],
                )?;
                if profile_pending {
                    "profile_pending"
                } else {
                    "admission_invalidated"
                }
            };
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                state,
            )
        }
        HumanCommand::DeleteDraftTask {
            task_id,
            expected_version,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            if let Some(reason) = draft_deletion_blocker(&transaction, task_id)? {
                bail!("{reason}")
            }
            transaction.execute(
                "DELETE FROM task_dependencies WHERE task_id=?1",
                params![task_id],
            )?;
            transaction.execute(
                "DELETE FROM trip_task_profile_activations WHERE task_id=?1",
                params![task_id],
            )?;
            transaction.execute(
                "DELETE FROM role_settings WHERE task_id=?1",
                params![task_id],
            )?;
            transaction.execute(
                "DELETE FROM task_recipe_bindings WHERE task_id=?1",
                params![task_id],
            )?;
            transaction.execute(
                "DELETE FROM task_workflow_selections WHERE task_id=?1",
                params![task_id],
            )?;
            transaction.execute(
                "DELETE FROM tasks WHERE id=?1 AND version=?2",
                params![task_id, expected_version],
            )?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "draft_deleted",
            )
        }
        HumanCommand::RevokeTaskAccess {
            task_id,
            expected_version,
            grant_id,
            ..
        } => task_access::revoke_in(
            &transaction,
            operation_id,
            task_id,
            *expected_version,
            grant_id,
            &now,
        )?,
        HumanCommand::EndTask { .. } | HumanCommand::RetryEndTask { .. } => {
            end::request(&transaction, command, &now)?
        }
        HumanCommand::CleanupWorkspace { .. } => {
            bail!("Review workspace cleanup in the desktop app.")
        }
        HumanCommand::ResumeReviewCommit {
            task_id,
            expected_version,
            action,
            preview,
            ..
        } => {
            crate::delivery::round::authorize(
                &transaction,
                task_id,
                *expected_version,
                preview,
                action,
                operation_id,
            )?;
            let mut recorded = result(
                operation_id,
                "task",
                task_id.clone(),
                None,
                "review_commit_recorded",
            );
            recorded.detail = serde_json::json!({"preview":preview,"action":action});
            recorded
        }
        HumanCommand::ApproveWorkspaceSetup {
            operation_id,
            edits,
            allow_commit_hooks,
            starting_branch,
            task_id,
            expected_version,
            review_key,
            files,
            commands,
        } => {
            let detail = crate::workspace::reservation::approve(
                &transaction,
                task_id,
                *expected_version,
                review_key,
                edits,
                files,
                commands,
                starting_branch.as_deref(),
                *allow_commit_hooks,
            )?;
            end::invalidate_queue(&transaction, task_id, &now)?;
            bump_task(&transaction, task_id, *expected_version, &now)?;
            crate::knowledge::advance_task_knowledge_version_in(
                &transaction,
                task_id,
                *expected_version,
            )?;
            let mut reviewed = result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "workspace_setup_reviewed",
            );
            reviewed.detail = detail;
            reviewed
        }
        HumanCommand::WithdrawStart {
            task_id,
            expected_version,
            ..
        } => start::withdraw(&transaction, operation_id, task_id, *expected_version, &now)?,
        HumanCommand::StartTask {
            task_id,
            expected_version,
            ..
        }
        | HumanCommand::MakeReady {
            task_id,
            expected_version,
            ..
        }
        | HumanCommand::AuthorizeTaskAccess {
            task_id,
            expected_version,
            ..
        } => {
            let checkout_authorization = match command {
                HumanCommand::MakeReady {
                    checkout_authorization,
                    ..
                } => checkout_authorization.as_ref(),
                _ => None,
            };
            let starting = matches!(command, HumanCommand::StartTask { .. });
            let allowed: &[&str] = if starting {
                &["backlog", "ready"]
            } else {
                &["backlog"]
            };
            require_task_state(&transaction, task_id, *expected_version, allowed)?;
            let (unarchived, was_ready, project_id): (bool, bool, String) = transaction.query_row(
                "SELECT archived_at IS NULL,lifecycle='ready',project_id FROM tasks WHERE id=?1",
                [task_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            if starting {
                start::require_available(&transaction, task_id)?;
            }
            if !unarchived {
                bail!("archived drafts must be restored before Queue task")
            }
            let checkout_scope = match task_workspace_mode(&transaction, task_id)? {
                crate::domain::WorkspaceMode::IsolatedWorktree => {
                    if checkout_authorization.is_some() {
                        bail!("The task now uses Isolated worktree. Refresh its workspace choice before Queue task.")
                    }
                    None
                }
                crate::domain::WorkspaceMode::MainCheckout if starting => {
                    bail!("Original folder requires Automatic mode. Review the folder and use Queue task.")
                }
                crate::domain::WorkspaceMode::MainCheckout => {
                    let current = task_checkout_scope(&transaction, task_id)?;
                    match checkout_authorization {
                        Some(authorization) if authorization.scope_hash == current.scope_hash => {}
                        Some(_) => bail!("The checkout or writer configuration changed. Refresh this task and authorize the displayed checkout again with Queue task."),
                        None if recorded_checkout_authorization(&transaction, task_id)?.as_ref() == Some(&current) => {}
                        None => bail!("Authorize write access to the displayed Main checkout before Queue task."),
                    }
                    Some(current)
                }
            };
            let single =
                task_family(&transaction, task_id)? == crate::domain::WorkflowFamily::SingleAgent;
            if single {
                validate_ready_scope(&transaction, task_id)?;
                if checkout_scope.is_some() {
                    // Original folder does not pass through the separate workspace review.
                    crate::workspace::reservation::starting_project(
                        &transaction,
                        &project_id,
                        task_id,
                    )?;
                }
                if was_ready {
                    require_current_single_admission(&transaction, task_id, *expected_version)?;
                }
                if let Some(problem) = single_agent_selection_problem(
                    &transaction,
                    &store.compatibility_bundles,
                    task_id,
                    false,
                )? {
                    bail!("{problem}")
                }
            } else {
                crate::trip::require_project_ready(&transaction, &project_id)?;
                if let Some(problem) =
                    crate::trip::task_baseline_problem(&transaction, &project_id, task_id, true)?
                {
                    bail!("{problem}")
                }
                crate::recipes::require_binding_current(&transaction, task_id)?;
                validate_ready_scope(&transaction, task_id)?;
                let configured: bool = transaction.query_row(
                    "SELECT COUNT(DISTINCT role)=6 AND MIN(role IN
                       ('manager','explorer','plan_reviewer','implementer','code_reviewer','final_verifier'))
                     FROM role_settings WHERE task_id=?1",
                    [task_id],
                    |row| row.get(0),
                )?;
                if !configured {
                    bail!("Ready tasks require current provider, model, and effort settings for all six app roles")
                }
                project_setup::require_trip_choice(&transaction, &project_id, task_id)?;
                let runtime =
                    runtime.context("Ready admission requires the service capability runtime")?;
                if matches!(command, HumanCommand::AuthorizeTaskAccess { .. }) {
                    crate::trip::require_unattended_profiles(&transaction, task_id, runtime)?;
                } else {
                    crate::trip::require_task_profiles_activated(&transaction, task_id, runtime)?;
                }
            }
            let queue = crate::workspace::reservation::prepare_queue(&transaction, task_id)?;
            let access = if starting || matches!(command, HumanCommand::AuthorizeTaskAccess { .. })
            {
                Some(task_access::Scope::reviewed(
                    &transaction,
                    task_id,
                    expected_version + 1,
                    starting,
                    queue.as_ref(),
                )?)
            } else {
                None
            };
            if single {
                admit_single_agent_ready(
                    &transaction,
                    &store.compatibility_bundles,
                    task_id,
                    expected_version + 1,
                    &now,
                )?;
            }
            let branch = queue
                .map(|q| q.persist(&transaction, task_id))
                .transpose()?;
            let changed = transaction.execute(
                "UPDATE tasks SET lifecycle='ready',ready_at=CASE WHEN lifecycle='ready' THEN ready_at ELSE ?1 END,
                     attention='none',version=version+1,updated_at=?1
                 WHERE id=?2 AND version=?3 AND (lifecycle='backlog' OR (?4 AND lifecycle='ready'))
                   AND archived_at IS NULL",
                params![now, task_id, expected_version, starting],
            )?;
            if changed != 1 {
                bail!("task version or lifecycle changed while becoming Ready")
            }
            crate::knowledge::advance_task_knowledge_version_in(
                &transaction,
                task_id,
                *expected_version,
            )?;
            let mut ready = result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "ready",
            );
            if starting {
                start::record(
                    &transaction,
                    access.context("Review the task before starting.")?,
                    task_id,
                    expected_version + 1,
                    operation_id,
                    branch.as_deref(),
                )?;
                ready.state = "start_requested".into();
                ready.detail = serde_json::json!({"start_id":operation_id});
            } else if let HumanCommand::AuthorizeTaskAccess { scope_hash, .. } = command {
                task_access::authorize_in(
                    &transaction,
                    store,
                    access.context("Review task access again.")?,
                    task_id,
                    expected_version + 1,
                    operation_id,
                    scope_hash,
                    &now,
                )?;
                ready.detail = serde_json::json!({"task_access":true,"grant_id":operation_id,"scope_hash":scope_hash});
            } else if let Some(scope) = checkout_scope {
                ready.detail = serde_json::json!({"checkout_authorization": scope});
            }
            ready
        }
        HumanCommand::SetQueuePaused {
            project_id,
            expected_version,
            paused,
            ..
        } => {
            let changed = transaction.execute(
                "UPDATE projects SET queue_paused=?1,version=version+1,updated_at=?2 WHERE id=?3 AND version=?4",
                params![paused, now, project_id, expected_version],
            )?;
            if changed != 1 {
                bail!("project version is stale")
            }
            result(
                operation_id,
                "project",
                project_id.clone(),
                Some(expected_version + 1),
                if *paused { "paused" } else { "running" },
            )
        }
        HumanCommand::SetProviderCapacity {
            expected_version,
            provider,
            limit,
            manager_limit,
            ..
        } => {
            ensure!(artifacts.is_some(), "Change capacity in the desktop app.");
            crate::scheduler::run_controls::save_provider_capacity(
                &transaction,
                operation_id,
                *expected_version,
                *provider,
                *limit,
                *manager_limit,
            )?
        }
        HumanCommand::SetCapacity {
            project_id,
            expected_version,
            limit,
            ..
        } => {
            ensure!(artifacts.is_some(), "Change capacity in the desktop app.");
            crate::scheduler::run_controls::save_capacity(
                &transaction,
                operation_id,
                *expected_version,
                project_id.as_deref(),
                *limit,
            )?
        }
        HumanCommand::SetRunControls {
            project_id,
            expected_version,
            settings,
            reset,
            ..
        } => {
            let controls = crate::scheduler::run_controls::update(
                &transaction,
                project_id,
                *expected_version,
                settings,
                *reset,
                &now,
            )?;
            let mut updated = result(
                operation_id,
                "project",
                project_id.clone(),
                Some(expected_version + 1),
                "run_controls_updated",
            );
            updated.detail = serde_json::json!({"run_controls":controls});
            updated
        }
        HumanCommand::UpdateProjectSettings {
            project_id,
            expected_version,
            settings,
            ..
        } => {
            if !settings.is_object() {
                bail!("project settings must be a JSON object")
            }
            if settings
                .get("role_report_reminders")
                .is_some_and(|value| !value.is_boolean())
            {
                bail!("role_report_reminders must be a boolean")
            }
            let changed=transaction.execute("UPDATE projects SET settings_json=?1,version=version+1,updated_at=?2 WHERE id=?3 AND version=?4",params![settings.to_string(),now,project_id,expected_version])?;
            if changed != 1 {
                bail!("project version is stale")
            }
            result(
                operation_id,
                "project",
                project_id.clone(),
                Some(expected_version + 1),
                "settings_updated",
            )
        }
        HumanCommand::UpsertCheckSuite {
            project_id,
            expected_version,
            name,
            position,
            executable,
            arguments,
            timeout_seconds,
            enabled,
            ..
        } => {
            if name.trim().is_empty()
                || !executable.is_absolute()
                || arguments.len() > 64
                || arguments.iter().any(|arg| arg.len() > 4096)
                || !(1..=3600).contains(timeout_seconds)
            {
                bail!("invalid bounded check suite")
            }
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND version=?2)",
                params![project_id, expected_version],
                |row| row.get(0),
            )?;
            if !exists {
                bail!("project version is stale")
            }
            let active:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE t.project_id=?1 AND a.status NOT IN ('done','cancelled','reworked'))",params![project_id],|row|row.get(0))?;
            if active {
                bail!("check suites cannot change while the project owns an active attempt")
            }
            transaction.execute("INSERT INTO check_suites(id,project_id,name,position,executable,arguments_json,timeout_seconds,enabled,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9) ON CONFLICT(project_id,name) DO UPDATE SET position=excluded.position,executable=excluded.executable,arguments_json=excluded.arguments_json,timeout_seconds=excluded.timeout_seconds,enabled=excluded.enabled,version=check_suites.version+1,updated_at=excluded.updated_at",params![uuid::Uuid::new_v4().to_string(),project_id,name,position,executable.to_string_lossy(),serde_json::to_string(arguments)?,timeout_seconds,*enabled,now])?;
            transaction.execute(
                "UPDATE projects SET version=version+1,updated_at=?1 WHERE id=?2",
                params![now, project_id],
            )?;
            result(
                operation_id,
                "project",
                project_id.clone(),
                Some(expected_version + 1),
                "check_suite_updated",
            )
        }
        HumanCommand::RemoveCheckSuite {
            project_id,
            expected_version,
            name,
            ..
        } => {
            let exists: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND version=?2)",
                params![project_id, expected_version],
                |row| row.get(0),
            )?;
            if !exists {
                bail!("project version is stale")
            }
            let active:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE t.project_id=?1 AND a.status NOT IN ('done','cancelled','reworked'))",params![project_id],|row|row.get(0))?;
            if active {
                bail!("check suites cannot change while the project owns an active attempt")
            }
            if transaction.execute(
                "DELETE FROM check_suites WHERE project_id=?1 AND name=?2",
                params![project_id, name],
            )? != 1
            {
                bail!("check suite is unknown")
            }
            transaction.execute(
                "UPDATE projects SET version=version+1,updated_at=?1 WHERE id=?2",
                params![now, project_id],
            )?;
            result(
                operation_id,
                "project",
                project_id.clone(),
                Some(expected_version + 1),
                "check_suite_removed",
            )
        }
        HumanCommand::AddDependency {
            task_id,
            depends_on_task_id,
            expected_version,
            ..
        }
        | HumanCommand::RedirectDependency {
            task_id,
            to_task_id: depends_on_task_id,
            expected_version,
            ..
        } => {
            require_task_editable(&transaction, task_id, *expected_version)?;
            if let HumanCommand::RedirectDependency {
                from_task_id,
                to_task_id,
                ..
            } = command
            {
                if [from_task_id, to_task_id]
                    .iter()
                    .any(|id| id.trim().is_empty() || id.len() > 256)
                {
                    bail!("Choose both the old and replacement dependency.")
                }
            }
            let same_project: bool = transaction.query_row(
                "SELECT a.project_id=b.project_id AND b.archived_at IS NULL AND b.lifecycle!='cancelled'
                    AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=b.id)
                 FROM tasks a JOIN tasks b ON b.id=?2 WHERE a.id=?1",
                params![task_id, depends_on_task_id], |row| row.get(0),
            )?;
            if !same_project {
                bail!(
                    "Choose a task in this project that has not been ended, cancelled or archived."
                )
            }
            let cycle: bool = transaction.query_row(
                "WITH RECURSIVE downstream(id) AS (SELECT task_id FROM task_dependencies WHERE depends_on_task_id=?1
                 UNION SELECT d.task_id FROM task_dependencies d JOIN downstream x ON d.depends_on_task_id=x.id)
                 SELECT EXISTS(SELECT 1 FROM downstream WHERE id=?2)",
                params![task_id, depends_on_task_id], |row| row.get(0),
            )?;
            if cycle || task_id == depends_on_task_id {
                bail!("dependency would create a cycle")
            }
            transaction.execute("INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at) VALUES(?1,?2,?3)", params![task_id, depends_on_task_id, now])?;
            let mut change = result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "dependency_added",
            );
            if let HumanCommand::RedirectDependency {
                from_task_id,
                to_task_id,
                ..
            } = command
            {
                if from_task_id == to_task_id
                    || transaction.execute(
                        "DELETE FROM task_dependencies WHERE task_id=?1 AND depends_on_task_id=?2",
                        params![task_id, from_task_id],
                    )? != 1
                {
                    bail!("The dependency changed. Refresh the task and choose a different replacement.")
                }
                end::invalidate_queue(&transaction, task_id, &now)?;
                change.state = "dependency_redirected".into();
                change.detail =
                    serde_json::json!({"from_task_id":from_task_id,"to_task_id":to_task_id});
            }
            bump_task(&transaction, task_id, *expected_version, &now)?;
            change
        }
        HumanCommand::RemoveDependency {
            task_id,
            depends_on_task_id,
            expected_version,
            ..
        } => {
            require_task_editable(&transaction, task_id, *expected_version)?;
            if transaction.execute(
                "DELETE FROM task_dependencies WHERE task_id=?1 AND depends_on_task_id=?2",
                params![task_id, depends_on_task_id],
            )? != 1
            {
                bail!("This dependency is no longer present. Refresh the task before making another change.")
            }
            if transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?1)",
                [depends_on_task_id],
                |row| row.get::<_, bool>(0),
            )? {
                end::invalidate_queue(&transaction, task_id, &now)?;
            }
            bump_task(&transaction, task_id, *expected_version, &now)?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "dependency_removed",
            )
        }
        HumanCommand::RecordIntegration {
            task_id,
            depends_on_task_id,
            git_ref,
            expected_version,
            ..
        } => {
            require_task_state(
                &transaction,
                task_id,
                *expected_version,
                &["backlog", "ready"],
            )?;
            let (repository_path, manifest_json, snapshot) = transaction.query_row(
                "SELECT p.repository_path,s.manifest_json,s.id FROM tasks t JOIN projects p ON p.id=t.project_id
                 JOIN task_dependencies d ON d.task_id=t.id AND d.depends_on_task_id=?2
                 JOIN attempts a ON a.task_id=d.depends_on_task_id JOIN snapshots s ON s.id=a.accepted_snapshot_id
                 WHERE t.id=?1 ORDER BY a.created_at DESC LIMIT 1",
                params![task_id, depends_on_task_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,row.get::<_,String>(2)?)),
            ).optional()?.ok_or_else(|| anyhow!("dependency has no accepted snapshot"))?;
            let mut repository =
                crate::workspace::inspect_for_registration(std::path::Path::new(&repository_path))?;
            if crate::workspace::reservation::ordinary(&transaction, task_id)? {
                repository.head = crate::workspace::branch::selected(
                    &transaction,
                    task_id,
                    &repository,
                    None,
                    false,
                )?
                .1;
            }
            let commit = crate::workspace::resolve_commit(&repository, git_ref)?;
            if !crate::workspace::is_ancestor(&repository, &commit, &repository.head)? {
                bail!("integration commit is not reachable from the task's starting branch")
            }
            let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(&manifest_json)?;
            let manifest_hash = json_hash(&manifest)?;
            let changed = match crate::delivery::dependencies::verified(
                &transaction,
                &repository,
                &snapshot,
                &manifest_hash,
                &commit,
            )? {
                Some(paths) => {
                    crate::delivery::dependencies::verified(
                        &transaction,
                        &repository,
                        &snapshot,
                        &manifest_hash,
                        &repository.head,
                    )?;
                    paths
                }
                None => crate::snapshot::verify_integration(&repository, &manifest, &commit)?,
            };
            transaction.execute("UPDATE task_dependencies SET integration_ref=?1,integration_commit=?2,verified_at=?3,integration_manifest_hash=?4,verification_json=?5 WHERE task_id=?6 AND depends_on_task_id=?7",
                params![git_ref,commit,now,manifest_hash,serde_json::json!({"changed_paths":changed,"repository_identity":repository.identity,"repository_head":repository.head}).to_string(),task_id,depends_on_task_id])?;
            bump_task(&transaction, task_id, *expected_version, &now)?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "integration_recorded",
            )
        }
        HumanCommand::SetRoleSettings {
            task_id,
            role,
            expected_version,
            config,
            ..
        } => {
            require_task_state(
                &transaction,
                task_id,
                *expected_version,
                &[
                    "backlog",
                    "ready",
                    "in_progress",
                    "validation",
                    "awaiting_review",
                ],
            )?;
            let lifecycle: String = transaction.query_row(
                "SELECT lifecycle FROM tasks WHERE id=?1",
                params![task_id],
                |row| row.get(0),
            )?;
            if config.model.trim().is_empty() || config.effort.trim().is_empty() {
                bail!("role model and effort are required")
            }
            let revision: i64 = transaction.query_row("SELECT COALESCE(MAX(revision),0)+1 FROM role_settings WHERE task_id=?1 AND role=?2",
                params![task_id, role.to_string()], |row| row.get(0))?;
            transaction.execute("INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
                params![uuid::Uuid::new_v4().to_string(), task_id, role.to_string(), revision, serde_json::to_string(config)?, now])?;
            bump_task(&transaction, task_id, *expected_version, &now)?;
            let profile_pending = lifecycle == "ready"
                && runtime
                    .ok_or_else(|| {
                        anyhow!("Ready admission requires the service capability runtime")
                    })
                    .and_then(|runtime| {
                        crate::trip::require_task_profiles_activated(&transaction, task_id, runtime)
                    })
                    .is_err();
            if lifecycle == "ready" {
                crate::workspace::reservation::invalidate_default(&transaction, task_id)?;
                transaction.execute(
                    "UPDATE tasks SET lifecycle='backlog',attention=?2,ready_at=NULL WHERE id=?1",
                    params![
                        task_id,
                        if profile_pending {
                            "needs_input"
                        } else {
                            "none"
                        }
                    ],
                )?;
            }
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                if profile_pending {
                    "settings_pending_project_activation"
                } else if lifecycle == "ready" {
                    "admission_invalidated"
                } else {
                    "settings_pending_next_invocation"
                },
            )
        }
        HumanCommand::ActivateTaskProfile { .. } => {
            bail!("task-profile activation requires the service capability runtime")
        }
        HumanCommand::Control {
            task_id,
            expected_version,
            action,
            payload,
            ..
        } => {
            let (lifecycle, attention, archived): (String, String, bool) = transaction.query_row(
                "SELECT lifecycle,attention,archived_at IS NOT NULL FROM tasks WHERE id=?1 AND version=?2",
                params![task_id,expected_version], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
            ).optional()?.ok_or_else(|| anyhow!("task version is stale"))?;
            if archived || matches!(lifecycle.as_str(), "done" | "cancelled") {
                bail!("terminal or archived tasks do not accept workflow controls")
            }
            if ![
                "run_next",
                "pause_after_role",
                "pause_now",
                "continue",
                "continue_manager",
                "stop_manager",
                "change_manager_safe_boundary",
                "change_manager_interrupt",
                "retry",
                "cancel",
                "checkpoint_switch",
            ]
            .contains(&action.as_str())
            {
                bail!("unsupported workflow control {action}")
            }
            if !matches!(
                action.as_str(),
                "cancel" | "pause_now" | "pause_after_role" | "stop_manager"
            ) {
                if let Some(reason) = task_execution_retirement_problem(&transaction, task_id)? {
                    bail!("{reason}")
                }
            }
            if matches!(action.as_str(), "run_next" | "continue")
                && (payload.get("probe").is_some()
                    || single_agent_probe_admission(&transaction, task_id)?.is_some())
            {
                let attempt: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM attempts WHERE task_id=?1 ORDER BY created_at DESC LIMIT 1",
                        [task_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let eligible = match attempt.as_deref() {
                    None => {
                        action == "run_next"
                            && lifecycle == "ready"
                            && attention != "run_next_requested"
                            && single_agent_selection_problem(
                                &transaction,
                                &store.compatibility_bundles,
                                task_id,
                                true,
                            )?
                            .is_none()
                    }
                    Some(id) => {
                        action == "continue"
                            && prepared_single_agent_continue_allowed(&transaction, task_id, id)?
                    }
                };
                if !eligible
                    || !check_probe(
                        &transaction,
                        task_id,
                        attempt.as_deref(),
                        None,
                        Some(payload),
                    )?
                {
                    bail!("{PROBE_CHANGED}")
                }
            }
            // A queued-check cancellation must never fall through to cancelling
            // an attempt that won the claim race.
            if action == "cancel" && payload.get("queued_probe").is_some() {
                let admission = single_agent_probe_admission(&transaction, task_id)?
                    .context("This task is not an agent check")?;
                if lifecycle != "ready"
                    || *payload != serde_json::json!({"queued_probe": admission})
                    || task_access::has_grant(&transaction, task_id)?
                    || verified_probe_receipt(&transaction, task_id, &admission, None)?.is_none()
                {
                    bail!("The queued agent check changed. Review its current status before cancelling.")
                }
                let changed = transaction.execute(
                    "UPDATE tasks SET lifecycle='cancelled',attention='none',version=version+1,updated_at=?1
                     WHERE id=?2 AND version=?3 AND lifecycle='ready'
                       AND NOT EXISTS(SELECT 1 FROM claims WHERE task_id=?2)
                       AND EXISTS(SELECT 1 FROM task_workflow_selections WHERE task_id=?2
                         AND admission_state='admitted' AND admitted_task_version=?3)",
                    params![now, task_id, expected_version],
                )?;
                if changed != 1 {
                    bail!("The agent check is no longer queued. Refresh Project setup.")
                }
                let mut cancelled = result(
                    operation_id,
                    "task",
                    task_id.clone(),
                    Some(expected_version + 1),
                    "queued_probe_cancelled",
                );
                cancelled.detail = serde_json::json!({"admission_id": admission});
                cancelled
            } else if lifecycle == "ready" {
                if task_access::has_grant(&transaction, task_id)? {
                    bail!("This task already has its own start authorization. Revoke full access to change it.")
                }
                if !ordinary_control_allowed(
                    &lifecycle, &attention, None, None, None, false, action,
                ) {
                    bail!("a Ready task accepts only Run next before an attempt is claimed")
                }
                change_queue_intent(
                    &transaction,
                    operation_id,
                    task_id,
                    *expected_version,
                    None,
                    &now,
                )?
            } else {
                let attempt: Option<String> = transaction
                    .query_row(
                        "SELECT id FROM attempts WHERE task_id=?1 ORDER BY created_at DESC LIMIT 1",
                        params![task_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                let attempt =
                    attempt.ok_or_else(|| anyhow!("task has no attempt for control {action}"))?;
                if action == "retry" && probe_refused(&transaction, &attempt)? {
                    bail!("{PROBE_CHANGED}")
                }
                if matches!(action.as_str(), "continue" | "run_next") {
                    crate::store::require_failure_stop_continuation_ready(&transaction, &attempt)?;
                }
                if action == "continue" && pending_continue(&transaction, &attempt, None)? {
                    bail!("a Continue control is already pending for this attempt")
                }
                let mut main_resume_release = None;
                if action == "continue" && attention == "resume_failed" {
                    if payload.get("resume_rejection").is_some() {
                        let (
                            rejection_event_id,
                            rejected_session_id,
                            rejected_generation_id,
                            rejected_epoch,
                            rejected_resume_count,
                        ) = fresh_resume_rejection_binding(payload)?;
                        let fresh_route_allowed = fresh_route_authorized(
                            &transaction,
                            &store.compatibility_bundles,
                            &rejection_event_id,
                            &rejected_session_id,
                            &rejected_generation_id,
                            &rejected_epoch,
                            rejected_resume_count,
                            &attempt,
                            task_id,
                            None,
                        )?;
                        if !fresh_route_allowed {
                            bail!("continue cannot clear a resume failure without the current exact rejected-session fresh-route authority")
                        }
                        let rejected_role: String = transaction.query_row(
                        "SELECT generation.role FROM sessions session
                         JOIN role_generations generation ON generation.id=session.role_generation_id
                         WHERE session.id=?1 AND generation.id=?2",
                        params![rejected_session_id, rejected_generation_id],
                        |row| row.get(0),
                    )?;
                        let explorer_decision_id: Option<String> = if rejected_role == "explorer" {
                            progression::pending_explorer(&transaction, &attempt)?
                                .map(|(decision, _)| decision)
                        } else {
                            None
                        };
                        transaction.execute(
                        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                         VALUES(?1,?2,'human','session.resume.fresh_route.reserved','session',?3,?4,?5)",
                        params![
                            uuid::Uuid::new_v4().to_string(),
                            operation_id,
                            rejected_session_id,
                            serde_json::json!({
                                "rejection_event_id":rejection_event_id,
                                "role_generation_id":rejected_generation_id,
                                "transcript_epoch":rejected_epoch,
                                "resume_count":rejected_resume_count,
                                "attempt_id":attempt,
                                "explorer_decision_id":explorer_decision_id,
                                "fresh_dispatch":"coordinator",
                            }).to_string(),
                            now,
                        ],
                    )?;
                        if matches!(rejected_role.as_str(), "plan_reviewer" | "code_reviewer") {
                            let changed = transaction.execute(
                                "UPDATE review_requests
                             SET delivery_state='superseded_after_rejected_resume',updated_at=?1
                             WHERE id=(SELECT json_extract(detail_json,'$.review_request_id')
                                       FROM audit_events WHERE id=?2)
                               AND attempt_id=?3 AND role_generation_id=?4 AND session_id=?5
                               AND delivery_state='delivered'",
                                params![
                                    now,
                                    rejection_event_id,
                                    attempt,
                                    rejected_generation_id,
                                    rejected_session_id,
                                ],
                            )?;
                            if changed != 1 {
                                bail!("fresh reviewer route no longer has the exact delivered review request")
                            }
                        } else if rejected_role == "explorer" {
                            let changed = transaction.execute(
                            "UPDATE trip_explorer_decisions
                             SET role_generation_id=NULL
                             WHERE attempt_id=?1 AND role_generation_id=?2 AND activated=1
                               AND outcome_json IS NULL
                               AND candidate_hash IS (SELECT candidate_hash FROM attempts WHERE id=?1)",
                            params![attempt, rejected_generation_id],
                        )?;
                            if changed != 1 {
                                bail!("fresh Explorer route no longer has the exact activated decision")
                            }
                        }
                    } else if !resume_failure_has_current_replacement_authority(
                        &transaction,
                        task_id,
                        &attempt,
                    )? {
                        bail!("continue cannot clear a resume failure without the current exact rejected-session fresh-route authority")
                    } else if task_family(&transaction, task_id)?
                        == crate::domain::WorkflowFamily::Trip
                        && task_workspace_mode(&transaction, task_id)?
                            == crate::domain::WorkspaceMode::MainCheckout
                    {
                        let mut statement = transaction.prepare(&format!(
                            "WITH resolved_main_rejections AS ({RESOLVED_MAIN_REJECTIONS})
                             SELECT c.id,c.payload_json,json_object('session_id',s.id,'role_generation_id',g.id,
                                'native_session_id',s.native_session_id,'capability_key',s.capability_key,
                                'transcript_epoch',s.transcript_epoch,'resume_count',s.resume_count,'settings_revision',g.config_revision)
                             FROM role_settings setting JOIN role_generations g ON g.id=setting.effective_generation_id
                             JOIN sessions s ON s.role_generation_id=g.id JOIN controls c ON c.attempt_id=g.attempt_id
                             JOIN audit_events rejection ON rejection.id=json_extract(c.payload_json,'$.resume_rejection.rejection_event_id')
                             JOIN sessions rejected_session ON rejected_session.id=rejection.entity_id
                             JOIN role_generations rejected_generation ON rejected_generation.id=rejected_session.role_generation_id
                             WHERE setting.task_id=?1 AND setting.role='manager' AND g.attempt_id=?2
                               AND g.role='manager' AND g.lane_id='default'
                               AND setting.revision=g.config_revision AND c.kind='main_checkout_verify'
                               AND rejection.event_code='session.resume.rejected' AND rejection.actor_kind='service' AND rejection.entity_kind='session'
                               AND rejected_generation.attempt_id=g.attempt_id AND rejected_generation.role=g.role
                               AND rejected_generation.lane_id=g.lane_id AND rejected_generation.generation<g.generation
                               AND json_extract(c.payload_json,'$.resume_rejection.session_id')=rejected_session.id
                               AND json_extract(c.payload_json,'$.resume_rejection.role_generation_id')=rejected_generation.id
                               AND json_extract(c.payload_json,'$.resume_rejection.transcript_epoch')=rejected_session.transcript_epoch
                               AND json_extract(c.payload_json,'$.resume_rejection.resume_count')=rejected_session.resume_count
                               AND NOT EXISTS(SELECT 1 FROM resolved_main_rejections resolved WHERE resolved.id=rejection.id)
                               AND (json_type(c.payload_json,'$.qualification_contract') IS NOT NULL
                                 OR json_extract(c.payload_json,'$.admitted_under_hold')=1)
                               AND (json_extract(c.payload_json,'$.session_id')=s.id
                                 OR json_extract(c.payload_json,'$.launch_reservation.session_id')=s.id)
                             LIMIT 2",
                        ))?;
                        let qualifications = statement
                            .query_map(params![task_id, attempt], |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, String>(2)?,
                                ))
                            })?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        drop(statement);
                        if qualifications.len() > 1 {
                            bail!("Continue requires one exact completed Main verification")
                        }
                        if let Some((verification_id, verification_json, current_json)) =
                            qualifications.first()
                        {
                            let verification: serde_json::Value =
                                serde_json::from_str(verification_json)?;
                            let current: serde_json::Value = serde_json::from_str(current_json)?;
                            if verification["qualification_contract"] != "functional-v2"
                                || verification["admitted_under_hold"] != true
                                || verification["actor"] != "manager"
                                || verification["actor_settings"]["settings_revision"]
                                    != current["settings_revision"]
                            {
                                bail!(
                                    "Continue requires the exact held Main qualification authority"
                                )
                            }
                            let publication: Option<(String,String)> = transaction.query_row(
                                "SELECT proof.id,publication.operation_id FROM capabilities proof
                                 JOIN operation_receipts publication ON publication.actor_key='human_control'
                                   AND publication.operation_kind='functional_main_proof' AND publication.result_json=proof.proof_json
                                 JOIN controls c ON c.id=?1 AND c.state='finished'
                                 JOIN sessions s ON s.id=json_extract(c.payload_json,'$.session_id')
                                 WHERE proof.mode='main_checkout' AND proof.status='supported' AND proof.role='manager'
                                   AND proof.provider=s.provider AND proof.executable_version=s.executable_version
                                   AND proof.config_hash=s.capability_key AND proof.config_hash=json_extract(c.payload_json,'$.capability_key')
                                   AND json_extract(proof.proof_json,'$.qualification_contract')='functional-v2'
                                   AND json_extract(proof.proof_json,'$.session_id')=s.id
                                   AND json_extract(proof.proof_json,'$.native_session_id')=s.native_session_id
                                   AND json_extract(proof.proof_json,'$.authorization.task_id')=?2
                                   AND json_extract(proof.proof_json,'$.scope_hash')=json_extract(c.payload_json,'$.scope_hash')
                                   AND json_extract(proof.proof_json,'$.retained_observations.resume_rejection')
                                     =json_extract(c.payload_json,'$.resume_rejection')",
                                params![verification_id,task_id], |row| Ok((row.get(0)?,row.get(1)?)),
                            ).optional()?;
                            let (capability_id, proof_operation_id) = publication.context("Continue requires the published proof for its exact held Main verification")?;
                            let source = crate::store::require_capability_record_contract_in(
                                &transaction,
                                &capability_id,
                                verification["capability_key"]
                                    .as_str()
                                    .context("Main qualification has no capability key")?,
                            )?;
                            crate::providers::require_recorded_profile(
                                &store.compatibility_bundles,
                                &source,
                            )?;
                            main_resume_release = Some(serde_json::json!({
                                "task_id":task_id,"attempt_id":attempt,"settings_revision":current["settings_revision"],
                                "resume_rejection":verification["resume_rejection"],"current":current,
                                "verification":{"control_id":verification_id,"session_id":verification["session_id"],
                                    "role_generation_id":verification["role_generation_id"],"transcript_epoch":verification["transcript_epoch"],
                                    "capability_key":verification["capability_key"],"scope_hash":verification["scope_hash"],"proof_operation_id":proof_operation_id},
                                "expected_task_version":expected_version,"task_version":expected_version+1
                            }));
                        }
                    }
                }
                let (attempt_status, attempt_phase): (String, String) = transaction.query_row(
                    "SELECT status,phase FROM attempts WHERE id=?1",
                    params![attempt],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if action == "continue"
                    && matches!(attempt_phase.as_str(), "awaiting_review" | "review_running")
                    && !single_agent_review_continue_allowed(&transaction, &attempt, None)?
                {
                    bail!("Continue requires a paused, undelivered independent review with current evidence and no other holds")
                }
                if matches!(action.as_str(), "continue" | "run_next" | "retry")
                    && (crate::review::ordinary_code_review_cap_reached(&transaction, &attempt)?
                        || crate::review::unanswered_ordinary_review(&transaction, &attempt)?
                            .is_some())
                {
                    bail!("this review needs its specific recovery action or has reached its review allowance; Continue and Retry cannot resolve it")
                }
                let unfinished_rework: Option<(String, bool)> = transaction
                    .query_row(
                        "SELECT state,COALESCE(json_extract(result_json,'$.cancellation_pending'),0)
                         FROM rework_intents WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
                        params![attempt],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let manager_control_active: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
                     AND kind IN ('manager_stop','manager_change')
                     AND state NOT IN ('finished','cancelled','superseded','rejected'))",
                    params![attempt],
                    |row| row.get(0),
                )?;
                let initial_single_agent_start = action == "continue"
                    && prepared_single_agent_continue_allowed(&transaction, task_id, &attempt)?;
                if let Some((rework_state, cancellation_pending)) = &unfinished_rework {
                    if *cancellation_pending {
                        bail!("pending rework cancellation accepts only the recovery cancellation decision")
                    }
                    let allowed = ordinary_control_allowed(
                        &lifecycle,
                        &attention,
                        Some(&attempt_status),
                        Some(&attempt_phase),
                        Some((rework_state, *cancellation_pending)),
                        manager_control_active,
                        action,
                    );
                    if !allowed {
                        if matches!(
                            action.as_str(),
                            "continue_manager"
                                | "stop_manager"
                                | "change_manager_safe_boundary"
                                | "change_manager_interrupt"
                        ) {
                            bail!("unfinished rework fences manager-only stop and change controls until its exact materialization state is resolved")
                        }
                        bail!("unfinished rework accepts only pause, continue, or cancel controls appropriate to its materialization state")
                    }
                }
                if matches!(
                    action.as_str(),
                    "continue" | "run_next" | "pause_after_role" | "pause_now" | "retry" | "cancel"
                ) && !(action == "continue" && attention == "resume_failed")
                    && !initial_single_agent_start
                    && !task_pause_control_allowed(&transaction, &attempt, action)?
                    && !ordinary_control_allowed(
                        &lifecycle,
                        &attention,
                        Some(&attempt_status),
                        Some(&attempt_phase),
                        unfinished_rework
                            .as_ref()
                            .map(|(state, pending)| (state.as_str(), *pending)),
                        manager_control_active,
                        action,
                    )
                    && !(action == "continue"
                        && restart_hold_continue_allowed(
                            &transaction,
                            task_id,
                            &attempt,
                            &lifecycle,
                            &attention,
                            &attempt_status,
                            &attempt_phase,
                            unfinished_rework
                                .as_ref()
                                .map(|(state, pending)| (state.as_str(), *pending)),
                            manager_control_active,
                        )?)
                {
                    bail!("workflow control is not available in the current task and attempt state")
                }
                if matches!(attempt_status.as_str(), "done" | "cancelled" | "failed")
                    && action != "retry"
                {
                    bail!("terminal attempts accept only an explicit retry that creates fresh lineage")
                }
                if action == "retry" {
                    if let Some(held) =
                        crate::store::provider_failure_hold_in_attempt(&transaction, &attempt)?
                    {
                        return Err(anyhow::Error::from(held).context(
                            "retry waits for the provider failure hold to end because it would replace the held work",
                        ));
                    }
                }
                if action == "continue"
                    && !workspace_automatic_dispatch_allowed(&transaction, &attempt)?
                {
                    record_workspace_dispatch_intent(
                        &transaction,
                        &attempt,
                        WorkspaceDispatchIntent::Automatic,
                        operation_id,
                        &now,
                    )?;
                }
                if action == "stop_manager" {
                    if lifecycle == "awaiting_review" {
                        bail!("You cannot stop the manager while the task awaits your review. Final evidence is preserved.")
                    }
                    let session: String = transaction.query_row(
                        "SELECT s.id FROM role_settings rs JOIN role_generations rg
                         ON rg.id=rs.effective_generation_id JOIN sessions s ON s.role_generation_id=rg.id
                         WHERE rs.task_id=?1 AND rs.role='manager' AND rg.attempt_id=?2
                           AND s.status IN ('launch_reserved','running')
                         ORDER BY s.created_at DESC,s.rowid DESC LIMIT 1",
                        params![task_id, attempt],
                        |row| row.get(0),
                    ).optional()?.ok_or_else(|| anyhow!("Stop manager requires the current manager to have an owned live or reserved session"))?;
                    let other_hold: bool = transaction.query_row(
                        &format!("SELECT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?1
                         AND c.state NOT IN ('finished','cancelled','superseded','rejected')
                         AND NOT ({SETTLED_FAILED_MAIN_VERIFICATION_SQL})
                         AND NOT (c.kind IN ('manager_stop','manager_change') AND c.state='failed'))"),
                        params![attempt],
                        |row| row.get(0),
                    )?;
                    if other_hold {
                        bail!("manager stop does not clear another active workflow hold")
                    }
                    transaction.execute(
                        "UPDATE controls SET state='superseded',updated_at=?1 WHERE attempt_id=?2
                         AND kind IN ('manager_stop','manager_change') AND state='failed'",
                        params![now, attempt],
                    )?;
                    transaction.execute(
                        "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                         VALUES(?1,?2,'manager_stop','held',?3,?4,?5,?5,?6)",
                        params![
                            uuid::Uuid::new_v4().to_string(),
                            attempt,
                            expected_version,
                            serde_json::json!({
                                "manager_session_id":session,
                                "signal_state":"pending",
                                "quiescent":false,
                                "next_action":"Signal only the manager, then wait for a verified process-group exit."
                            }).to_string(),
                            now,
                            operation_id
                        ],
                    )?;
                    bump_task(&transaction, task_id, *expected_version, &now)?;
                    result(
                        operation_id,
                        "task",
                        task_id.clone(),
                        Some(expected_version + 1),
                        "manager_stop_held",
                    )
                } else if matches!(
                    action.as_str(),
                    "change_manager_safe_boundary" | "change_manager_interrupt"
                ) {
                    if lifecycle == "awaiting_review" {
                        bail!("While the task awaits your review, manager settings apply only to future revisions. Saving them does not dispatch, resume, replace, or rerun final review.")
                    }
                    let settings_revision = requested_manager_revision(payload)?;
                    let current_manager = require_manager_replacement_authority(
                        &transaction,
                        runtime,
                        task_id,
                        &attempt,
                        settings_revision,
                    )?;
                    let failed_signal_recovery: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM switch_intents
                         WHERE old_generation_id=?1 AND role='manager'
                           AND state='recovery_required')",
                        params![current_manager],
                        |row| row.get(0),
                    )?;
                    if failed_signal_recovery
                        && action != "change_manager_interrupt"
                        && !manager_stop_is_quiescent(&transaction, &attempt)?
                    {
                        bail!("the prior manager-only signal delivery failed; a fresh recovery requires the explicit Change manager interrupt action after the exact version check")
                    }
                    let source_stop: Option<String> = transaction.query_row(
                        "SELECT id FROM controls WHERE attempt_id=?1 AND kind='manager_stop' AND state='held'
                         ORDER BY created_at DESC LIMIT 1",
                        params![attempt],
                        |row| row.get(0),
                    ).optional()?;
                    if source_stop.is_some() && !manager_stop_is_quiescent(&transaction, &attempt)?
                    {
                        bail!("change manager waits for the stopped manager's verified process-group exit")
                    }
                    let conflicting_hold: bool = transaction.query_row(
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?1
                         AND c.state NOT IN ('finished','cancelled','superseded','rejected')
                         AND NOT ({SETTLED_FAILED_MAIN_VERIFICATION_SQL})
                         AND NOT ((c.kind='manager_stop' AND c.state='held')
                           OR (c.kind IN ('manager_stop','manager_change') AND c.state='failed')))"
                        ),
                        params![attempt],
                        |row| row.get(0),
                    )?;
                    if conflicting_hold {
                        bail!("manager change does not clear another active workflow hold")
                    }
                    transaction.execute(
                        "UPDATE controls SET state='superseded',updated_at=?1 WHERE attempt_id=?2
                         AND kind IN ('manager_stop','manager_change') AND state='failed'",
                        params![now, attempt],
                    )?;
                    let mode = if action == "change_manager_interrupt" {
                        "interrupt"
                    } else {
                        "safe_boundary"
                    };
                    transaction.execute(
                        "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                         VALUES(?1,?2,'manager_change',?3,?4,?5,?6,?6,?7)",
                        params![
                            uuid::Uuid::new_v4().to_string(),
                            attempt,
                            if mode == "interrupt" { "switch_requested" } else { "waiting_safe_boundary" },
                            expected_version,
                            serde_json::json!({
                                "mode":mode,
                                "old_generation_id":current_manager,
                                "settings_revision":settings_revision,
                                "switch_operation_id":uuid::Uuid::new_v4().to_string(),
                                "expected_task_version":expected_version + 1,
                                "source_manager_stop_control_id":source_stop.clone(),
                                "next_action":if mode == "interrupt" {
                                    "Revoke old manager authority, interrupt only that manager, and wait for verified quiescence."
                                } else {
                                    "Wait for the current manager's verified native idle boundary, or a verified process-group exit, before authority transfer."
                                }
                            }).to_string(),
                            now,
                            operation_id
                        ],
                    )?;
                    if let Some(stop_id) = source_stop {
                        transaction.execute(
                            "UPDATE controls SET state='superseded',updated_at=?1 WHERE id=?2 AND kind='manager_stop' AND state='held'",
                            params![now, stop_id],
                        )?;
                    }
                    bump_task(&transaction, task_id, *expected_version, &now)?;
                    result(
                        operation_id,
                        "task",
                        task_id.clone(),
                        Some(expected_version + 1),
                        if mode == "interrupt" {
                            "manager_change_interrupt_requested"
                        } else {
                            "manager_change_waiting_safe_boundary"
                        },
                    )
                } else if action == "continue_manager" {
                    if lifecycle == "awaiting_review" {
                        bail!("The manager retains authority while the task awaits your review. Your decision is still required.")
                    }
                    let stop_id: String = transaction.query_row(
                        "SELECT id FROM controls WHERE attempt_id=?1 AND kind='manager_stop' AND state='held'
                         ORDER BY created_at DESC LIMIT 1",
                        params![attempt],
                        |row| row.get(0),
                    ).optional()?.ok_or_else(|| anyhow!("continue manager requires this task's durable manager stop hold"))?;
                    let other_hold: bool = transaction.query_row(
                        &format!("SELECT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?1 AND c.id!=?2
                         AND c.state NOT IN ('finished','cancelled','superseded','rejected')
                         AND NOT ({SETTLED_FAILED_MAIN_VERIFICATION_SQL}))"),
                        params![attempt, stop_id],
                        |row| row.get(0),
                    )?;
                    if other_hold {
                        bail!("continue manager does not clear another active workflow hold")
                    }
                    transaction.execute(
                        "UPDATE controls SET state='cancelled',updated_at=?1 WHERE id=?2 AND kind='manager_stop' AND state='held'",
                        params![now, stop_id],
                    )?;
                    bump_task(&transaction, task_id, *expected_version, &now)?;
                    result(
                        operation_id,
                        "task",
                        task_id.clone(),
                        Some(expected_version + 1),
                        "manager_stop_released",
                    )
                } else if initial_single_agent_start {
                    let control_id = uuid::Uuid::new_v4().to_string();
                    transaction.execute(
                        "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                         VALUES(?1,?2,'continue','finished',?3,?4,?5,?5,?6)",
                        params![control_id, attempt, expected_version, serde_json::to_string(payload)?, now, operation_id],
                    )?;
                    transaction.execute(
                        "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2 AND status='held'",
                        params![now, attempt],
                    )?;
                    transaction.execute(
                        "UPDATE tasks SET attention='none',version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
                        params![now, task_id, expected_version],
                    )?;
                    transaction.execute(
                        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                         VALUES(?1,?2,'human','control.applied','control',?3,?4,?5)",
                        params![uuid::Uuid::new_v4().to_string(), operation_id, control_id,
                            serde_json::json!({"attention":"none","attempt_status":"running","initial_single_agent_start":true}).to_string(), now],
                    )?;
                    result(
                        operation_id,
                        "task",
                        task_id.clone(),
                        Some(expected_version + 1),
                        "continued",
                    )
                } else if let Some(mut release) = main_resume_release {
                    let control_id = uuid::Uuid::new_v4().to_string();
                    release["release_control_id"] = control_id.clone().into();
                    release["release_operation_id"] = operation_id.into();
                    release["attempt_phase"] = attempt_phase.into();
                    release["attempt_status"] = attempt_status.into();
                    let release_json = serde_json::to_string(&release)?;
                    transaction.execute("INSERT INTO controls(id,attempt_id,role_generation_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                        VALUES(?1,?2,?3,'continue','finished',?4,?5,?6,?6,?7)",
                        params![control_id,attempt,release["current"]["role_generation_id"].as_str(),expected_version,release_json,now,operation_id])?;
                    if transaction.execute(
                        "UPDATE tasks SET attention='none',version=version+1,updated_at=?1
                        WHERE id=?2 AND version=?3 AND attention='resume_failed'",
                        params![now, task_id, expected_version],
                    )? != 1
                    {
                        bail!("task changed while releasing its qualified Main resume failure")
                    }
                    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,old_version,new_version,detail_json,created_at)
                        VALUES(?1,?2,'service','session.resume.main_verification_released','session',?3,?4,?5,?6,?7)",
                        params![uuid::Uuid::new_v4().to_string(),operation_id,release["resume_rejection"]["session_id"].as_str(),expected_version,expected_version+1,release_json,now])?;
                    let mut completed = result(
                        operation_id,
                        "task",
                        task_id.clone(),
                        Some(expected_version + 1),
                        "main_resume_failure_released",
                    );
                    completed.detail = release;
                    completed
                } else {
                    transaction.execute("INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id) VALUES(?1,?2,?3,'requested',?4,?5,?6,?6,?7)",
                    params![uuid::Uuid::new_v4().to_string(), attempt, action, expected_version, serde_json::to_string(payload)?, now,operation_id])?;
                    let attention = match action.as_str() {
                        "pause_now" => "pause_requested",
                        "cancel" => "pause_requested",
                        "continue" if attention == "restart_parked" => "restart_parked",
                        _ => "none",
                    };
                    transaction.execute("UPDATE tasks SET attention=?1,version=version+1,updated_at=?2 WHERE id=?3 AND version=?4", params![attention, now, task_id, expected_version])?;
                    result(
                        operation_id,
                        "task",
                        task_id.clone(),
                        Some(expected_version + 1),
                        "control_requested",
                    )
                }
            }
        }
        HumanCommand::RequestPlanChanges {
            project_id,
            task_id,
            attempt_id,
            expected_version,
            plan_hash,
            feedback,
            authorize_extra_review,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            if feedback.trim().is_empty() || feedback.len() > 4096 || feedback.contains('\0') {
                bail!("Describe the changes in 1 to 4096 bytes of text")
            }
            let needs_extra = crate::trip::plan_revision_extension(
                &transaction,
                project_id,
                task_id,
                attempt_id,
                plan_hash,
            )?
            .ok_or_else(|| anyhow!("This plan is no longer available for changes. Refresh the task and check the review budget."))?;
            crate::trip::require_attempt_ready(&transaction, attempt_id, None)?;
            if needs_extra != *authorize_extra_review {
                bail!("Refresh the task and confirm the required review allowance")
            }
            if needs_extra {
                progression::extend_review_budget(
                    &transaction,
                    task_id,
                    attempt_id,
                    *expected_version,
                    "plan",
                    1,
                )?;
            }
            let detail = serde_json::json!({
                "project_id":project_id, "attempt_id":attempt_id, "plan_hash":plan_hash,
                "feedback":feedback, "authorize_extra_review":authorize_extra_review,
            });
            crate::store::queue_plan_revision(
                &transaction,
                attempt_id,
                &crate::trip::plan_revision_notice(&detail),
                &now,
            )?;
            transaction.execute(
                "UPDATE controls SET state='superseded',updated_at=?1
                 WHERE attempt_id=?2 AND kind='transition_proposal' AND state='proposed'",
                params![now, attempt_id],
            )?;
            transaction.execute(
                "UPDATE attempts SET phase='planning',plan_hash=NULL,structured_plan_id=NULL,updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            bump_task(&transaction, task_id, *expected_version, &now)?;
            let mut applied = result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "plan_changes_requested",
            );
            applied.detail = detail;
            applied
        }
        HumanCommand::ApprovePlan {
            task_id,
            attempt_id,
            expected_version,
            plan_hash,
            ..
        } => approve_plan_in(
            &transaction,
            operation_id,
            task_id,
            attempt_id,
            *expected_version,
            plan_hash,
            &now,
        )?,
        HumanCommand::ReviewVerdict {
            task_id,
            attempt_id,
            expected_version,
            review_kind,
            candidate_hash,
            verdict,
            feedback,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            crate::trip::require_attempt_ready(&transaction, attempt_id, None)?;
            if !["plan", "code", "final"].contains(&review_kind.as_str())
                || !["approved", "request_changes", "needs_rework"].contains(&verdict.as_str())
            {
                bail!("invalid review kind or verdict")
            }
            if verdict != "approved" && feedback.trim().is_empty() {
                bail!("review feedback is required")
            }
            let expected_hash: Option<String> = transaction.query_row("SELECT CASE WHEN ?1='plan' THEN plan_hash ELSE candidate_hash END FROM attempts WHERE id=?2 AND task_id=?3",
                params![review_kind, attempt_id, task_id], |row| row.get(0))?;
            if expected_hash.as_deref() != Some(candidate_hash) {
                bail!("review candidate drifted or hash is stale")
            }
            let expected_role = match review_kind.as_str() {
                "plan" => "plan_reviewer",
                "code" => "code_reviewer",
                "final" => "final_verifier",
                _ => unreachable!(),
            };
            let (request_id, generation, session): (String, String, String) = transaction.query_row(
                "SELECT r.id,r.role_generation_id,r.session_id FROM review_requests r JOIN role_settings rs ON rs.effective_generation_id=r.role_generation_id AND rs.role=?4 WHERE r.attempt_id=?1 AND r.review_kind=?2 AND r.candidate_hash=?3 AND r.delivery_state='delivered'",
                params![attempt_id,review_kind,candidate_hash,expected_role],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
            ).optional()?.ok_or_else(||anyhow!("current delivered review request is missing"))?;
            let result_id: String = transaction.query_row(
                "SELECT rr.id FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id
                 JOIN sessions s ON s.id=rr.session_id AND s.role_generation_id=rg.id
                 WHERE rg.id=?1 AND rg.attempt_id=?2 AND rg.role=?3 AND rr.session_id=?4
                   AND rr.outcome=?5 AND json_extract(rr.metadata_json,'$.candidate_hash')=?6
                   AND json_extract(rr.metadata_json,'$.review_kind')=?7 AND rr.consumed_at IS NULL
                   AND json_extract(rr.metadata_json,'$.review_request_id')=?8
                 ORDER BY rr.created_at LIMIT 1",
                params![generation,attempt_id,expected_role,session,verdict,candidate_hash,review_kind,request_id],
                |row| row.get(0),
            ).optional()?.ok_or_else(||anyhow!("review transition requires the current request's authenticated structured role result"))?;
            // Same rule as the coordinator: in the final repair round only the
            // receipt's dedicated recheck result can be applied.
            if review_kind == "code" {
                if let crate::review::RecheckBinding::Held(reason) =
                    crate::review::final_repair_code_review_binding(
                        &transaction,
                        Some(&store.compatibility_bundles),
                        attempt_id,
                        Some((request_id.as_str(), true)),
                    )?
                {
                    bail!("final-repair recheck held: {reason}")
                }
            }
            let repair_held = progression::prepare_correction(
                &transaction,
                &store.compatibility_bundles,
                attempt_id,
                review_kind,
                verdict,
                &request_id,
                &result_id,
                &now,
            )?;
            if repair_held {
                transaction.execute(
                    "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                     VALUES(?1,?2,'service','review.result.applied','review_request',?3,?4,?5)",
                    params![uuid::Uuid::new_v4().to_string(), operation_id, request_id,
                        serde_json::json!({"kind":review_kind,"verdict":verdict,"repair_held":true}).to_string(), now],
                )?;
            }
            let recheck = review_kind == "code"
                && crate::review::settle_final_repair_recheck(
                    &transaction,
                    &request_id,
                    verdict,
                    &now,
                )?;
            if transaction.execute("UPDATE review_requests SET delivery_state='finished',verdict=?1,feedback=?2,updated_at=?3 WHERE id=?4 AND delivery_state='delivered'",
                params![verdict,feedback,now,request_id])? != 1 {
                bail!("current delivered review request changed before its verdict was applied")
            }
            apply_review_transition(
                &transaction,
                attempt_id,
                review_kind,
                verdict,
                recheck || repair_held,
                &now,
            )?;
            if review_kind == "plan" && verdict == "approved" {
                transaction.execute(
                    "UPDATE trip_structured_plans SET review_request_id=?1,reviewed_at=?2
                     WHERE attempt_id=?3 AND plan_hash=?4 AND reviewed_at IS NULL",
                    params![request_id, now, attempt_id, candidate_hash],
                )?;
            }
            if review_kind == "plan" && verdict != "approved" && !repair_held {
                crate::store::record_plan_rejection(
                    &transaction,
                    attempt_id,
                    &request_id,
                    candidate_hash,
                    verdict,
                    feedback,
                    &now,
                )?;
            }
            if transaction.execute(
                "UPDATE role_results SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL",
                params![now, result_id],
            )? != 1
            {
                bail!("current review result changed before its verdict was applied")
            }
            if transaction.execute(
                "UPDATE tasks SET version=version+1,
                 attention=CASE
                   WHEN NOT ?1 THEN attention
                   WHEN attention IN ('paused','pause_requested','needs_recovery') THEN attention
                   ELSE 'needs_input'
                 END,
                 updated_at=?2 WHERE id=?3 AND version=?4",
                params![
                    verdict == "needs_rework" || repair_held || (recheck && verdict != "approved"),
                    now,
                    task_id,
                    expected_version
                ],
            )? != 1
            {
                bail!("task version is stale")
            }
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                verdict,
            )
        }
        HumanCommand::ExtendReviewBudget {
            task_id,
            attempt_id,
            expected_version,
            review_kind,
            additional,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            progression::extend_review_budget(
                &transaction,
                task_id,
                attempt_id,
                *expected_version,
                review_kind,
                *additional,
            )?;
            bump_task(&transaction, task_id, *expected_version, &now)?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "review_budget_extended",
            )
        }
        HumanCommand::HumanReview {
            task_id,
            attempt_id,
            expected_version,
            decision,
            feedback,
            carry_plan_approval,
            ..
        } => {
            require_task_state(
                &transaction,
                task_id,
                *expected_version,
                &["awaiting_review"],
            )?;
            if attempt_family(&transaction, attempt_id)?
                == crate::domain::WorkflowFamily::SingleAgent
            {
                bail!("A Single agent result is decided with Accept result or Request rework")
            }
            crate::trip::require_attempt_ready(&transaction, attempt_id, None)?;
            let owner = crate::workspace::branch::prepare_acceptance(&transaction, attempt_id)?;
            match decision.as_str() {
                "accept" => {
                    if let Some(checked) = &checked_checkout {
                        checked.recheck(&transaction, attempt_id)?;
                    }
                    let (snapshot,candidate_hash,attempt_status): (Option<String>,Option<String>,String) = transaction.query_row(
                        "SELECT accepted_snapshot_id,candidate_hash,status FROM attempts WHERE id=?1 AND task_id=?2",
                        params![attempt_id, task_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
                    )?;
                    if !matches!(attempt_status.as_str(), "running" | "held") {
                        bail!(
                            "accept requires a live running or held attempt without unresolved blockers"
                        )
                    }
                    let Some(snapshot_id) = snapshot else {
                        bail!("accept requires an immutable accepted snapshot")
                    };
                    let snapshot_matches: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM snapshots WHERE id=?1 AND attempt_id=?2 AND complete=1 AND manifest_hash=?3)",
                        params![snapshot_id,attempt_id,candidate_hash],|row|row.get(0),
                    )?;
                    let final_gate: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1 AND review_kind='final' AND candidate_hash=?2 AND verdict='approved' AND delivery_state='finished')",params![attempt_id,candidate_hash],|row|row.get(0))?;
                    let checks_ok: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
                           WHERE s.attempt_id=?1 AND s.revision=a.selected_checks_revision AND s.required=1)
                         AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1 AND candidate_hash=?2 AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
                         AND NOT EXISTS(SELECT 1 FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
                           WHERE s.attempt_id=?1 AND s.revision=a.selected_checks_revision AND s.required=1
                             AND NOT EXISTS(SELECT 1 FROM check_runs cr WHERE cr.attempt_id=?1 AND cr.candidate_hash=?2
                               AND cr.check_id=s.check_id AND cr.selected_check_revision=s.revision AND cr.status='finished'
                               AND cr.exit_code=0 AND cr.freshness_state='current'))",
                        params![attempt_id,candidate_hash],|row|row.get(0),
                    )?;
                    let conformance_ok:bool=transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN trip_conformance_receipts c
                           ON c.attempt_id=a.id AND c.revision=a.manager_conformance_revision
                           AND c.candidate_hash=a.candidate_hash WHERE a.id=?1)
                         AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=?1 AND required=1 AND state!='yielded')",
                        params![attempt_id],|row|row.get(0)
                    )?;
                    let handoff: bool = transaction.query_row(
                        "SELECT phase='awaiting_human_review' FROM attempts WHERE id=?1",
                        params![attempt_id],
                        |row| row.get(0),
                    )?;
                    if transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM trip_progression_decisions
                        WHERE attempt_id=?1 AND action='waive')",
                        [attempt_id],
                        |r| r.get::<_, bool>(0),
                    )? {
                        bail!("Review the recorded exceptions and use Accept with exceptions.")
                    }
                    if !(snapshot_matches && final_gate && checks_ok && conformance_ok && handoff) {
                        bail!("accept requires the exact immutable snapshot, final review, selected-check matrix, current manager conformance, yielded lanes, and manager handoff evidence")
                    }
                    transaction.execute("UPDATE tasks SET lifecycle='done',attention='none',version=version+1,updated_at=?1 WHERE id=?2", params![now, task_id])?;
                    transaction.execute(
                        "UPDATE attempts SET status='done',human_acceptance_at=?1,updated_at=?1 WHERE id=?2",
                        params![now, attempt_id],
                    )?;
                    record_accepted_lesson(&transaction, prepared_lesson, LessonDecision::Trip)?;
                    transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL",params![now,attempt_id])?;
                    transaction.execute("UPDATE role_generations SET status='stopping',updated_at=?1 WHERE attempt_id=?2 AND status IN ('launch_reserved','running')",params![now,attempt_id])?;
                    crate::workspace::branch::accept(&transaction, attempt_id, &now, owner)?;
                    result(
                        operation_id,
                        "task",
                        task_id.clone(),
                        Some(expected_version + 1),
                        "accepted",
                    )
                }
                "request_changes" => {
                    if feedback.trim().is_empty() {
                        bail!("request changes feedback cannot be blank")
                    }
                    let (base, config, plan_hash, plan_approved,snapshot,scope_hash,configuration_hash): (String,i64,Option<String>,Option<String>,Option<String>,String,String) = transaction.query_row(
                        "SELECT base_revision,configuration_revision,plan_hash,plan_approved_at,accepted_snapshot_id,scope_hash,configuration_hash FROM attempts WHERE id=?1 AND task_id=?2",
                        params![attempt_id, task_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?)))?;
                    let snapshot = snapshot.ok_or_else(|| {
                        anyhow!("rework requires the exact reviewed accepted snapshot")
                    })?;
                    if let Some(held) =
                        crate::store::provider_failure_hold_in_attempt(&transaction, attempt_id)?
                    {
                        return Err(anyhow::Error::from(held).context(
                            "rework waits for the provider failure hold to end because it would replace the held work",
                        ));
                    }
                    let scope = current_lineage_scope(&transaction, task_id, &base, config)?;
                    let carry = *carry_plan_approval
                        && plan_hash.is_some()
                        && plan_approved.is_some()
                        && scope_hash == scope.scope_hash
                        && configuration_hash == scope.configuration_hash;
                    if *carry_plan_approval && !carry {
                        bail!("plan approval cannot carry because task scope or role configuration changed")
                    }
                    let lineage = stage_rework_lineage(
                        &transaction,
                        &LineageChild {
                            task_id,
                            parent_attempt_id: attempt_id,
                            operation_id,
                            phase: if carry { "implementation" } else { "planning" },
                            base_revision: &base,
                            scope: &scope,
                            carried_plan_hash: if carry { plan_hash.as_deref() } else { None },
                            carry_plan_approval: carry,
                            accepted_snapshot_id: Some(&snapshot),
                            source_snapshot_id: &snapshot,
                            feedback,
                            continuation_kind: "trip_rework",
                            result_binding: &snapshot,
                            review_binding: None,
                        },
                        &now,
                    )?;
                    result(
                        operation_id,
                        "attempt",
                        lineage
                            .as_ref()
                            .map(|(child, _)| child.clone())
                            .unwrap_or_else(|| attempt_id.clone()),
                        Some(if lineage.is_some() {
                            expected_version + 1
                        } else {
                            *expected_version
                        }),
                        if lineage.is_some() {
                            "rework_created"
                        } else {
                            "knowledge_hold"
                        },
                    )
                }
                _ => bail!("review decision must be accept or request_changes"),
            }
        }
        HumanCommand::ReplanMissingChecks {
            task_id,
            attempt_id,
            expected_version,
            candidate_hash,
            reason,
            ..
        }
        | HumanCommand::ReplanAfterTerminalReview {
            task_id,
            attempt_id,
            expected_version,
            candidate_hash,
            reason,
            ..
        } => {
            let binding;
            let (review_request_id, role_result_id, snapshot_id) = match command {
                HumanCommand::ReplanAfterTerminalReview {
                    review_request_id,
                    role_result_id,
                    snapshot_id,
                    ..
                } => (review_request_id, role_result_id, snapshot_id),
                _ => {
                    binding = missing_checks_source(&transaction, attempt_id, candidate_hash)?
                        .context("The task is no longer held at Checks on this reviewed candidate. Refresh the task.")?;
                    (&binding.0, &binding.1, &binding.2)
                }
            };
            let (child, detail) = stage_terminal_replan(
                &transaction,
                runtime,
                operation_id,
                &TerminalReplan {
                    task_id,
                    attempt_id,
                    expected_version: *expected_version,
                    missing_required_checks: matches!(
                        command,
                        HumanCommand::ReplanMissingChecks { .. }
                    ),
                    review_request_id,
                    role_result_id,
                    candidate_hash,
                    snapshot_id,
                    reason,
                },
                &now,
            )?;
            // Deliberately not `rework_created`: materialization waits for the
            // coordinator to prove the parent quiescent.
            let mut staged = result(
                operation_id,
                "attempt",
                child.clone().unwrap_or_else(|| attempt_id.clone()),
                Some(if child.is_some() {
                    expected_version + 1
                } else {
                    *expected_version
                }),
                if child.is_some() {
                    "replan_created_pending_quiescence"
                } else {
                    "knowledge_hold"
                },
            );
            staged.detail = detail;
            staged
        }
        HumanCommand::Guidance {
            task_id,
            role_generation_id,
            expected_version,
            body,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            if body.trim().is_empty() {
                bail!("guidance cannot be blank")
            }
            let attempt: String = transaction.query_row("SELECT rg.attempt_id FROM role_generations rg JOIN attempts a ON a.id=rg.attempt_id WHERE rg.id=?1 AND a.task_id=?2 AND rg.role='manager' AND rg.status='running'", params![role_generation_id,task_id], |row| row.get(0))
                .optional()?.ok_or_else(||anyhow!("guidance targets only the current running manager generation"))?;
            let manager_session: Option<(String, String, Option<String>)> = transaction
                .query_row(
                    "SELECT id,provider,capability_identity_json FROM sessions
                     WHERE role_generation_id=?1 AND status='running' ORDER BY created_at DESC LIMIT 1",
                    params![role_generation_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((session, provider, capability_identity)) = manager_session {
                if crate::store::interactive_codex_manager(&transaction, &session)? {
                    bail!("Open Watch to type directly to this Manager.")
                }
                crate::roles::guidance_submission(&provider, capability_identity.as_deref(), body)?;
            }
            transaction.execute("INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at) VALUES(?1,?2,?3,?4,'queued','awaiting_supported_idle_boundary',?5)",
                params![uuid::Uuid::new_v4().to_string(), attempt, role_generation_id, body, now])?;
            bump_task(&transaction, task_id, *expected_version, &now)?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "guidance_queued",
            )
        }
        HumanCommand::ApplyTransition {
            task_id,
            proposal_id,
            expected_version,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            let (attempt,target,payload,manager_safe): (String,String,String,bool) = transaction.query_row(
                "SELECT c.attempt_id,json_extract(c.payload_json,'$.phase'),c.payload_json,
                   EXISTS(SELECT 1 FROM sessions s WHERE s.role_generation_id=c.role_generation_id AND (s.status='exited' OR (s.status='running' AND s.readiness_state='idle_candidate')))
                 FROM controls c JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
                 JOIN role_generations rg ON rg.id=c.role_generation_id
                 JOIN role_settings rs ON rs.effective_generation_id=rg.id AND rs.role='manager'
                 WHERE c.id=?1 AND a.task_id=?2 AND c.kind='transition_proposal' AND c.state='proposed'
                   AND a.status='running'
                   AND c.expected_version=t.version AND json_extract(c.payload_json,'$.expected_task_version')=t.version",
                params![proposal_id,task_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
            ).optional()?.ok_or_else(||anyhow!("transition proposal is stale"))?;
            crate::trip::require_attempt_ready(&transaction, &attempt, None)?;
            if !manager_safe {
                bail!("transition waits for a proven manager turn boundary or process quiescence")
            }
            let evidence: serde_json::Value = serde_json::from_str(&payload)?;
            if evidence
                .get("evidence")
                .and_then(|value| value.as_array())
                .is_none_or(Vec::is_empty)
            {
                bail!("transition proposal has no structured evidence")
            }
            let current: (String, Option<String>, Option<String>) = transaction.query_row(
                "SELECT phase,plan_hash,candidate_hash FROM attempts WHERE id=?1",
                params![attempt],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            if evidence
                .get("source_phase")
                .and_then(|value| value.as_str())
                != Some(&current.0)
                || evidence.get("plan_hash")
                    != Some(
                        &current
                            .1
                            .clone()
                            .map_or(serde_json::Value::Null, serde_json::Value::String),
                    )
                || evidence.get("candidate_hash")
                    != Some(
                        &current
                            .2
                            .clone()
                            .map_or(serde_json::Value::Null, serde_json::Value::String),
                    )
            {
                bail!("transition proposal no longer matches the exact attempt phase and candidate")
            }
            match target.as_str() {
                "plan_review" if current.0 == "planning" && current.1.is_some() => {}
                "code_review" if current.0 == "implementation" && current.2.is_some() => {}
                "final_review" if current.0 == "checks" && current.2.is_some() => {
                    let checks_ok:bool=transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
                           WHERE s.attempt_id=?1 AND s.revision=a.selected_checks_revision AND s.required=1)
                         AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1 AND candidate_hash=?2 AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
                         AND NOT EXISTS(SELECT 1 FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
                           WHERE s.attempt_id=?1 AND s.revision=a.selected_checks_revision AND s.required=1
                             AND NOT EXISTS(SELECT 1 FROM check_runs cr WHERE cr.attempt_id=?1 AND cr.candidate_hash=?2
                               AND cr.check_id=s.check_id AND cr.selected_check_revision=s.revision AND cr.status='finished'
                               AND cr.exit_code=0 AND cr.freshness_state='current'))
                         AND EXISTS(SELECT 1 FROM attempts a JOIN trip_conformance_receipts c ON c.attempt_id=a.id
                           AND c.revision=a.manager_conformance_revision AND c.candidate_hash=a.candidate_hash WHERE a.id=?1)
                         AND EXISTS(SELECT 1 FROM trip_explorer_decisions d WHERE d.attempt_id=?1 AND d.stage='final'
                           AND d.candidate_hash=?2 AND (d.activated=0 OR d.outcome_json IS NOT NULL))
                         AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=?1 AND required=1 AND state!='yielded')",
                        params![attempt,current.2],|row|row.get(0))?;
                    if !checks_ok {
                        bail!("final review requires successful checks for the exact candidate")
                    }
                }
                "human_review" if current.0 == "manager_handoff" && current.2.is_some() => {
                    let ready:bool=transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1 AND review_kind='final' AND candidate_hash=?2 AND verdict='approved' AND delivery_state='finished')
                         AND EXISTS(SELECT 1 FROM snapshots s JOIN attempts a ON a.accepted_snapshot_id=s.id WHERE a.id=?1 AND s.manifest_hash=?2 AND s.complete=1)",
                        params![attempt,current.2],|row|row.get(0))?;
                    if !ready {
                        bail!("Your review requires final approval and the exact accepted snapshot")
                    }
                }
                "implementation" => {
                    bail!("Implementation begins only after you approve the plan")
                }
                "checks" => bail!("checks begin only through an authenticated code-review verdict"),
                _ => bail!("transition is not valid from the current attempt phase"),
            }
            let persisted_phase = if target == "human_review" {
                "awaiting_human_review"
            } else {
                target.as_str()
            };
            transaction.execute(
                "UPDATE attempts SET phase=?1,updated_at=?2 WHERE id=?3",
                params![persisted_phase, now, attempt],
            )?;
            transaction.execute("UPDATE controls SET state='finished',updated_at=?1 WHERE id=?2 AND state='proposed'",params![now,proposal_id])?;
            if target == "human_review" {
                transaction.execute("UPDATE tasks SET lifecycle='awaiting_review',attention='needs_human_review' WHERE id=?1",params![task_id])?;
                crate::scheduler::run_controls::settle_places(&transaction)?;
            }
            bump_task(&transaction, task_id, *expected_version, &now)?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                &format!("transitioned_{target}"),
            )
        }
        HumanCommand::ResolveRecovery {
            task_id,
            attempt_id,
            recovery_id,
            session_id,
            expected_version,
            decision,
            evidence,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            validate_recovery_identity(
                &transaction,
                recovery_id,
                task_id,
                attempt_id,
                session_id.as_deref(),
            )?;
            if evidence.trim().is_empty() || evidence.len() > 64 * 1024 {
                bail!("bounded recovery evidence is required")
            }
            // Releasing a failed step changes no attempt status, so it does not
            // need the attempt to be in a recovery status.
            let belongs:bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND task_id=?2 AND (status IN ('needs_recovery','running') OR ?3))",params![attempt_id,task_id,decision == "retry_failed_step"],|row|row.get(0))?;
            if !belongs {
                bail!("attempt is not awaiting recovery")
            }
            let ending = end::blocks_attempt(&transaction, attempt_id)?;
            if ending && decision != "confirm_quiescent" {
                bail!("End owns this attempt. Resolve restore recovery, then retry End.")
            }
            let rework = rework_recovery(&transaction, attempt_id)?;
            if rework.as_ref().is_some_and(|(_, pending)| *pending) && decision != "cancel" {
                bail!("a requested rework cancellation must be completed with the cancel recovery decision")
            }
            if rework.is_some() && decision == "confirm_quiescent" {
                bail!("failed rework recovery must retry materialization or cancel the rework lineage")
            }
            match decision.as_str() {
                "retry_failed_step" => release_failed_step(
                    &transaction,
                    operation_id,
                    task_id,
                    attempt_id,
                    recovery_id,
                    *expected_version,
                    evidence,
                    &now,
                )?,
                "confirm_quiescent" => {
                    let verified = recovery_evidence
                        .as_ref()
                        .ok_or_else(|| anyhow!("recorded process verification is required"))?;
                    if ending {
                        end::confirm_restored_subject(&transaction, task_id, attempt_id, recovery_id, &now)?;
                    }
                    if let Some(session) = session_id.as_deref() {
                        let (record,resume_authority):(String,Option<String>)=transaction.query_row(
                            "SELECT recovery.id,
                                    CASE WHEN permit.purpose IN ('setup_discovery','profile_probe','runtime_probe')
                                           AND permit.state='issued'
                                           AND ((permit.purpose='setup_discovery' AND s.validation_cell='trip_setup_discovery')
                                             OR (permit.purpose='profile_probe' AND s.validation_cell='trip_setup_probe')
                                             OR (permit.purpose='runtime_probe' AND s.validation_cell='trip_runtime_probe'))
                                         THEN json_object('recovery_record_id',recovery.id,'session_id',s.id,
                                           'attempt_id',rg.attempt_id,'role_generation_id',rg.id,
                                           'setup_permit_id',permit.id,'setup_operation_id',permit.setup_operation_id,
                                           'transcript_epoch',s.transcript_epoch,'resume_count',s.resume_count,
                                           'validation_cell',s.validation_cell,'purpose',permit.purpose)
                                         ELSE NULL END
                             FROM recovery_records recovery
                             JOIN sessions s ON s.id=recovery.session_id
                             JOIN role_generations rg ON rg.id=s.role_generation_id
                             LEFT JOIN trip_setup_permits permit ON permit.id=s.setup_permit_id
                             WHERE recovery.id=?1 AND recovery.session_id=?2 AND recovery.attempt_id=?3
                               AND recovery.state='attention_required'
                               AND s.status IN ('recovery_required','exited')
                             ",
                            params![recovery_id,session,attempt_id],|row|Ok((row.get(0)?,row.get(1)?))
                        ).optional()?.ok_or_else(||anyhow!("no unresolved recovery record matches the session"))?;
                        let recovery_patch = serde_json::json!({
                            "human_annotation":evidence,
                            "verification":verified,
                            "resolved_resume_authority":resume_authority
                                .and_then(|value|serde_json::from_str::<serde_json::Value>(&value).ok())
                        });
                        transaction.execute("UPDATE recovery_records SET state='resolved_quiescent',detail_json=json_patch(detail_json,?1),resolved_at=?2,updated_at=?2 WHERE id=?3",params![recovery_patch.to_string(),now,record])?;
                        transaction.execute("UPDATE sessions SET status='exited',readiness_state='unknown',
                            exit_json=CASE WHEN ?4 THEN exit_json ELSE ?1 END,updated_at=?2
                            WHERE id=?3 AND status IN ('recovery_required','exited')",
                            params![serde_json::json!({"process_group_quiescent":true,"source":"recorded_process_inventory_reconciled","verification":verified,"human_annotation":evidence}).to_string(),now,session,ending])?;
                        park_resolved_admission(
                            &transaction,
                            session,
                            attempt_id,
                            recovery_id,
                            &now,
                        )?;
                        transaction.execute("UPDATE role_generations SET status='exited',updated_at=?1 WHERE id=(SELECT role_generation_id FROM sessions WHERE id=?2)",params![now,session])?;
                        transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id=(SELECT role_generation_id FROM sessions WHERE id=?2) AND revoked_at IS NULL",params![now,session])?;
                        transaction.execute("UPDATE review_requests SET delivery_state='abandoned',ambiguity_state='human_abandoned_after_verified_quiescence',updated_at=?1 WHERE session_id=?2 AND attempt_id=?3 AND delivery_state='ambiguous'",params![now,session,attempt_id])?;
                    } else {
                        let (record,kind,subject):(String,String,String)=transaction.query_row(
                            "SELECT id,COALESCE(json_extract(detail_json,'$.kind'),'check'),
                                    COALESCE(json_extract(detail_json,'$.check_id'),
                                             json_extract(detail_json,'$.claim_id'),
                                             json_extract(detail_json,'$.freeze_id'))
                             FROM recovery_records
                             WHERE id=?1 AND session_id IS NULL AND attempt_id=?2 AND state='attention_required'
                               AND (json_extract(detail_json,'$.check_id') IS NOT NULL
                                 OR json_extract(detail_json,'$.kind') IN ('database_restore_claim','database_restore_freeze'))
                             ",
                            params![recovery_id,attempt_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))
                        ).optional()?.ok_or_else(||anyhow!("no unresolved check, claim, or freeze recovery record matches the attempt"))?;
                        transaction.execute("UPDATE recovery_records SET state='resolved_quiescent',detail_json=json_patch(detail_json,?1),resolved_at=?2,updated_at=?2 WHERE id=?3",params![serde_json::json!({"human_annotation":evidence,"verification":verified,"reconciled_id":&subject}).to_string(),now,record])?;
                        match kind.as_str() {
                            "database_restore_claim" => {
                                if !ending {
                                    transaction.execute("UPDATE claims SET state='cancelled',updated_at=?1 WHERE id=?2 AND state IN ('reserved','launching','running','unknown','stopping')",params![now,subject])?;
                                }
                            }
                            "database_restore_freeze" => {
                                transaction.execute("UPDATE freeze_intents SET state='abandoned',error='database restore recovery verified quiescence',updated_at=?1 WHERE id=?2 AND state='recovery_required'",params![now,subject])?;
                            }
                            _ => {
                                transaction.execute("UPDATE check_runs SET status='reconciled_interrupted',
                                    finished_at=?1,evidence_json=CASE WHEN ?4 THEN evidence_json ELSE ?2 END
                                    WHERE id=?3 AND status='recovery_required'
                                      AND (NOT ?4 OR NOT EXISTS(SELECT 1 FROM recovery_records pending
                                        WHERE pending.state='attention_required' AND pending.attempt_id=check_runs.attempt_id
                                          AND json_extract(pending.detail_json,'$.check_id')=check_runs.id))",
                                    params![now,serde_json::json!({"verification":verified,"human_annotation":evidence}).to_string(),subject,ending])?;
                            }
                        }
                    }
                    let restore_hold_active: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')",
                        [],
                        |row| row.get(0),
                    )?;
                    if restore_hold_active && !ending {
                        transaction.execute("UPDATE claims SET state='cancelled',updated_at=?1 WHERE attempt_id=?2 AND state IN ('reserved','launching','running','unknown','stopping')",params![now,attempt_id])?;
                    }
                    // A coordinator failure holds through its own record, not the attempt status.
                    let remaining:i64=transaction.query_row("SELECT COUNT(*) FROM recovery_records WHERE attempt_id=?1 AND state='attention_required' AND COALESCE(json_extract(detail_json,'$.kind'),'')!='coordinator_failure'",params![attempt_id],|row|row.get(0))?;
                    let return_to_validation_hold: bool = transaction.query_row(
                        "SELECT EXISTS(
                           SELECT 1 FROM sessions s
                           JOIN role_generations rg ON rg.id=s.role_generation_id
                           JOIN attempts a ON a.id=rg.attempt_id
                           JOIN tasks t ON t.id=a.task_id
                           WHERE a.id=?1 AND s.validation_cell IS NOT NULL
                             AND t.lifecycle='validation'
                         )",
                        params![attempt_id],
                        |row| row.get(0),
                    )?;
                    let explicit_restart_hold: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM restart_candidates rc
                           JOIN sessions s ON s.id=rc.session_id
                           LEFT JOIN recovery_records r ON r.id=json_extract(rc.result_json,'$.startup_admission_reconciliation.recovery_id')
                           WHERE rc.attempt_id=?1 AND rc.state NOT IN ('resumed','released_fresh_dispatch','cancelled')
                             AND ((rc.state='parked' AND COALESCE(json_extract(rc.result_json,'$.native_resume_forbidden'),0)=1
                                   AND json_extract(rc.result_json,'$.startup_admission_reconciliation.recovery_id') IS NULL)
                               OR (r.session_id=rc.session_id AND r.attempt_id=rc.attempt_id
                                   AND r.state='resolved_quiescent'
                                   AND json_extract(rc.result_json,'$.startup_admission_reconciliation.role_generation_id')=s.role_generation_id
                                   AND NOT EXISTS(SELECT 1 FROM recovery_records newer WHERE newer.session_id=r.session_id
                                     AND newer.id!=r.id AND (newer.created_at>r.created_at OR
                                       (newer.created_at=r.created_at AND newer.rowid>r.rowid))))))",
                        params![attempt_id],|row|row.get(0)
                    )?;
                    let active_restored_lane: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM restart_candidates rc JOIN sessions s ON s.id=rc.session_id
                         WHERE rc.attempt_id=?1 AND rc.state='resumed' AND s.status='running')",
                        params![attempt_id],|row|row.get(0)
                    )?;
                    let park_restart = explicit_restart_hold
                        && !active_restored_lane
                        && !return_to_validation_hold
                        && !restore_hold_active;
                    if remaining == 0 {
                        transaction.execute(
                            "UPDATE attempts SET status=CASE WHEN ?1 OR ?2 THEN 'held' WHEN ?3 THEN 'restart_parked' ELSE 'running' END,updated_at=?4 WHERE id=?5",
                            params![return_to_validation_hold, restore_hold_active, park_restart, now, attempt_id],
                        )?;
                        if !restore_hold_active {
                            transaction.execute("UPDATE claims SET state='running',updated_at=?1 WHERE attempt_id=?2 AND state='unknown'",params![now,attempt_id])?;
                        }
                    }
                    transaction.execute("UPDATE tasks SET attention=CASE WHEN ?1!=0 OR EXISTS(
                        SELECT 1 FROM recovery_records r JOIN attempts a ON a.id=r.attempt_id
                        WHERE a.task_id=?6 AND r.state='attention_required'
                          AND json_extract(r.detail_json,'$.kind')='database_restore_preparation')
                        THEN 'needs_recovery' WHEN ?2 OR ?3 THEN 'paused' WHEN ?4 THEN 'restart_parked'
                        WHEN EXISTS(SELECT 1 FROM final_repair_rechecks f JOIN attempts a ON a.id=f.attempt_id
                          WHERE a.id=?7 AND a.phase='needs_input' AND f.state='closed'
                            AND f.closed_reason='ambiguous_delivery_resolved') THEN 'needs_input'
                        ELSE 'none' END,version=version+1,updated_at=?5 WHERE id=?6",
                        params![remaining,return_to_validation_hold,restore_hold_active,park_restart,now,task_id,attempt_id])?;
                    if remaining == 0 && !restore_hold_active && !explicit_restart_hold {
                        Store::release_restart_hold_for_fresh_dispatch_in(
                            &transaction,
                            attempt_id,
                            "human_recovery",
                            &now,
                        )?;
                    }
                    result(
                        operation_id,
                        "attempt",
                        attempt_id.clone(),
                        Some(expected_version + 1),
                        if remaining == 0 {
                            "recovery_quiescence_confirmed"
                        } else {
                            "recovery_identity_confirmed_more_pending"
                        },
                    )
                }
                "cancel" => {
                    if let Some((parent, _)) = rework {
                        let verified = recovery_evidence.as_ref().ok_or_else(|| {
                            anyhow!(
                                "rework cancellation requires verified parent and child ownership"
                            )
                        })?;
                        if verified["kind"] != "rework_cancellation" {
                            bail!("rework cancellation verification has the wrong scope")
                        }
                        let verified_attempts =
                            serde_json::from_value::<Vec<String>>(verified["attempt_ids"].clone())?;
                        let verified_ownership =
                            serde_json::from_value::<Vec<String>>(verified["ownership"].clone())?;
                        let (current_ownership, current_attempts) =
                            rework_recovery_ownership(&transaction, attempt_id, &parent)?;
                        if verified_attempts != current_attempts
                            || verified_ownership != current_ownership
                        {
                            bail!("rework cancellation ownership changed during verification")
                        }
                        let preparation: Option<String> = transaction.query_row(
                            "SELECT json_extract(result_json,'$.restore_preparation') FROM rework_intents
                             WHERE new_attempt_id=?1 AND state='recovery_required'", [attempt_id], |row| row.get(0),
                        )?;
                        let preparation = preparation.map(|value| serde_json::from_str::<serde_json::Value>(&value)).transpose()?;
                        if verified["preparation"] != serde_json::to_value(&preparation)? {
                            bail!("restored preparation changed during cancellation verification")
                        }
                        if let Some(preparation) = preparation.as_ref() {
                            let current: bool = transaction.query_row(
                                "SELECT EXISTS(SELECT 1 FROM recovery_records r JOIN recovery_records hold
                                   ON hold.id='database-restore-hold' AND hold.state='attention_required'
                                 WHERE r.attempt_id=?1 AND r.state='attention_required'
                                   AND json_extract(r.detail_json,'$.kind')='database_restore_preparation'
                                   AND json_extract(r.detail_json,'$.preparation')=?2
                                   AND json_extract(r.detail_json,'$.operation_id')=json_extract(hold.detail_json,'$.operation_id'))",
                                params![attempt_id,preparation.to_string()], |row| row.get(0),
                            )?;
                            let occurrence = preparation["occurrence_id"].as_str()
                                .ok_or_else(|| anyhow!("restored preparation has no occurrence"))?;
                            if !current || !crate::recipes::schedule_attempt_member_in(&transaction, occurrence, attempt_id)? {
                                bail!("restored preparation no longer matches the current restore and repair receipt")
                            }
                        }
                        transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT role_generation_id FROM sessions WHERE id IN (SELECT session_id FROM recovery_records WHERE attempt_id IN (?2,?3) AND session_id IS NOT NULL)) AND revoked_at IS NULL",params![now,attempt_id,parent])?;
                        transaction.execute("UPDATE role_generations SET status='exited',updated_at=?1 WHERE id IN (SELECT role_generation_id FROM sessions WHERE id IN (SELECT session_id FROM recovery_records WHERE attempt_id IN (?2,?3) AND session_id IS NOT NULL))",params![now,attempt_id,parent])?;
                        transaction.execute("UPDATE sessions SET status='exited',readiness_state='unknown',exit_json=?1,updated_at=?2 WHERE id IN (SELECT session_id FROM recovery_records WHERE attempt_id IN (?3,?4) AND session_id IS NOT NULL) AND status='recovery_required'",params![serde_json::json!({"process_group_quiescent":true,"source":"rework_recovery_cancel_after_recorded_inventory","verification":verified,"human_evidence":evidence}).to_string(),now,attempt_id,parent])?;
                        transaction.execute("UPDATE review_requests SET delivery_state='abandoned',ambiguity_state='human_abandoned_after_verified_quiescence',updated_at=?1 WHERE session_id IN (SELECT session_id FROM recovery_records WHERE attempt_id IN (?2,?3) AND session_id IS NOT NULL) AND delivery_state='ambiguous'",params![now,attempt_id,parent])?;
                        transaction.execute("UPDATE check_runs SET status='reconciled_cancelled',finished_at=?1 WHERE id IN (SELECT json_extract(detail_json,'$.check_id') FROM recovery_records WHERE attempt_id IN (?2,?3) AND session_id IS NULL)",params![now,attempt_id,parent])?;
                        transaction.execute("UPDATE recovery_records SET state='resolved_cancelled',detail_json=json_patch(detail_json,?1),resolved_at=?2,updated_at=?2 WHERE attempt_id IN (?3,?4) AND state='attention_required'",params![serde_json::json!({"human_evidence":evidence,"verification":verified}).to_string(),now,attempt_id,parent])?;
                        let changed = transaction.execute(
                            "UPDATE rework_intents SET state='cancelled',result_json=json_patch(result_json,?1),updated_at=?2 WHERE new_attempt_id=?3 AND state='recovery_required'",
                            params![serde_json::json!({"cancellation_pending":false,"cancelled_after_verified_quiescence":true,"verification":verified}).to_string(),now,attempt_id],
                        )?;
                        if changed != 1 {
                            bail!("rework recovery changed before cancellation completed")
                        }
                        transaction.execute(
                            "UPDATE workspaces SET state='cancelled',updated_at=?1 WHERE attempt_id IN (?2,?3)",
                            params![now, attempt_id, parent],
                        )?;
                        transaction.execute(
                            "UPDATE attempts SET status='cancelled',updated_at=?1 WHERE id IN (?2,?3)",
                            params![now, attempt_id, parent],
                        )?;
                        transaction.execute(
                            "UPDATE claims SET state='cancelled',updated_at=?1 WHERE attempt_id IN (?2,?3)",
                            params![now, attempt_id, parent],
                        )?;
                        transaction.execute(
                            "UPDATE controls SET state='cancelled',updated_at=?1 WHERE attempt_id IN (?2,?3) AND state IN ('requested','draining','proposed','recovery_required')",
                            params![now, attempt_id, parent],
                        )?;
                    } else {
                        let process_recovery: bool = transaction.query_row(
                            "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required' AND (session_id IS NOT NULL OR json_extract(detail_json,'$.check_id') IS NOT NULL))",
                            params![attempt_id], |row| row.get(0),
                        )?;
                        if process_recovery && recovery_evidence.is_none() {
                            bail!("process recovery cancellation requires verified quiescence")
                        }
                        if process_recovery {
                            let verified = recovery_evidence.as_ref().ok_or_else(|| {
                                anyhow!(
                                    "process recovery cancellation requires verified quiescence"
                                )
                            })?;
                            if verified["kind"] != "attempt_cancellation" {
                                bail!("attempt recovery cancellation verification has the wrong scope")
                            }
                            let verified_attempts = serde_json::from_value::<Vec<String>>(
                                verified["attempt_ids"].clone(),
                            )?;
                            let verified_ownership = serde_json::from_value::<Vec<String>>(
                                verified["ownership"].clone(),
                            )?;
                            let (current_ownership, current_attempts) =
                                rework_recovery_ownership(&transaction, attempt_id, attempt_id)?;
                            if verified_attempts != current_attempts
                                || verified_ownership != current_ownership
                            {
                                bail!("attempt recovery ownership changed during verification")
                            }
                        }
                        let failed_step: bool = transaction.query_row(
                            "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id=?1
                               AND json_extract(detail_json,'$.kind')='coordinator_failure')",
                            params![recovery_id],
                            |row| row.get(0),
                        )?;
                        require_settled_for_exact_cancel(&transaction, attempt_id, failed_step)?;
                        let verified_recovery = recovery_evidence.as_ref();
                        transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL",params![now,attempt_id])?;
                        transaction.execute("UPDATE role_generations SET status='exited',updated_at=?1 WHERE id IN (SELECT role_generation_id FROM sessions WHERE id IN (SELECT session_id FROM recovery_records WHERE attempt_id=?2 AND session_id IS NOT NULL))",params![now,attempt_id])?;
                        transaction.execute("UPDATE sessions SET status='exited',readiness_state='unknown',exit_json=?1,updated_at=?2 WHERE id IN (SELECT session_id FROM recovery_records WHERE attempt_id=?3 AND session_id IS NOT NULL) AND status='recovery_required'",params![serde_json::json!({"process_group_quiescent":true,"source":"attempt_recovery_cancel_after_recorded_inventory","verification":verified_recovery}).to_string(),now,attempt_id])?;
                        transaction.execute("UPDATE check_runs SET status='reconciled_cancelled',finished_at=?1 WHERE id IN (SELECT json_extract(detail_json,'$.check_id') FROM recovery_records WHERE attempt_id=?2 AND session_id IS NULL)",params![now,attempt_id])?;
                        transaction.execute("UPDATE recovery_records SET state='resolved_cancelled',detail_json=json_patch(detail_json,?1),resolved_at=?2,updated_at=?2 WHERE attempt_id=?3 AND state='attention_required'",params![serde_json::json!({"human_evidence":evidence,"verification":verified_recovery}).to_string(),now,attempt_id])?;
                        transaction.execute(
                            "UPDATE attempts SET status='cancelled',updated_at=?1 WHERE id=?2",
                            params![now, attempt_id],
                        )?;
                        transaction.execute(
                            "UPDATE claims SET state='cancelled',updated_at=?1 WHERE attempt_id=?2",
                            params![now, attempt_id],
                        )?;
                        transaction.execute(
                            "UPDATE controls SET state='cancelled',updated_at=?1 WHERE attempt_id=?2 AND state IN ('requested','draining','proposed','recovery_required')",
                            params![now, attempt_id],
                        )?;
                    }
                    transaction.execute("UPDATE tasks SET lifecycle='cancelled',attention='none',version=version+1,updated_at=?1 WHERE id=?2",params![now,task_id])?;
                    result(
                        operation_id,
                        "attempt",
                        attempt_id.clone(),
                        Some(expected_version + 1),
                        "recovery_cancelled",
                    )
                }
                "retry_materialization" => {
                    let changed=transaction.execute("UPDATE rework_intents SET state='reserved',result_json=?1,updated_at=?2 WHERE new_attempt_id=?3 AND state='recovery_required' AND COALESCE(json_extract(result_json,'$.cancellation_pending'),0)=0 AND EXISTS(SELECT 1 FROM tasks WHERE id=?4 AND lifecycle='in_progress' AND attention='needs_recovery')",params![serde_json::json!({"human_evidence":evidence}).to_string(),now,attempt_id,task_id])?;
                    if changed != 1 {
                        bail!("attempt has no failed rework materialization")
                    }
                    transaction.execute("UPDATE attempts SET status='materialization_pending',updated_at=?1 WHERE id=?2",params![now,attempt_id])?;
                    transaction.execute("UPDATE tasks SET attention='none',version=version+1,updated_at=?1 WHERE id=?2",params![now,task_id])?;
                    result(
                        operation_id,
                        "attempt",
                        attempt_id.clone(),
                        Some(expected_version + 1),
                        "materialization_retry_reserved",
                    )
                }
                _ => bail!(
                    "recovery decision must be confirm_quiescent, retry_materialization, retry_failed_step, or cancel"
                ),
            }
        }
        HumanCommand::NormalizeLegacyTask {
            task_id,
            expected_version,
            ..
        } => {
            let normalized: bool = transaction.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM tasks t WHERE t.id=?1 AND t.version=?2
                     AND t.lifecycle IN ('backlog','in_progress','awaiting_review')
                     AND NOT EXISTS(SELECT 1 FROM attempts a WHERE a.task_id=t.id)
                     AND COALESCE(json_extract(t.legacy_json,'$.source_status'),
                         json_extract(t.legacy_json,'$.frontmatter.status')) IN ('in_progress','implemented')
                     AND json_extract(t.legacy_json,'$.agentpane_normalization.state') IS NULL
                 )",
                params![task_id, expected_version],
                |row| row.get(0),
            )?;
            if !normalized {
                bail!("legacy task is stale, has attempt lineage, or has no supported nonterminal source status")
            }
            transaction.execute(
                "UPDATE tasks SET lifecycle='backlog',attention='needs_input',ready_at=NULL,
                        legacy_json=json_set(COALESCE(legacy_json,'{}'),
                          '$.agentpane_normalization',
                          json_object('state','normalized','normalized_at',?1)),
                        version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
                params![now, task_id, expected_version],
            )?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "legacy_task_normalized",
            )
        }
        HumanCommand::ReauthorizeAttemptGuidance {
            task_id,
            attempt_id,
            expected_version,
            plan_hash,
            config_revision_id,
            policy_hash,
            files,
            ..
        } => {
            let detail = crate::trip::reauthorize_attempt_guidance(
                &transaction,
                task_id,
                attempt_id,
                *expected_version,
                plan_hash,
                config_revision_id,
                policy_hash,
                files,
                &now,
            )?;
            let changed = transaction.execute(
                "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
                params![now, task_id, expected_version],
            )?;
            if changed != 1 {
                bail!("task version changed while applying the guidance approval")
            }
            let mut applied = result(
                operation_id,
                "attempt",
                attempt_id.clone(),
                Some(expected_version + 1),
                "guidance_reauthorized",
            );
            applied.detail = detail;
            applied
        }
        HumanCommand::AbandonUnconfirmedGuidance { delivery, .. } => {
            let quiescence = session_quiescence.as_ref().ok_or_else(|| {
                anyhow!("guidance abandonment requires verified delivery session quiescence")
            })?;
            let detail = abandon_unconfirmed_guidance(
                &transaction,
                operation_id,
                delivery,
                quiescence,
                &now,
            )?;
            bump_task(
                &transaction,
                &delivery.task_id,
                delivery.expected_version,
                &now,
            )?;
            let mut applied = result(
                operation_id,
                "guidance_message",
                delivery.guidance_id.clone(),
                Some(delivery.expected_version + 1),
                "guidance_delivery_abandoned",
            );
            applied.detail = detail;
            applied
        }
        HumanCommand::CancelStaleRestartCandidate { candidate, .. } => {
            let quiescence = session_quiescence.as_ref().ok_or_else(|| {
                anyhow!("restart candidate cancellation requires verified session quiescence")
            })?;
            let detail = cancel_stale_restart_candidate(
                &transaction,
                operation_id,
                candidate,
                quiescence,
                &now,
            )?;
            bump_task(
                &transaction,
                &candidate.task_id,
                candidate.expected_version,
                &now,
            )?;
            let mut applied = result(
                operation_id,
                "restart_candidate",
                candidate.session_id.clone(),
                Some(candidate.expected_version + 1),
                "restart_candidate_cancelled",
            );
            applied.detail = detail;
            applied
        }
        HumanCommand::DismissNativePrompt { binding, .. } => {
            let current = native_prompt_presentation(
                &transaction,
                &binding.session_id,
                Some(&binding.displayed_boundary_hook_event_id),
            )?;
            if current.and_then(|prompt| prompt.dismissal).as_ref() != Some(binding) {
                bail!(
                    "This notice or session changed. Refresh before dismissing the current notice."
                )
            }
            transaction.execute(
                "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES(?1,?2,'human','session.native_prompt.dismissed','session',?3,?4,?5)",
                params![uuid::Uuid::new_v4().to_string(), operation_id, binding.session_id,
                    serde_json::to_string(binding)?, now],
            )?;
            result(
                operation_id,
                "session",
                binding.session_id.clone(),
                None,
                "native_prompt_dismissed",
            )
        }
        HumanCommand::ReleaseProviderFailureHold {
            task_id,
            attempt_id,
            session_id,
            hold_id,
            expected_task_version,
            ..
        } => {
            let disposition = crate::store::release_provider_failure_hold(
                &transaction,
                operation_id,
                task_id,
                attempt_id,
                session_id,
                hold_id,
                *expected_task_version,
                &now,
            )?;
            let version = if disposition == crate::store::ProviderFailureHoldRelease::Released {
                bump_task(&transaction, task_id, *expected_task_version, &now)?;
                expected_task_version + 1
            } else {
                *expected_task_version
            };
            result(
                operation_id,
                "provider_failure_hold",
                hold_id.clone(),
                Some(version),
                disposition.as_str(),
            )
        }
        HumanCommand::RetryWorkspaceReservation { .. }
        | HumanCommand::CancelWorkspaceReservation { .. }
        | HumanCommand::RetryGracefulStop { .. }
        | HumanCommand::StopFailedSession { .. }
        | HumanCommand::ForceStopExactProcess { .. } => {
            bail!("this exact recovery command requires the application runtime authority")
        }
        HumanCommand::Archive {
            task_id,
            expected_version,
            ..
        } => {
            let changed = transaction.execute(
                "UPDATE tasks SET archived_at=?1,version=version+1,updated_at=?1
                 WHERE id=?2 AND version=?3 AND archived_at IS NULL
                   AND (lifecycle='done' OR (lifecycle='backlog' AND ready_at IS NULL
                     AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=?2)))",
                params![now, task_id, expected_version],
            )?;
            if changed != 1 {
                bail!("only a completed task or a never attempted backlog draft can be archived at its current version")
            }
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "archived",
            )
        }
        HumanCommand::Restore {
            task_id,
            expected_version,
            ..
        } => {
            task_version(&transaction, task_id, *expected_version)?;
            let changed = transaction.execute("UPDATE tasks SET archived_at=NULL,version=version+1,updated_at=?1 WHERE id=?2 AND archived_at IS NOT NULL", params![now, task_id])?;
            if changed != 1 {
                bail!("task is not archived")
            }
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "restored",
            )
        }
        HumanCommand::SetAutoResume {
            expected_version,
            enabled,
            ..
        } => {
            let changed = transaction.execute(
                "UPDATE instance_settings SET auto_resume_eligible=?1,version=version+1,updated_at=?2
                 WHERE singleton=1 AND version=?3",
                params![enabled, now, expected_version],
            )?;
            if changed != 1 {
                bail!("instance settings version is stale")
            }
            result(
                operation_id,
                "instance_settings",
                "local".to_owned(),
                Some(expected_version + 1),
                if *enabled {
                    "auto_resume_enabled"
                } else {
                    "auto_resume_disabled"
                },
            )
        }
        HumanCommand::DecidePermission {
            request_id,
            expected_revision,
            decision,
            lifetime,
            reason,
            ..
        } => crate::permissions::apply_human_decision(
            store,
            &transaction,
            operation_id,
            request_id,
            *expected_revision,
            *decision,
            *lifetime,
            reason,
        )?,
        HumanCommand::RevokePermissionRule {
            rule_id,
            expected_revision,
            reason,
            ..
        } => crate::permissions::revoke_rule(
            &transaction,
            operation_id,
            rule_id,
            *expected_revision,
            reason,
        )?,
    };
    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,new_version,detail_json,created_at)
        VALUES(?1,?2,'human','human.command.applied',?3,?4,?5,?6,?7)", params![uuid::Uuid::new_v4().to_string(), operation_id,
            result.entity_kind, result.entity_id, result.version, serde_json::to_string(&result)?, now])?;
    transaction.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
        VALUES(?1,'human_control','human_command',?2,?3,?4)", params![operation_id, request_hash, serde_json::to_string(&result)?, now])?;
    transaction.commit()?;
    if let Some(mut saved) = publication {
        saved.commit();
    }
    Ok(result)
}

pub fn role_preparations(
    store: &Store,
    task_id: &str,
    hooks: &crate::providers::HookAssets,
    role_socket: &std::path::Path,
    executable: &std::path::Path,
) -> Result<Vec<serde_json::Value>> {
    role_preparations_for(
        store,
        RoleSubject::Task(task_id),
        hooks,
        role_socket,
        executable,
    )
}

pub fn project_role_preparations(
    store: &Store,
    project_id: &str,
    hooks: &crate::providers::HookAssets,
    role_socket: &std::path::Path,
    executable: &std::path::Path,
) -> Result<Vec<serde_json::Value>> {
    role_preparations_for(
        store,
        RoleSubject::Project(project_id),
        hooks,
        role_socket,
        executable,
    )
}

#[derive(Clone, Copy)]
enum RoleSubject<'a> {
    Task(&'a str),
    Project(&'a str),
}

fn role_preparations_for(
    store: &Store,
    subject: RoleSubject<'_>,
    hooks: &crate::providers::HookAssets,
    role_socket: &std::path::Path,
    executable: &std::path::Path,
) -> Result<Vec<serde_json::Value>> {
    let (task_id, project_id) = match subject {
        RoleSubject::Task(id) => (Some(id), None),
        RoleSubject::Project(id) => (None, Some(id)),
    };
    let requested = {
        let connection = store.lock()?;
        let (sql, id) = match subject {
            RoleSubject::Project(project_id) => {
                crate::trip::require_project_ready(&connection, project_id)?;
                (
                    "SELECT r.key, NULL, r.value, p.repository_path
                  FROM projects p, json_each(p.settings_json,'$.roles') r
                  WHERE p.id=?1 AND p.internal_purpose IS NULL ORDER BY r.key",
                    project_id,
                )
            }
            RoleSubject::Task(id) => (
                "SELECT rs.role,rs.revision,rs.config_json,
                    COALESCE((SELECT w.path FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
                      WHERE a.task_id=t.id AND w.state='ready' ORDER BY a.created_at DESC LIMIT 1),
                      p.repository_path)
             FROM tasks t JOIN projects p ON p.id=t.project_id
             JOIN role_settings rs ON rs.task_id=t.id
             WHERE t.id=?1 AND rs.revision=(SELECT MAX(current.revision)
               FROM role_settings current WHERE current.task_id=rs.task_id AND current.role=rs.role)
             ORDER BY rs.role",
                id,
            ),
        };
        let mut statement = connection.prepare(sql)?;
        let rows = statement
            .query_map(params![id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    if requested.is_empty() {
        let Some(task_id) = task_id else {
            bail!("No team found. Choose a team in Project setup.")
        };
        let connection = store.lock()?;
        let exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
            params![task_id],
            |row| row.get(0),
        )?;
        if !exists {
            bail!("task does not exist")
        }
    }
    let mut preparations = Vec::with_capacity(requested.len());
    for (role_text, revision, config_json, cwd) in requested {
        let role = role_text
            .parse::<crate::domain::RoleKind>()
            .map_err(|error| anyhow!(error))?;
        let config: crate::domain::RoleOverride = serde_json::from_str(&config_json)?;
        let provider = config.provider;
        let prepared = crate::providers::prepare_role_launch_with_bundles(
            provider,
            role,
            &config.model,
            &config.effort,
            std::path::Path::new(&cwd),
            "current role capability preparation",
            role_socket,
            "normalized-preparation-token",
            "normalized-preparation-generation",
            "normalized-preparation-session",
            None,
            hooks,
            executable,
            &store.compatibility_bundles,
        );
        match prepared {
            Ok(prepared) => {
                let capability_key = match crate::providers::capability_key(&prepared.config) {
                    Ok(key) => key,
                    Err(error) => {
                        let mut preparation = serde_json::json!({
                            "task_id":task_id,
                            "role":role,
                            "requested_revision":revision,
                            "config":config,
                            "status":"unsupported",
                            "reason":format!("Current preparation identity failed: {error:#}"),
                        });
                        if let Some(contract) = prepared.config.security_policy.get("qualification_contract")
                        {
                            preparation["qualification_contract"] = contract.clone();
                        }
                        preparations.push(preparation);
                        continue;
                    }
                };
                let supported = {
                    let connection = store.lock()?;
                    crate::store::require_supported_capability_in(
                        &connection, &prepared.config, &store.compatibility_bundles,
                    ).is_ok()
                };
                let authority = {
                    let connection = store.lock()?;
                    match (subject, revision) {
                        (RoleSubject::Task(task), Some(revision)) => crate::trip::task_profile_preparation_authority_with_bundles(
                            &connection, task, role, revision, &prepared.config, &store.compatibility_bundles,
                        ),
                        (RoleSubject::Project(project), None) => crate::trip::project_role_preparation(
                            &connection, project, &prepared.config, &store.compatibility_bundles,
                        ),
                        _ => bail!("Unexpected role settings revision"),
                    }
                };
                let runtime_admission = {
                    let connection = store.lock()?;
                    let source = authority
                        .as_ref()
                        .ok()
                        .map(|value| value.source.as_str())
                        .unwrap_or(if project_id.is_some() { "project_default" } else { "task_override" });
                    // A saved preview only applies to one team and settings
                    // revision. An older live session still needs recovery.
                    connection.query_row(
                        "SELECT json_object('id',a.id,'scope_hash',a.scope_hash,'state',a.state,'fresh_call_count',a.fresh_call_count,'failure_reason',a.failure_reason,'failure_category',(SELECT json_extract(rr.metadata_json,'$.validation_observation.failure_category') FROM role_results rr WHERE rr.session_id=p.session_id AND rr.outcome='capability_observed' ORDER BY rr.created_at DESC LIMIT 1),'probe_state',p.state,'session_id',p.session_id,'session_status',s.status,'readiness',s.readiness_state,'hook_trust',s.hook_trust_state,'has_native_session',s.native_session_id IS NOT NULL),p.capability_identity_json,
                            (p.settings_revision IS CASE WHEN ?4='task_override' THEN ?6 ELSE NULL END
                             AND EXISTS(SELECT 1 FROM trip_project_state ps
                               JOIN trip_config_revisions cfg ON cfg.id=ps.active_config_revision_id AND cfg.project_id=ps.project_id
                               WHERE ps.project_id=a.project_id AND cfg.state='activated'
                                 AND cfg.id=p.project_config_revision_id
                                 AND cfg.configuration_hash=p.project_configuration_hash)) AS current_scope
                         FROM trip_runtime_probes p JOIN trip_runtime_admissions a ON a.id=p.admission_id
                         LEFT JOIN sessions s ON s.id=p.session_id
                         WHERE a.project_id=COALESCE(?5,(SELECT project_id FROM tasks WHERE id=?1))
                           AND ((?4='task_override' AND a.task_id=?1) OR (?4='project_default' AND a.task_id IS NULL))
                           AND p.role=?2 AND p.capability_key=?3
                           AND (current_scope OR s.status NOT IN ('exited','launch_failed'))
                         ORDER BY current_scope,a.created_at DESC,a.rowid DESC LIMIT 1",
                        params![task_id,role.to_string(),capability_key,source,project_id,revision],
                        |row|Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?,row.get::<_,bool>(2)?)),
                    ).optional()?.map(|(value, identity, current_scope)| -> Result<_> {
                        if !current_scope {
                            bail!("A previous check is still open. Finish or stop it in Project setup → History.")
                        }
                        let mut admission: serde_json::Value = serde_json::from_str(&value)?;
                        let identity: serde_json::Value = serde_json::from_str(&identity)?;
                        if let Some(contract) = identity.pointer("/security_policy/qualification_contract") {
                            admission["qualification_contract"] = contract.clone();
                        }
                        Ok(admission)
                    }).transpose()?
                };
                let generic_supported = supported;
                let first_use = authority.as_ref().is_ok_and(|value| value.first_use);
                let exact_runtime_authority = authority
                    .as_ref()
                    .is_ok_and(|value| value.exact_runtime_authority);
                let exact_reason = authority
                    .as_ref()
                    .err()
                    .map(|error| format!("{error:#}"))
                    .or_else(|| {
                        authority
                            .as_ref()
                            .ok()
                            .and_then(|value| value.exact_runtime_reason.clone())
                    });
                let mut preparation = serde_json::json!({
                    "task_id":task_id,
                    "role":role,
                    "requested_revision":revision,
                    "config":config,
                    "capability_key":capability_key,
                    "generic_capability_supported":generic_supported,
                    "manager_terminal_supported":role == RoleKind::Manager
                        && (provider != crate::domain::Provider::Codex || crate::providers::codex::supports_manager_terminal(prepared.config.profile_version())),
                    "exact_runtime_authority":exact_runtime_authority,
                    "exact_runtime_reason":exact_reason,
                    "task_profile_activated":authority.as_ref().ok().is_some_and(|value|value.task_profile_activated),
                    "task_profile_reason":authority.as_ref().ok().and_then(|value|value.task_profile_reason.as_deref()),
                    "task_profile_source":authority.as_ref().ok().map(|value|value.source.as_str()),
                    "adapter":authority.as_ref().ok().map(|value|value.adapter_name.as_str()),
                    "runtime_admission":runtime_admission,
                    "compatibility":prepared.config.compatibility.as_ref().map(|binding|
                        crate::provider_compatibility::matched_explanation(binding, generic_supported)),
                    "status":if first_use { "first_use" } else if exact_runtime_authority { "supported" } else { "unverified" },
                    "reason":if first_use {
                        "Local checks complete. The first real task uses the selected agent and may incur charges."
                    } else if exact_runtime_authority {
                        "Exact current runtime-scoped authority is supported"
                    } else if generic_supported {
                        "The generic prepared tuple is Supported, but exact current scoped authority is missing; it is not a usable replacement until corrected"
                    } else if provider == crate::domain::Provider::Codex && role == crate::domain::RoleKind::Implementer {
                        crate::providers::codex::IMPLEMENTER_NATIVE_POLICY_REASON
                    } else {
                        "Exact current prepared capability requires validation"
                    },
                });
                if let Some(contract) = prepared.config.security_policy.get("qualification_contract")
                {
                    preparation["qualification_contract"] = contract.clone();
                }
                preparations.push(preparation);
            }
            Err(error) => preparations.push(serde_json::json!({
                "task_id":task_id,
                "role":role,
                "requested_revision":revision,
                "config":config,
                "status":"unsupported",
                "compatibility":error.chain().find_map(|cause| cause.downcast_ref::<crate::provider_compatibility::CompatibilityError>())
                    .map(crate::provider_compatibility::CompatibilityError::explanation),
                "reason":format!("Current preparation failed: {error:#}"),
            })),
        }
    }
    Ok(preparations)
}

/// Why a selected setup profile has no current compatibility observation.
fn missing_selection_observation(
    selection: &serde_json::Value,
    receipts: &[serde_json::Value],
) -> &'static str {
    let same_role = |receipt: &&serde_json::Value| {
        receipt.get("role") == selection.get("role")
            && receipt.get("provider") == selection.pointer("/profile/provider")
    };
    let exact = receipts
        .iter()
        .filter(same_role)
        .filter(|receipt| receipt.get("profile_hash") == selection.get("profile_hash"))
        .max_by_key(|receipt| {
            receipt
                .get("created_at")
                .and_then(serde_json::Value::as_str)
        });
    match exact {
        None if receipts.iter().any(|receipt| same_role(&receipt)) => {
            "The agent settings changed. Check the team again in Project setup."
        }
        None => "Check this agent in Project setup before starting.",
        Some(receipt) if json_text(receipt, "result") != Some("success") => {
            "The last agent check failed. Try again in Project setup."
        }
        Some(_) => "A newer check replaced this result. Review the team in Project setup.",
    }
}

fn selected_setup_capability<'a>(
    selection: &serde_json::Value,
    receipts: &[serde_json::Value],
    capabilities: &'a [serde_json::Value],
) -> Option<&'a serde_json::Value> {
    let mut matching = receipts.iter().filter(|receipt| {
        receipt.get("role") == selection.get("role")
            && receipt.get("provider") == selection.pointer("/profile/provider")
            && receipt.get("profile_hash") == selection.get("profile_hash")
    });
    let checked = matching
        .clone()
        .filter(|receipt| receipt["result"] == "success")
        .max_by_key(|receipt| json_text(receipt, "created_at"))?;
    let key = json_text(checked, "capability_key").filter(|key| !key.is_empty())?;
    if matching.any(|receipt| {
        json_text(receipt, "capability_key") == Some(key)
            && receipt["result"] != "success"
            && json_text(receipt, "created_at") >= json_text(checked, "created_at")
    }) {
        return None;
    }
    capabilities.iter().find(|capability| {
        json_text(capability, "config_hash") == Some(key)
            && capability.get("provider") == selection.pointer("/profile/provider")
            && capability.get("role") == selection.get("role")
            && capability["mode"] == "interactive_pty"
            && capability["status"] == "supported"
    })
}

#[cfg(test)]
mod m7_setup_projection_tests;

/// Recovery reads must not depend on the size of unrelated workspace history.
pub fn task_recovery_bindings(store: &Store, task_id: &str) -> Result<serde_json::Value> {
    let mut connection = store.lock()?;
    let transaction = connection.transaction()?;
    let task: Option<String> = transaction.query_row(
        "SELECT json_object('task_id',t.id,'expected_version',t.version,'project_id',t.project_id,
            'config_revision_id',s.active_config_revision_id,
            'attempt_id',a.id,'phase',a.phase,'status',a.status,
            'plan_hash',a.plan_hash,'candidate_hash',a.candidate_hash)
         FROM tasks t JOIN projects p ON p.id=t.project_id
         LEFT JOIN trip_project_state s ON s.project_id=t.project_id
         LEFT JOIN attempts a ON a.id=(SELECT latest.id FROM attempts latest
           WHERE latest.task_id=t.id ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
         WHERE t.id=?1 AND p.internal_purpose IS NULL",
        params![task_id], |row| row.get(0),
    ).optional()?;
    let mut value: serde_json::Value =
        serde_json::from_str(&task.ok_or_else(|| anyhow!("task not found: {task_id}"))?)?;
    let attempt_id = value["attempt_id"].as_str();
    let workspace: Option<(String, String, String)> = transaction
        .query_row(
            "SELECT path,state,policy_json FROM workspaces WHERE attempt_id=?1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let workspace = workspace
        .map(|(path, state, policy)| -> Result<serde_json::Value> {
            let parsed: serde_json::Value = serde_json::from_str(&policy)?;
            Ok(serde_json::json!({"path":path,"state":state,
            "policy_hash":format!("{:x}", Sha256::digest(policy.as_bytes())),
            "pinned_files":parsed.get("files")}))
        })
        .transpose()?;
    let recoveries = {
        let mut statement = transaction.prepare(
            "SELECT json_object('id',id,'state',state,'session_id',session_id,
                'kind',json_extract(detail_json,'$.kind'),
                'operation',json_extract(detail_json,'$.operation'),
                'effect_certainty',json_extract(detail_json,'$.effect_certainty'),
                'failure_key',json_extract(detail_json,'$.failure_key'))
             FROM recovery_records WHERE attempt_id=?1 AND state='attention_required'
             ORDER BY created_at,rowid LIMIT 101",
        )?;
        let rows = statement
            .query_map(params![attempt_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.len() > 100 {
            bail!("task recovery bindings exceed the 100 open-recovery limit")
        }
        rows.into_iter()
            .map(|row| serde_json::from_str::<serde_json::Value>(&row))
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    value["workspace"] = serde_json::to_value(workspace)?;
    value["recoveries"] = serde_json::to_value(recoveries)?;
    if serde_json::to_vec(&value)?.len() > 256 * 1024 {
        bail!("task recovery bindings exceed the 256 KiB limit")
    }
    transaction.commit()?;
    Ok(value)
}

fn check_desktop_revision(connection: &Connection, revision: &str) -> Result<()> {
    if crate::store::read_state_revision(connection)?.to_string() != revision {
        bail!("The workspace changed during the read. Refresh to see the current state.")
    }
    Ok(())
}

pub(crate) fn desktop_attention(
    store: &Store,
    instance_key: &str,
) -> Result<(String, Vec<crate::domain::DesktopAttentionEntry>)> {
    let snapshot = state(store)?;
    let connection = store.lock()?;
    check_desktop_revision(&connection, &snapshot.revision)?;
    let observations = crate::store::open_attention_observations(&connection)?;
    let deferral = crate::coordinator::open_tick_deferral(&connection)?;
    let entries = snapshot
        .attention
        .iter()
        .map(|item| {
            let mut source = item
                .target
                .as_ref()
                .and_then(AttentionTarget::desktop_episode_source);
            if let Some(id) = item.id.strip_prefix("recovery_record:") {
                source = Some(serde_json::json!(["recovery", id]));
            } else if item.id.starts_with("coordinator_deferred") {
                source = deferral.as_ref().map(|value| {
                    serde_json::json!(["coordinator_deferral", value.since, value.attempt_id])
                });
            } else if let Some(AttentionTarget::Attempt {
                task_id,
                attempt_id,
                phase,
                ..
            }) = &item.target
            {
                if let Some(result) = snapshot
                    .tasks
                    .iter()
                    .find(|task| task.id == *task_id)
                    .and_then(|task| task.workflow.as_ref()?.run.as_ref())
                    .filter(|run| run.attempt_id == *attempt_id)
                    .and_then(|run| run.result.as_ref())
                {
                    source = Some(serde_json::json!([
                        "single_agent_result",
                        attempt_id,
                        phase,
                        result.id,
                        result.candidate_hash
                    ]));
                }
            } else if let Some(AttentionTarget::Session {
                session_id,
                role_generation_id,
                attempt_id,
                ..
            }) = &item.target
            {
                // Only explicit source discriminators from the existing projection
                // identify an event. A recycled session/task attention ID does not.
                source = [
                    "native_turn_failure:",
                    "native_prompt:",
                    "codex_capacity:",
                    "provider_failure_hold:",
                    "guidance_unaccepted:",
                    "resume_unaccepted:",
                ]
                .into_iter()
                .find_map(|prefix| {
                    item.id
                        .strip_prefix(prefix)
                        .filter(|id| !id.is_empty())
                        .map(|id| serde_json::json!([prefix, session_id, role_generation_id, id]))
                });
                if source.is_none() {
                    source = observations
                        .iter()
                        .find(|observation| {
                            !observation.uncertain
                                && item.id == format!("attention_observation:{}", observation.id)
                                && observation.session_id.as_deref() == Some(session_id)
                                && observation.role_generation_id.as_deref()
                                    == Some(role_generation_id)
                        })
                        .and_then(|observation| {
                            Some(serde_json::json!([
                                "session_observation",
                                observation.kind.as_str(),
                                session_id,
                                role_generation_id,
                                observation.transcript_epoch.as_ref()?,
                                observation.source_id.as_ref()?
                            ]))
                        });
                }
                if source.is_none() && item.action.kind == AttentionActionKind::AnswerQuestion {
                    if let Ok(Some(question)) = current_input_source(&connection, attempt_id) {
                        if question.role_generation_id.as_deref() == Some(role_generation_id)
                            && matches!(question.source, CurrentInputSourceState::Available { .. })
                        {
                            source = question.result_id.map(|id| {
                                serde_json::json!(["question", session_id, role_generation_id, id])
                            });
                        }
                    }
                }
            }
            crate::domain::DesktopAttentionEntry {
                attention_id: item.id.clone(),
                category: item.category,
                episode_key: source.map(|source| desktop_episode_key(instance_key, &source)),
                target: item.target.clone(),
            }
        })
        .collect();
    Ok((snapshot.revision, entries))
}

#[derive(serde::Serialize)]
struct DesktopSession {
    id: String,
    task_id: Option<String>,
    role: Option<String>,
    provider: String,
    readiness: String,
}

fn desktop_running_sessions(
    store: &Store,
    revision: &str,
    visible_tasks: &HashSet<&str>,
) -> Result<Vec<DesktopSession>> {
    let connection = store.lock()?;
    let mut statement = connection.prepare(
        "SELECT s.id,a.task_id,g.role,s.provider,s.readiness_state
         FROM sessions s
         LEFT JOIN role_generations g ON g.id=s.role_generation_id
         LEFT JOIN attempts a ON a.id=g.attempt_id
         WHERE s.status='running' ORDER BY s.created_at DESC,s.id",
    )?;
    let sessions = statement
        .query_map([], |row| {
            Ok(DesktopSession {
                id: row.get(0)?,
                task_id: row
                    .get::<_, Option<String>>(1)?
                    .filter(|id| visible_tasks.contains(id.as_str())),
                role: row.get(2)?,
                provider: row.get(3)?,
                readiness: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    check_desktop_revision(&connection, revision)?;
    Ok(sessions)
}

// The dashboard history is bounded. Include older work, pending launches and
// taskless sessions in the stop warning without publishing command details.
fn desktop_stop_tasks(
    store: &Store,
    revision: &str,
    visible_tasks: &HashSet<&str>,
) -> Result<Vec<Option<String>>> {
    let connection = store.lock()?;
    let mut statement = connection.prepare(
        "SELECT a.task_id FROM sessions s
         LEFT JOIN role_generations g ON g.id=s.role_generation_id
         LEFT JOIN attempts a ON a.id=g.attempt_id
         WHERE s.status IN ('running','launch_reserved','interrupt_requested','recovery_required')
         UNION SELECT a.task_id FROM attempts a JOIN check_runs c ON c.attempt_id=a.id
         WHERE c.status IN ('running','launch_reserved','launch_ambiguous','recovery_required')
         UNION SELECT a.task_id FROM attempts a JOIN launch_permits p ON p.attempt_id=a.id
         WHERE p.state='issued' ORDER BY 1",
    )?;
    let tasks = statement
        .query_map([], |row| {
            Ok(row
                .get::<_, Option<String>>(0)?
                .filter(|id| visible_tasks.contains(id.as_str())))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    check_desktop_revision(&connection, revision)?;
    Ok(tasks)
}

#[cfg(test)]
#[test]
fn desktop_running_sessions_reject_a_changed_workspace_revision() -> Result<()> {
    let store = Store::open(std::path::Path::new(":memory:"))?;
    let revision = state(&store)?.revision;
    store.lock()?.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('project','project','/project','repo','base','2026-01-01','2026-01-01')",
        [],
    )?;
    let error = desktop_running_sessions(&store, &revision, &HashSet::new())
        .err()
        .context("accepted a stale workspace revision")?;
    assert!(error.to_string().contains("workspace changed"));
    assert!(desktop_stop_tasks(&store, &revision, &HashSet::new()).is_err());
    Ok(())
}

fn desktop_task_progress<'a>(
    task: &'a TaskDto,
    decisions: &'a [DecisionExplanation],
    projects: &[ProjectDto],
) -> (Option<&'a str>, Option<&'a str>) {
    if let Some(progress) = &task.progress {
        return (
            Some(&progress.waiting_reason),
            progress.next_operation.as_deref(),
        );
    }
    let mut matching = decisions
        .iter()
        .filter(|decision| decision.subject.task_id.as_deref() == Some(task.id.as_str()));
    let decision = match task.lifecycle.as_str() {
        "backlog" => matching.find(|decision| decision.reason_code == "task.backlog_readiness"),
        "ready" => matching.find(|decision| decision.reason_code.starts_with("scheduler.")),
        _ => None,
    };
    let Some(decision) = decision else {
        return (None, None);
    };
    if task.lifecycle == "backlog"
        && decision
            .primary_blocker
            .as_ref()
            .is_some_and(|blocker| blocker.code == "task.project_ready")
        && projects.iter().any(|project| {
            project.id == task.project_id
                && matches!(
                    json_text(&project.trip, "readiness"),
                    Some("not_initialized") | None
                )
        })
    {
        return (Some(crate::trip::TEAM_CHECK_REQUIRED), Some("Queue task"));
    }
    let waiting = decision
        .primary_blocker
        .as_ref()
        .and_then(|blocker| blocker.message.as_deref());
    let next = decision
        .next_action
        .as_ref()
        .filter(|action| action.enabled)
        .and_then(|action| match action.operation.as_str() {
            "make_ready" => Some("Queue task"),
            "set_queue_paused" if action.binding.desired_queue_paused == Some(false) => {
                Some("Resume project queue")
            }
            operation => next_operation_label(operation),
        });
    (waiting, next)
}

pub(crate) fn desktop_workspace(
    store: &Store,
    instance_key: &str,
    incarnation: &str,
) -> Result<serde_json::Value> {
    use serde_json::json;
    const DESCRIPTION_CHARS: usize = 8_192;
    const MAX_WORKSPACE_BYTES: usize = 8 * 1024 * 1024;

    let mut snapshot = state(store)?;
    snapshot.tasks.retain(|task| !task.archived);
    let visible_tasks: HashSet<_> = snapshot.tasks.iter().map(|task| task.id.as_str()).collect();
    let sessions = desktop_running_sessions(store, &snapshot.revision, &visible_tasks)
        .context("read running sessions for the native workspace")?;
    let stop_tasks = desktop_stop_tasks(store, &snapshot.revision, &visible_tasks)?;
    let mut workspace = json!({
        "instance_key": instance_key,
        "incarnation": incarnation,
        "revision": snapshot.revision,
        "sessions": sessions,
        "stop_task_ids": stop_tasks,
    });
    workspace["projects"] = snapshot
        .projects
        .iter()
        .map(|project| {
            json!({
                "id": project.id,
                "name": project.display_name,
                "path": project.repository_path,
                "paused": project.queue_paused,
            })
        })
        .collect();
    workspace["tasks"] = snapshot
        .tasks
        .iter()
        .map(|task| {
            let mut description = task.description.chars();
            let preview: String = description.by_ref().take(DESCRIPTION_CHARS).collect();
            let (waiting, next) =
                desktop_task_progress(task, &snapshot.decisions, &snapshot.projects);
            json!({
                "id": task.id,
                "project_id": task.project_id,
                "title": task.title,
                "description": preview,
                "truncated": description.next().is_some(),
                "lifecycle": task.lifecycle,
                "phase": current_task_phase(task),
                "waiting": waiting,
                "next": next,
            })
        })
        .collect();
    workspace["attention"] = snapshot
        .attention
        .iter()
        .map(|item| {
            let task_id = item.target.as_ref().and_then(AttentionTarget::task_id);
            // Attention IDs can embed control, permission or invocation identifiers.
            json!({
                "id": hex::encode(Sha256::digest(item.id.as_bytes())),
                "task_id": task_id.filter(|id| visible_tasks.contains(id)),
                "title": item.title,
                "reason": item.reason,
                "action": item.action.label,
            })
        })
        .collect();
    if serde_json::to_vec(&workspace)?.len() > MAX_WORKSPACE_BYTES {
        bail!("This workspace is too large to load. Open Diagnostics and check the service data size.")
    }
    Ok(workspace)
}

pub(crate) fn desktop_episode_key(instance_key: &str, source: &serde_json::Value) -> String {
    use sha2::Digest;
    format!(
        "v1:{}",
        hex::encode(sha2::Sha256::digest(
            serde_json::json!(["desktop_episode_v1", instance_key, source])
                .to_string()
                .as_bytes()
        ))
    )
}

fn recorded_report_helper(launch: &str) -> Option<std::path::PathBuf> {
    let launch: serde_json::Value = serde_json::from_str(launch).ok()?;
    let mut helpers = launch["security_policy"]["allowed_operations"]
        .as_array()?
        .iter()
        .filter_map(|rule| {
            rule.as_str()?
                .strip_prefix("Bash(")?
                .strip_suffix(" role report:*)")
        });
    let helper = helpers.next()?;
    let rule = format!("Bash({helper} role report:*)");
    (helpers.next().is_none()
        && std::path::Path::new(helper).is_absolute()
        && launch["argv"].as_array()?.iter().any(|arg| arg == &rule))
    .then(|| helper.into())
}

fn redact_historical_report(
    request: &mut PermissionRequestDto,
    session: &mut rusqlite::Statement<'_>,
    fallback: Option<&std::path::Path>,
) -> Result<()> {
    if request.actionable
        || (request.state == "pending" && request.native_resolution.is_none())
        || request.provider != crate::domain::Provider::Claude
        || request.tool_name != "Bash"
    {
        return Ok(());
    }
    let stored = session
        .query_row(
            params![request.session_id, request.role_generation_id],
            |row| {
                Ok(row
                    .get::<_, Option<String>>(0)?
                    .and_then(|raw| recorded_report_helper(&raw)))
            },
        )
        .optional()?
        .flatten();
    let Some(executable) = stored.as_deref().or(fallback) else {
        return Ok(());
    };
    let is_report = |input: &serde_json::Value| {
        crate::permissions::is_direct_role_command(
            request.provider,
            &request.tool_name,
            input,
            executable,
            "report",
        )
    };
    // Display only. A rejected payload can itself prevent parsing the command.
    let report_prefix = |command: &str| {
        let Some((head, tail)) = command.split_once("--json") else {
            return false;
        };
        let tail = tail.strip_prefix(['\'', '"']).unwrap_or(tail);
        if !tail.starts_with(char::is_whitespace) && !tail.starts_with('=') {
            return false;
        }
        let head = head.strip_suffix(['\'', '"']).unwrap_or(head);
        is_report(&serde_json::json!({"command":format!("{head}--json '{{}}'")}))
    };
    if is_report(&request.input)
        || request.input["command"].as_str().is_some_and(report_prefix)
        || request.command_display.as_deref().is_some_and(|command| {
            report_prefix(command) || is_report(&serde_json::json!({"command":command}))
        })
    {
        // Only the public projection changes. Hook and approval evidence retain the exact command.
        let label = "Role report";
        request.input = serde_json::json!({"command":label});
        request.command_display = Some(label.into());
    }
    Ok(())
}

pub fn state(store: &Store) -> Result<AppStateDto> {
    state_with_chat(store, None)
}

pub(crate) fn state_with_chat(store: &Store, chat: Option<Result<()>>) -> Result<AppStateDto> {
    // A private in-memory dashboard has no second connection to its state.
    let in_memory = store.lock()?.path().is_none_or(str::is_empty);
    let reader = if in_memory {
        store.clone()
    } else {
        store.independent_reader()?
    };
    let connection = reader.lock()?;
    // Read before any projected row: without a read transaction, an external
    // writer can only make the rows newer than this cursor, never older.
    let read_revision = |connection: &Connection| {
        crate::store::read_state_revision(connection)
            .context("read state revision for the dashboard projection")
    };
    let revision = read_revision(&connection)?;
    let recorded_before_sample = recorded_resource_processes(&connection)?;
    let (connection, revision, process_sample) = if recorded_before_sample.is_empty() {
        (connection, revision, None)
    } else {
        drop(connection);
        let sampled_keys = recorded_before_sample
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        let sample = sample_process_resources();
        let connection = reader.lock()?;
        let revision = read_revision(&connection)?;
        (connection, revision, Some((sampled_keys, sample)))
    };
    let projects = {
        let mut statement = connection.prepare("SELECT p.id,p.display_name,p.repository_path,p.repository_identity,p.base_revision,p.queue_paused,p.version,p.settings_json,
            COALESCE((SELECT json_object('readiness',s.readiness,'reason',s.reason,'detected_installation',s.detected_installation,'detected',json(s.detected_json),'setup_operation_id',s.setup_operation_id,'active_config_revision_id',s.active_config_revision_id,'workflow_id',s.workflow_id,'package_version',s.package_version,'upstream_source_hash',s.upstream_source_hash,'overlay_hash',s.overlay_hash,'manifest_hash',s.manifest_hash,'activated_at',s.activated_at,'updated_at',s.updated_at,
                'configuration',(SELECT json_object('id',r.id,'revision',r.revision,'state',r.state,'configuration_hash',r.configuration_hash,'config',json(r.config_json),'adapters',json(r.adapters_json),'preflight',json_object('status',CASE WHEN json_extract(r.preflight_json,'$[0].result')='first_use' THEN 'first_use' ELSE 'recorded' END,'receipt_count',CASE WHEN json_extract(r.preflight_json,'$[0].result')='first_use' THEN 0 ELSE json_array_length(r.preflight_json) END),'verification',json(r.verification_json),'created_at',r.created_at,'activated_at',r.activated_at) FROM trip_config_revisions r WHERE r.id=s.active_config_revision_id AND r.project_id=p.id)) FROM trip_project_state s WHERE s.project_id=p.id),'{}')
            FROM projects p WHERE p.internal_purpose IS NULL ORDER BY p.display_name")?;
        let rows = statement
            .query_map([], |row| {
                let id = row.get::<_, String>(0)?;
                Ok(ProjectDto {
                    run_controls: crate::scheduler::run_controls::load(&connection, &id)?,
                    id,
                    display_name: row.get(1)?,
                    repository_path: row.get::<_, String>(2)?.into(),
                    repository_identity: row.get::<_, String>(3)?.into(),
                    base_revision: row.get(4)?,
                    queue_paused: row.get(5)?,
                    version: row.get(6)?,
                    settings: parse(row.get(7)?),
                    trip: {
                        let mut trip = parse(row.get(8)?);
                        trip["setup_storage"] = "application".into();
                        trip["bundled_version"] = crate::trip::PACKAGE_VERSION.into();
                        if trip["readiness"] == "ready"
                            && !crate::trip::matches_bundle(
                                trip["workflow_id"].as_str(),
                                trip["package_version"].as_str(),
                                trip["upstream_source_hash"].as_str(),
                                trip["overlay_hash"].as_str(),
                            )
                        {
                            trip["readiness"] = "needs_upgrade_review".into();
                            trip["reason"] =
                                "The workflow changed. Review the team in Project setup.".into();
                        }
                        trip
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let task_ids = {
        let mut statement = connection
            .prepare("SELECT t.id FROM tasks t JOIN projects p ON p.id=t.project_id WHERE p.internal_purpose IS NULL ORDER BY t.priority DESC,t.manual_order,t.created_at,t.rowid")?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut tasks = Vec::new();
    let mut migration_actions = Vec::new();
    for id in task_ids {
        let mut task = connection.query_row(&format!("SELECT id,project_id,title,description,acceptance_criteria_json,priority,manual_order,lifecycle,attention,version,archived_at,role_overrides_json,legacy_json,EXISTS(SELECT 1 FROM permission_requests pr WHERE pr.task_id=tasks.id AND {}),(archived_at IS NULL AND (lifecycle='done' OR (lifecycle='backlog' AND ready_at IS NULL AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=tasks.id)))) FROM tasks WHERE id=?1", crate::permissions::ACTIONABLE_REQUEST_SQL),
            params![id], |row| Ok(TaskDto { task_access:serde_json::Value::Null,id:row.get(0)?,project_id:row.get(1)?,knowledge:serde_json::Value::Null,workspace_mode:Default::default(),title:row.get(2)?,description:row.get(3)?,acceptance_criteria:serde_json::from_str(&row.get::<_,String>(4)?).unwrap_or_default(),priority:row.get(5)?,manual_order:row.get(6)?,lifecycle:row.get(7)?,attention:row.get(8)?,version:row.get(9)?,archived:row.get::<_,Option<String>>(10)?.is_some(),can_archive:row.get(14)?,draft_deletion:None,recipe_provenance:None,role_overrides:parse(row.get(11)?),legacy:parse(row.get(12)?),permission_waiting:row.get(13)?,dependencies:vec![],active_attempt:None,role_settings:vec![],reviews:vec![],snapshots:vec![],review_budgets:vec![],progress:None,observed_usage:None,workflow:None }))?;
        if task.lifecycle == "backlog" {
            let reason = draft_deletion_blocker(&connection, &id)?;
            task.draft_deletion = Some(crate::domain::DraftDeletion {
                allowed: reason.is_none(),
                reason,
            });
        }
        task.knowledge = crate::knowledge::task_knowledge_projection_in(&connection, &id)?;
        task.observed_usage = Some(observed_usage(&connection, "task_id", &id, None)?);
        task.recipe_provenance = crate::recipes::task_provenance(&connection, &id)?;
        task.dependencies = json_rows(&connection, "SELECT json_object('task_id',depends_on_task_id,'integration_ref',integration_ref,'verified_at',verified_at) FROM task_dependencies WHERE task_id=?1", &id)?;
        if progression::installed(&connection)? {
            for dependency in &mut task.dependencies {
                let outcome: Option<String> = connection.query_row(
                    "SELECT CASE d.action WHEN 'accept' THEN json_extract(d.detail_json,'$.effect.outcome')
                            ELSE 'accepted_with_exceptions' END
                     FROM trip_progression_decisions d JOIN attempts a ON a.id=d.attempt_id
                     WHERE d.task_id=?1 AND d.action IN ('accept','waive')
                       AND a.human_acceptance_at IS NOT NULL AND a.status='done'
                     ORDER BY a.rowid DESC,d.rowid DESC LIMIT 1",
                    [dependency["task_id"].as_str()], |row|row.get(0),
                ).optional()?;
                dependency["acceptance_outcome"] = serde_json::json!(outcome);
            }
        }
        task.active_attempt = connection
            .query_row(
                &format!(
                    "SELECT json_object(
            'id',a.id,'phase',a.phase,'status',a.status,'base_revision',a.base_revision,
            'content_revision',{TASK_CONTENT_REVISION_SQL},
            'plan_hash',a.plan_hash,'plan_approved_at',a.plan_approved_at,'plan',(
                SELECT json_extract(rr.metadata_json,'$.plan') FROM snapshots s
                JOIN role_results rr ON rr.id=json_extract(s.manifest_json,'$.role_result_id')
                WHERE s.attempt_id=a.id AND s.kind='plan' AND s.complete=1
                  AND s.manifest_hash=a.plan_hash AND json_type(rr.metadata_json,'$.plan')='text'
                ORDER BY s.created_at DESC LIMIT 1
            ),
            'candidate_hash',a.candidate_hash,'accepted_snapshot_id',a.accepted_snapshot_id,
            'candidate_publication',(
                SELECT json_object('id',f.id,'snapshot_id',s.id,'completed_at',f.updated_at)
                FROM freeze_intents f JOIN snapshots s ON s.id=f.result_snapshot_id
                  AND s.attempt_id=a.id AND s.kind='candidate' AND s.complete=1
                  AND s.manifest_hash=a.candidate_hash
                WHERE f.rowid=(SELECT rowid FROM freeze_intents WHERE attempt_id=a.id
                    AND kind='candidate' AND state='complete' ORDER BY rowid DESC LIMIT 1)
            ),
            'parent_attempt_id',a.parent_attempt_id,'workflow_version',a.workflow_version,
            'workflow_hash',a.workflow_hash,'structured_plan_id',a.structured_plan_id,
            'config_revision_id',(SELECT active_config_revision_id FROM trip_project_state
                WHERE project_id=t.project_id),
            'selected_checks_revision',a.selected_checks_revision,
            'manager_conformance_revision',a.manager_conformance_revision,
            'final_repair_round',a.final_repair_round,
            'legacy_migration_required',a.legacy_migration_required,
            'human_acceptance_at',a.human_acceptance_at
        ) FROM attempts a JOIN tasks t ON t.id=a.task_id
          WHERE a.task_id=?1 ORDER BY a.created_at DESC,a.rowid DESC LIMIT 1"
                ),
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(parse);
        if task
            .active_attempt
            .as_ref()
            .is_some_and(|a| a["status"] == "cancelled")
            && crate::workspace::branch::returned_parent(&connection, &id)?.is_some()
        {
            task.active_attempt = None;
        }
        if let Some(attempt) = task.active_attempt.as_ref() {
            if let Some(attempt_id) = attempt.get("id").and_then(serde_json::Value::as_str) {
                let pending = crate::trip::pending_attempt_migration(&connection, attempt_id)?;
                let required = attempt
                    .get("legacy_migration_required")
                    .is_some_and(|value| {
                        value.as_bool() == Some(true) || value.as_i64() == Some(1)
                    });
                let linked_adoption = attempt["workflow_version"]
                    == "trip-explorer-0.16.0-agentpane-1"
                    && crate::trip::WORKFLOW_ID != "trip-explorer-0.16.0-agentpane-1";
                if (required && !linked_adoption) || pending.is_some() {
                    let (plan, config, blocker) = match pending {
                        Some(Ok((plan, config))) => (Some(plan), Some(config), None),
                        None => {
                            let plan = attempt.get("plan_hash").and_then(serde_json::Value::as_str);
                            let blocker = crate::trip::initial_attempt_migration_blocker(
                                &connection,
                                attempt_id,
                                plan.unwrap_or_default(),
                            )?
                            .map(str::to_owned);
                            (
                                plan.map(str::to_owned),
                                attempt
                                    .get("config_revision_id")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_owned),
                                blocker,
                            )
                        }
                        Some(Err(reason)) => (None, None, Some(reason.to_owned())),
                    };
                    let enabled = blocker.is_none()
                        && plan
                            .as_deref()
                            .is_some_and(|value| !value.trim().is_empty())
                        && config
                            .as_deref()
                            .is_some_and(|value| !value.trim().is_empty());
                    migration_actions.push(continuation(
                        ContinuationActionKind::MigrateAttempt,
                        enabled,
                        blocker.as_deref().unwrap_or("Move this older task to the current workflow, or recover its already authorized migration, before continuing."),
                        "human", None, None, None, "migrate_attempt",
                        serde_json::json!({"task_id":task.id,"attempt_id":attempt_id,"expected_task_version":task.version,
                            "plan_hash":plan,"config_revision_id":config}),
                        Some("Moving it first checks that no agent is still running and that the current workflow settings apply."),
                    ));
                }
            }
        }
        task.role_settings = json_rows(
            &connection,
            "SELECT json_object('id',rs.id,'role',rs.role,'revision',rs.revision,
                'config',json(rs.config_json),'effective_generation_id',rs.effective_generation_id,
                'activation',json((SELECT json_object('id',a.id,'source','task_override',
                    'profile_hash',a.profile_hash,'project_config_revision_id',a.project_config_revision_id,
                    'project_configuration_hash',a.project_configuration_hash,'adapter',a.adapter_name,
                    'adapter_hash',a.adapter_hash,'capability_id',a.capability_id,'capability_key',a.capability_key,
                    'capability_proof_hash',a.capability_proof_hash,'first_use_id',a.first_use_id,
                    'activated_at',a.activated_at) FROM trip_task_profile_activations a
                    WHERE a.settings_id=rs.id ORDER BY a.activated_at DESC,a.rowid DESC LIMIT 1)))
             FROM role_settings rs WHERE rs.task_id=?1 ORDER BY rs.role,rs.revision",
            &id,
        )?;
        task.reviews = json_rows(&connection, "SELECT json_object('id',r.id,'attempt_id',r.attempt_id,'kind',r.review_kind,'created_at',r.created_at,'updated_at',r.updated_at,'candidate_hash',r.candidate_hash,'delivery_state',r.delivery_state,'verdict',r.verdict,'feedback',r.feedback,'session_id',r.session_id,'role_generation_id',r.role_generation_id,'settings_revision',r.settings_revision,'ambiguity_state',r.ambiguity_state) FROM review_requests r JOIN attempts a ON a.id=r.attempt_id WHERE a.task_id=?1 ORDER BY r.created_at", &id)?;
        task.snapshots = json_rows(&connection, "SELECT json_object('id',s.id,'attempt_id',s.attempt_id,'kind',s.kind,'manifest_hash',s.manifest_hash,'manifest',json(s.manifest_json),'complete',s.complete,'created_at',s.created_at,'original_base',s.original_base,'candidate_head',s.candidate_head,'source_role_generation_id',s.source_role_generation_id,'source_settings_revision',s.source_settings_revision,'workspace_id',s.workspace_id,'workspace_hash',s.workspace_hash) FROM snapshots s JOIN attempts a ON a.id=s.attempt_id WHERE a.task_id=?1 ORDER BY s.created_at", &id)?;
        for snapshot in &mut task.snapshots {
            let Some(manifest) = snapshot
                .get_mut("manifest")
                .and_then(serde_json::Value::as_object_mut)
            else {
                continue;
            };
            let total = manifest
                .get_mut("entries")
                .and_then(serde_json::Value::as_array_mut)
                .map(|entries| {
                    let total = entries.len();
                    entries.truncate(100);
                    total
                });
            let Some(total) = total else { continue };
            manifest.insert("total_entries".into(), total.into());
            manifest.insert("entries_truncated".into(), (total > 100).into());
        }
        task.review_budgets = json_rows(&connection, "SELECT json_object('id',b.id,'attempt_id',b.attempt_id,'kind',b.review_kind,'initial_allowance',b.initial_allowance,'extension_allowance',b.extension_allowance,'spent',b.spent,'remaining',b.initial_allowance+b.extension_allowance-b.spent,'version',b.version) FROM review_budgets b JOIN attempts a ON a.id=b.attempt_id WHERE a.task_id=?1 ORDER BY b.review_kind", &id)?;
        if let Some(attempt) = task.active_attempt.as_mut() {
            if let Some(key) = attempt["id"].as_str() {
                let projection =
                    progression::projection(&connection, key, &store.compatibility_bundles)?;
                attempt["progression"] = projection;
            }
        }
        tasks.push(task);
    }
    let production_role_restrictions = vec![serde_json::json!({
        "provider": "codex",
        "role": "implementer",
        "status": "unverified",
        "reason": crate::providers::codex::IMPLEMENTER_NATIVE_POLICY_REASON,
    })];
    let mut capabilities = json_rows_no_param(&connection, "SELECT json_object('id',id,'rowid',rowid,'provider',provider,'version',executable_version,'role',role,'mode',mode,'config_hash',config_hash,'hook_hash',hook_hash,'status',status,'proof',json(proof_json),'gaps',json(gaps_json),'checked_at',checked_at) FROM capabilities ORDER BY provider,role")?;
    for capability in &mut capabilities {
        if capability["role"] == "single_agent" {
            if capability["status"] != "supported" {
                continue;
            }
            let identity = if capability["mode"] == "main_checkout" {
                crate::store::require_capability_record_contract_in(
                    &connection,
                    capability["id"].as_str().unwrap_or_default(),
                    capability["config_hash"].as_str().unwrap_or_default(),
                )
            } else {
                Ok(capability["proof"]["native_identity"].clone())
            };
            if identity
                .and_then(|value| {
                    crate::providers::require_recorded_profile(&store.compatibility_bundles, &value)
                })
                .is_err()
            {
                capability["status"] = "unverified".into();
                continue;
            }
        }
        if capability["mode"] == "single_agent_writer" {
            if let Ok(native) = serde_json::from_value::<crate::providers::SingleAgentNativeIdentity>(
                capability["proof"]["native_identity"].clone(),
            ) {
                capability["writer_installation_key"] = crate::store::writer_installation_key(
                    native.provider,
                    &native.executable_version,
                    &native.executable,
                    &native.policy_binding_hash,
                )
                .into();
            }
            continue;
        }
        let Some(provider) = capability
            .get("provider")
            .and_then(serde_json::Value::as_str)
            .and_then(|value| value.parse::<crate::domain::Provider>().ok())
        else {
            continue;
        };
        let Some(role) = capability
            .get("role")
            .and_then(serde_json::Value::as_str)
            .and_then(|value| value.parse::<crate::domain::RoleKind>().ok())
        else {
            continue;
        };
        let version = capability
            .get("version")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let current = store.compatibility_bundles.resolve(provider, version, role);
        let source_compatibility = if capability["mode"] == "main_checkout" {
            capability.pointer("/proof/session_id").and_then(serde_json::Value::as_str)
                .map(|session| connection.query_row(
                    "SELECT json_extract(capability_identity_json,'$.compatibility') FROM sessions WHERE id=?1",
                    params![session], |row| row.get::<_, Option<String>>(0),
                ).optional()).transpose()?.flatten().flatten()
                .and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
        } else {
            None
        };
        let recorded = capability
            .pointer("/proof/compatibility")
            .or_else(|| capability.pointer("/proof/capability_identity/compatibility"))
            .or(source_compatibility.as_ref())
            .and_then(|value| {
                serde_json::from_value::<crate::provider_compatibility::AuthorityBinding>(
                    value.clone(),
                )
                .ok()
            });
        let explanation = match current {
            Ok(binding) if recorded.as_ref() == Some(&(&binding).into()) => {
                crate::provider_compatibility::matched_explanation(
                    &binding,
                    capability.get("status").and_then(serde_json::Value::as_str)
                        == Some("supported"),
                )
            }
            Ok(binding) => crate::provider_compatibility::CompatibilityExplanation {
                status: crate::provider_compatibility::CompatibilityStatus::EvidenceStale,
                observed_version: None,
                pack_id: Some(binding.pack_id),
                pack_revision: Some(binding.pack_revision),
                contract_id: Some(binding.contract_id),
                contract_revision: Some(binding.contract_revision),
                short_hash: Some(binding.effective_hash.chars().take(12).collect()),
                predicate_id: Some(binding.predicate_id),
                missing_evidence: vec!["current_contract_proof".into()],
                action: crate::provider_compatibility::SafeAction::RequalifyExactProfile,
                message:
                    "Stored evidence predates or differs from this exact compatibility contract."
                        .into(),
            },
            Err(error) => error.explanation().clone(),
        };
        if explanation.status != crate::provider_compatibility::CompatibilityStatus::Matched {
            if capability["status"] == "supported" {
                capability["status"] = serde_json::json!("unverified");
            }
            let gap = serde_json::json!("provider_compatibility_requalification_required");
            if let Some(gaps) = capability["gaps"].as_array_mut() {
                if !gaps.contains(&gap) {
                    gaps.push(gap);
                }
            } else {
                capability["gaps"] = serde_json::json!([gap]);
            }
        }
        if capability["status"] == "supported"
            && matches!(
                capability["mode"].as_str(),
                Some("interactive_pty" | "main_checkout")
            )
            && crate::store::require_capability_record_contract_in(
                &connection,
                capability["id"].as_str().unwrap_or_default(),
                capability["config_hash"].as_str().unwrap_or_default(),
            )
            .and_then(|identity| {
                crate::providers::require_recorded_profile(&store.compatibility_bundles, &identity)
            })
            .is_err()
        {
            capability["status"] = "unverified".into();
            if let Some(gaps) = capability["gaps"].as_array_mut() {
                gaps.push("qualification_contract_mismatch".into());
            }
        }
        capability["compatibility"] = serde_json::to_value(explanation)?;
    }
    let codex_capacity = crate::store::current_codex_capacity(&connection)?;
    let capacity_sessions = codex_capacity
        .iter()
        .map(|(binding, _)| &binding.session_id)
        .collect::<Vec<_>>();
    let active_sessions = json_rows(
        &connection,
        &format!(
            r#"
        SELECT json_object(
            'id',s.id,'role_generation_id',s.role_generation_id,'provider',s.provider,
            'status',s.status,'launch_state',s.launch_state,'launch_error',s.launch_error,
            'exit_code',json_extract(s.exit_json,'$.code'),
            'exit_success',json_extract(s.exit_json,'$.success'),
            'exit_status',substr(json_extract(s.exit_json,'$.status'),1,256),
            'exit_reason',substr(COALESCE(json_extract(s.exit_json,'$.reason'),json_extract(s.exit_json,'$.output_tail')),1,2048),
            'process_group_quiescent',COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0),
            'native_session_id',s.native_session_id,'validation_cell',s.validation_cell,
            'runtime_admission_id',(SELECT probe.admission_id FROM trip_runtime_probes probe
              WHERE probe.session_id=s.id ORDER BY probe.updated_at DESC LIMIT 1),
            'readiness',s.readiness_state,
            'capture_state',s.capture_state,'updated_at',s.updated_at,
            'interrupt_requested_at',s.interrupt_requested_at,
            'transcript_epoch',s.transcript_epoch,'resume_count',s.resume_count,
            'process_identity',json(s.process_identity_json),'task_id',t.id,
            'attempt_id',a.id,'role',rg.role,'generation',rg.generation,
            'config_revision',rg.config_revision,'lane_id',rg.lane_id,
            'generation_status',rg.status,
            'latest_checkpoint_id',CASE WHEN rg.role='implementer' AND s.status='exited' THEN (
                SELECT f.result_snapshot_id FROM freeze_intents f
                WHERE f.attempt_id=a.id AND f.source_role_generation_id=rg.id
                  AND f.kind='checkpoint' AND f.state='complete'
                ORDER BY f.updated_at DESC,f.rowid DESC LIMIT 1
            ) END,
            'has_newer_generation',EXISTS(
                SELECT 1 FROM role_generations newer
                 WHERE newer.attempt_id=rg.attempt_id AND newer.role=rg.role
                   AND newer.lane_id=rg.lane_id AND newer.generation>rg.generation
                   AND newer.status IN ('launch_reserved','running','exited','stopping')
                   AND (
                     EXISTS(SELECT 1 FROM role_settings setting
                             WHERE setting.task_id=t.id AND setting.role=newer.role
                               AND setting.revision=newer.config_revision
                               AND setting.effective_generation_id=newer.id)
                     OR (newer.role='implementer' AND newer.lane_id!='default'
                         AND EXISTS(SELECT 1 FROM lane_generations lane
                                     WHERE lane.lane_id=newer.lane_id
                                       AND lane.effective_generation_id=newer.id))
                   )
            ),
            'attempt_phase',a.phase,'attempt_candidate_hash',a.candidate_hash,
            'attempt_plan_hash',a.plan_hash,'setup_permit_id',s.setup_permit_id,
            'setup_operation_id',a.setup_operation_id,'workflow_version',s.workflow_version,
            'workflow_hash',s.workflow_hash,'role_prompt_hash',s.prompt_hash,
            'launch',json(s.launch_config_json),
            'capability_key',s.capability_key,
            'current_capability_key',(SELECT c.config_hash FROM capabilities c
              WHERE c.provider=s.provider AND c.executable_version=s.executable_version
                AND c.role=rg.role AND c.mode=CASE WHEN json_type(s.launch_config_json,'$.security_policy.checkout_scope')='object' THEN 'main_checkout' ELSE 'interactive_pty' END
                AND c.config_hash=s.capability_key),
            'current_capability_rowid',(SELECT c.rowid FROM capabilities c
              WHERE c.provider=s.provider AND c.executable_version=s.executable_version
                AND c.role=rg.role AND c.mode=CASE WHEN json_type(s.launch_config_json,'$.security_policy.checkout_scope')='object' THEN 'main_checkout' ELSE 'interactive_pty' END
                AND c.config_hash=s.capability_key),
            'cmux_surface',json((
                SELECT json_object(
                    'id',r.id,'task_workspace_id',r.task_workspace_id,
                    'workspace_id',r.workspace_id,'surface_id',r.surface_id,
                    'binding_revision',r.binding_revision,'surface_state',r.surface_state,
                    'attachment_state',r.attachment_state,
                    'desired_input_state',r.desired_input_state,
                    'actual_input_state',r.actual_input_state,
                    'control_revision',r.control_revision,
                    'applied_revision',r.applied_revision,
                    'last_error',r.last_error,'updated_at',r.updated_at
                )
                FROM cmux_session_surfaces r
                WHERE r.session_id=s.id AND r.role_generation_id=s.role_generation_id
                  AND r.transcript_epoch=s.transcript_epoch
                  AND r.process_identity_json=s.process_identity_json
                -- A current service boot may begin again at binding revision
                -- one. Keep a live current route ahead of retired prior-boot
                -- history whose revision is numerically higher.
                ORDER BY CASE
                    WHEN r.surface_state IN ('opening','open','unknown')
                     AND r.attachment_state IN ('pending','live') THEN 0
                    ELSE 1
                END,r.created_at DESC,r.binding_revision DESC LIMIT 1
            )),
            'agy_verifier_keyboard_changed',CASE WHEN s.provider='agy' AND rg.role='final_verifier'
                AND s.validation_cell='trip_setup_probe' AND s.resume_count=0 THEN {late_keyboard} ELSE 0 END,
            'agy_verifier_activity_changed',{activity},
            'input_control',json((
                SELECT json_object('owner_kind',lease.owner_kind,'expires_at',lease.expires_at)
                FROM input_leases lease
                WHERE lease.session_id=s.id AND lease.revoked_at IS NULL
                  AND julianday(lease.expires_at)>julianday('now') LIMIT 1
            ))
        )
        FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
        JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
        LEFT JOIN trip_setup_permits sp ON sp.id=s.setup_permit_id
        -- Sessions an open observation names stay reachable beyond the newest 200.
        WHERE s.id IN (SELECT newest.id FROM sessions newest
                         JOIN role_generations newest_generation
                           ON newest_generation.id=newest.role_generation_id
                         JOIN attempts newest_attempt ON newest_attempt.id=newest_generation.attempt_id
                         JOIN tasks newest_task ON newest_task.id=newest_attempt.task_id
                         ORDER BY newest.created_at DESC,newest.id LIMIT 200)
           OR s.id IN (SELECT observation.session_id FROM attention_observations observation
                       WHERE observation.state='open' AND observation.session_id IS NOT NULL)
           OR s.id IN (SELECT value FROM json_each(?1))
        ORDER BY s.created_at DESC,s.id
    "#,
            late_keyboard = crate::store::AGY_LATE_KEYBOARD_SQL,
            activity = crate::store::AGY_VERIFIER_ACTIVITY_SQL
        ),
        &serde_json::to_string(&capacity_sessions)?,
    )?;
    let mut active_sessions = active_sessions;
    for session in &mut active_sessions {
        session["terminal_input_supported"] = crate::store::terminal_input_supported(
            &connection,
            session["id"].as_str().context("Missing session id")?,
        )?
        .into();
        let current = capabilities.iter().find(|capability| {
            capability.get("rowid") == session.get("current_capability_rowid")
                && capability.get("config_hash") == session.get("capability_key")
                && capability.get("status").and_then(serde_json::Value::as_str) == Some("supported")
        });
        let eligible = session
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(|id| {
                crate::store::session_capability_is_current_in(
                    &connection,
                    id,
                    Some(&store.compatibility_bundles),
                )
            })
            .transpose()?
            .unwrap_or(false);
        let id = session["id"].as_str().context("Missing session id")?;
        let local = crate::trip::first_use::session_binding(&connection, id)?;
        if let Some(binding) = &local {
            let outcome = crate::trip::first_use::session_outcome(&connection, id)?;
            session["first_use_id"] = serde_json::json!(binding);
            session["first_use_outcome"] = serde_json::json!(outcome);
            if eligible {
                session["current_capability_key"] = session["capability_key"].clone();
            }
        }
        session["capability_current"] =
            serde_json::json!(eligible && (current.is_some() || local.is_some()));
        if let Some(session_id) = session
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
        {
            let report = latest_invocation_report(&connection, &session_id)?;
            session["reported_in_latest_invocation"] = serde_json::json!(report.is_some());
            session["latest_invocation_report"] = report.unwrap_or(serde_json::Value::Null);
            session["native_turn"] = serde_json::to_value(native_turn(&connection, &session_id)?)?;
            session["observed_usage"] = serde_json::to_value(session_observed_usage(
                &connection,
                &session_id,
                json_text(session, "provider")
                    .context("Session has no provider")?
                    .parse()
                    .map_err(anyhow::Error::msg)?,
                session
                    .pointer("/native_turn/accepted_hook_event_id")
                    .and_then(serde_json::Value::as_str),
            )?)?;
            session["native_prompt"] =
                serde_json::to_value(native_prompt_presentation(&connection, &session_id, None)?)?;
            session["failed_session_stop"] =
                serde_json::to_value(failed_session_stop_binding(&connection, &session_id)?)?;
            let attempt_id = session
                .get("attempt_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| anyhow!("session projection has no attempt"))?
                .to_owned();
            session["failure_stop_fenced"] =
                serde_json::json!(
                    crate::store::failure_stop_fence(&connection, &attempt_id)?.is_some()
                );
            let pause: Option<String> = connection
                .query_row(
                    "SELECT json_object('control_id',id,'state',state) FROM controls
                 WHERE attempt_id=?1 AND kind='pause_after_role'
                   AND json_extract(payload_json,'$.session_id')=?2
                   AND json_type(payload_json,'$.failure_stop_operation_id')='text'
                   AND json_type(payload_json,'$.failure_stop_released_by') IS NULL
                 ORDER BY created_at DESC LIMIT 1",
                    params![attempt_id, session_id],
                    |row| row.get(0),
                )
                .optional()?;
            session["failure_stop_pause"] = pause
                .map(|value| serde_json::from_str(&value))
                .transpose()?
                .unwrap_or(serde_json::Value::Null);
            session["unaccepted_inputs"] =
                serde_json::to_value(unaccepted_inputs(&connection, &session_id)?)?;
            session["provider_failure_holds"] =
                serde_json::to_value(provider_failure_holds(&connection, &session_id)?)?;
        }
    }
    let mut controls = json_rows_no_param(&connection, "SELECT json_object('id',id,'attempt_id',attempt_id,'role_generation_id',role_generation_id,'kind',kind,'state',state,'payload',json(payload_json),'updated_at',updated_at)
        FROM controls WHERE state NOT IN ('finished','cancelled')
          OR (kind='main_checkout_verify' AND state='finished' AND (json_extract(payload_json,'$.actor') IN ('manager','explorer','plan_reviewer','implementer','code_reviewer','final_verifier')
            OR json_type(payload_json,'$.local_writer_check')='true')
            AND COALESCE(json_extract(payload_json,'$.coding_started'),0)=0)
          OR (kind='main_checkout_verify' AND state='cancelled'
          AND NOT EXISTS(SELECT 1 FROM controls newer WHERE newer.kind='main_checkout_verify'
            AND newer.attempt_id IS controls.attempt_id
            AND json_extract(newer.payload_json,'$.task_id') IS json_extract(controls.payload_json,'$.task_id')
            AND (newer.created_at>controls.created_at OR (newer.created_at=controls.created_at AND newer.rowid>controls.rowid))))
        ORDER BY created_at,rowid")?;
    let mut guidance=json_rows_no_param(&connection,"SELECT json_object('id',id,'attempt_id',attempt_id,'role_generation_id',role_generation_id,'body',body,'state',state,'reason',reason,'message_revision',message_revision,'delivery_session_id',delivery_session_id,'unsubmitted',json(CASE WHEN submitted_text IS NULL AND submitted_digest IS NULL THEN 'true' ELSE 'false' END),'created_at',created_at,'acknowledged_at',acknowledged_at) FROM guidance_messages ORDER BY created_at DESC LIMIT 200")?;
    for message in &mut guidance {
        if let Some(id) = message.get("id").and_then(serde_json::Value::as_str) {
            if let Some(reminder) = crate::store::report_reminder_display(&connection, id)? {
                let body = message
                    .get("body")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                message["body"] = serde_json::Value::String(format!(
                    "Report reminder {} of {}. {} of {} reservations spent for this agent generation. {body}",
                    reminder["ordinal"], reminder["generation_limit"],
                    reminder["reservations_spent"], reminder["generation_limit"],
                ));
                message["report_reminder"] = reminder;
            }
        }
    }
    let check_suites=json_rows_no_param(&connection,"SELECT json_object('id',id,'project_id',project_id,'name',name,'position',position,'executable',executable,'arguments',json(arguments_json),'timeout_seconds',timeout_seconds,'enabled',enabled,'version',version) FROM check_suites ORDER BY project_id,position,name")?;
    let checks=json_rows_no_param(&connection,"SELECT json_object('id',id,'attempt_id',attempt_id,'candidate_hash',candidate_hash,'check_id',check_id,'selected_check_revision',selected_check_revision,'suite_name',suite_name,'suite_version',check_suite_version,'executable',executable,'arguments',json(arguments_json),'status',status,'launch_state',launch_state,'launch_error',launch_error,'failure_category',json_extract(evidence_json,'$.failure_category'),'exit_code',exit_code,'inputs_hash',inputs_hash,'acceptance_coverage',json(acceptance_coverage_json),'elapsed_millis',elapsed_millis,'freshness_state',freshness_state,'evidence',json(evidence_json),'created_at',created_at,'finished_at',finished_at) FROM check_runs ORDER BY created_at DESC LIMIT 200")?;
    let switches=json_rows_no_param(&connection,"SELECT json_object('id',si.id,'attempt_id',si.attempt_id,'role',si.role,'lane_id',COALESCE((SELECT lane_id FROM role_generations WHERE id=si.old_generation_id),(SELECT lane_id FROM role_generations WHERE id=si.new_generation_id),'default'),'old_generation_id',si.old_generation_id,'new_generation_id',si.new_generation_id,'requested_settings_revision',si.requested_settings_revision,'checkpoint_snapshot_id',si.checkpoint_snapshot_id,'handoff',CASE WHEN json_valid(si.handoff_json) THEN json(si.handoff_json) ELSE json_object('malformed_handoff',1) END,'state',si.state,'updated_at',si.updated_at,
        'rejection',CASE WHEN si.role='implementer' AND si.state='rejected' THEN (
            SELECT json_extract(event.detail_json,'$.reason')
            FROM audit_events event WHERE event.entity_kind='switch_intent' AND event.entity_id=si.id
              AND event.event_code='switch.dispositioned_after_failure' AND json_valid(event.detail_json)
            ORDER BY event.rowid DESC LIMIT 1
        ) END) FROM switch_intents si ORDER BY si.created_at DESC LIMIT 200")?;
    let mut recovery = json_rows_no_param(
        &connection,
        r#"
        SELECT json_object(
            'id',r.id,'session_id',r.session_id,'attempt_id',r.attempt_id,
            'state',r.state,'detail',json(r.detail_json),'resolved_at',r.resolved_at,
            'updated_at',r.updated_at,
            'actionable',CASE
                WHEN r.state!='attention_required' THEN 0
                WHEN json_extract(r.detail_json,'$.kind')='workspace_reservation' THEN EXISTS(
                    SELECT 1 FROM attempts a
                    JOIN tasks t ON t.id=a.task_id
                    JOIN workspaces w ON w.id=json_extract(r.detail_json,'$.workspace_id')
                      AND w.attempt_id=a.id
                    JOIN claims c ON c.attempt_id=a.id
                     WHERE a.id=r.attempt_id AND a.status='needs_recovery'
                       AND t.lifecycle NOT IN ('done','cancelled')
                       AND NOT EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=a.id)
                       AND a.id=(SELECT latest.id FROM attempts latest
                                 WHERE latest.task_id=t.id
                                 ORDER BY latest.created_at DESC LIMIT 1)
                       AND w.state IN ('reserved','unknown','recovery_required')
                       AND c.state='unknown'
                )
                WHEN json_extract(r.detail_json,'$.kind')='graceful_stop_deadline' THEN EXISTS(
                    SELECT 1 FROM sessions s
                    JOIN role_generations rg ON rg.id=s.role_generation_id
                    JOIN attempts a ON a.id=rg.attempt_id
                    JOIN tasks t ON t.id=a.task_id
                     WHERE s.id=r.session_id AND s.process_identity_json=r.process_identity_json
                       AND s.status IN ('interrupt_requested','recovery_required')
                       AND s.interrupt_requested_at IS NOT NULL
                       AND rg.id=json_extract(r.detail_json,'$.role_generation_id')
                       AND s.transcript_epoch=json_extract(r.detail_json,'$.transcript_epoch')
                       AND a.id=r.attempt_id AND CASE
                         WHEN EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=a.id)
                         THEN json_extract(r.detail_json,'$.interrupt_requested_at')=s.interrupt_requested_at
                         ELSE a.status='needs_recovery' END
                       AND t.lifecycle NOT IN ('done','cancelled')
                )
                ELSE 1
            END
        ) FROM recovery_records r ORDER BY r.created_at DESC LIMIT 200
    "#,
    )?;
    recovery.extend(json_rows_no_param(
        &connection,
        "SELECT json_object('id',ri.id,'session_id',NULL,'attempt_id',ri.new_attempt_id,
          'state','attention_required','detail',json_object('kind','rework_materialization',
          'rework_intent_id',ri.id,'parent_attempt_id',ri.parent_attempt_id),
          'updated_at',ri.updated_at,'actionable',1)
         FROM rework_intents ri JOIN attempts a ON a.id=ri.new_attempt_id
         JOIN tasks t ON t.id=a.task_id WHERE ri.state='recovery_required'
           AND a.status='needs_recovery' AND t.attention='needs_recovery'
           AND t.lifecycle='in_progress' ORDER BY ri.updated_at DESC",
    )?);
    for record in &mut recovery {
        let detail = record.get("detail");
        let failed_step = json_text(record, "state") == Some("attention_required")
            && detail.and_then(|detail| json_text(detail, "kind")) == Some("coordinator_failure");
        if !failed_step {
            continue;
        }
        let possible_effects =
            detail.and_then(|detail| json_text(detail, "effect_certainty")) != Some("none");
        let operation = detail
            .and_then(|detail| json_text(detail, "operation"))
            .map(str::to_owned);
        let attempt_id = json_text(record, "attempt_id").map(str::to_owned);
        if possible_effects {
            let blocked_by = match attempt_id.as_deref() {
                Some(attempt_id) => retry_blockers(
                    &connection,
                    attempt_id,
                    json_text(record, "id").unwrap_or_default(),
                )?,
                None => Vec::new(),
            };
            record["retry_blocked_by"] = serde_json::json!(blocked_by);
        }
        if let Some(cause) = attempt_id.as_deref().and_then(|attempt_id| {
            failed_step_prerequisite(&connection, attempt_id, operation.as_deref())
        }) {
            record["retry_prerequisite"] = serde_json::json!(cause);
        }
    }
    let history=json_rows_no_param(&connection,"SELECT json_object('id',id,'operation_id',operation_id,'actor_kind',actor_kind,'actor_id',actor_id,'event_code',event_code,'entity_kind',entity_kind,'entity_id',entity_id,'old_version',old_version,'new_version',new_version,'detail',json(detail_json),'created_at',created_at) FROM audit_events WHERE event_code IN ('session.resume.rejected','session.resume.fresh_route.reserved') OR rowid IN (SELECT rowid FROM audit_events ORDER BY created_at DESC LIMIT 500) ORDER BY created_at DESC")?;
    let process_observations = match process_sample {
        Some((recorded, sample)) => resource_observations(&connection, recorded, sample)?,
        None => Vec::new(),
    };
    let capacity = capacity_status(&connection)?;
    let instance_settings: (i64, bool, String) = connection.query_row(
        "SELECT version,auto_resume_eligible,updated_at FROM instance_settings WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let restart_candidates=json_rows_no_param(&connection,"SELECT json_object('session_id',session_id,'attempt_id',attempt_id,'task_id',task_id,'source',source,'state',state,'reason',reason,'requested_by',requested_by,'result',json(result_json),'created_at',created_at,'updated_at',updated_at) FROM restart_candidates ORDER BY updated_at DESC")?;
    let (mut permission_requests, permission_rules) = crate::permissions::state_rows(&connection)?;
    if !permission_requests.is_empty() {
        let executable = std::env::current_exe().ok();
        let mut session = connection.prepare_cached(
            "SELECT CASE WHEN json_valid(launch_config_json) THEN launch_config_json END
             FROM sessions WHERE id=?1 AND role_generation_id=?2 AND provider='claude'",
        )?;
        for request in &mut permission_requests {
            redact_historical_report(request, &mut session, executable.as_deref())?;
        }
    }
    let (mut trip_setups, trip_explorer, trip_lanes, trip_checks, trip_task_verification) =
        crate::trip::state_rows(&connection)?;
    let mut decisions =
        crate::coordinator::read_only_decisions(&connection, &store.compatibility_bundles)?;
    let (queue_decisions, start_requests) =
        crate::scheduler::read_only_decisions(&connection, &store.compatibility_bundles)?;
    decisions.extend(queue_decisions);
    for task in &mut tasks {
        task.workspace_mode = task_workspace_mode(&connection, &task.id)?;
        task.workflow =
            task_workflow_projection(&connection, &task.id, &store.compatibility_bundles)?;
        task.task_access = task_access::projection(&connection, store, task)?;
    }
    let workspace_plans = crate::workspace::reservation::projection(&connection, &tasks)?;
    let mut start_baselines: std::collections::HashMap<
        (&str, bool, Option<String>),
        Option<String>,
    > = std::collections::HashMap::new();
    for task in &tasks {
        if decisions
            .iter()
            .any(|decision| decision.subject.task_id.as_deref() == Some(task.id.as_str()))
        {
            continue;
        }
        if task.lifecycle == "backlog" {
            let key = (
                task.project_id.as_str(),
                task.workspace_mode == crate::domain::WorkspaceMode::IsolatedWorktree,
                crate::workspace::branch::choice(&connection, &task.id)?,
            );
            let start_baseline = start_baselines
                .entry(key)
                .or_insert_with(|| {
                    crate::trip::task_baseline_problem(
                        &connection,
                        &task.project_id,
                        &task.id,
                        false,
                    )
                    .unwrap_or_else(|error| {
                        Some(format!(
                            "AgentPane could not check the project's workflow files: {error:#}"
                        ))
                    })
                })
                .as_deref();
            let retained_hold = workspace_plans.iter().find(|plan| {
                plan.task_id == task.id
                    && plan.needs_review
                    && !plan.can_review
                    && (plan.reserved_base.is_some() || plan.task_head.is_some())
            });
            decisions.push(backlog_readiness_decision(
                &connection,
                &store.compatibility_bundles,
                task,
                start_baseline.or_else(|| retained_hold.map(|plan| plan.reason.as_str())),
            )?);
            continue;
        }
        let terminal = matches!(task.lifecycle.as_str(), "done" | "cancelled");
        let project_ready =
            crate::trip::require_project_ready(&connection, &task.project_id).is_ok();
        let prerequisite = DecisionPrerequisite {
            code: if terminal {
                "task.terminal"
            } else {
                "task.owner_evaluation"
            }
            .into(),
            state: if terminal {
                DecisionEvidenceState::Satisfied
            } else if !project_ready {
                DecisionEvidenceState::Missing
            } else {
                DecisionEvidenceState::Unknown
            },
            owner: DecisionOwner::Human,
            evidence: serde_json::json!({"lifecycle":task.lifecycle,"project_id":task.project_id}),
            message: Some(if terminal {
                format!("Task is {}", task.lifecycle)
            } else if !project_ready {
                "Project readiness must be restored before task admission".into()
            } else {
                "Task admission needs current profile and owner verification".into()
            }),
        };
        decisions.push(DecisionExplanation {
            decision_schema: 1,
            reason_code: if terminal {
                "task.terminal"
            } else {
                "task.owner_evaluation_unknown"
            }
            .into(),
            disposition: if terminal {
                DecisionDisposition::Terminal
            } else {
                DecisionDisposition::Waiting
            },
            subject: DecisionSubject {
                project_id: Some(task.project_id.clone()),
                task_id: Some(task.id.clone()),
                attempt_id: task
                    .active_attempt
                    .as_ref()
                    .and_then(|attempt| attempt.get("id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                ..DecisionSubject::default()
            },
            observed_revision: DecisionObservedRevision {
                task_version: Some(task.version),
                ..DecisionObservedRevision::default()
            },
            primary_blocker: (!terminal).then_some(prerequisite.clone()),
            prerequisites: vec![prerequisite],
            ownership: DecisionOwnership {
                owner: DecisionOwner::Human,
                state: "recorded_task_status".into(),
                binding: DecisionActionBinding {
                    task_id: Some(task.id.clone()),
                    expected_task_version: Some(task.version),
                    ..DecisionActionBinding::default()
                },
            },
            next_action: None,
            control_policy: DecisionControlPolicy {
                allowed_controls: Vec::new(),
                disabled_reason_code: (!terminal)
                    .then_some("task.current_admission_unknown".into()),
            },
        });
    }
    let restore_hold_active: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')",
        [], |row| row.get(0),
    )?;
    if restore_hold_active {
        let prerequisites = crate::database::restore_prerequisites(&connection, false)?;
        decisions.push(DecisionExplanation {
            decision_schema: 1,
            reason_code: "restore.hold_active".into(),
            disposition: DecisionDisposition::Held,
            subject: DecisionSubject {
                recovery_id: Some("database-restore-hold".into()),
                ..DecisionSubject::default()
            },
            observed_revision: DecisionObservedRevision::default(),
            primary_blocker: prerequisites
                .iter()
                .find(|item| item.state != crate::domain::DecisionEvidenceState::Satisfied)
                .cloned(),
            prerequisites,
            ownership: DecisionOwnership {
                owner: DecisionOwner::External,
                state: "offline_restore_release".into(),
                binding: DecisionActionBinding {
                    recovery_id: Some("database-restore-hold".into()),
                    ..DecisionActionBinding::default()
                },
            },
            next_action: None,
            control_policy: DecisionControlPolicy {
                allowed_controls: Vec::new(),
                disabled_reason_code: Some("restore.release_offline_only".into()),
            },
        });
    }
    let mut continuation_actions = continuation_actions(
        &projects,
        &tasks,
        &capabilities,
        &active_sessions,
        &controls,
        &switches,
        &recovery,
        &history,
        &restart_candidates,
        &trip_setups,
        &trip_explorer,
        &trip_lanes,
        &decisions,
    );
    // A finished check is no longer an active control. Keep its exact binding
    // available to the task that requested publication, without its prompts.
    for control in controls.iter().filter(|control| {
        control["kind"] == "main_checkout_verify"
            && control["state"] == "finished"
            && control["payload"]["publish_functional"] == true
    }) {
        let payload = &control["payload"];
        let Some(workflow) = tasks
            .iter_mut()
            .find(|task| {
                payload["task_id"] == task.id
                    && task.lifecycle == "in_progress"
                    && task
                        .active_attempt
                        .as_ref()
                        .is_some_and(|attempt| control["attempt_id"] == attempt["id"])
            })
            .and_then(|task| task.workflow.as_mut())
        else {
            continue;
        };
        let mut summary = control.clone();
        if let Some(fields) = summary["payload"].as_object_mut() {
            fields.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "task_id"
                        | "actor"
                        | "authorization"
                        | "actor_settings"
                        | "local_writer_check"
                        | "publish_functional"
                        | "queued_task_version"
                        | "claimed_task_version"
                        | "stop_error"
                        | "qualification_contract"
                        | "max_turns"
                        | "executable_version"
                        | "probe_id"
                        | "session_id"
                        | "role_generation_id"
                        | "transcript_epoch"
                        | "capability_key"
                        | "publication_complete"
                        | "publication_error"
                        | "artifact_cleanup_error"
                )
            });
        }
        workflow.completed_checkout_checks.push(summary);
    }
    controls.retain(|control| control["state"] != "finished");
    continuation_actions.extend(migration_actions);
    for setup in &mut trip_setups {
        let setup_id = setup["setup_operation_id"]
            .as_str()
            .context("Missing setup operation")?
            .to_owned();
        let setup_receipts = setup
            .get("probe_receipts")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(selections) = setup
            .get_mut("selected_profiles")
            .and_then(serde_json::Value::as_array_mut)
        {
            for selection in selections {
                let Some(provider) = selection
                    .pointer("/profile/provider")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|value| value.parse::<crate::domain::Provider>().ok())
                else {
                    continue;
                };
                let Some(role) = selection
                    .get("role")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|value| value.parse::<crate::domain::RoleKind>().ok())
                else {
                    continue;
                };
                if let Some((id, explanation)) = crate::trip::first_use::setup_selection(
                    &connection,
                    &store.compatibility_bundles,
                    &setup_id,
                    selection,
                )? {
                    selection["authority"] = serde_json::json!("first_use");
                    selection["first_use_id"] = serde_json::json!(id);
                    selection["compatibility"] = explanation;
                    continue;
                }
                let observed = selected_setup_capability(selection, &setup_receipts, &capabilities);
                // Without an observation the installed version is unknown, so
                // only a release with no support for the provider at all may be
                // reported as unsupported; otherwise the evidence is missing.
                let release_unsupported = store
                    .compatibility_bundles
                    .resolve(provider, "", role)
                    .err()
                    .filter(|error| {
                        error.explanation().action
                            == crate::provider_compatibility::SafeAction::UpdateAgentPaneRelease
                    });
                let explanation = if let Some(observed) = observed {
                    observed.get("compatibility").cloned()
                } else if let Some(error) = release_unsupported {
                    serde_json::to_value(error.explanation()).ok()
                } else {
                    Some(serde_json::to_value(
                        crate::provider_compatibility::CompatibilityExplanation {
                            status:
                                crate::provider_compatibility::CompatibilityStatus::EvidenceStale,
                            observed_version: None,
                            pack_id: None,
                            pack_revision: None,
                            contract_id: None,
                            contract_revision: None,
                            short_hash: None,
                            predicate_id: None,
                            missing_evidence: vec!["exact_selected_profile_observation".into()],
                            action:
                                crate::provider_compatibility::SafeAction::RequalifyExactProfile,
                            message: missing_selection_observation(selection, &setup_receipts)
                                .into(),
                        },
                    )?)
                };
                let explanation = explanation.map(|mut value| {
                    if value["status"] == "matched" {
                        value["message"] = serde_json::json!(
                            "A reviewed contract candidate exists. Selected profile authority is checked separately."
                        );
                    }
                    value
                });
                if let (Some(explanation), Some(object)) = (explanation, selection.as_object_mut())
                {
                    object.insert("compatibility".into(), explanation);
                }
            }
        }
        let setup_id = setup.get("setup_operation_id");
        let project_id = setup.get("project_id");
        let discovery_attempt = setup.get("discovery_attempt_id");
        let probe_attempt = setup.get("probe_attempt_id");
        let setup_actions = continuation_actions
            .iter()
            .filter(|action| {
                action.binding.get("setup_operation_id") == setup_id
                    || action.binding.get("attempt_id") == discovery_attempt
                    || action.binding.get("attempt_id") == probe_attempt
                    || (action.binding.get("project_id") == project_id
                        && matches!(
                            action.operation.as_str(),
                            "prepare_runtime_admission" | "recover_installation"
                        ))
            })
            .cloned()
            .collect::<Vec<_>>();
        if let Some(object) = setup.as_object_mut() {
            object.insert(
                "continuation_actions".to_owned(),
                serde_json::to_value(setup_actions)?,
            );
        }
    }
    let observations = crate::store::open_attention_observations(&connection)?;
    let workflow_execution = workflow_execution_projection(
        &connection,
        &store.compatibility_bundles,
        &projects
            .iter()
            .map(|project| project.id.clone())
            .collect::<Vec<_>>(),
    )?;
    let task_end = tasks
        .iter()
        .map(|task| end::projection(&connection, &task.id))
        .collect::<Result<Vec<_>>>()?;
    let attention = AttentionSources {
        projects: &projects,
        tasks: &tasks,
        task_end: &task_end,
        sessions: &active_sessions,
        recovery: &recovery,
        permission_requests: &permission_requests,
        trip_setups: &trip_setups,
        decisions: &decisions,
        continuation_actions: &continuation_actions,
        coordinator_deferral: crate::coordinator::open_tick_deferral(&connection)?,
        observations: &observations,
        codex_capacity: &codex_capacity,
    }
    .items();
    let task_actions = crate::domain::task_actions(&attention);
    for task in &mut tasks {
        task.progress = task_progress(&connection, task, &decisions, &task_actions, &attention)?;
    }
    let resources = serde_json::json!({
        "active_sessions":active_sessions.iter().filter(|value|!matches!(value.get("status").and_then(|state|state.as_str()),Some("exited"|"launch_failed"))).count(),
        "active_controls":controls.iter().filter(|value|value.get("state").and_then(|state|state.as_str())!=Some("cancelled")).count(),
        "queued_guidance":guidance.iter().filter(|value|value.get("state").and_then(|state|state.as_str())==Some("queued")).count(),
        "running_checks":checks.iter().filter(|value|matches!(value.get("status").and_then(|state|state.as_str()),Some("launch_reserved"|"running"|"recovery_required"))).count(),
        "capacity":capacity,
        "observed_at":Utc::now().to_rfc3339(),
        "processes":process_observations,
    });
    let (profile_sets, task_recipes, recipe_schedules) = crate::recipes::projection(&connection)?;
    let provider_validation = crate::store::provider_validation_state_in(&connection)?;
    Ok(AppStateDto {
        workspace_plans,
        workspace_cleanup: crate::workspace::cleanup::summaries(&connection)?,
        capacity: crate::scheduler::run_controls::capacity(&connection)?,
        deliveries: crate::delivery::summaries(&connection)?,
        chat: crate::chat::projection(&connection, chat)?,
        schema: 8,
        generated_at: Utc::now().to_rfc3339(),
        revision: revision.to_string(),
        projects,
        task_end,
        tasks,
        ideas: ideas::active(&connection)?,
        start_requests,
        profile_sets,
        task_recipes,
        recipe_schedules,
        production_role_restrictions,
        capabilities,
        active_sessions,
        controls,
        guidance,
        check_suites,
        checks,
        switches,
        recovery,
        history,
        resources,
        instance_settings: serde_json::json!({"version":instance_settings.0,"auto_resume_eligible":instance_settings.1,"updated_at":instance_settings.2}),
        restart_candidates,
        permission_requests,
        permission_rules,
        trip_setups,
        trip_explorer,
        trip_lanes,
        trip_checks,
        trip_task_verification,
        decisions,
        continuation_actions,
        task_actions,
        attention,
        provider_validation,
        scoped_writer_probes: true,
        workflow_execution,
    })
}

fn backlog_readiness_decision(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    task: &TaskDto,
    start_baseline: Option<&str>,
) -> Result<DecisionExplanation> {
    let single_agent =
        task_family(connection, &task.id)? == crate::domain::WorkflowFamily::SingleAgent;
    let project = if single_agent {
        Ok(())
    } else {
        crate::trip::require_project_ready(connection, &task.project_id).and_then(|()| {
            project_setup::require_trip_choice(connection, &task.project_id, &task.id)
        })
    };
    let scope = validate_task(&task.title, &task.acceptance_criteria).and_then(|()| {
        if single_agent && task.acceptance_criteria.is_empty() {
            bail!("A Single agent task needs at least one acceptance criterion so its result can account for it")
        }
        Ok(())
    });
    let configured: i64 = if single_agent {
        0
    } else {
        connection.query_row(
        "SELECT COUNT(DISTINCT role)
         FROM role_settings WHERE task_id=?1 AND role IN
         ('manager','explorer','plan_reviewer','implementer','code_reviewer','final_verifier')
         AND revision=(SELECT MAX(latest.revision) FROM role_settings latest
                       WHERE latest.task_id=role_settings.task_id AND latest.role=role_settings.role)",
        params![task.id], |row| row.get(0),
        )?
    };
    let prerequisite =
        |code: &str, state: DecisionEvidenceState, message: Option<String>| DecisionPrerequisite {
            code: code.into(),
            state,
            owner: DecisionOwner::Human,
            evidence: serde_json::json!({"task_id":task.id,"project_id":task.project_id}),
            message,
        };
    let prerequisites = if single_agent {
        let problem = start::reviewed_branch(connection, &task.project_id, &task.id)
            .and_then(|_| single_agent_selection_problem(connection, bundles, &task.id, false))
            .unwrap_or_else(|error| Some(format!("{error:#}")));
        vec![
            prerequisite(
                "task.valid_scope",
                if scope.is_ok() {
                    DecisionEvidenceState::Satisfied
                } else {
                    DecisionEvidenceState::Missing
                },
                scope.as_ref().err().map(|error| format!("{error:#}")),
            ),
            prerequisite(
                "task.single_agent_admission",
                if problem.is_none() {
                    DecisionEvidenceState::Satisfied
                } else {
                    DecisionEvidenceState::Missing
                },
                problem,
            ),
        ]
    } else {
        vec![
        prerequisite("task.project_ready", if project.is_ok() { DecisionEvidenceState::Satisfied } else { DecisionEvidenceState::Missing }, project.as_ref().err().map(|error| format!("{error:#}"))),
        prerequisite("task.start_baseline_current", if start_baseline.is_none() { DecisionEvidenceState::Satisfied } else { DecisionEvidenceState::Stale }, start_baseline.map(str::to_owned)),
        prerequisite("task.valid_scope", if scope.is_ok() { DecisionEvidenceState::Satisfied } else { DecisionEvidenceState::Missing }, scope.as_ref().err().map(|error| format!("{error:#}"))),
        prerequisite("task.six_role_settings", if configured == 6 { DecisionEvidenceState::Satisfied } else { DecisionEvidenceState::Missing }, (configured != 6).then(|| format!("{configured} of six team members are set. Open the task, choose a team preset and select Queue task."))),
        prerequisite("task.profile_activation_and_runtime", DecisionEvidenceState::Unknown, Some("Exact project-default or task-override activation and current runtime capability are checked by Queue task".into())),
        ]
    };
    let blocker = prerequisites
        .iter()
        .find(|item| {
            matches!(
                item.state,
                DecisionEvidenceState::Missing | DecisionEvidenceState::Stale
            )
        })
        .cloned();
    let enabled = blocker.is_none();
    let binding = DecisionActionBinding {
        project_id: Some(task.project_id.clone()),
        task_id: Some(task.id.clone()),
        expected_task_version: Some(task.version),
        ..DecisionActionBinding::default()
    };
    Ok(DecisionExplanation {
        decision_schema: 1, reason_code: "task.backlog_readiness".into(),
        disposition: DecisionDisposition::Waiting,
        subject: DecisionSubject { project_id: Some(task.project_id.clone()), task_id: Some(task.id.clone()), ..DecisionSubject::default() },
        observed_revision: DecisionObservedRevision { task_version: Some(task.version), ..DecisionObservedRevision::default() },
        primary_blocker: blocker.clone(), prerequisites,
        ownership: DecisionOwnership { owner: DecisionOwner::Human, state: "recorded_task_status".into(), binding: binding.clone() },
        next_action: Some(DecisionNextAction {
            operation: if project.is_ok() { "make_ready" } else { "inspect_project" }.into(),
            enabled: enabled || project.is_err(), owner: DecisionOwner::Human, binding,
            accounting_note: Some(if single_agent {
                "Queue task rechecks the repository baseline, task scope, selected configuration and profile admission"
            } else {
                "Queue task rechecks project, scope, six settings, activations, and current runtime authority"
            }.into()),
        }),
        control_policy: DecisionControlPolicy {
            allowed_controls: if enabled { vec!["make_ready".into()] } else if project.is_err() { vec!["inspect_project".into()] } else { Vec::new() },
            disabled_reason_code: blocker.map(|item| item.code),
        },
    })
}

fn continuation(
    kind: ContinuationActionKind,
    enabled: bool,
    reason: impl Into<String>,
    owner: &str,
    waiting_for: Option<&str>,
    since: Option<String>,
    deadline_at: Option<String>,
    operation: &str,
    binding: serde_json::Value,
    accounting_note: Option<&str>,
) -> ContinuationAction {
    ContinuationAction {
        kind,
        enabled,
        reason: reason.into(),
        owner: owner.to_owned(),
        waiting_for: waiting_for.map(str::to_owned),
        since,
        deadline_at,
        operation: operation.to_owned(),
        binding,
        accounting_note: accounting_note.map(str::to_owned),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ReviewerFreshRoute {
    NotReviewer,
    Eligible,
    AllowanceExtendable,
    AllowanceExhausted,
    Stale,
    FinalFreshOnly,
}

fn reviewer_fresh_route(
    tasks: &[TaskDto],
    session: &serde_json::Value,
    detail: &serde_json::Value,
) -> ReviewerFreshRoute {
    let role = session.get("role").and_then(serde_json::Value::as_str);
    if role == Some("final_verifier") {
        return ReviewerFreshRoute::FinalFreshOnly;
    }
    let Some((review_kind, candidate_key)) = (match role {
        Some("plan_reviewer") => Some(("plan", "plan_hash")),
        Some("code_reviewer") => Some(("code", "candidate_hash")),
        _ => None,
    }) else {
        return ReviewerFreshRoute::NotReviewer;
    };
    let task_id = session.get("task_id").and_then(serde_json::Value::as_str);
    let attempt_id = session
        .get("attempt_id")
        .and_then(serde_json::Value::as_str);
    let session_id = session.get("id").and_then(serde_json::Value::as_str);
    let generation_id = session
        .get("role_generation_id")
        .and_then(serde_json::Value::as_str);
    let review_id = detail
        .get("review_request_id")
        .and_then(serde_json::Value::as_str);
    let candidate = detail.get(candidate_key);
    let Some(task) = tasks.iter().find(|task| Some(task.id.as_str()) == task_id) else {
        return ReviewerFreshRoute::Stale;
    };
    if task
        .active_attempt
        .as_ref()
        .and_then(|attempt| attempt.get("id"))
        .and_then(serde_json::Value::as_str)
        != attempt_id
    {
        return ReviewerFreshRoute::Stale;
    }
    let current_review = task.reviews.iter().find(|review| {
        review.get("id").and_then(serde_json::Value::as_str) == review_id
            && review.get("kind").and_then(serde_json::Value::as_str) == Some(review_kind)
            && review.get("session_id").and_then(serde_json::Value::as_str) == session_id
            && review
                .get("role_generation_id")
                .and_then(serde_json::Value::as_str)
                == generation_id
            && review
                .get("delivery_state")
                .and_then(serde_json::Value::as_str)
                == Some("delivered")
            && review.get("candidate_hash") == candidate
            && review.get("settings_revision") == detail.get("config_revision")
    });
    if current_review.is_none() {
        return ReviewerFreshRoute::Stale;
    }
    if task.review_budgets.iter().any(|budget| {
        budget.get("attempt_id").and_then(serde_json::Value::as_str) == attempt_id
            && budget.get("kind").and_then(serde_json::Value::as_str) == Some(review_kind)
            && budget
                .get("remaining")
                .and_then(serde_json::Value::as_i64)
                .is_some_and(|remaining| remaining > 0)
    }) {
        ReviewerFreshRoute::Eligible
    } else if task
        .active_attempt
        .as_ref()
        .and_then(|attempt| attempt.get("final_repair_round"))
        .and_then(serde_json::Value::as_i64)
        == Some(0)
        && task.review_budgets.iter().any(|budget| {
            budget.get("attempt_id").and_then(serde_json::Value::as_str) == attempt_id
                && budget.get("kind").and_then(serde_json::Value::as_str) == Some(review_kind)
                && budget
                    .get("initial_allowance")
                    .and_then(serde_json::Value::as_i64)
                    .zip(
                        budget
                            .get("extension_allowance")
                            .and_then(serde_json::Value::as_i64),
                    )
                    .is_some_and(|(initial, extension)| {
                        initial
                            .checked_add(extension)
                            .is_some_and(|total| total < i64::MAX)
                    })
        })
    {
        ReviewerFreshRoute::AllowanceExtendable
    } else {
        ReviewerFreshRoute::AllowanceExhausted
    }
}

fn session_generation_is_current(
    tasks: &[TaskDto],
    trip_lanes: &[serde_json::Value],
    session: &serde_json::Value,
) -> bool {
    let (Some(task_id), Some(attempt_id), Some(role), Some(generation_id)) = (
        session.get("task_id").and_then(serde_json::Value::as_str),
        session
            .get("attempt_id")
            .and_then(serde_json::Value::as_str),
        session.get("role").and_then(serde_json::Value::as_str),
        session
            .get("role_generation_id")
            .and_then(serde_json::Value::as_str),
    ) else {
        return false;
    };
    let Some(task) = tasks.iter().find(|task| task.id == task_id) else {
        return false;
    };
    if task
        .active_attempt
        .as_ref()
        .and_then(|attempt| attempt.get("id"))
        .and_then(serde_json::Value::as_str)
        != Some(attempt_id)
    {
        return false;
    }
    if !matches!(
        session
            .get("generation_status")
            .and_then(serde_json::Value::as_str),
        Some("running" | "exited" | "launch_reserved" | "stopping")
    ) {
        return false;
    }
    if session
        .get("has_newer_generation")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        || session
            .get("has_newer_generation")
            .and_then(serde_json::Value::as_i64)
            == Some(1)
    {
        return false;
    }
    let lane_id = session
        .get("lane_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("default");
    if role == "implementer" && lane_id != "default" {
        return trip_lanes.iter().any(|lane| {
            lane.get("id").and_then(serde_json::Value::as_str) == Some(lane_id)
                && lane.get("attempt_id").and_then(serde_json::Value::as_str) == Some(attempt_id)
                && lane
                    .get("effective_generation_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(generation_id)
        });
    }
    task.role_settings.iter().any(|setting| {
        setting.get("role").and_then(serde_json::Value::as_str) == Some(role)
            && setting.get("revision") == session.get("config_revision")
            && setting
                .get("effective_generation_id")
                .and_then(serde_json::Value::as_str)
                == Some(generation_id)
    })
}

fn native_resume_is_fenced(
    controls: &[serde_json::Value],
    switches: &[serde_json::Value],
    session: &serde_json::Value,
) -> bool {
    if session
        .get("failure_stop_fenced")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        return true;
    }
    let (Some(session_id), Some(attempt_id), Some(generation_id)) = (
        session.get("id").and_then(serde_json::Value::as_str),
        session
            .get("attempt_id")
            .and_then(serde_json::Value::as_str),
        session
            .get("role_generation_id")
            .and_then(serde_json::Value::as_str),
    ) else {
        return false;
    };
    let manager_stop_fenced = controls.iter().any(|control| {
        control
            .get("attempt_id")
            .and_then(serde_json::Value::as_str)
            == Some(attempt_id)
            && control.get("kind").and_then(serde_json::Value::as_str) == Some("manager_stop")
            && control.get("state").and_then(serde_json::Value::as_str) == Some("held")
            && control
                .get("payload")
                .and_then(|payload| payload.get("manager_session_id"))
                .and_then(serde_json::Value::as_str)
                == Some(session_id)
    });
    let manager_change_fenced = controls.iter().any(|control| {
        control
            .get("attempt_id")
            .and_then(serde_json::Value::as_str)
            == Some(attempt_id)
            && control.get("kind").and_then(serde_json::Value::as_str) == Some("manager_change")
            && !matches!(
                control.get("state").and_then(serde_json::Value::as_str),
                Some("finished" | "cancelled" | "superseded" | "rejected" | "failed")
            )
            && control
                .get("payload")
                .and_then(|payload| payload.get("old_generation_id"))
                .and_then(serde_json::Value::as_str)
                == Some(generation_id)
    });
    manager_stop_fenced
        || manager_change_fenced
        || switches.iter().any(|switch| {
            switch.get("attempt_id").and_then(serde_json::Value::as_str) == Some(attempt_id)
                && switch
                    .get("old_generation_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(generation_id)
                && !matches!(
                    switch.get("state").and_then(serde_json::Value::as_str),
                    Some("completed" | "cancelled" | "superseded")
                )
        })
}

fn observed_resume_identity_is_complete(detail: &serde_json::Value) -> bool {
    let Some(identity) = detail
        .get("observed_identity")
        .and_then(serde_json::Value::as_object)
    else {
        return false;
    };
    ["provider", "executable_version", "role", "model", "effort"]
        .iter()
        .all(|field| {
            identity
                .get(*field)
                .and_then(serde_json::Value::as_str)
                .is_some_and(|value| !value.is_empty())
        })
        && identity.get("mode").and_then(serde_json::Value::as_str) == Some("interactive_pty")
        && detail
            .get("observed_capability_key")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| !value.is_empty())
}

fn observed_resume_capability_is_current_supported(
    capabilities: &[serde_json::Value],
    detail: &serde_json::Value,
) -> bool {
    if !observed_resume_identity_is_complete(detail) {
        return false;
    }
    let Some(identity) = detail
        .get("observed_identity")
        .and_then(serde_json::Value::as_object)
    else {
        return false;
    };
    capabilities.iter().any(|capability| {
        capability.get("provider") == identity.get("provider")
            && capability.get("version") == identity.get("executable_version")
            && capability.get("role") == identity.get("role")
            && capability.get("mode") == identity.get("mode")
            && capability.get("config_hash") == detail.get("observed_capability_key")
            && capability["status"] == "supported"
            && capability["proof"]
                .as_object()
                .is_some_and(|proof| !proof.is_empty())
    })
}

fn observed_resume_profile_is_current(
    tasks: &[TaskDto],
    session: &serde_json::Value,
    detail: &serde_json::Value,
) -> bool {
    if !observed_resume_identity_is_complete(detail) {
        return false;
    }
    let (Some(identity), Some(task_id), Some(role)) = (
        detail
            .get("observed_identity")
            .and_then(serde_json::Value::as_object),
        session.get("task_id").and_then(serde_json::Value::as_str),
        session.get("role").and_then(serde_json::Value::as_str),
    ) else {
        return false;
    };
    if identity.get("role").and_then(serde_json::Value::as_str) != Some(role) {
        return false;
    }
    let Some(task) = tasks.iter().find(|task| task.id == task_id) else {
        return false;
    };
    task.role_settings.iter().any(|setting| {
        setting.get("role").and_then(serde_json::Value::as_str) == Some(role)
            && setting.get("revision") == session.get("config_revision")
            && setting
                .get("config")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|profile| {
                    profile.get("provider") == identity.get("provider")
                        && profile.get("model") == identity.get("model")
                        && profile.get("effort") == identity.get("effort")
                })
    })
}

fn permanent_resume_rejection_is_current(
    tasks: &[TaskDto],
    trip_lanes: &[serde_json::Value],
    capabilities: &[serde_json::Value],
    rejection_created_at: Option<&str>,
    detail: &serde_json::Value,
    session: &serde_json::Value,
) -> bool {
    if !session_generation_is_current(tasks, trip_lanes, session) {
        return false;
    }
    match detail.get("category").and_then(serde_json::Value::as_str) {
        Some(
            "provider_compatibility_unsupported"
            | "provider_compatibility_contract_changed"
            | "provider_compatibility_invalid_manifest",
        ) => {
            // A proved replacement does not make an unsupported or changed frozen session resumable.
            if detail.get("category").and_then(serde_json::Value::as_str)
                == Some("provider_compatibility_invalid_manifest")
            {
                let replacement_proved = capabilities.iter().any(|capability| {
                    let (Some(rejected_at), Some(proof)) =
                        (rejection_created_at, capability.get("proof"))
                    else {
                        return false;
                    };
                    if capability.get("status").and_then(serde_json::Value::as_str)
                        != Some("supported")
                        || capability.get("provider") != session.get("provider")
                        || capability.get("role") != session.get("role")
                        || capability
                            .get("checked_at")
                            .and_then(serde_json::Value::as_str)
                            .is_none_or(|checked| checked <= rejected_at)
                        || proof.get("compatibility").is_none()
                    {
                        return false;
                    }
                    let candidate = serde_json::json!({
                        "observed_capability_key":capability.get("config_hash"),
                        "observed_identity":{
                            "provider":capability.get("provider"),
                            "executable_version":capability.get("version"),
                            "role":capability.get("role"),
                            "model":proof.get("model"),
                            "effort":proof.get("effort"),
                            "mode":"interactive_pty"
                        }
                    });
                    observed_resume_profile_is_current(tasks, session, &candidate)
                        && observed_resume_capability_is_current_supported(capabilities, &candidate)
                });
                return !replacement_proved;
            }
            let Some(observed_key) = detail
                .get("observed_capability_key")
                .and_then(serde_json::Value::as_str)
            else {
                return true;
            };
            let capability_current = session
                .get("capability_current")
                .and_then(serde_json::Value::as_bool)
                == Some(true);
            !capability_current
                || session
                    .get("current_capability_key")
                    .and_then(serde_json::Value::as_str)
                    != Some(observed_key)
        }
        Some("frozen_runtime_identity_changed") => detail
            .get("frozen_capability_key")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| !value.is_empty()),
        Some(_) | None => true,
    }
}

const PROVIDER_RECHECK_GUIDANCE: &str = "Open Providers and check for compatibility updates. Then open the task to review access before starting a new session.";

fn permanent_resume_rejection_route(
    category: &str,
) -> (
    ContinuationActionKind,
    bool,
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
) {
    match category {
        "provider_compatibility_invalid_manifest" => (
            ContinuationActionKind::TerminalIncomplete, false,
            "AgentPane's built-in agent support information is invalid. Update AgentPane.",
            "external", "terminal_incomplete", Some("No retry is available from this release."),
        ),
        "provider_compatibility_unsupported" | "provider_compatibility_contract_changed" => (
            ContinuationActionKind::ReplaceStaleAuthority, false,
            PROVIDER_RECHECK_GUIDANCE,
            "human", "replace_stale_authority", Some("A new session can start only after the profile is verified."),
        ),
        "resume_spent" | "authority_consumed" => (
            ContinuationActionKind::AuthorizationRequired,
            false,
            "This session's approval has already been used, so it cannot be resumed. A new approval is needed before the role can continue.",
            "external",
            "authorization_required",
            Some("AgentPane never reuses an approval that was already used."),
        ),
        "profile_authority_changed"
        | "native_history_unavailable"
        | "hook_trust_unavailable"
        | "invocation_provenance_missing"
        | "stale_generation"
        | "stale_review_or_scope" => (
            ContinuationActionKind::ReplaceStaleAuthority,
            true,
            "This session can't be resumed. Review the role's current settings and approve a replacement session.",
            "human",
            "replace_stale_authority",
            Some("A replacement is a new session that you approve separately."),
        ),
        _ => (
            ContinuationActionKind::TerminalIncomplete,
            false,
            "This session can't be resumed for a reason this version of AgentPane doesn't recognize.",
            "external",
            "terminal_incomplete",
            Some("Keep the record and ask the person who manages this installation before replacing the session."),
        ),
    }
}

const NATIVE_TURN_TEXT_LIMIT: usize = 2048;

pub(crate) fn fold_observed_usage(
    usage: &mut crate::domain::ObservedUsage,
    sum: &mut Option<crate::domain::ObservedUsageCounters>,
    row: &rusqlite::Row<'_>,
) -> Result<()> {
    use crate::domain::{ObservedUsageCounters, ObservedUsageStatus};
    let counters = ObservedUsageCounters {
        input_tokens: row.get(0)?,
        cached_input_tokens: row.get(1)?,
        cache_write_input_tokens: row.get(2)?,
        output_tokens: row.get(3)?,
        reasoning_output_tokens: row.get(4)?,
        total_tokens: row.get(5)?,
    };
    usage.observed_responses = usage
        .observed_responses
        .and_then(|count| count.checked_add(1))
        .filter(|count| *count <= crate::domain::MAX_OBSERVED_TOKENS);
    let received_at: String = row.get(7)?;
    if usage
        .last_observed_at
        .as_ref()
        .is_none_or(|last| last < &received_at)
    {
        usage.last_observed_at = Some(received_at);
    }
    if row.get::<_, bool>(6)?
        || !counters.valid()
        || !matches!(
            (
                row.get::<_, String>(8)?.as_str(),
                row.get::<_, String>(9)?.as_str()
            ),
            ("0.157.1", "codex-0.157.1-response-usage-v1")
                | ("0.160.0", "codex-0.160.0-response-usage-v1")
                | (
                    crate::providers::codex::SOURCE_VERSION,
                    crate::providers::codex::USAGE_CONTRACT_REVISION
                )
        )
    {
        usage.status = ObservedUsageStatus::Invalid;
        usage.reason =
            Some("Conflicting or invalid response observations; usage is unavailable.".into());
    }
    if usage.status == ObservedUsageStatus::Invalid {
        usage.counters = None;
        return Ok(());
    }
    *sum = match sum.as_ref() {
        Some(total) => total.checked_add(&counters),
        None => Some(counters),
    };
    if sum.is_none() || usage.observed_responses.is_none() {
        usage.status = ObservedUsageStatus::Invalid;
        usage.reason = Some("Observed usage exceeds the supported display range.".into());
    } else {
        usage.status = ObservedUsageStatus::Observed;
        usage.reason = None;
    }
    Ok(())
}

fn observed_usage(
    connection: &Connection,
    owner_column: &str,
    owner_id: &str,
    accepted_id: Option<&str>,
) -> Result<crate::domain::ObservedUsage> {
    use crate::domain::{ObservedUsage, ObservedUsageCounters, ObservedUsageStatus};
    let mut usage =
        ObservedUsage::unavailable("No response usage has been observed for this scope.");
    let mut statement = connection.prepare(&format!(
        "WITH owned AS (
           SELECT rowid FROM codex_usage_observations
           WHERE {owner_column}=?1 AND (?2 IS NULL OR accepted_hook_event_id=?2)
           UNION
           SELECT rowid FROM codex_usage_observations
           WHERE invalid=1 AND EXISTS(SELECT 1 FROM json_each(conflict_owners_json) owner
               WHERE json_extract(owner.value,'$.{owner_column}')=?1
                 AND (?2 IS NULL OR json_extract(owner.value,'$.accepted_hook_event_id')=?2))
         )
         SELECT input_tokens,cached_input_tokens,cache_write_input_tokens,output_tokens,
            reasoning_output_tokens,total_tokens,invalid,received_at,source_version,contract_revision
         FROM codex_usage_observations WHERE rowid IN (SELECT rowid FROM owned)"
    ))?;
    let mut rows = statement.query(params![owner_id, accepted_id])?;
    let mut sum: Option<ObservedUsageCounters> = None;
    while let Some(row) = rows.next()? {
        fold_observed_usage(&mut usage, &mut sum, row)?;
    }
    if usage.status == ObservedUsageStatus::Observed {
        usage.counters = sum;
    }
    Ok(usage)
}

fn session_observed_usage(
    connection: &Connection,
    session_id: &str,
    provider: crate::domain::Provider,
    accepted_id: Option<&str>,
) -> Result<crate::domain::SessionObservedUsage> {
    use crate::domain::{ObservedUsage, SessionObservedUsage};
    let unavailable_provider = match provider {
        crate::domain::Provider::Codex => None,
        crate::domain::Provider::Claude => Some("Claude"),
        crate::domain::Provider::Agy => Some("AGY"),
    };
    if let Some(name) = unavailable_provider {
        let mut unavailable =
            ObservedUsage::unavailable(&format!("Observed usage is not supported for {name} yet."));
        unavailable.source = format!("{name} usage unavailable");
        return Ok(SessionObservedUsage {
            current_turn: unavailable.clone(),
            session: unavailable,
        });
    }
    Ok(SessionObservedUsage {
        current_turn: match accepted_id {
            Some(id) => observed_usage(connection, "session_id", session_id, Some(id))?,
            None => ObservedUsage::unavailable("No current accepted turn is available."),
        },
        session: observed_usage(connection, "session_id", session_id, None)?,
    })
}

/// CTEs over one session's current invocation: its trusted hooks after that
/// invocation's own SessionStart, and the newest accepted UserPromptSubmit.
/// Only hooks that ingestion kept as trusted keep their event names.
pub(crate) const CURRENT_TURN_HOOKS_SQL: &str = "invocation AS (
       SELECT s.id,s.role_generation_id,s.native_session_id,s.status,
              CASE WHEN ri.id IS NULL THEN s.initial_hook_event_boundary_rowid
                   ELSE ri.hook_event_boundary_rowid END AS boundary
       FROM sessions s
       LEFT JOIN resume_invocations ri
         ON ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
       WHERE s.id=?1 AND s.native_session_id IS NOT NULL
     ),
     invocation_start AS (
       SELECT MIN(start.rowid) AS hook_rowid FROM hook_events start JOIN invocation i
         ON start.session_id=i.id AND start.role_generation_id=i.role_generation_id
        AND start.native_session_id=i.native_session_id
       WHERE start.event_name='SessionStart' AND start.rowid>i.boundary
     ),
     current_hooks AS (
       SELECT h.rowid AS hook_rowid,h.id,h.event_name,h.payload_json,h.received_at
       FROM hook_events h JOIN invocation i ON h.session_id=i.id
       WHERE h.role_generation_id=i.role_generation_id
         AND h.native_session_id=i.native_session_id
         AND h.rowid>(SELECT hook_rowid FROM invocation_start)
     ),
     accepted AS (
       SELECT hook_rowid,id,payload_json,received_at FROM current_hooks
       WHERE event_name='UserPromptSubmit' ORDER BY hook_rowid DESC LIMIT 1
     )";

/// A hook carrying a provider `prompt_id` other than the accepted turn's
/// belongs to an earlier turn that arrived late; without both ids, arrival
/// order is the only evidence.
pub(crate) fn belongs_to_accepted_turn(alias: &str) -> String {
    format!(
        "(json_type({alias}.payload_json,'$.prompt_id') IS NOT 'text'
          OR (SELECT json_type(payload_json,'$.prompt_id') FROM accepted) IS NOT 'text'
          OR json_extract({alias}.payload_json,'$.prompt_id')=
             (SELECT json_extract(payload_json,'$.prompt_id') FROM accepted))"
    )
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum ReportRequirement {
    ManagerPlan,
    ImplementerCandidate {
        plan_hash: String,
    },
    Explorer {
        decision_id: String,
    },
    Review {
        request_id: String,
        kind: String,
        candidate_hash: String,
    },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ReportReminderBinding {
    pub session_id: String,
    pub role_generation_id: String,
    pub attempt_id: String,
    pub role: RoleKind,
    pub transcript_epoch: String,
    pub resume_invocation_id: Option<String>,
    pub accepted_hook_event_id: String,
    pub stop_hook_event_id: String,
    pub authority: serde_json::Value,
    pub requirement: ReportRequirement,
}

pub(crate) fn report_reminder_turn(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<(String, String)>> {
    Ok(connection.query_row(
        &format!(
            "WITH {CURRENT_TURN_HOOKS_SQL}
             SELECT accepted.id,stop.id FROM accepted JOIN current_hooks stop
               ON stop.event_name='Stop' AND stop.hook_rowid>accepted.hook_rowid
             WHERE {} AND EXISTS(SELECT 1 FROM audit_events audit
               WHERE audit.event_code='provider.hook.received' AND audit.actor_kind='hook'
                 AND audit.entity_id=?1 AND audit.actor_id=(SELECT role_generation_id FROM invocation)
                 AND json_extract(audit.detail_json,'$.hook_event_id')=stop.id
                 AND json_type(audit.detail_json,'$.safe_idle_boundary')='true')
               AND NOT EXISTS(SELECT 1 FROM current_hooks later
                 WHERE later.hook_rowid>stop.hook_rowid
                   AND later.event_name NOT IN ('Notification','SubagentStop'))
             ORDER BY stop.hook_rowid DESC LIMIT 1",
            belongs_to_accepted_turn("stop")
        ),
        params![session_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?)
}

pub(crate) fn report_reminder_binding(
    connection: &Connection,
    session_id: &str,
    guidance_id: Option<&str>,
) -> Result<Option<ReportReminderBinding>> {
    // A quiet interactive Manager may be waiting for the operator. Only a
    // current workflow obligation can prompt this bridge automatically.
    if crate::store::interactive_codex_manager(connection, session_id)? {
        return Ok(None);
    }
    let row: Option<(String, String, String, String, Option<String>, String)> = connection.query_row(
        &format!(
            "SELECT g.id,a.id,g.role,s.transcript_epoch,
               (SELECT ri.id FROM resume_invocations ri WHERE ri.session_id=s.id
                 AND ri.transcript_epoch=s.transcript_epoch ORDER BY ri.resume_ordinal DESC LIMIT 1),
               json_object('project_version',p.version,'task_version',t.version,
                 'settings_revision',rs.revision,'settings',json(rs.config_json),
                 'configuration_revision',a.configuration_revision,'configuration_hash',a.configuration_hash,
                 'scope_hash',a.scope_hash,'plan_hash',a.plan_hash,'candidate_hash',a.candidate_hash,
                 'workflow_hash',a.workflow_hash,'authority_generation',g.authority_generation,
                 'project_config_revision',project_state.active_config_revision_id,
                 'project_config',json(project_config.config_json),
                 'launch_config',json(s.launch_config_json),'process_identity',s.process_identity_json,
                 'capability_key',s.capability_key,'native_session_id',s.native_session_id)
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id
             JOIN trip_project_state project_state ON project_state.project_id=p.id
             LEFT JOIN trip_config_revisions project_config ON project_config.id=project_state.active_config_revision_id
             JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role
               AND rs.effective_generation_id=g.id AND rs.revision=g.config_revision
             WHERE s.id=?1 AND s.status='running' AND s.launch_state='started'
               AND g.status='running' AND s.lane_id=g.lane_id AND g.lane_id='default'
               AND g.role IN ('manager','explorer','implementer','plan_reviewer','code_reviewer')
               AND s.setup_permit_id IS NULL AND s.validation_cell IS NULL
               AND a.setup_operation_id IS NULL AND p.internal_purpose IS NULL
               AND s.process_identity_json IS NOT NULL AND s.native_session_id IS NOT NULL
               AND (s.readiness_state='idle_candidate' OR (s.readiness_state='idle_verified'
                 AND EXISTS(SELECT 1 FROM guidance_messages own WHERE own.id=?2
                   AND own.role_generation_id=g.id AND own.delivery_session_id=s.id
                   AND own.delivery_transcript_epoch=s.transcript_epoch
                   AND own.state IN ('delivery_reserved','written_awaiting_submit'))))
               AND json_type(p.settings_json,'$.role_report_reminders')='true'
               AND t.archived_at IS NULL AND t.lifecycle='in_progress' AND t.attention='none'
               AND a.status='running' AND a.legacy_migration_required=0
               AND a.workflow_version=?3 AND a.workflow_hash=?4
               AND project_state.readiness='ready' AND project_state.workflow_id=?3
               AND project_state.package_version=?5 AND project_state.upstream_source_hash=?6
               AND project_state.overlay_hash=?7
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)
               AND EXISTS(SELECT 1 FROM role_credentials rc WHERE rc.role_generation_id=g.id
                 AND rc.revoked_at IS NULL AND EXISTS(SELECT 1 FROM json_each(rc.permissions_json)
                   WHERE value='report_result'))
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
                 AND c.state NOT IN ('finished','cancelled','superseded','rejected'))
               AND NOT EXISTS(SELECT 1 FROM recovery_records r WHERE r.state='attention_required'
                 AND (r.attempt_id=a.id OR r.id='database-restore-hold'))
               AND NOT EXISTS(SELECT 1 FROM switch_intents sw WHERE sw.attempt_id=a.id
                 AND sw.state NOT IN {switch_settled})
               AND NOT EXISTS(SELECT 1 FROM restart_candidates restart WHERE restart.attempt_id=a.id
                 AND restart.state IN ('pending_reconciliation','admitting'))
               AND NOT EXISTS(SELECT 1 FROM permission_requests pr JOIN sessions ps ON ps.id=pr.session_id
                 JOIN role_generations pg ON pg.id=ps.role_generation_id
                 WHERE pg.attempt_id=a.id AND {})
               AND NOT EXISTS(SELECT 1 FROM guidance_messages pending WHERE pending.attempt_id=a.id
                 AND pending.id IS NOT ?2
                 AND pending.state IN ('queued','delivery_reserved','written_awaiting_submit','delivery_unknown'))
               AND NOT EXISTS(SELECT 1 FROM input_leases lease JOIN sessions ls ON ls.id=lease.session_id
                 JOIN role_generations lg ON lg.id=ls.role_generation_id
                 WHERE lg.attempt_id=a.id AND lease.revoked_at IS NULL
                   AND julianday(lease.expires_at)>julianday('now')
                   AND (?2 IS NULL OR lease.session_id!=s.id OR lease.owner_id!='guidance:'||?2))
               AND NOT EXISTS(SELECT 1 FROM check_runs checks WHERE checks.attempt_id=a.id
                 AND checks.status IN ('running','launch_reserved','launch_ambiguous','recovery_required'))
               AND NOT EXISTS(SELECT 1 FROM freeze_intents freeze WHERE freeze.attempt_id=a.id
                 AND freeze.state IN ('reserved','capturing','recovery_required'))
               AND NOT EXISTS(SELECT 1 FROM rework_intents rework WHERE rework.new_attempt_id=a.id
                 AND rework.state IN ('reserved','materializing','recovery_required'))",
            crate::permissions::ACTIONABLE_REQUEST_SQL,
            switch_settled = crate::store::SWITCH_SETTLED_STATES_SQL
        ),
        params![session_id, guidance_id, crate::trip::WORKFLOW_ID,
            crate::workflow_resources::workflow_hash(), crate::trip::PACKAGE_VERSION,
            crate::trip::source_hash(), crate::trip::overlay_hash()],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).optional()?;
    let Some((generation, attempt, role, epoch, resume, authority)) = row else {
        return Ok(None);
    };
    let role = role.parse::<RoleKind>().map_err(|error| anyhow!(error))?;
    if role == RoleKind::FinalReviewer
        || crate::store::failure_stop_fence(connection, &attempt)?.is_some()
        || crate::store::provider_failure_hold_for_session(connection, session_id)?.is_some()
    {
        return Ok(None);
    }
    crate::trip::require_attempt_ready(connection, &attempt, None)?;
    let Some((accepted, stop)) = report_reminder_turn(connection, session_id)? else {
        return Ok(None);
    };
    let Some(requirement) = missing_report_requirement(
        connection,
        &attempt,
        &generation,
        session_id,
        role,
        &accepted,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(ReportReminderBinding {
        session_id: session_id.to_owned(),
        role_generation_id: generation,
        attempt_id: attempt,
        role,
        transcript_epoch: epoch,
        resume_invocation_id: resume,
        accepted_hook_event_id: accepted,
        stop_hook_event_id: stop,
        authority: serde_json::from_str(&authority)?,
        requirement,
    }))
}

fn missing_report_requirement(
    connection: &Connection,
    attempt_id: &str,
    generation: &str,
    session_id: &str,
    role: RoleKind,
    accepted_hook_event_id: &str,
) -> Result<Option<ReportRequirement>> {
    let (phase, plan_hash, approved): (String, Option<String>, bool) = connection.query_row(
        "SELECT phase,plan_hash,plan_approved_at IS NOT NULL FROM attempts WHERE id=?1",
        params![attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let requirement = match role {
        RoleKind::FinalReviewer => return Ok(None),
        RoleKind::Manager => {
            let proposed: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
                   AND kind='transition_proposal' AND state='proposed')",
                params![attempt_id],
                |row| row.get(0),
            )?;
            if phase != "planning"
                || plan_hash.is_some()
                || proposed
                || crate::store::eligible_manager_plan(connection, attempt_id, false)?.is_some()
            {
                return Ok(None);
            }
            ReportRequirement::ManagerPlan
        }
        RoleKind::Implementer => {
            if phase != "implementation"
                || !approved
                || crate::store::eligible_implementer_candidate(connection, attempt_id, false)?
                    .is_some()
            {
                return Ok(None);
            }
            let Some(plan_hash) = plan_hash else {
                return Ok(None);
            };
            ReportRequirement::ImplementerCandidate { plan_hash }
        }
        RoleKind::Explorer => {
            let Some((decision_id, owner)) = progression::pending_explorer(connection, attempt_id)?
            else {
                return Ok(None);
            };
            if owner.as_deref() != Some(generation)
                || !matches!(
                    phase.as_str(),
                    "planning" | "implementation" | "code_review" | "checks" | "final_review"
                )
            {
                return Ok(None);
            }
            ReportRequirement::Explorer { decision_id }
        }
        RoleKind::PlanReviewer | RoleKind::CodeReviewer => {
            let (kind, required_phase) = if role == RoleKind::PlanReviewer {
                ("plan", "plan_review")
            } else {
                ("code", "code_review")
            };
            if phase != required_phase {
                return Ok(None);
            }
            let request: Option<(String, String)> = connection.query_row(
                "SELECT r.id,r.candidate_hash FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
                 WHERE r.attempt_id=?1 AND r.role_generation_id=?2 AND r.session_id=?3
                   AND r.review_kind=?4 AND r.delivery_state='delivered'
                   AND r.candidate_hash=CASE WHEN r.review_kind='plan' THEN a.plan_hash ELSE a.candidate_hash END
                   AND NOT EXISTS(SELECT 1 FROM role_results result
                     WHERE result.role_generation_id=r.role_generation_id AND result.session_id=r.session_id
                       AND json_extract(result.metadata_json,'$.review_request_id')=r.id
                       AND json_extract(result.metadata_json,'$.review_kind')=r.review_kind
                       AND json_extract(result.metadata_json,'$.candidate_hash')=r.candidate_hash
                       AND result.created_at>=COALESCE((SELECT MAX(ri.created_at) FROM resume_invocations ri
                         WHERE ri.session_id=r.session_id),(SELECT created_at FROM sessions WHERE id=r.session_id))
                       AND NOT EXISTS(SELECT 1 FROM role_result_supersessions superseded WHERE superseded.role_result_id=result.id)
                       AND NOT EXISTS(SELECT 1 FROM hook_events accepted WHERE accepted.id=?5
                         AND julianday(accepted.received_at)>julianday(result.created_at)))
                 ORDER BY r.rowid DESC LIMIT 1",
                params![attempt_id,generation,session_id,kind,accepted_hook_event_id], |row| Ok((row.get(0)?,row.get(1)?)),
            ).optional()?;
            let Some((request_id, candidate_hash)) = request else {
                return Ok(None);
            };
            return Ok(Some(ReportRequirement::Review {
                request_id,
                kind: kind.into(),
                candidate_hash,
            }));
        }
    };
    if latest_invocation_report(connection, session_id)?.is_some() {
        return Ok(None);
    }
    Ok(Some(requirement))
}

pub(crate) fn failed_session_stop_binding(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<FailedSessionStopBinding>> {
    let row: Option<(String, String, i64, String, String, String)> = connection.query_row(
        &format!("SELECT t.id,a.id,t.version,g.id,s.transcript_epoch,s.process_identity_json
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE s.id=?1 AND s.status='running' AND s.launch_state='started'
           AND s.setup_permit_id IS NULL AND a.setup_operation_id IS NULL
           AND s.process_identity_json IS NOT NULL AND g.status='running'
           AND t.archived_at IS NULL AND t.lifecycle IN ('in_progress','validation')
           AND t.attention='none' AND a.status='running'
           AND a.phase IN ('planning','plan_review','awaiting_plan_approval',
               'awaiting_implementation_authorization','implementation','code_review',
               'checks','final_review','manager_handoff')
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)
           AND (EXISTS(SELECT 1 FROM role_settings rs WHERE rs.task_id=t.id AND rs.role=g.role
                  AND rs.effective_generation_id=g.id AND rs.revision=g.config_revision)
             OR (g.role='implementer' AND g.lane_id!='default' AND EXISTS(
                  SELECT 1 FROM lane_generations lane WHERE lane.lane_id=g.lane_id AND lane.effective_generation_id=g.id)))
           AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
                 AND c.state NOT IN ('finished','cancelled','superseded','rejected'))
           AND NOT EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id AND r.state='attention_required')
           AND NOT EXISTS(SELECT 1 FROM switch_intents sw WHERE sw.attempt_id=a.id
                 AND sw.state NOT IN {switch_settled})", switch_settled = crate::store::SWITCH_SETTLED_STATES_SQL),
        params![session_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).optional()?;
    let Some((
        task_id,
        attempt_id,
        expected_task_version,
        role_generation_id,
        transcript_epoch,
        process,
    )) = row
    else {
        return Ok(None);
    };
    if crate::store::failure_stop_fence(connection, &attempt_id)?.is_some() {
        return Ok(None);
    }
    let (accepted_hook_event_id, failure_source) = if let Some(NativeTurnDto {
        accepted_hook_event_id,
        failure: Some(failure),
        ..
    }) = native_turn(connection, session_id)?
    {
        (
            accepted_hook_event_id,
            crate::domain::ProviderFailureSource::FailureHook {
                failure_hook_event_id: failure.hook_event_id,
            },
        )
    } else if let Some((binding, id, _)) =
        crate::store::current_codex_capacity_for_session(connection, session_id)?
    {
        (
            Some(binding.accepted_hook_id),
            crate::domain::ProviderFailureSource::CodexHistory {
                history_observation_id: id,
            },
        )
    } else {
        return Ok(None);
    };
    Ok(Some(FailedSessionStopBinding {
        task_id,
        attempt_id,
        expected_task_version,
        session_id: session_id.to_owned(),
        role_generation_id,
        transcript_epoch,
        process_identity: serde_json::from_str(&process)?,
        accepted_hook_event_id,
        failure_source,
    }))
}

/// The session's newest native turn in its current invocation. A failure is
/// reported only after the newest UserPromptSubmit and while no later Stop or
/// tool activity shows the turn went on.
fn native_turn(connection: &Connection, session_id: &str) -> Result<Option<NativeTurnDto>> {
    type TurnRow = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let turn: Option<TurnRow> = connection
        .query_row(
            &format!(
                "WITH {CURRENT_TURN_HOOKS_SQL},
                 failure AS (
                   SELECT failed.id,failed.payload_json,failed.received_at FROM current_hooks failed
                   WHERE failed.event_name='StopFailure'
                     AND failed.hook_rowid>COALESCE((SELECT hook_rowid FROM accepted),0)
                     AND {}
                     AND NOT EXISTS(SELECT 1 FROM current_hooks later
                       WHERE later.hook_rowid>failed.hook_rowid
                         AND later.event_name IN ('Stop','PreToolUse','PostToolUse',
                           'PostToolUseFailure','PermissionRequest','PermissionDenied',
                           'SubagentStart','SubagentStop'))
                   ORDER BY failed.hook_rowid LIMIT 1
                 )
                 SELECT (SELECT id FROM accepted),(SELECT received_at FROM accepted),
                        (SELECT id FROM failure),(SELECT payload_json FROM failure),
                        (SELECT received_at FROM failure)
                 FROM invocation WHERE (SELECT hook_rowid FROM invocation_start) IS NOT NULL",
                belongs_to_accepted_turn("failed")
            ),
            params![session_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let Some((accepted_hook_event_id, accepted_at, failure_id, failure_payload, failure_at)) = turn
    else {
        return Ok(None);
    };
    let bounded = |value: &str| {
        value
            .chars()
            .take(NATIVE_TURN_TEXT_LIMIT)
            .collect::<String>()
    };
    let failure = match (failure_id, failure_payload, failure_at) {
        (Some(hook_event_id), Some(payload), Some(observed_at)) => {
            let payload = serde_json::from_str::<serde_json::Value>(&payload)
                .unwrap_or(serde_json::Value::Null);
            let provider_error = payload
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown");
            let details = payload.get("error_details").and_then(|value| match value {
                serde_json::Value::Null => None,
                serde_json::Value::String(text) => Some(bounded(text)),
                other => Some(bounded(&other.to_string())),
            });
            Some(NativeTurnFailureDto {
                hook_event_id,
                kind: NativeTurnFailureKind::from_provider_error(provider_error),
                provider_error: bounded(provider_error),
                details,
                observed_at,
            })
        }
        _ => None,
    };
    Ok(Some(NativeTurnDto {
        accepted_hook_event_id,
        accepted_at,
        failure,
    }))
}

/// The session's newest report from its exact current generation and latest
/// invocation, unless a durable supersession retired it or a trusted accepted
/// turn followed it. Its consumption is the stored workflow fact, not
/// acceptance.
fn latest_invocation_report(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<serde_json::Value>> {
    let report: Option<String> = connection
        .query_row(
            &format!(
                "WITH {CURRENT_TURN_HOOKS_SQL}
                 SELECT json_object('id',result.id,'outcome',result.outcome,
                          'created_at',result.created_at,'consumed_at',result.consumed_at)
                 FROM role_results result
                 JOIN sessions s ON s.id=result.session_id
                   AND s.role_generation_id=result.role_generation_id
                 WHERE s.id=?1
                   AND result.created_at>=COALESCE((SELECT MAX(invocation.created_at)
                     FROM resume_invocations invocation WHERE invocation.session_id=s.id),
                     s.created_at)
                   AND NOT EXISTS(SELECT 1 FROM role_result_supersessions superseded
                                  WHERE superseded.role_result_id=result.id)
                   AND NOT EXISTS(SELECT 1 FROM accepted
                     WHERE julianday(accepted.received_at)>julianday(result.created_at))
                 ORDER BY result.created_at DESC,result.rowid DESC LIMIT 1"
            ),
            params![session_id],
            |row| row.get(0),
        )
        .optional()?;
    report
        .map(|report| serde_json::from_str(&report).context("parse latest invocation report"))
        .transpose()
}

/// The generic wait the provider announced in the session's current turn, if
/// it still stands: the first supported Notification after the newest
/// accepted turn or turn-ending hook. A notification names no tool call, so
/// other tool or subagent activity never retires it; later reminders keep the
/// first one's identity, and an unsupported notification type announces
/// nothing.
pub(crate) fn native_prompt(
    connection: &Connection,
    session_id: &str,
) -> Result<Option<NativePromptDto>> {
    let prompt: Option<(String, String, String)> = connection
        .query_row(
            &format!(
                "WITH {CURRENT_TURN_HOOKS_SQL},
                 wait_start AS (
                   SELECT COALESCE(MAX(ending.hook_rowid),0) AS hook_rowid FROM current_hooks ending
                   WHERE ending.event_name IN ('UserPromptSubmit','Stop','StopFailure','SessionEnd')
                     AND {}
                 )
                 SELECT prompt.id,json_extract(prompt.payload_json,'$.notification_type'),
                        prompt.received_at
                 FROM current_hooks prompt JOIN invocation ON invocation.status='running'
                 WHERE prompt.event_name='Notification' AND json_valid(prompt.payload_json)
                   AND json_extract(prompt.payload_json,'$.notification_type') IN (
                     'permission_prompt','elicitation_dialog','elicitation_url_dialog',
                     'agent_needs_input')
                   AND prompt.hook_rowid>(SELECT hook_rowid FROM wait_start)
                   AND {}
                 ORDER BY prompt.hook_rowid LIMIT 1",
                belongs_to_accepted_turn("ending"),
                belongs_to_accepted_turn("prompt")
            ),
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((hook_event_id, kind, observed_at)) = prompt else {
        return Ok(None);
    };
    Ok(Some(NativePromptDto {
        hook_event_id,
        kind: kind.parse().map_err(|error: String| anyhow!(error))?,
        observed_at,
        dismissed: false,
        dismissal: None,
    }))
}

fn native_prompt_presentation(
    connection: &Connection,
    session_id: &str,
    displayed_boundary: Option<&str>,
) -> Result<Option<NativePromptDto>> {
    let Some(mut prompt) = native_prompt(connection, session_id)? else {
        return Ok(None);
    };
    let row: Option<(String, String, String, String, Option<String>, Option<String>, Option<String>, String, String, String, bool)> = connection.query_row(
        &format!("WITH {CURRENT_TURN_HOOKS_SQL},
         wait_start AS (
           SELECT ending.hook_rowid,ending.id FROM current_hooks ending
           WHERE ending.event_name IN ('UserPromptSubmit','Stop','StopFailure','SessionEnd')
             AND {} ORDER BY ending.hook_rowid DESC LIMIT 1
         ),
         prompts AS (
           SELECT p.* FROM current_hooks p WHERE p.event_name='Notification'
             AND json_valid(p.payload_json) AND json_extract(p.payload_json,'$.notification_type') IN
               ('permission_prompt','elicitation_dialog','elicitation_url_dialog','agent_needs_input')
             AND p.hook_rowid>COALESCE((SELECT hook_rowid FROM wait_start),0) AND {}
         ),
         acknowledged AS (
           SELECT COALESCE(MAX(p.hook_rowid),0) AS frontier FROM prompts p
           JOIN audit_events e ON p.id=json_extract(e.detail_json,'$.displayed_boundary_hook_event_id')
           JOIN sessions s ON s.id=e.entity_id
           WHERE e.entity_kind='session' AND e.entity_id=?1 AND e.actor_kind='human'
             AND e.event_code='session.native_prompt.dismissed'
             AND json_extract(e.detail_json,'$.role_generation_id')=s.role_generation_id
             AND json_extract(e.detail_json,'$.transcript_epoch')=s.transcript_epoch
             AND json_extract(e.detail_json,'$.accepted_hook_event_id') IS (SELECT id FROM accepted)
             AND json_extract(e.detail_json,'$.raw_wait_start_hook_event_id') IS (SELECT id FROM wait_start)
         )
         SELECT a.task_id,a.id,s.role_generation_id,s.transcript_epoch,
                (SELECT id FROM accepted),(SELECT id FROM wait_start),
                (SELECT id FROM prompts WHERE ?2 IS NULL OR id=?2 ORDER BY hook_rowid DESC LIMIT 1),
                p.id,json_extract(p.payload_json,'$.notification_type'),p.received_at,
                p.hook_rowid<=(SELECT frontier FROM acknowledged)
         FROM prompts p JOIN sessions s ON s.id=?1
         JOIN role_generations g ON g.id=s.role_generation_id JOIN attempts a ON a.id=g.attempt_id
         JOIN tasks t ON t.id=a.task_id
         WHERE a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)
           AND t.archived_at IS NULL AND t.lifecycle NOT IN ('done','cancelled')
           AND (EXISTS(SELECT 1 FROM role_settings rs WHERE rs.task_id=t.id AND rs.role=g.role
                  AND rs.effective_generation_id=g.id AND rs.revision=g.config_revision)
             OR (g.role='implementer' AND g.lane_id!='default' AND EXISTS(
                  SELECT 1 FROM lane_generations lane WHERE lane.lane_id=g.lane_id AND lane.effective_generation_id=g.id)))
         ORDER BY CASE WHEN p.hook_rowid>(SELECT frontier FROM acknowledged) THEN 0 ELSE 1 END,p.hook_rowid LIMIT 1",
            belongs_to_accepted_turn("ending"), belongs_to_accepted_turn("p")),
        params![session_id, displayed_boundary],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?,row.get(10)?)),
    ).optional()?;
    if let Some((
        task_id,
        attempt_id,
        role_generation_id,
        transcript_epoch,
        accepted_hook_event_id,
        raw_wait_start_hook_event_id,
        boundary,
        hook_event_id,
        kind,
        observed_at,
        dismissed,
    )) = row
    {
        prompt.hook_event_id = hook_event_id;
        prompt.kind = kind.parse().map_err(|error: String| anyhow!(error))?;
        prompt.observed_at = observed_at;
        prompt.dismissed = dismissed;
        prompt.dismissal = boundary.map(|displayed_boundary_hook_event_id| NativePromptDismissal {
            task_id,
            attempt_id,
            session_id: session_id.to_owned(),
            role_generation_id,
            transcript_epoch,
            accepted_hook_event_id,
            raw_wait_start_hook_event_id,
            displayed_boundary_hook_event_id,
        });
    }
    Ok(Some(prompt))
}

/// Includes exited sessions: a hold outlives the session that recorded it.
fn provider_failure_holds(
    connection: &Connection,
    session_id: &str,
) -> Result<Vec<ProviderFailureHoldDto>> {
    let holds = json_rows(
        connection,
        &format!(
            "SELECT json_object('id',hold.id,'task_id',t.id,'task_version',t.version,
                      'attempt_id',hold.attempt_id,'session_id',hold.session_id,
                      'role_generation_id',hold.role_generation_id,
                      'transcript_epoch',hold.transcript_epoch,
                      'accepted_hook_event_id',hold.accepted_hook_event_id,
                      'failure_hook_event_id',hold.failure_hook_event_id,
                      'source',hold.source,'history_observation_id',hold.history_observation_id,
                      'kind',hold.failure_kind,'attribution',hold.attribution,
                      'created_at',hold.created_at,'expires_at',hold.expires_at)
             FROM provider_failure_holds hold JOIN attempts a ON a.id=hold.attempt_id
             JOIN tasks t ON t.id=a.task_id
             WHERE hold.session_id=?1 AND {}
               AND t.archived_at IS NULL AND t.lifecycle NOT IN ('done','cancelled')
             ORDER BY hold.created_at,hold.rowid",
            crate::store::provider_failure_hold_active("hold")
        ),
        session_id,
    )?;
    holds
        .into_iter()
        .map(|mut hold| {
            let (cause, remedy) =
                native_turn_failure_explanation(json_text(&hold, "kind").unwrap_or("unknown"));
            hold["cause"] = serde_json::json!(cause);
            hold["remedy"] = serde_json::json!(remedy);
            serde_json::from_value(hold).context("parse provider failure hold")
        })
        .collect()
}

/// Plain copy only; identifiers belong in the collapsed technical details.
pub(crate) fn provider_failure_hold_message(
    role: RoleKind,
    kind: NativeTurnFailureKind,
    cooldown: bool,
) -> String {
    let (cause, remedy) = native_turn_failure_explanation(kind.as_str());
    let role = role.label();
    if cooldown {
        format!("The provider reported a failure for {role} ({cause}). AgentPane paused automatic work for this role for a short cooldown of its own, which is not the provider's reset time. {remedy} Work that is already allowed may continue after the cooldown. To end the hold sooner, first confirm the invocation has stopped, then choose Release provider hold on the agent's session; releasing it sends no input.")
    } else {
        format!("The provider reported a failure for {role} ({cause}). This needs your action: AgentPane will not start, resume or send input to this role while the hold stands. {remedy} After the invocation is confirmed stopped, choose Release provider hold on the agent's session; releasing it sends no input. Then open task controls to check whether Continue or Run next is available under the existing checks.")
    }
}

/// How long after AgentPane writes guidance or reserves a resumed turn the
/// dashboard waits for a trusted acceptance before saying it is unconfirmed.
/// It times presentation only; nothing is resent, submitted or relaunched.
pub(crate) const ACCEPTANCE_OBSERVATION_SECONDS: i64 = 30;

/// Guidance written into the session's current invocation and its current
/// resumed invocation, when no trusted `UserPromptSubmit` of that invocation
/// accepted them within the observation bound. A running process, later tool
/// activity or a report is never taken as acceptance.
fn unaccepted_inputs(connection: &Connection, session_id: &str) -> Result<Vec<UnacceptedInputDto>> {
    let bound = format!("-{ACCEPTANCE_OBSERVATION_SECONDS} seconds");
    let mut inputs = {
        let mut statement = connection.prepare(
            "SELECT g.id,g.written_at FROM guidance_messages g
             JOIN sessions s ON s.id=g.delivery_session_id
             WHERE s.id=?1 AND s.status='running' AND g.state='written_awaiting_submit'
               AND g.delivery_transcript_epoch=s.transcript_epoch AND g.written_at IS NOT NULL
               AND julianday(g.written_at)<=julianday('now',?2)
             ORDER BY g.written_at,g.rowid",
        )?;
        let rows = statement
            .query_map(params![session_id, bound], |row| {
                Ok(UnacceptedInputDto {
                    kind: UnacceptedInputKind::Guidance,
                    id: row.get(0)?,
                    since: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let resume = connection
        .query_row(
            &format!(
                "WITH {CURRENT_TURN_HOOKS_SQL}
                 SELECT ri.id,ri.created_at FROM invocation
                 JOIN sessions s ON s.id=invocation.id
                 JOIN resume_invocations ri ON ri.session_id=s.id
                   AND ri.transcript_epoch=s.transcript_epoch
                 WHERE invocation.status='running' AND ri.state='running'
                   AND NOT EXISTS(SELECT 1 FROM accepted)
                   AND julianday(ri.created_at)<=julianday('now',?2)"
            ),
            params![session_id, bound],
            |row| {
                Ok(UnacceptedInputDto {
                    kind: UnacceptedInputKind::Resume,
                    id: row.get(0)?,
                    since: row.get(1)?,
                })
            },
        )
        .optional()?;
    inputs.extend(resume);
    Ok(inputs)
}

const TASK_CONTENT_RECORD_LIMIT: usize = 50;
const TASK_CONTENT_BYTE_LIMIT: usize = 512 * 1024;

/// Changes whenever the current attempt gains a report, its review state
/// changes, rework feedback is recorded, a report is superseded, or anything
/// that decides the current input source changes: a hold is recorded or
/// released, the held attempt changes, or a role generation is added or
/// replaced. The dashboard refetches the task content when it differs.
const TASK_CONTENT_REVISION_SQL: &str = "(SELECT COUNT(*)||':'||COALESCE(MAX(rr.created_at),'')
      FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id
      WHERE rg.attempt_id=a.id)
    ||'|'||(SELECT COUNT(*)||':'||COALESCE(MAX(r.updated_at),'') FROM review_requests r WHERE r.attempt_id=a.id)
    ||'|'||(SELECT COUNT(*) FROM rework_intents ri WHERE ri.new_attempt_id=a.id)
    ||'|'||(SELECT COUNT(*) FROM role_result_supersessions superseded
      JOIN role_generations superseded_generation
        ON superseded_generation.id=superseded.role_generation_id
      WHERE superseded_generation.attempt_id=a.id)
    ||'|'||(SELECT COUNT(*) FROM audit_events hold
      WHERE hold.entity_kind='attempt' AND hold.entity_id=a.id
        AND hold.event_code IN ('attempt.attention.changed','single_agent.attempt.held'))
    ||'|'||CASE WHEN a.status='needs_input'
                 AND (SELECT attention FROM tasks WHERE id=a.task_id)='needs_input'
               THEN a.updated_at ELSE '' END
    ||'|'||(SELECT COUNT(*)||':'||COALESCE(SUM(g.status IN ('replaced','revoked')),0)
      FROM role_generations g WHERE g.attempt_id=a.id)";

const TASK_CONTENT_REPORT_SQL: &str = "SELECT rr.id,rr.created_at,rg.role,rr.outcome,rr.summary,
        CASE WHEN json_type(rr.metadata_json,'$.plan')='text'
             THEN json_extract(rr.metadata_json,'$.plan') END,
        json_extract(rr.metadata_json,'$.review_kind'),
        superseded.superseding_hook_event_id,superseded.created_at
 FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id
 LEFT JOIN role_result_supersessions superseded ON superseded.role_result_id=rr.id";

fn task_content_report(row: &rusqlite::Row<'_>) -> rusqlite::Result<serde_json::Value> {
    let superseded_by_native_turn = row
        .get::<_, Option<String>>(7)?
        .zip(row.get::<_, Option<String>>(8)?)
        .map(|(hook_event_id, superseded_at)| {
            serde_json::json!({"hook_event_id":hook_event_id,"superseded_at":superseded_at})
        });
    Ok(serde_json::json!({
        "kind":"report",
        "id":row.get::<_, String>(0)?,
        "created_at":row.get::<_, String>(1)?,
        "role":row.get::<_, String>(2)?,
        "outcome":row.get::<_, String>(3)?,
        "summary":row.get::<_, String>(4)?,
        "plan":row.get::<_, Option<String>>(5)?,
        "review_kind":row.get::<_, Option<String>>(6)?,
        "superseded_by_native_turn":superseded_by_native_turn,
    }))
}

/// The report behind the attempt's current input hold, resolved by its exact
/// recorded ID only after the coordinator has verified it as the hold's
/// source. Only the bounded question fields are kept: plan text belongs to the
/// plan viewer, and `review_kind` is free metadata irrelevant to a question.
fn current_input_source(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<CurrentInputSourceDto>> {
    let Some(hold) = crate::coordinator::current_input_hold(connection, attempt_id)? else {
        return Ok(None);
    };
    let source = match (hold.source, hold.result_id.as_deref()) {
        (Ok(()), Some(result_id)) => connection
            .query_row(
                &format!("{TASK_CONTENT_REPORT_SQL} WHERE rr.id=?1"),
                params![result_id],
                task_content_report,
            )
            .optional()?
            .map_or(
                CurrentInputSourceState::Unavailable {
                    unavailable_reason: CurrentInputUnavailableReason::Missing,
                },
                |mut report| {
                    report["plan"] = serde_json::Value::Null;
                    report["review_kind"] = serde_json::Value::Null;
                    CurrentInputSourceState::Available { report }
                },
            ),
        (Ok(()), None) => CurrentInputSourceState::Unavailable {
            unavailable_reason: CurrentInputUnavailableReason::NotRecorded,
        },
        (Err(unavailable_reason), _) => CurrentInputSourceState::Unavailable { unavailable_reason },
    };
    Ok(Some(CurrentInputSourceDto {
        attempt_id: attempt_id.to_owned(),
        kind: hold.kind,
        role: hold.role,
        result_id: hold.result_id,
        role_generation_id: hold.role_generation_id,
        source,
    }))
}

/// Readable plans, agent reports and rework feedback for a task's current
/// attempt, oldest first, plus the exact report behind its current input
/// hold. Only presentation text is returned: no metadata beyond the plan, no
/// transcripts, permission details or other attempts. The hold's report is
/// kept first and counts toward the record bound; the serialized response,
/// including that report, never exceeds the byte bound, and history keeps its
/// newest records within what remains.
pub fn task_content(store: &Store, task_id: &str) -> Result<serde_json::Value> {
    let connection = store.lock()?;
    let current: Option<(String, String)> = connection
        .query_row(
            &format!(
                "SELECT a.id,{TASK_CONTENT_REVISION_SQL} FROM attempts a
                 WHERE a.task_id=?1 ORDER BY a.created_at DESC LIMIT 1"
            ),
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((attempt_id, content_revision)) = current else {
        return Ok(serde_json::json!({
            "task_id":task_id,"attempt_id":null,"content_revision":"",
            "records":[],"truncated":false,"current_input":null,
        }));
    };
    let current_input = current_input_source(&connection, &attempt_id)?;
    let bound_report = matches!(
        current_input,
        Some(CurrentInputSourceDto {
            source: CurrentInputSourceState::Available { .. },
            ..
        })
    );
    let mut content = serde_json::json!({
        "task_id":task_id,
        "attempt_id":attempt_id,
        "content_revision":content_revision,
        "records":[],
        "truncated":false,
        "current_input":serde_json::to_value(current_input)?,
    });
    let envelope_bytes = content.to_string().len();
    if envelope_bytes > TASK_CONTENT_BYTE_LIMIT {
        bail!("the report behind this task's question is too large to show");
    }
    let record_limit = TASK_CONTENT_RECORD_LIMIT - usize::from(bound_report);
    let byte_limit = TASK_CONTENT_BYTE_LIMIT - envelope_bytes;
    let mut records = Vec::new();
    {
        let mut statement = connection.prepare(&format!(
            "{TASK_CONTENT_REPORT_SQL} WHERE rg.attempt_id=?1 ORDER BY rr.created_at,rr.id"
        ))?;
        let rows = statement.query_map(params![attempt_id], task_content_report)?;
        for row in rows {
            records.push(row?);
        }
    }
    let rework: Option<(String, String, String)> = connection
        .query_row(
            "SELECT id,created_at,feedback FROM rework_intents WHERE new_attempt_id=?1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((id, created_at, feedback)) = rework {
        records.push(serde_json::json!({
            "kind":"rework_request","id":id,"created_at":created_at,"summary":feedback,
        }));
        records.sort_by(|left, right| {
            json_text(left, "created_at").cmp(&json_text(right, "created_at"))
        });
    }
    let mut truncated = records.len() > record_limit;
    let mut kept = Vec::new();
    let mut bytes = 0;
    for record in records.into_iter().rev().take(record_limit) {
        let separator = usize::from(!kept.is_empty());
        let size = record.to_string().len() + separator;
        if bytes + size > byte_limit {
            truncated = true;
            break;
        }
        bytes += size;
        kept.push(record);
    }
    kept.reverse();
    content["records"] = serde_json::Value::Array(kept);
    content["truncated"] = serde_json::Value::Bool(truncated);
    Ok(content)
}

/// What happened to a held automatic step and what the user can do next.
fn failed_step_reason(
    detail: &serde_json::Value,
    blocked_by: &[serde_json::Value],
    guidance_not_ready: bool,
) -> String {
    if guidance_not_ready {
        return "AgentPane could not deliver instructions to the agent because the task's reviewed instruction files changed or are not ready. Retrying would fail the same way, so Retry step stays unavailable. Restore the files to their approved content, or approve a planned documentation update under Review changed instruction files; Retry step becomes available once they are ready. You can also cancel the task.".into();
    }
    if json_text(detail, "effect_certainty") == Some("none") {
        return "An automatic step for this task failed before it could start any agent action, so AgentPane stopped advancing the task. Describe what you checked, then choose Retry step to let AgentPane re-check the task, or Cancel task.".into();
    }
    if blocked_by.is_empty() {
        return "An automatic step for this task failed after it may have started an agent action. Every action AgentPane recorded for this task now has a known outcome, so Retry step re-checks the task from its current state without repeating what already happened. Refresh and review the task first, then describe what you checked and choose Retry step, or Cancel task.".into();
    }
    let open = blocked_by
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    format!("An automatic step for this task failed after it may have started an agent action, and AgentPane does not yet know the outcome of: {open}. Resolve those items first; Retry step stays unavailable until then.")
}

/// Plain next step for an uncertain workspace reservation. A workspace always
/// starts from the reservation's recorded commit, so the guidance depends on
/// whether retrying can ever succeed for the recorded failure.
fn workspace_recovery_reason(detail: &serde_json::Value) -> String {
    let failure = [
        json_text(detail, "reason"),
        detail
            .get("observed_filesystem")
            .and_then(|observed| json_text(observed, "error")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    if let Some(path) = failure
        .split("approved guidance collides with different worktree content: ")
        .nth(1)
    {
        let path = path.split_whitespace().next().unwrap_or(path);
        return format!("The guidance file {path} has uncommitted changes, so the task's workspace, which starts from the last commit, does not match it. AgentPane did not overwrite anything. Restore {path} to its committed version and choose Inspect and retry workspace reservation, or choose Verify and cancel reservation, which cancels this task.");
    }
    if failure.contains("policy materialization collision")
        || failure.contains("activated manifest drifted")
        || failure.contains("activated package file drifted")
    {
        return "The project's workflow files were changed again after setup without being committed, so this task's workspace, which starts from the last commit, cannot be prepared without overwriting them. AgentPane did not overwrite anything, and retrying cannot fix this reservation. Choose Verify and cancel reservation (this cancels the task), commit the workflow changes, choose Validate and relink in Project settings, then create the task again.".into();
    }
    "AgentPane could not confirm that this task's workspace was set up correctly. Check the folder shown in Technical details, then choose Inspect and retry workspace reservation, or Verify and cancel reservation, which cancels this task.".into()
}

fn runtime_probe_identity_matches(
    expected: &serde_json::Value,
    observed: &serde_json::Value,
) -> bool {
    [
        "role",
        "profile_hash",
        "project_config_revision_id",
        "project_configuration_hash",
        "adapter",
        "adapter_hash",
        "capability_key",
    ]
    .into_iter()
    .all(|key| {
        json_text(expected, key)
            .filter(|value| !value.is_empty())
            .is_some_and(|value| json_text(observed, key) == Some(value))
    }) && expected.get("settings_revision").is_some_and(|revision| {
        // A project profile has no task override revision; absence is not that binding.
        (revision.is_null() || revision.as_i64().is_some_and(|value| value > 0))
            && observed.get("settings_revision") == Some(revision)
    })
}

fn runtime_probe_attention_is_superseded(
    project_id: &str,
    admission: &serde_json::Value,
    probe: &serde_json::Value,
    admissions: &[serde_json::Value],
    capabilities: &[serde_json::Value],
) -> bool {
    let Some(created_at) = json_text(admission, "created_at")
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
    else {
        return false;
    };
    let Some(task_id) = admission
        .get("task_id")
        .filter(|value| value.is_null() || value.as_str().is_some_and(|value| !value.is_empty()))
    else {
        return false;
    };
    if project_id.is_empty()
        || json_text(admission, "project_id") != Some(project_id)
        || !json_text(admission, "id").is_some_and(|value| !value.is_empty())
    {
        return false;
    }
    admissions.iter().any(|replacement| {
        let Some(replacement_created_at) = json_text(replacement, "created_at")
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        else {
            return false;
        };
        if json_text(replacement, "project_id") != Some(project_id)
            || replacement.get("task_id") != Some(task_id)
            || replacement_created_at <= created_at
            || !json_text(replacement, "id").is_some_and(|value| !value.is_empty())
            || replacement.get("id") == admission.get("id")
        {
            return false;
        }
        replacement
            .get("probes")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|probes| {
                probes.iter().any(|replacement_probe| {
                    if !runtime_probe_identity_matches(probe, replacement_probe)
                        || !probe.get("profile").is_some_and(|profile| {
                            ["provider", "model", "effort"].into_iter().all(|key| {
                                json_text(profile, key).is_some_and(|value| !value.is_empty())
                            }) && replacement_probe.get("profile") == Some(profile)
                        })
                    {
                        return false;
                    }
                    if matches!(
                        json_text(replacement_probe, "state"),
                        Some("failed" | "stale")
                    ) {
                        return true;
                    }
                    if json_text(replacement_probe, "state") != Some("published")
                        || !json_text(replacement_probe, "capability_id")
                            .is_some_and(|value| !value.is_empty())
                        || !json_text(replacement_probe, "published_at")
                            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                            .is_some_and(|value| value >= replacement_created_at)
                    {
                        return false;
                    }
                    let provider = replacement_probe.pointer("/profile/provider");
                    capabilities.iter().any(|current| {
                        if current.get("provider") != provider
                            || current.get("role") != probe.get("role")
                            || json_text(current, "mode") != Some("interactive_pty")
                            || current.get("config_hash") != probe.get("capability_key")
                            || !json_text(current, "version").is_some_and(|value| !value.is_empty())
                            || current.get("id") != replacement_probe.get("capability_id")
                            || current["status"] != "supported"
                            || current["compatibility"]["status"] != "matched"
                            || json_text(current, "checked_at").is_none_or(str::is_empty)
                            || current["rowid"].as_i64().is_none_or(|value| value <= 0)
                        {
                            return false;
                        }
                        let Some(proof) = current.get("proof").filter(|proof| {
                            ["provider", "version", "role"]
                                .into_iter()
                                .all(|key| proof.get(key) == current.get(key))
                                && proof.get("config_hash") == probe.get("capability_key")
                                && proof.get("model") == probe.pointer("/profile/model")
                                && proof.get("effort") == probe.pointer("/profile/effort")
                        }) else {
                            return false;
                        };
                        proof
                            .get("runtime_scopes")
                            .and_then(serde_json::Value::as_array)
                            .into_iter()
                            .flatten()
                            .chain(proof.get("runtime_scope"))
                            .any(|scope| {
                                json_text(scope, "project_id") == Some(project_id)
                                    && scope.get("task_id") == Some(task_id)
                                    && scope
                                        .get("profiles")
                                        .and_then(serde_json::Value::as_array)
                                        .is_some_and(|profiles| {
                                            profiles.iter().any(|profile| {
                                                runtime_probe_identity_matches(probe, profile)
                                            })
                                        })
                            })
                    })
                })
            })
    })
}

fn continuation_actions(
    projects: &[ProjectDto],
    tasks: &[TaskDto],
    capabilities: &[serde_json::Value],
    sessions: &[serde_json::Value],
    controls: &[serde_json::Value],
    switches: &[serde_json::Value],
    recovery: &[serde_json::Value],
    history: &[serde_json::Value],
    restart_candidates: &[serde_json::Value],
    trip_setups: &[serde_json::Value],
    trip_explorer: &[serde_json::Value],
    trip_lanes: &[serde_json::Value],
    decisions: &[DecisionExplanation],
) -> Vec<ContinuationAction> {
    let mut actions = Vec::new();
    for task in tasks {
        let active = task.active_attempt.as_ref();
        if let Some(attempt) = active {
            let attempt_id = attempt.get("id").and_then(serde_json::Value::as_str);
            if attempt.get("phase").and_then(serde_json::Value::as_str)
                == Some("awaiting_implementation_authorization")
            {
                actions.push(continuation(
                    ContinuationActionKind::AuthorizeImplementation,
                    attempt_id.is_some() && attempt.get("plan_hash").and_then(serde_json::Value::as_str).is_some(),
                    "Review the approved plan before you allow file changes.",
                    "human",
                    None,
                    None,
                    None,
                    "authorize_implementation",
                    serde_json::json!({"task_id":task.id,"attempt_id":attempt_id,"expected_task_version":task.version,"plan_hash":attempt.get("plan_hash"),"config_revision_id":attempt.get("config_revision_id")}),
                    Some("Allowing implementation starts no agent call by itself; it applies only to this exact plan."),
                ));
            }
        }
        let source_status = task
            .legacy
            .get("source_status")
            .or_else(|| {
                task.legacy
                    .get("frontmatter")
                    .and_then(|value| value.get("status"))
            })
            .and_then(serde_json::Value::as_str);
        let legacy_normalized = task
            .legacy
            .get("agentpane_normalization")
            .and_then(|value| value.get("state"))
            .and_then(serde_json::Value::as_str)
            == Some("normalized");
        if matches!(source_status, Some("in_progress" | "implemented"))
            && active.is_none()
            && !task.archived
            && !matches!(task.lifecycle.as_str(), "done" | "cancelled")
            && !legacy_normalized
        {
            actions.push(continuation(
                ContinuationActionKind::StartManagedLegacyAttempt,
                true,
                "This imported task has no AgentPane history yet. Start a fresh attempt to run it through the normal workflow.",
                "human",
                None,
                None,
                None,
                "normalize_legacy_task",
                serde_json::json!({"task_id":task.id,"expected_task_version":task.version,"source_status":source_status}),
                Some("Starting a fresh attempt runs no agent by itself; the normal Ready checks still apply."),
            ));
        }
    }
    for setup in trip_setups {
        let state = setup.get("state").and_then(serde_json::Value::as_str);
        if matches!(state, Some("applying" | "recovery_required")) {
            actions.push(continuation(
                ContinuationActionKind::RecoverSetupApply,
                state == Some("recovery_required"),
                "Setup was interrupted while installing workflow files. Recover the installation so AgentPane can check every file before continuing.",
                "human",
                (state == Some("applying")).then_some("startup reconciliation"),
                setup.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                None,
                "recover_installation",
                serde_json::json!({"setup_operation_id":setup.get("setup_operation_id"),"project_id":setup.get("project_id")}),
                Some("Recovery checks each file against what you approved and never overwrites files that changed."),
            ));
        }
        if let Some(admissions) = setup
            .get("runtime_admissions")
            .and_then(serde_json::Value::as_array)
        {
            for admission in admissions {
                let admission_state = admission
                    .get("probe_state")
                    .or_else(|| admission.get("state"))
                    .and_then(serde_json::Value::as_str);
                let probes = admission
                    .get("probes")
                    .and_then(serde_json::Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let mut failures = probes
                    .iter()
                    .filter(|probe| matches!(json_text(probe, "state"), Some("failed" | "stale")))
                    .map(Some)
                    .collect::<Vec<_>>();
                if matches!(admission_state, Some("failed" | "stale"))
                    && (failures.is_empty()
                        || probes.iter().any(|probe| {
                            !matches!(
                                json_text(probe, "state"),
                                Some(
                                    "current"
                                        | "published"
                                        | "authorized"
                                        | "running"
                                        | "awaiting_resume"
                                        | "pending_approval"
                                        | "evidence_recorded"
                                        | "failed"
                                        | "stale"
                                )
                            )
                        }))
                {
                    failures.push(None);
                }
                for probe in failures {
                    let role = probe
                        .and_then(|probe| json_text(probe, "role"))
                        .and_then(|role| role.parse::<RoleKind>().ok());
                    if role.is_some()
                        && probe.is_some_and(|probe| {
                            runtime_probe_attention_is_superseded(
                                json_text(setup, "project_id").unwrap_or_default(),
                                admission,
                                probe,
                                admissions,
                                capabilities,
                            )
                        })
                    {
                        continue;
                    }
                    let failure_reason = probe
                        .and_then(|probe| json_text(probe, "failure_reason"))
                        .or_else(|| json_text(admission, "failure_reason"));
                    let category = probe
                        .and_then(|probe| json_text(probe, "failure_category"))
                        .or_else(|| {
                            failure_reason.filter(|reason| {
                                matches!(
                                    *reason,
                                    "model_refusal"
                                        | "authentication_missing"
                                        | "observation_unavailable"
                                        | "os_denial"
                                        | "provider_denial"
                                        | "shell_construction"
                                        | "unexpected_result"
                                )
                            })
                        });
                    let problem = match category {
                        Some("model_refusal") => format!("{} declined a required verification check, so this profile is not verified.", role_name(role)),
                        Some("authentication_missing") => format!("{} could not complete verification because agent sign-in was unavailable.", role_name(role)),
                        Some("observation_unavailable") => format!("{} did not provide enough evidence to complete verification.", role_name(role)),
                        Some("os_denial" | "provider_denial" | "shell_construction" | "unexpected_result") => format!("{}'s recorded check did not meet the verification requirements.", role_name(role)),
                        _ if probe.is_some_and(|probe| json_text(probe, "state") == Some("stale")) => format!("{}'s verification no longer matches its settings or application environment.", role_name(role)),
                        _ => format!("{}'s earlier verification could not be used.", role_name(role)),
                    };
                    let recovery = if json_text(admission, "task_id").is_some() {
                        "Open the task and review the team."
                    } else {
                        "Review any interrupted checks in Project settings."
                    };
                    actions.push(continuation(
                        ContinuationActionKind::PrepareCorrectedRuntime,
                        true,
                        format!("{problem} {recovery} Review {} session, then choose Queue task on the draft to try again.", role.map_or("the agent’s".to_owned(), |role| format!("the {}’s", role.label()))),
                        "human",
                        None,
                        admission.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                        None,
                        "prepare_runtime_admission",
                        serde_json::json!({"project_id":setup.get("project_id"),"task_id":admission.get("task_id"),"admission_id":admission.get("id"),"role":role,"failure_category":category,"failure_reason":failure_reason}),
                        Some("The new verification is a separate agent call that you approve before it runs."),
                    ));
                }
            }
        }
    }
    for record in recovery {
        if record.get("state").and_then(serde_json::Value::as_str) != Some("attention_required") {
            continue;
        }
        let detail = record.get("detail").cloned().unwrap_or_default();
        let kind = detail.get("kind").and_then(serde_json::Value::as_str);
        let actionable = record
            .get("actionable")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            || record.get("actionable").and_then(serde_json::Value::as_i64) == Some(1);
        let binding = serde_json::json!({
            "recovery_id":record.get("id"),"attempt_id":record.get("attempt_id"),
            "session_id":record.get("session_id"),"workspace_id":detail.get("workspace_id"),
            "detail":detail
        });
        if kind == Some("workspace_reservation") {
            if !actionable {
                actions.push(continuation(
                    ContinuationActionKind::RefreshAndReconcile,
                    true,
                    "This workspace problem no longer matches the task's current state. Refresh to see what is current before trying again.",
                    "human",
                    None,
                    record.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                    None,
                    "refresh_and_reconcile",
                    binding,
                    Some("An older workspace record cannot be used to retry or cancel."),
                ));
                continue;
            }
            actions.push(continuation(
                ContinuationActionKind::RecoverWorkspaceReservation,
                true,
                workspace_recovery_reason(&detail),
                "human",
                None,
                record
                    .get("updated_at")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                None,
                "recover_workspace_reservation",
                binding,
                Some("Neither retry nor cancel deletes files in the workspace folder."),
            ));
        } else if kind == Some("graceful_stop_deadline") {
            if !actionable {
                actions.push(continuation(
                    ContinuationActionKind::RefreshAndReconcile,
                    true,
                    "This stop request no longer matches the agent's current session. Refresh to see the current state; retry and force stop are not available for it.",
                    "human",
                    None,
                    record.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                    None,
                    "refresh_and_reconcile",
                    binding,
                    Some("An older stop request cannot stop a process again."),
                ));
                continue;
            }
            let session = record
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .and_then(|session_id| {
                    sessions.iter().find(|session| {
                        session.get("id").and_then(serde_json::Value::as_str) == Some(session_id)
                    })
                });
            if let Some(session) = session {
                let binding = serde_json::json!({
                    "task_id":session.get("task_id"),
                    "attempt_id":session.get("attempt_id"),
                    "session_id":session.get("id"),
                    "role_generation_id":session.get("role_generation_id"),
                    "transcript_epoch":session.get("transcript_epoch"),
                    "process_identity":session.get("process_identity"),
                    "interrupt_requested_at":detail.get("interrupt_requested_at"),
                    "recovery_id":record.get("id"),
                });
                let exact_binding = binding
                    .get("session_id")
                    .and_then(serde_json::Value::as_str)
                    .is_some()
                    && binding
                        .get("role_generation_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some()
                    && binding
                        .get("transcript_epoch")
                        .and_then(serde_json::Value::as_str)
                        .is_some()
                    && binding
                        .get("process_identity")
                        .is_some_and(serde_json::Value::is_object);
                actions.push(continuation(
                    ContinuationActionKind::RetryGracefulStop,
                    exact_binding,
                    "The agent was asked to stop but did not stop within the allowed time.",
                    "human",
                    None,
                    record
                        .get("updated_at")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                    None,
                    "retry_graceful_stop",
                    binding.clone(),
                    Some("Retrying asks the same process to stop again."),
                ));
                actions.push(continuation(
                    ContinuationActionKind::ForceStopExactProcess,
                    exact_binding,
                    "If asking it to stop again does not work, you can force stop this exact process.",
                    "human",
                    None,
                    record.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                    None,
                    "force_stop_exact_process",
                    binding,
                    Some("Force stop never happens automatically; AgentPane still confirms the process has stopped afterwards."),
                ));
            } else {
                actions.push(continuation(
                    ContinuationActionKind::RefreshAndReconcile,
                    true,
                    "The session for this stop request is no longer shown. Refresh and review the record in Technical details; AgentPane cannot act on it without that session.",
                    "human",
                    None,
                    record.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                    None,
                    "refresh_and_reconcile",
                    binding,
                    None,
                ));
            }
        } else if kind == Some("coordinator_failure") {
            let blocked_by = record
                .get("retry_blocked_by")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default();
            let prerequisite = record
                .get("retry_prerequisite")
                .and_then(serde_json::Value::as_str);
            let mut binding = binding;
            binding["decisions"] = serde_json::json!(["retry_failed_step", "cancel"]);
            binding["retry_enabled"] =
                serde_json::json!(blocked_by.is_empty() && prerequisite.is_none());
            binding["retry_blocked_by"] = serde_json::json!(blocked_by);
            binding["retry_prerequisite"] = serde_json::json!(prerequisite);
            actions.push(continuation(
                ContinuationActionKind::RecoverFailedStep,
                true,
                failed_step_reason(&detail, &blocked_by, prerequisite.is_some()),
                "human",
                None,
                record.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                None,
                "resolve_recovery",
                binding,
                Some("Retry step only lets AgentPane evaluate the task again from its current state; it never repeats a step whose outcome is unknown."),
            ));
        } else {
            let exact_process_or_check = record
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|session_id| !session_id.is_empty())
                || detail
                    .get("check_id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|check_id| !check_id.is_empty())
                || matches!(
                    kind,
                    Some(
                        "database_restore_claim"
                            | "database_restore_freeze"
                            | "rework_materialization"
                    )
                );
            let restoring_end = matches!(
                kind,
                Some(
                    "database_restore_session"
                        | "database_restore_check"
                        | "database_restore_claim"
                        | "database_restore_freeze"
                )
            ) && json_text(record, "attempt_id").is_some_and(|id| {
                tasks
                    .iter()
                    .any(|task| task.lifecycle == "ending" && active_attempt_id(task) == Some(id))
            });
            actions.push(continuation(
                if exact_process_or_check {
                    ContinuationActionKind::RecoverOwnership
                } else {
                    ContinuationActionKind::RefreshAndReconcile
                },
                true,
                if restoring_end && exact_process_or_check {
                    "Choose Check recovery and continue to verify this record. Work stays stopped. Release the restore hold offline before retrying End."
                } else if exact_process_or_check {
                    "AgentPane must confirm that the agent's processes have stopped before automatic work can continue. Describe what you saw, then choose Check recovery and continue."
                } else {
                    "This earlier request can no longer be recovered here. Refresh the task and use its current controls to submit a corrected request."
                },
                "human",
                None,
                record.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                None,
                if exact_process_or_check {
                    "resolve_recovery"
                } else {
                    "refresh_and_reconcile"
                },
                binding,
                None,
            ));
        }
    }
    for session in sessions {
        let status = session.get("status").and_then(serde_json::Value::as_str);
        let id = session.get("id").and_then(serde_json::Value::as_str);
        let restart_candidate_managed = id.is_some_and(|session_id| {
            session
                .get("validation_cell")
                .is_some_and(serde_json::Value::is_null)
                && restart_candidates.iter().any(|candidate| {
                    candidate
                        .get("session_id")
                        .and_then(serde_json::Value::as_str)
                        == Some(session_id)
                        && !matches!(
                            candidate.get("state").and_then(serde_json::Value::as_str),
                            Some("resumed" | "released_fresh_dispatch" | "cancelled")
                        )
                })
        });
        let session_generation_current = session_generation_is_current(tasks, trip_lanes, session);
        let native_resume_fenced = native_resume_is_fenced(controls, switches, session);
        if status == Some("interrupt_requested") {
            let since = session
                .get("interrupt_requested_at")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            let deadline_at = since.as_deref().and_then(|value| {
                chrono::DateTime::parse_from_rfc3339(value)
                    .ok()
                    .map(|time| {
                        (time + chrono::Duration::seconds(GRACEFUL_STOP_SECONDS)).to_rfc3339()
                    })
            });
            actions.push(continuation(
                ContinuationActionKind::WaitForExit,
                false,
                "Waiting for the agent to stop. It can be replaced or resumed only after AgentPane confirms it has exited.",
                "service",
                Some("the agent to exit"),
                since.clone(),
                deadline_at.clone(),
                "wait_for_exit",
                serde_json::json!({"task_id":session.get("task_id"),"attempt_id":session.get("attempt_id"),"session_id":id,"role_generation_id":session.get("role_generation_id"),"transcript_epoch":session.get("transcript_epoch"),"process_identity":session.get("process_identity")}),
                None,
            ));
        }
        if status == Some("exited") {
            let ordinary_task = session
                .get("task_id")
                .and_then(serde_json::Value::as_str)
                .and_then(|task_id| tasks.iter().find(|task| task.id == task_id));
            // Finished, cancelled and archived tasks keep their sessions only as
            // history; nothing about them can be resumed.
            if native_resume_fenced
                || ordinary_task.is_some_and(|task| {
                    task.archived || matches!(task.lifecycle.as_str(), "done" | "cancelled")
                })
            {
                continue;
            }
            let trip_task = ordinary_task
                .and_then(|task| task.workflow.as_ref())
                .is_some_and(|workflow| workflow.family == crate::domain::WorkflowFamily::Trip);
            let unfinished_main_verification = trip_task
                && controls.iter().any(|control| {
                    control["kind"] == "main_checkout_verify"
                        && control["state"] != "finished"
                        && control["attempt_id"] == session["attempt_id"]
                        && control["payload"]["session_id"] == session["id"]
                });
            let completed_main_verification = trip_task
                && controls.iter().any(|control| {
                    let payload = &control["payload"];
                    control["kind"] == "main_checkout_verify"
                        && control["state"] == "finished"
                        && control["attempt_id"] == session["attempt_id"]
                        && payload["actor"] == session["role"]
                        && payload["session_id"] == session["id"]
                        && payload["role_generation_id"] == session["role_generation_id"]
                        && payload["transcript_epoch"] == session["transcript_epoch"]
                        && payload["capability_key"]
                            .as_str()
                            .is_some_and(|key| session["capability_key"].as_str() == Some(key))
                        && payload["coding_started"] != true
                });
            let historical_role_session =
                ordinary_task.is_some()
                    && (!session_generation_current
                        || unfinished_main_verification
                        || (!completed_main_verification
                            && session.get("reported_in_latest_invocation").is_some_and(
                                |value| value.as_bool() == Some(true) || value.as_i64() == Some(1),
                            )));
            let matching_rejection = history.iter().find(|event| {
                event.get("event_code").and_then(serde_json::Value::as_str)
                    == Some("session.resume.rejected")
                    && event.get("entity_id") == session.get("id")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("role_generation_id"))
                        == session.get("role_generation_id")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("transcript_epoch"))
                        == session.get("transcript_epoch")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("resume_count"))
                        == session.get("resume_count")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("attempt_id"))
                        == session.get("attempt_id")
                    && event.get("detail").and_then(|detail| detail.get("role"))
                        == session.get("role")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("config_revision"))
                        == session.get("config_revision")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("attempt_phase"))
                        == session.get("attempt_phase")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("candidate_hash"))
                        == session.get("attempt_candidate_hash")
                    && event
                        .get("detail")
                        .and_then(|detail| detail.get("plan_hash"))
                        == session.get("attempt_plan_hash")
            });
            let current_rejection = matching_rejection.filter(|event| {
                permanent_resume_rejection_is_current(
                    tasks,
                    trip_lanes,
                    capabilities,
                    event.get("created_at").and_then(serde_json::Value::as_str),
                    event.get("detail").unwrap_or(&serde_json::Value::Null),
                    session,
                ) && !history.iter().any(|consumed| {
                    consumed
                        .get("event_code")
                        .and_then(serde_json::Value::as_str)
                        == Some("session.resume.fresh_route.reserved")
                        && consumed
                            .get("detail")
                            .and_then(|detail| detail.get("rejection_event_id"))
                            == event.get("id")
                })
            });
            let rejection_authority_replaced =
                matching_rejection.is_some() && !session_generation_current;
            if let Some(event) = current_rejection {
                if session
                    .get("validation_cell")
                    .and_then(serde_json::Value::as_str)
                    == Some("trip_runtime_probe")
                {
                    continue;
                }
                let detail = event.get("detail").cloned().unwrap_or_default();
                let same_profile_authority = detail
                    .get("same_profile_authority")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true);
                let current_capability_supported =
                    observed_resume_capability_is_current_supported(capabilities, &detail)
                        && observed_resume_profile_is_current(tasks, session, &detail);
                let typed_setup = matches!(
                    session
                        .get("validation_cell")
                        .and_then(serde_json::Value::as_str),
                    Some("trip_setup_discovery" | "trip_setup_probe")
                );
                let category = detail
                    .get("category")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown");
                let reviewer_route = reviewer_fresh_route(tasks, session, &detail);
                let (kind, enabled, reason, owner, operation, accounting_note) = if matches!(
                    category,
                    "provider_compatibility_unsupported"
                        | "provider_compatibility_contract_changed"
                ) {
                    (
                        ContinuationActionKind::ReplaceStaleAuthority,
                        same_profile_authority && current_capability_supported,
                        PROVIDER_RECHECK_GUIDANCE,
                        "human",
                        "replace_stale_authority",
                        Some("A new session can start only after the profile is verified."),
                    )
                } else if category == "frozen_runtime_identity_changed"
                    || (category == "native_history_unavailable"
                        && session
                            .get("native_session_id")
                            .is_none_or(serde_json::Value::is_null)
                        && matches!(
                            session.get("role").and_then(serde_json::Value::as_str),
                            Some("plan_reviewer" | "code_reviewer")
                        ))
                {
                    match reviewer_route {
                            ReviewerFreshRoute::FinalFreshOnly => (
                                ContinuationActionKind::AuthorizationRequired,
                                false,
                                "Final verification always runs as a new session, and this one was already used, so it can't be resumed or run again here.",
                                "external",
                                "authorization_required",
                                Some("No more final checks are available for this task."),
                            ),
                            ReviewerFreshRoute::AllowanceExtendable if same_profile_authority && current_capability_supported => (
                                ContinuationActionKind::AuthorizationRequired,
                                true,
                                "The previous review used the last authorized round without producing a verdict. You can allow one more review, then choose Start a fresh session.",
                                "human", "extend_review_budget",
                                Some("Allows one additional paid review. This button does not launch it."),
                            ),
                            ReviewerFreshRoute::AllowanceExhausted if same_profile_authority => (
                                ContinuationActionKind::AuthorizationRequired,
                                false,
                                "This review was already delivered and no reviews are left for a new request.",
                                "external",
                                "authorization_required",
                                Some("The current review allowance is exhausted. Keep the task held or choose Cancel; recorded work is preserved."),
                            ),
                            ReviewerFreshRoute::Stale if same_profile_authority => (
                                ContinuationActionKind::ReplaceStaleAuthority,
                                true,
                                "The review this session was working on has changed, so the session can't be resumed. Review the role's settings and approve a replacement.",
                                "human",
                                "replace_stale_authority",
                                None,
                            ),
                            ReviewerFreshRoute::Eligible | ReviewerFreshRoute::NotReviewer
                                if same_profile_authority && current_capability_supported => (
                                ContinuationActionKind::FreshAccountedRetry,
                                true,
                                detail
                                    .get("reason")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("This session can no longer be resumed."),
                                "human",
                                if typed_setup {
                                    "trip_setup_dispatch"
                                } else {
                                    "fresh_accounted_retry"
                                },
                                Some("Starting fresh uses one of this role's allowed agent calls or reviews."),
                            ),
                            _ => (
                                ContinuationActionKind::ReplaceStaleAuthority,
                                true,
                                detail
                                    .get("reason")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("This session can no longer be replaced with its current settings."),
                                "human",
                                "replace_stale_authority",
                                None,
                            ),
                        }
                } else {
                    permanent_resume_rejection_route(category)
                };
                actions.push(continuation(
                    kind,
                    enabled,
                    reason,
                    owner,
                    None,
                    event
                        .get("created_at")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                    None,
                    operation,
                    serde_json::json!({
                        "task_id":session.get("task_id"),
                        "attempt_id":session.get("attempt_id"),
                        "session_id":id,
                        "role_generation_id":session.get("role_generation_id"),
                        "transcript_epoch":session.get("transcript_epoch"),
                        "resume_count":detail.get("resume_count"),
                        "category":detail.get("category"),
                        "rejection_event_id":event.get("id"),
                        "role":session.get("role"),
                        "config_revision":session.get("config_revision"),
                        "attempt_phase":session.get("attempt_phase"),
                        "candidate_hash":session.get("attempt_candidate_hash"),
                        "plan_hash":session.get("attempt_plan_hash"),
                        "setup_permit_id":detail.get("setup_permit_id"),
                        "review_request_id":detail.get("review_request_id"),
                        "review_kind":match session.get("role").and_then(serde_json::Value::as_str) {
                            Some("plan_reviewer") => Some("plan"), Some("code_reviewer") => Some("code"), _ => None,
                        },
                    }),
                    accounting_note,
                ));
            } else if session
                .get("validation_cell")
                .and_then(serde_json::Value::as_str)
                == Some("trip_runtime_probe")
            {
                let runtime_admission = session
                    .get("runtime_admission_id")
                    .and_then(serde_json::Value::as_str);
                let bound_probe = trip_setups.iter().find_map(|setup| {
                    let admissions = setup.get("runtime_admissions")?.as_array()?;
                    let admission = admissions.iter().find(|admission| {
                        admission.get("id").and_then(serde_json::Value::as_str) == runtime_admission
                            && matches!(
                                admission.get("state").and_then(serde_json::Value::as_str),
                                Some("running" | "awaiting_publication")
                            )
                    })?;
                    let created_at = admission.get("created_at")?.as_str()?;
                    let superseded = admissions.iter().any(|newer| {
                        newer.get("id") != admission.get("id")
                            && newer.get("task_id") == admission.get("task_id")
                            && newer
                                .get("created_at")
                                .and_then(serde_json::Value::as_str)
                                .is_some_and(|time| time >= created_at)
                            && matches!(
                                newer.get("state").and_then(serde_json::Value::as_str),
                                Some("authorized" | "running" | "awaiting_publication" | "ready")
                            )
                            && newer
                                .get("probes")
                                .and_then(serde_json::Value::as_array)
                                .is_some_and(|probes| {
                                    probes.iter().any(|probe| {
                                        probe.get("role") == session.get("role")
                                            && matches!(
                                                probe
                                                    .get("state")
                                                    .and_then(serde_json::Value::as_str),
                                                Some(
                                                    "authorized"
                                                        | "running"
                                                        | "awaiting_resume"
                                                        | "evidence_recorded"
                                                        | "current"
                                                        | "published"
                                                )
                                            )
                                    })
                                })
                    });
                    if superseded {
                        return None;
                    }
                    let probes = admission.get("probes")?.as_array()?;
                    let probe = probes.iter().find(|probe| {
                        matches!(
                            probe.get("state").and_then(serde_json::Value::as_str),
                            Some("running" | "awaiting_resume")
                        ) && probe.get("session_id").and_then(serde_json::Value::as_str) == id
                            && probe.get("role") == session.get("role")
                            && probe.get("attempt_id") == session.get("attempt_id")
                            && probe.pointer("/profile/provider") == session.get("provider")
                            && probe.pointer("/profile/model") == session.pointer("/launch/model")
                            && probe.pointer("/profile/effort") == session.pointer("/launch/effort")
                            && probe
                                .pointer("/profile/session")
                                .and_then(serde_json::Value::as_str)
                                == Some("retained")
                            && probe.get("hook_trust").and_then(serde_json::Value::as_str)
                                == Some("observed_unverified")
                    })?;
                    let current_binding = projects
                        .iter()
                        .find(|project| {
                            setup.get("project_id").and_then(serde_json::Value::as_str)
                                == Some(project.id.as_str())
                        })
                        .is_some_and(|project| {
                            probes.iter().all(|profile_probe| {
                                let Some(role) = profile_probe
                                    .get("role")
                                    .and_then(serde_json::Value::as_str)
                                else {
                                    return false;
                                };
                                let Some(project_profile) = project
                                    .settings
                                    .get("roles")
                                    .and_then(|roles| roles.get(role))
                                else {
                                    return false;
                                };
                                if ["provider", "model", "effort"].iter().any(|field| {
                                    project_profile
                                        .get(*field)
                                        .and_then(serde_json::Value::as_str)
                                        .is_none_or(|value| value.trim().is_empty())
                                }) {
                                    return false;
                                }
                                let current_profile = if let Some(task_id) =
                                    admission.get("task_id").and_then(serde_json::Value::as_str)
                                {
                                    tasks
                                        .iter()
                                        .find(|task| {
                                            task.id == task_id
                                                && task.project_id == project.id
                                                && !task.archived
                                                && !matches!(
                                                    task.lifecycle.as_str(),
                                                    "done" | "cancelled"
                                                )
                                        })
                                        .and_then(|task| {
                                            let setting = task
                                                .role_settings
                                                .iter()
                                                .filter(|setting| {
                                                    setting
                                                        .get("role")
                                                        .and_then(serde_json::Value::as_str)
                                                        == Some(role)
                                                })
                                                .max_by_key(|setting| {
                                                    setting
                                                        .get("revision")
                                                        .and_then(serde_json::Value::as_i64)
                                                })?;
                                            let revision = setting.get("revision")?.as_i64()?;
                                            if profile_probe
                                                .get("settings_revision")
                                                .and_then(serde_json::Value::as_i64)
                                                != Some(revision)
                                            {
                                                return None;
                                            }
                                            let config = setting.get("config")?;
                                            if ["provider", "model", "effort"].iter().all(|field| {
                                                config.get(*field) == project_profile.get(*field)
                                            }) {
                                                return None;
                                            }
                                            Some(config)
                                        })
                                } else if admission
                                    .get("task_id")
                                    .is_some_and(serde_json::Value::is_null)
                                    && profile_probe
                                        .get("settings_revision")
                                        .is_some_and(serde_json::Value::is_null)
                                {
                                    Some(project_profile)
                                } else {
                                    None
                                };
                                project
                                    .trip
                                    .get("readiness")
                                    .and_then(serde_json::Value::as_str)
                                    == Some("ready")
                                    && project
                                        .trip
                                        .get("active_config_revision_id")
                                        .and_then(serde_json::Value::as_str)
                                        .is_some_and(|revision| {
                                            !revision.is_empty()
                                                && project
                                                    .settings
                                                    .get("trip_config_revision_id")
                                                    .and_then(serde_json::Value::as_str)
                                                    == Some(revision)
                                                && project
                                                    .trip
                                                    .pointer("/configuration/id")
                                                    .and_then(serde_json::Value::as_str)
                                                    == Some(revision)
                                                && profile_probe
                                                    .get("project_config_revision_id")
                                                    .and_then(serde_json::Value::as_str)
                                                    == Some(revision)
                                        })
                                    && project
                                        .trip
                                        .pointer("/configuration/configuration_hash")
                                        .and_then(serde_json::Value::as_str)
                                        .is_some_and(|hash| {
                                            !hash.is_empty()
                                                && profile_probe
                                                    .get("project_configuration_hash")
                                                    .and_then(serde_json::Value::as_str)
                                                    == Some(hash)
                                        })
                                    && current_profile.is_some_and(|profile| {
                                        ["provider", "model", "effort"].iter().all(|field| {
                                            profile
                                                .get(*field)
                                                .and_then(serde_json::Value::as_str)
                                                .is_some_and(|value| {
                                                    profile_probe
                                                        .get("profile")
                                                        .and_then(|profile| profile.get(*field))
                                                        .and_then(serde_json::Value::as_str)
                                                        == Some(value)
                                                })
                                        })
                                    })
                            })
                        });
                    Some((probe, current_binding))
                });
                let quiescent = session.get("process_group_quiescent").is_some_and(|value| {
                    value.as_bool() == Some(true) || value.as_i64() == Some(1)
                });
                let first_retained_exit = !rejection_authority_replaced
                    && !historical_role_session
                    && runtime_admission.is_some()
                    && id.is_some()
                    && bound_probe.is_some()
                    && session
                        .get("role")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|role| role != "final_verifier")
                    && session
                        .get("resume_count")
                        .and_then(serde_json::Value::as_i64)
                        == Some(0)
                    && session
                        .get("launch_state")
                        .and_then(serde_json::Value::as_str)
                        == Some("finished")
                    && session
                        .get("generation_status")
                        .and_then(serde_json::Value::as_str)
                        == Some("exited")
                    && session
                        .get("process_identity")
                        .is_some_and(serde_json::Value::is_object)
                    && session.get("has_newer_generation").is_some_and(|value| {
                        value.as_bool() == Some(false) || value.as_i64() == Some(0)
                    })
                    && session
                        .get("native_session_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|value| !value.trim().is_empty())
                    && session
                        .get("role_generation_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|value| !value.is_empty())
                    && session
                        .get("attempt_id")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|value| !value.is_empty())
                    && session
                        .get("transcript_epoch")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|value| !value.is_empty())
                    && session
                        .get("capability_key")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|value| !value.is_empty())
                    && quiescent;
                if first_retained_exit {
                    let current_binding = bound_probe.is_some_and(|(_, current)| current);
                    actions.push(continuation(
                        if current_binding {
                            ContinuationActionKind::ExactResume
                        } else {
                            ContinuationActionKind::AuthorizationRequired
                        },
                        current_binding,
                        if current_binding {
                            "The first check finished. AgentPane will resume the same session for its report. If preparation stopped, choose Queue task on the draft."
                        } else {
                            "The selected agent settings or project configuration no longer match this verification. Return to the draft and choose Queue task to check access again."
                        },
                        "human", None,
                        session.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                        None, if current_binding { "runtime_probe_resume" } else { "authorization_required" },
                        serde_json::json!({"task_id":session.get("task_id"),"attempt_id":session.get("attempt_id"),"session_id":id,"role_generation_id":session.get("role_generation_id"),"transcript_epoch":session.get("transcript_epoch"),"runtime_admission_id":runtime_admission,"role":session.get("role")}),
                        Some(if current_binding {
                            "The agent reports once without repeating the checks."
                        } else {
                            "Existing evidence is preserved. A new verification requires separate approval."
                        }),
                    ));
                }
            } else if !rejection_authority_replaced
                && !historical_role_session
                && session.get("role").and_then(serde_json::Value::as_str) != Some("final_verifier")
                && !restart_candidate_managed
                && !matches!(
                    session
                        .get("validation_cell")
                        .and_then(serde_json::Value::as_str),
                    Some("trip_setup_discovery" | "trip_setup_probe")
                )
            {
                let quiescent = session
                    .get("process_group_quiescent")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                    || session
                        .get("process_group_quiescent")
                        .and_then(serde_json::Value::as_i64)
                        == Some(1);
                let native_session = session
                    .get("native_session_id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|value| !value.is_empty());
                let runtime_admission = session
                    .get("runtime_admission_id")
                    .and_then(serde_json::Value::as_str);
                let production_capability_current = session["capability_current"] == true
                    || (session["validation_cell"].is_null() && session["first_use_id"].is_null());
                let resumable = quiescent && native_session && production_capability_current;
                // Continue releases an ordinary task pause. Direct role resume
                // is only permitted during a pause for held validation work.
                if resumable
                    && ordinary_task.is_some_and(|task| match task.attention.as_str() {
                        "pause_requested" | "needs_recovery" => true,
                        "paused" => {
                            task.lifecycle != "validation"
                                || !task
                                    .active_attempt
                                    .as_ref()
                                    .is_some_and(|a| a["status"] == "held")
                        }
                        _ => false,
                    })
                {
                    continue;
                }
                actions.push(continuation(
                    if resumable {
                        ContinuationActionKind::ExactResume
                    } else if !quiescent {
                        ContinuationActionKind::WaitForExit
                    } else {
                        ContinuationActionKind::AuthorizationRequired
                    },
                    resumable,
                    if resumable && completed_main_verification {
                        "Main verification is complete. Resume this qualified conversation to continue the task; Continue releases any separate resume-failure hold."
                    } else if resumable {
                        "The session stopped before reporting its result. You can resume the same session where it left off."
                    } else if !quiescent {
                        "The session stopped before reporting its result. It can be resumed once AgentPane confirms it has fully exited."
                    } else if !native_session {
                        "The agent has fully exited without a resumable conversation. Its session recovery must be checked before a replacement can be authorized; waiting for exit will not resolve this."
                    } else {
                        "The agent has fully exited, but the current profile verification does not authorize resuming it. Review the team on the task and check provider access."
                    },
                    if resumable || quiescent { "human" } else { "service" },
                    (!quiescent).then_some("AgentPane to confirm the session has fully exited"),
                    session.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned),
                    None,
                    if resumable {
                        "role_resume"
                    } else if !quiescent {
                        "wait_for_exit"
                    } else {
                        "authorization_required"
                    },
                    serde_json::json!({"task_id":session.get("task_id"),"attempt_id":session.get("attempt_id"),"session_id":id,"role_generation_id":session.get("role_generation_id"),"transcript_epoch":session.get("transcript_epoch"),"runtime_admission_id":runtime_admission,"role":session.get("role")}),
                    Some("Resuming continues the same conversation; it does not start a new agent call."),
                ));
            }
        }
    }
    for decision in decisions.iter().filter(|decision| {
        decision.reason_code.starts_with("restart.")
            && decision.reason_code != "restart.hold_active"
            && decision.subject.session_id.is_some()
    }) {
        let Some(next_action) = decision.next_action.as_ref() else {
            continue;
        };
        let kind = match next_action.operation.as_str() {
            "restart_resume" => ContinuationActionKind::ExactResume,
            "continue" => ContinuationActionKind::ContinueFreshDispatch,
            "wait_for_capacity" => ContinuationActionKind::WaitForCapacity,
            "wait_for_service" => ContinuationActionKind::WaitForService,
            "resolve_recovery" => ContinuationActionKind::RecoverOwnership,
            "refresh_and_reconcile" => ContinuationActionKind::RefreshAndReconcile,
            _ => ContinuationActionKind::TerminalIncomplete,
        };
        let reason = decision
            .primary_blocker
            .as_ref()
            .and_then(|blocker| blocker.message.as_deref())
            .or_else(|| {
                decision
                    .prerequisites
                    .first()
                    .and_then(|prerequisite| prerequisite.message.as_deref())
            })
            .unwrap_or("AgentPane must recheck this session after the restart.");
        let owner = match next_action.owner {
            DecisionOwner::Service => "service",
            DecisionOwner::Human => "human",
            DecisionOwner::Provider => "provider",
            DecisionOwner::External => "external",
        };
        actions.push(continuation(
            kind,
            next_action.enabled,
            reason,
            owner,
            (!next_action.enabled).then_some(decision.reason_code.as_str()),
            None,
            None,
            &next_action.operation,
            serde_json::to_value(&next_action.binding).unwrap_or_default(),
            next_action.accounting_note.as_deref(),
        ));
    }
    for control in controls {
        if matches!(
            control.get("state").and_then(serde_json::Value::as_str),
            Some("recovery_required" | "rejected")
        ) && control
            .get("payload")
            .and_then(|payload| payload.get("failure"))
            .is_some()
        {
            actions.push(continuation(ContinuationActionKind::RefreshAndReconcile, true, "Your earlier request was rejected. Refresh, read why in Technical details, and submit it again if it is still needed.", "human", None, control.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned), None, "refresh_and_reconcile", serde_json::json!({"control_id":control.get("id"),"attempt_id":control.get("attempt_id")}), None));
        }
    }
    for switch in switches {
        if matches!(
            switch.get("state").and_then(serde_json::Value::as_str),
            Some("recovery_required" | "rejected")
        ) {
            actions.push(continuation(ContinuationActionKind::RefreshAndReconcile, true, "The role change was rejected before it started. Refresh and submit the change again if it is still needed.", "human", None, switch.get("updated_at").and_then(serde_json::Value::as_str).map(str::to_owned), None, "refresh_and_reconcile", serde_json::json!({"switch_intent_id":switch.get("id"),"attempt_id":switch.get("attempt_id")}), None));
        }
    }
    for decision in trip_explorer {
        let extension = decision
            .get("additional_authorization")
            .cloned()
            .unwrap_or_default();
        let attempt_id = decision
            .get("attempt_id")
            .and_then(serde_json::Value::as_str);
        let task = attempt_id.and_then(|attempt_id| {
            tasks.iter().find(|task| {
                task.active_attempt
                    .as_ref()
                    .and_then(|attempt| attempt.get("id"))
                    .and_then(serde_json::Value::as_str)
                    == Some(attempt_id)
            })
        });
        if decision.get("stage").and_then(serde_json::Value::as_str) == Some("rescue")
            && decision
                .get("activated")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && extension.get("authorized_at").is_none()
            && task.is_some()
        {
            let task = task.expect("checked above");
            actions.push(continuation(ContinuationActionKind::AuthorizeAdditionalExplorer, true, "The manager asked for one more Explorer call. It runs only if you approve it with a short reason.", "human", None, decision.get("created_at").and_then(serde_json::Value::as_str).map(str::to_owned), None, "authorize_additional_explorer", serde_json::json!({"task_id":task.id,"attempt_id":attempt_id,"expected_task_version":task.version,"stage":"rescue"}), Some("Approving allows exactly one extra Explorer call.")));
        }
    }
    actions
}

/// The newest authoritative workflow evidence for an attempt: reports the
/// workflow consumed and did not later retire as stale (an unconsumed report is
/// added separately, only when the current phase would consume it), decided permissions, confirmed
/// guidance submission, recorded holds and releases, audited phase changes,
/// settings materialization, safe-boundary and nondelivery reconciliation,
/// resolved recoveries, finished reviews, captures and your own decisions.
/// Hooks, session updates, review bookkeeping, process observations and a
/// generic attempt rewrite are deliberately absent: they show that something
/// happened, not that the workflow advanced.
const MEANINGFUL_EVIDENCE_SQL: &str = "
    SELECT at,event FROM (
      SELECT rr.created_at AS at,'report_'||rr.outcome AS event FROM role_results rr
        JOIN role_generations rg ON rg.id=rr.role_generation_id WHERE rg.attempt_id=?1
          AND rr.consumed_at IS NOT NULL
          AND NOT EXISTS(SELECT 1 FROM audit_events retired
            WHERE retired.event_code='role_result.superseded' AND retired.entity_id=rr.id)
      UNION ALL SELECT updated_at,'permission_'||state FROM permission_requests
        WHERE attempt_id=?1 AND state!='pending'
      UNION ALL SELECT submitted_at,'guidance_submitted' FROM guidance_messages
        WHERE attempt_id=?1 AND submitted_at IS NOT NULL
      UNION ALL SELECT acknowledged_at,'guidance_acknowledged' FROM guidance_messages
        WHERE attempt_id=?1 AND acknowledged_at IS NOT NULL
      UNION ALL SELECT created_at,event_code FROM audit_events
        WHERE entity_kind='attempt' AND entity_id=?1
          AND event_code IN ('attempt.attention.changed','attempt.attention.superseded',
            'attempt.phase.changed','task.profile.materialized_at_safe_boundary')
      UNION ALL SELECT e.created_at,e.event_code FROM audit_events e
        JOIN sessions s ON s.id=e.entity_id JOIN role_generations g ON g.id=s.role_generation_id
        WHERE e.entity_kind='session' AND g.attempt_id=?1
          AND e.event_code IN ('provider.codex_stop_idle.reconciled','session.launch.proven_nondelivery')
      UNION ALL SELECT updated_at,'recovery_'||state FROM recovery_records
        WHERE attempt_id=?1 AND state!='attention_required'
      UNION ALL SELECT updated_at,'review_finished' FROM review_requests
        WHERE attempt_id=?1 AND delivery_state='finished'
      UNION ALL SELECT created_at,'snapshot_'||kind FROM snapshots WHERE attempt_id=?1
      UNION ALL SELECT created_at,'your_decision' FROM audit_events
        WHERE event_code='human.command.applied'
          AND ((entity_kind='task' AND entity_id=?2) OR (entity_kind='attempt' AND entity_id=?1))
          AND COALESCE(json_extract(detail_json,'$.state'),'') NOT IN ('guidance_queued')
    ) WHERE at IS NOT NULL ORDER BY julianday(at) DESC LIMIT 1";

/// When the task's current wait began: the creation of the unresolved thing it
/// is waiting on, not the time of the latest progress. `None` when that start
/// is not recorded, rather than a guess.
fn blocker_started_at(
    connection: &Connection,
    task: &TaskDto,
    attempt_id: &str,
    decision: &DecisionExplanation,
) -> Result<Option<String>> {
    let first = |sql: &str| -> Result<Option<String>> {
        Ok(connection
            .query_row(sql, params![attempt_id], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten())
    };
    let actionable_permission_since = format!(
        "SELECT MIN(pr.created_at) FROM permission_requests pr WHERE pr.attempt_id=?1 AND {}",
        crate::permissions::ACTIONABLE_REQUEST_SQL
    );
    if let Some(at) = first(&actionable_permission_since)? {
        return Ok(Some(at));
    }
    if task.attention != "none" {
        // The hold currently in force, when its start was recorded.
        let hold: Option<(Option<String>, String)> = connection
            .query_row(
                "SELECT json_extract(detail_json,'$.attention'),created_at FROM audit_events
                 WHERE event_code='attempt.attention.changed' AND entity_kind='attempt' AND entity_id=?1
                 ORDER BY created_at DESC,rowid DESC LIMIT 1",
                params![attempt_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((Some(attention), at)) = hold {
            if attention == task.attention {
                return Ok(Some(at));
            }
        }
    }
    for sql in [
        "SELECT MIN(created_at) FROM recovery_records WHERE attempt_id=?1 AND state='attention_required'",
        "SELECT MIN(created_at) FROM controls WHERE attempt_id=?1
           AND state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned')
           AND kind!='transition_proposal'",
        "SELECT MAX(created_at) FROM review_requests WHERE attempt_id=?1
           AND delivery_state IN ('reserved','launching','delivered','ambiguous')",
    ] {
        if let Some(at) = first(sql)? {
            return Ok(Some(at));
        }
    }
    if task.attention != "none" {
        return Ok(None);
    }
    if decision
        .primary_blocker
        .as_ref()
        .is_some_and(|blocker| blocker.owner == DecisionOwner::Provider)
    {
        // Waiting for an agent's step: the step began with its invocation.
        return first(
            "SELECT COALESCE(
               (SELECT ri.created_at FROM resume_invocations ri
                WHERE ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
                ORDER BY ri.resume_ordinal DESC LIMIT 1),s.created_at)
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             WHERE g.attempt_id=?1 AND s.status='running' AND g.status='running'
             ORDER BY s.created_at DESC LIMIT 1",
        );
    }
    Ok(None)
}

/// A user-facing label for a decision's next operation. Unknown operations are
/// left unnamed rather than shown as internal identifiers.
fn next_operation_label(operation: &str) -> Option<&'static str> {
    Some(match operation {
        "inspect_project" => "Open project settings",
        "verify_task_profile" => "Review task team",
        "approve_plan" | "review_plan" => "Review plan",
        "resolve_recovery" => "Resolve issue",
        "release_provider_failure_hold" => "Release provider hold",
        "resume_run" => "Resume agent",
        "authorize_check" => "Review check",
        "accept_result" | "request_rework" => "Review result",
        _ => return None,
    })
}

fn task_progress(
    connection: &Connection,
    task: &TaskDto,
    decisions: &[DecisionExplanation],
    task_actions: &[crate::domain::TaskAction],
    attention: &[AttentionItem],
) -> Result<Option<crate::domain::TaskProgress>> {
    if task.archived || matches!(task.lifecycle.as_str(), "done" | "cancelled") {
        return Ok(None);
    }
    let Some(attempt_id) = active_attempt_id(task) else {
        return Ok(None);
    };
    let Some(decision) = decisions
        .iter()
        .find(|decision| decision.subject.task_id.as_deref() == Some(task.id.as_str()))
    else {
        return Ok(None);
    };
    let (mut last_meaningful_at, mut last_meaningful_event) = connection
        .query_row(
            MEANINGFUL_EVIDENCE_SQL,
            params![attempt_id, task.id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?
        .unwrap_or((None, None));
    // Reports not yet consumed count only when the current phase would consume
    // them from the current authority.
    for (at, outcome) in crate::coordinator::current_progress_reports(connection, attempt_id)? {
        let newer = match &last_meaningful_at {
            Some(current) => connection.query_row(
                "SELECT julianday(?1)>julianday(?2)",
                params![at, current],
                |row| row.get::<_, bool>(0),
            )?,
            None => true,
        };
        if newer {
            last_meaningful_at = Some(at);
            last_meaningful_event = Some(format!("report_{outcome}"));
        }
    }
    let (last_agent_activity_at, live_role): (Option<String>, Option<String>) = connection
        .query_row(
            "SELECT (SELECT h.received_at FROM hook_events h JOIN sessions s ON s.id=h.session_id
                       JOIN role_generations g ON g.id=s.role_generation_id
                     WHERE g.attempt_id=?1 ORDER BY h.rowid DESC LIMIT 1),
                    (SELECT g.role FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                     WHERE g.attempt_id=?1 AND s.status='running' AND g.status='running'
                     ORDER BY CASE g.role WHEN 'manager' THEN 1 ELSE 0 END,s.updated_at DESC LIMIT 1)",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
    let newer_activity: bool = match (&last_agent_activity_at, &last_meaningful_at) {
        (Some(activity), Some(evidence)) => connection.query_row(
            "SELECT julianday(?1)>julianday(?2)",
            params![activity, evidence],
            |row| row.get(0),
        )?,
        (Some(_), None) => true,
        _ => false,
    };
    let activity = match (&live_role, newer_activity) {
        (None, _) => "no_live_agent",
        (Some(_), true) => "agent_active_without_progress",
        (Some(_), false) => "agent_live_idle",
    };
    let blocker = decision.primary_blocker.as_ref();
    let owner = blocker.map(|blocker| blocker.owner);
    let responsible = match owner {
        Some(DecisionOwner::Human) => "you",
        Some(DecisionOwner::Provider) => "agent",
        Some(DecisionOwner::External) => "external",
        _ => "agentpane",
    };
    let responsible_role = blocker
        .and_then(|blocker| json_text(&blocker.evidence, "role"))
        .and_then(|role| role.parse().ok())
        .or_else(|| {
            (owner == Some(DecisionOwner::Provider))
                .then(|| live_role.as_deref().and_then(|role| role.parse().ok()))
                .flatten()
        });
    let action = task_actions.iter().find(|action| action.task_id == task.id);
    let item = action.and_then(|action| attention.iter().find(|item| item.id == action.item_id));
    let waiting = decision.disposition != DecisionDisposition::Ready;
    Ok(Some(crate::domain::TaskProgress {
        reason_code: decision.reason_code.clone(),
        waiting_reason: blocker
            .and_then(|blocker| blocker.message.clone())
            .unwrap_or_else(|| plain_decision_reason(&decision.reason_code)),
        responsible: responsible.to_owned(),
        responsible_role,
        next_operation: action
            .map(|action| action.action.label.clone())
            .or_else(|| {
                decision
                    .next_action
                    .as_ref()
                    .and_then(|next| next_operation_label(&next.operation))
                    .map(str::to_owned)
            }),
        next_target: item.and_then(|item| item.target.clone()),
        waiting_since: if waiting {
            blocker_started_at(connection, task, attempt_id, decision)?
        } else {
            None
        },
        last_meaningful_at,
        last_meaningful_event,
        last_agent_activity_at,
        activity: activity.to_owned(),
    }))
}

/// Rows already read for one snapshot, so attention derives from exactly what
/// the dashboard shows under the same cursor.
struct AttentionSources<'a> {
    projects: &'a [ProjectDto],
    tasks: &'a [TaskDto],
    task_end: &'a [crate::domain::TaskEndDto],
    sessions: &'a [serde_json::Value],
    recovery: &'a [serde_json::Value],
    permission_requests: &'a [PermissionRequestDto],
    trip_setups: &'a [serde_json::Value],
    decisions: &'a [DecisionExplanation],
    continuation_actions: &'a [ContinuationAction],
    /// Set while the coordinator keeps failing the same step.
    coordinator_deferral: Option<crate::coordinator::TickDeferral>,
    observations: &'a [crate::store::OpenObservation],
    codex_capacity: &'a [(crate::store::CodexCapacityBinding, NativeTurnFailureKind)],
}

impl AttentionSources<'_> {
    /// Precedence: every pending permission request and open recovery record
    /// is its own item, as is the restore hold. A continuation action bound to
    /// an open recovery record or to an unready project's setup folds into
    /// that item; implementation authorization folds into its attempt's
    /// decision. A task item comes last and is omitted when listed permission
    /// or recovery items already explain its attention.
    fn items(&self) -> Vec<AttentionItem> {
        let mut items: Vec<AttentionItem> = self.permission_items().collect();
        items.extend(self.restore_hold_item());
        items.extend(self.coordinator_deferral_item());
        items.extend(self.recovery_items());
        items.extend(self.native_turn_failure_items());
        items.extend(self.codex_capacity_items());
        items.extend(self.provider_failure_hold_items());
        items.extend(self.observation_items());
        items.extend(self.native_prompt_items());
        items.extend(self.unaccepted_input_items());
        items.extend(self.setup_items());
        items.extend(self.continuation_items());
        let task_items = self
            .tasks
            .iter()
            .filter_map(|task| self.task_item(task, &items))
            .collect::<Vec<_>>();
        items.extend(task_items);
        let mut seen = HashSet::new();
        items.retain(|item| seen.insert(item.id.clone()));
        items.sort_by_key(|item| item.category);
        items
    }

    fn permission_items(&self) -> impl Iterator<Item = AttentionItem> + '_ {
        fn permission_actor_label(request: &crate::domain::PermissionRequestDto) -> &'static str {
            request.role.map_or("The Single agent", |role| role.label())
        }
        self.permission_requests
            .iter()
            .filter(|request| request.actionable)
            .map(|request| match self.observation(
                ObservationKind::PermissionOnExitedSession,
                &request.id,
            ) {
                // An answer can no longer reach an exited process, so none is offered.
                Some(observation) => AttentionItem {
                    id: format!("permission_request:{}", request.id),
                    category: AttentionCategory::Blocked,
                    title: format!(
                        "{}'s permission request outlived its session",
                        permission_actor_label(request)
                    ),
                    reason: "The agent's session exited while this request was still waiting for an answer, so no answer can reach the agent now. Open agent output to see where it stopped.".into(),
                    task_title: self.task(&request.task_id).map(|task| task.title.clone()),
                    role: request.role,
                    action: AttentionActionKind::OpenAgentOutput.into(),
                    target: self.observed_session_target(observation),
                    held_tasks: Vec::new(),
                    details: Some(format!(
                        "Request {} to use {} · its session exited · native correlation {} · observed {}",
                        request.id,
                        request.tool_name,
                        if request.native_correlation_available {
                            "available"
                        } else {
                            "unavailable"
                        },
                        observation.opened_at
                    )),
                },
                None => AttentionItem {
                    id: format!("permission_request:{}", request.id),
                    category: AttentionCategory::Permission,
                    title: format!(
                        "{} is asking to use {}",
                        permission_actor_label(request),
                        request.tool_name
                    ),
                    reason: "The agent is waiting for you to approve or deny this request. Nothing runs until you decide.".into(),
                    task_title: self.task(&request.task_id).map(|task| task.title.clone()),
                    role: request.role,
                    action: AttentionActionKind::ReviewRequest.into(),
                    target: Some(AttentionTarget::PermissionRequest {
                        project_id: request.project_id.clone(),
                        task_id: request.task_id.clone(),
                        attempt_id: request.attempt_id.clone(),
                        session_id: request.session_id.clone(),
                        request_id: request.id.clone(),
                        request_revision: request.revision,
                    }),
                    held_tasks: Vec::new(),
                    details: None,
                },
            })
    }

    fn restore_hold_item(&self) -> Option<AttentionItem> {
        let hold = self.decisions.iter().find(|decision| {
            decision.subject.recovery_id.as_deref() == Some("database-restore-hold")
        })?;
        let held = |task: &&TaskDto| {
            hold.prerequisites
                .iter()
                .any(|item| json_text(&item.evidence, "task_id") == Some(task.id.as_str()))
        };
        Some(AttentionItem {
            id: "restore_hold".into(),
            category: AttentionCategory::Recovery,
            title: "Work is on hold after a database restore".into(),
            reason: hold
                .prerequisites
                .iter()
                .filter(|item| item.state != DecisionEvidenceState::Satisfied)
                .map(|item| item.message.as_deref().unwrap_or(&item.code))
                .collect::<Vec<_>>()
                .join("; "),
            task_title: None,
            role: None,
            action: AttentionActionKind::ResolveIssue.into(),
            target: None,
            held_tasks: self.tasks.iter().filter(held).map(task_target).collect(),
            details: None,
        })
    }

    fn coordinator_deferral_item(&self) -> Option<AttentionItem> {
        let deferral = self.coordinator_deferral.as_ref()?;
        let details = Some(format!(
            "Failing since {}: {}",
            deferral.since, deferral.cause
        ));
        // A failure while advancing one attempt belongs to that task; anything
        // else is service-wide and opens Diagnostics, which lists the event.
        if let Some(task) = deferral
            .attempt_id
            .as_deref()
            .and_then(|attempt| self.task_with_active_attempt(attempt))
        {
            return Some(AttentionItem {
                id: format!("coordinator_deferred:{}", task.id),
                category: AttentionCategory::Blocked,
                title: "Automatic progress is paused for this task".into(),
                reason: "The next workflow step for this task failed on every try. AgentPane keeps retrying it and continues on its own once it succeeds. Open the task to see its current state; Technical details has the failure.".into(),
                task_title: Some(task.title.clone()),
                role: None,
                action: AttentionActionKind::ResolveIssue.into(),
                target: Some(AttentionTarget::Task(task_target(task))),
                held_tasks: Vec::new(),
                details,
            });
        }
        Some(AttentionItem {
            id: "coordinator_deferred".into(),
            category: AttentionCategory::Blocked,
            title: "Automatic progress is paused".into(),
            reason: "A service step failed on every try, so waiting work is not advancing. AgentPane keeps retrying it and continues on its own once it succeeds. Diagnostics lists the failure.".into(),
            task_title: None,
            role: None,
            action: AttentionActionKind::OpenDiagnostics.into(),
            target: Some(AttentionTarget::Diagnostics),
            held_tasks: Vec::new(),
            details,
        })
    }

    // A staged replan can leave a live session on an earlier attempt. Only
    // the exact stop action for that session can route its held End notice.
    fn held_end_stop_task(&self, record: &serde_json::Value) -> Option<&TaskDto> {
        let session_id = json_text(record, "session_id")?;
        let attempt_id = json_text(record, "attempt_id")?;
        let session = self
            .sessions
            .iter()
            .find(|session| session["id"] == session_id && session["attempt_id"] == attempt_id)?;
        let task = self.task(json_text(session, "task_id")?)?;
        let current = active_attempt_id(task)?;
        if task.lifecycle != "ending"
            || !self.task_end.iter().any(|end| {
                end.task_id == task.id
                    && end.version == task.version
                    && end.phase == crate::domain::EndPhase::Held
                    && end.attempt_id.as_deref() == Some(current)
            })
        {
            return None;
        }
        self.continuation_actions
            .iter()
            .any(|action| {
                let binding = &action.binding;
                action.enabled
                    && matches!(
                        action.kind,
                        ContinuationActionKind::RetryGracefulStop
                            | ContinuationActionKind::ForceStopExactProcess
                    )
                    && binding["recovery_id"] == record["id"]
                    && binding["task_id"] == task.id
                    && binding["attempt_id"] == attempt_id
                    && binding["session_id"] == session_id
                    && binding["role_generation_id"] == session["role_generation_id"]
                    && binding["transcript_epoch"] == session["transcript_epoch"]
                    && binding["process_identity"] == session["process_identity"]
                    && binding["interrupt_requested_at"] == session["interrupt_requested_at"]
            })
            .then_some(task)
    }

    fn recovery_items(&self) -> impl Iterator<Item = AttentionItem> + '_ {
        self.recovery
            .iter()
            .filter(|record| json_text(record, "state") == Some("attention_required"))
            .filter_map(|record| {
                let recovery_id =
                    json_text(record, "id").filter(|id| *id != "database-restore-hold")?;
                let attempt_id = json_text(record, "attempt_id");
                let kind = record
                    .get("detail")
                    .and_then(|detail| json_text(detail, "kind"))
                    .unwrap_or("process_ownership");
                let role = json_text(record, "session_id")
                    .and_then(|session_id| self.session_role(session_id));
                let problem = recovery_title(kind, role);
                let setup = self.setup_owning_recovery(recovery_id);
                let active = attempt_id.and_then(|id| self.task_with_active_attempt(id));
                let held_stop = if setup.is_none()
                    && active.is_none()
                    && kind == "graceful_stop_deadline"
                {
                    self.held_end_stop_task(record)
                } else {
                    None
                };
                let (title, task_title, target) = match setup {
                    Some(setup) => {
                        let project_id = json_text(setup, "project_id").unwrap_or_default();
                        let project = self
                            .project(project_id)
                            .map_or(project_id, |item| item.display_name.as_str());
                        (
                            format!("{project} setup: {problem}"),
                            None,
                            json_text(setup, "setup_operation_id")
                                .and_then(|id| self.setup_target(id)),
                        )
                    }
                    None => match attempt_id.zip(active.or(held_stop)) {
                        Some((attempt_id, task)) => (
                            problem,
                            Some(task.title.clone()),
                            Some(AttentionTarget::RecoveryRecord {
                                project_id: task.project_id.clone(),
                                task_id: task.id.clone(),
                                attempt_id: attempt_id.to_owned(),
                                recovery_id: recovery_id.to_owned(),
                            }),
                        ),
                        // Unresolved records of a replaced attempt stay listed;
                        // they are still safety holds even without a current view.
                        None => (
                            format!("{problem} (earlier attempt)"),
                            attempt_id
                                .and_then(|id| self.task_with_any_attempt(id))
                                .map(|task| task.title.clone()),
                            None,
                        ),
                    },
                };
                let read_only = setup.is_none() && attempt_id.is_some() && target.is_none();
                let reason = if held_stop.is_some() {
                    "Open Decisions to review stop options for this earlier attempt. Once the agent has stopped, retry End.".to_owned()
                } else if read_only {
                    "This unresolved record belongs to an earlier attempt of the task, so no current page can resolve it. AgentPane keeps it as a safety record; its details are below.".to_owned()
                } else {
                    self.continuation_actions
                        .iter()
                        .find(|action| {
                            json_text(&action.binding, "recovery_id") == Some(recovery_id)
                        })
                        .map_or_else(
                            || {
                                "AgentPane must confirm what happened before automatic work can continue."
                                    .to_owned()
                            },
                            |action| action.reason.clone(),
                        )
                };
                let details = read_only.then(|| {
                    format!(
                        "Recovery record {recovery_id} · attempt {} · {kind} · updated {}",
                        attempt_id.unwrap_or("unknown"),
                        json_text(record, "updated_at").unwrap_or("unknown")
                    )
                });
                Some(AttentionItem {
                    id: format!("recovery_record:{recovery_id}"),
                    category: AttentionCategory::Recovery,
                    title,
                    reason,
                    task_title,
                    role,
                    action: AttentionActionKind::ResolveIssue.into(),
                    target,
                    held_tasks: Vec::new(),
                    details,
                })
            })
    }

    /// A TRIP installation nobody has started is an obligation only for a
    /// project that runs TRIP work: its default family, or a live TRIP task.
    /// A started setup stays visible whatever the project runs.
    fn trip_setup_needed(&self, project: &ProjectDto) -> bool {
        // The default team is a preference, not a pending action. New and
        // draft tasks prepare their own team. Preserve recovery for active work.
        !matches!(
            json_text(&project.trip, "readiness"),
            Some("not_initialized") | None
        ) || self.tasks.iter().any(|task| {
            task.project_id == project.id
                && !task.archived
                && !matches!(task.lifecycle.as_str(), "backlog" | "done" | "cancelled")
                && task
                    .workflow
                    .as_ref()
                    .is_none_or(|workflow| workflow.family == crate::domain::WorkflowFamily::Trip)
        })
    }

    fn setup_items(&self) -> impl Iterator<Item = AttentionItem> + '_ {
        self.projects
            .iter()
            .filter(|project| json_text(&project.trip, "readiness") != Some("ready"))
            .filter(|project| self.trip_setup_needed(project))
            .map(|project| {
                let readiness = json_text(&project.trip, "readiness");
                AttentionItem {
                    id: format!("project_setup:{}", project.id),
                    category: if readiness == Some("recovery_required") {
                        AttentionCategory::Recovery
                    } else {
                        AttentionCategory::Compatibility
                    },
                    title: format!(
                        "{} · TRIP {}",
                        project.display_name,
                        match readiness {
                            Some("not_initialized") | None => "team needs a check",
                            Some("setup_in_progress") => "checking the team",
                            Some("needs_upgrade_review") => "review the team update",
                            Some("recovery_required") => "agent checks interrupted",
                            Some(_) => "check the team",
                        }
                    ),
                    reason: if matches!(readiness, Some("not_initialized") | None) {
                        "Open the affected task to review its team and agent checks.".to_owned()
                    } else {
                        json_text(&project.trip, "reason")
                            .unwrap_or("Open a task and choose a team.")
                            .to_owned()
                    },
                    task_title: None,
                    role: None,
                    action: AttentionActionKind::OpenProjectSetup.into(),
                    target: Some(AttentionTarget::ProjectSetup {
                        project_id: project.id.clone(),
                        setup_operation_id: json_text(&project.trip, "setup_operation_id")
                            .map(str::to_owned),
                    }),
                    held_tasks: Vec::new(),
                    details: None,
                }
            })
    }

    fn continuation_items(&self) -> Vec<AttentionItem> {
        let open_recoveries = self
            .recovery
            .iter()
            .filter(|record| json_text(record, "state") == Some("attention_required"))
            .filter_map(|record| json_text(record, "id"))
            .collect::<HashSet<_>>();
        let unready_projects = self
            .projects
            .iter()
            .filter(|project| json_text(&project.trip, "readiness") != Some("ready"))
            .map(|project| project.id.as_str())
            .collect::<HashSet<_>>();
        self.continuation_actions
            .iter()
            .filter(|action| {
                action.owner != "service" || action.waiting_for.is_some() || action.enabled
            })
            // Projected only for an attempt awaiting this authorization, which
            // already has its own decision item.
            .filter(|action| {
                !matches!(action.kind, ContinuationActionKind::AuthorizeImplementation)
            })
            .filter(|action| {
                !json_text(&action.binding, "recovery_id")
                    .is_some_and(|id| open_recoveries.contains(id))
            })
            .filter_map(|action| {
                let target = self.continuation_target(action);
                match &target {
                    Some(AttentionTarget::ProjectSetup { project_id, .. })
                        if unready_projects.contains(project_id.as_str()) =>
                    {
                        None
                    }
                    _ => Some(self.continuation_item(action, target)),
                }
            })
            .collect()
    }

    fn continuation_item(
        &self,
        action: &ContinuationAction,
        target: Option<AttentionTarget>,
    ) -> AttentionItem {
        let identity = [
            "session_id",
            "recovery_id",
            "control_id",
            "switch_intent_id",
            "admission_id",
            "setup_operation_id",
            "attempt_id",
            "task_id",
            "project_id",
        ]
        .into_iter()
        .find_map(|key| json_text(&action.binding, key))
        .unwrap_or("instance");
        let role = json_text(&action.binding, "role")
            .and_then(|role| role.parse::<RoleKind>().ok())
            .or_else(|| {
                json_text(&action.binding, "session_id")
                    .and_then(|session_id| self.session_role(session_id))
            });
        let identity = if matches!(action.kind, ContinuationActionKind::PrepareCorrectedRuntime) {
            role.map_or_else(|| identity.to_owned(), |role| format!("{identity}:{role}"))
        } else {
            identity.to_owned()
        };
        let task_title = match &target {
            Some(AttentionTarget::ProjectSetup { .. }) => None,
            Some(target) => attention_task_id(target),
            None => json_text(&action.binding, "task_id"),
        }
        .and_then(|task_id| self.task(task_id))
        .map(|task| task.title.clone());
        let action_kind = match (&target, &action.kind) {
            (Some(AttentionTarget::ProjectSetup { .. }), _) => {
                AttentionActionKind::OpenProjectSetup
            }
            (
                Some(AttentionTarget::Session { .. }),
                ContinuationActionKind::WaitForExit
                | ContinuationActionKind::WaitForCapacity
                | ContinuationActionKind::WaitForService,
            ) => AttentionActionKind::OpenAgentOutput,
            (_, ContinuationActionKind::AuthorizeAdditionalExplorer) => {
                AttentionActionKind::ReviewRequest
            }
            _ => AttentionActionKind::ResolveIssue,
        };
        AttentionItem {
            id: format!("continuation:{}:{identity}", action.operation),
            category: continuation_category(&action.kind, &action.operation),
            title: continuation_title(&action.kind, &action.operation, role),
            reason: match &action.waiting_for {
                Some(waiting_for) => format!("{} Waiting for {waiting_for}.", action.reason),
                None => action.reason.clone(),
            },
            task_title,
            role,
            action: action_kind.into(),
            target,
            held_tasks: Vec::new(),
            details: matches!(action.kind, ContinuationActionKind::PrepareCorrectedRuntime).then(
                || {
                    format!(
                        "Failure category: {}. Recorded failure: {}",
                        json_text(&action.binding, "failure_category").unwrap_or("unavailable"),
                        json_text(&action.binding, "failure_reason").unwrap_or("unavailable")
                    )
                },
            ),
        }
    }

    fn continuation_target(&self, action: &ContinuationAction) -> Option<AttentionTarget> {
        let binding = &action.binding;
        if let Some(setup_operation_id) = json_text(binding, "setup_operation_id") {
            return self.setup_target(setup_operation_id);
        }
        if let Some(session_id) = json_text(binding, "session_id") {
            let session = self
                .sessions
                .iter()
                .find(|session| json_text(session, "id") == Some(session_id))?;
            let Some(task) = json_text(session, "task_id").and_then(|id| self.task(id)) else {
                return json_text(session, "setup_operation_id")
                    .and_then(|id| self.setup_target(id));
            };
            return Some(AttentionTarget::Session {
                project_id: task.project_id.clone(),
                task_id: task.id.clone(),
                attempt_id: json_text(session, "attempt_id")?.to_owned(),
                session_id: session_id.to_owned(),
                role_generation_id: json_text(session, "role_generation_id")?.to_owned(),
            });
        }
        let attempt_id = json_text(binding, "attempt_id");
        let task = json_text(binding, "task_id")
            .and_then(|id| self.task(id))
            .or_else(|| attempt_id.and_then(|id| self.task_with_active_attempt(id)));
        if let Some(task) = task {
            return match attempt_id {
                Some(attempt_id) => attempt_target(task, attempt_id),
                None => Some(AttentionTarget::Task(task_target(task))),
            };
        }
        let project = json_text(binding, "project_id").and_then(|id| self.project(id))?;
        Some(AttentionTarget::ProjectSetup {
            project_id: project.id.clone(),
            setup_operation_id: json_text(&project.trip, "setup_operation_id").map(str::to_owned),
        })
    }

    fn task_item(&self, task: &TaskDto, listed: &[AttentionItem]) -> Option<AttentionItem> {
        let attempt_id = active_attempt_id(task);
        let phase = current_task_phase(task);
        let task_scope = || Some(AttentionTarget::Task(task_target(task)));
        let result_decision = task
            .workflow
            .as_ref()
            .and_then(|workflow| workflow.run.as_ref())
            .is_some_and(|run| {
                run.result.is_some()
                    && run.available_actions.iter().any(|action| {
                        matches!(
                            action.as_str(),
                            "authorize_check" | "accept_result" | "request_rework"
                        )
                    })
            });
        let mut details = None;
        let (id, category, title, reason, action, target) = match (phase, task.attention.as_str()) {
            (Some(phase @ "awaiting_plan_approval"), _) => (
                format!("attempt:{}:{phase}", attempt_id?),
                AttentionCategory::Decision,
                "Plan ready for your approval".to_owned(),
                "The plan passed its independent review and is waiting for your approval."
                    .to_owned(),
                AttentionActionKind::ReviewPlan,
                attempt_target(task, attempt_id?),
            ),
            (Some(phase @ "awaiting_implementation_authorization"), _) => (
                format!("attempt:{}:{phase}", attempt_id?),
                AttentionCategory::Decision,
                "Approved plan is waiting to start".to_owned(),
                "Implementation starts only after you allow it for this exact plan.".to_owned(),
                AttentionActionKind::ReviewPlan,
                attempt_target(task, attempt_id?),
            ),
            (Some(phase @ "awaiting_human_review"), _) => (
                format!("attempt:{}:{phase}", attempt_id?),
                AttentionCategory::AwaitingAcceptance,
                "Result ready for your review".to_owned(),
                "The result passed its checks and final review. Review it, then accept it or request rework."
                    .to_owned(),
                AttentionActionKind::ReviewResult,
                attempt_target(task, attempt_id?),
            ),
            (Some(phase @ ("awaiting_checks" | "awaiting_human")), "needs_input")
                if result_decision =>
            {
                let run = task.workflow.as_ref()?.run.as_ref()?;
                (
                    format!("attempt:{}:{phase}", attempt_id?),
                    AttentionCategory::Decision,
                    if phase == "awaiting_checks" {
                        "Selected checks need your decision".to_owned()
                    } else {
                        "Result ready for your review".to_owned()
                    },
                    run.stage_reason.clone(),
                    AttentionActionKind::ReviewResult,
                    attempt_target(task, attempt_id?),
                )
            }
            (Some(phase @ "awaiting_human"), "none") => {
                let run = task.workflow.as_ref()?.run.as_ref()?;
                // A probe's result is admission evidence AgentPane settles itself.
                if run.probe_admission_id.is_some() {
                    return None;
                }
                (
                    format!("attempt:{}:{phase}", attempt_id?),
                    AttentionCategory::AwaitingAcceptance,
                    "Result ready for your review".to_owned(),
                    run.stage_reason.clone(),
                    AttentionActionKind::ReviewResult,
                    attempt_target(task, attempt_id?),
                )
            }
            (_, "none") => {
                // Automatic waits (capacity, queue order, admission) are shown
                // on the task; only a hold the user can act on is attention.
                let verify_profile = |decision: &&DecisionExplanation| {
                    decision
                        .next_action
                        .as_ref()
                        .is_some_and(|action| action.operation == "verify_task_profile")
                };
                let decision = self.decisions.iter().find(|decision| {
                    decision.subject.task_id.as_deref() == Some(task.id.as_str())
                        && (task.lifecycle == "ready"
                            || decision.disposition == DecisionDisposition::RetryDeferred
                            || verify_profile(decision))
                        && decision.disposition != DecisionDisposition::Ready
                        && decision
                            .primary_blocker
                            .as_ref()
                            .is_some_and(|blocker| blocker.owner == DecisionOwner::Human)
                })?;
                if matches!(
                    decision.reason_code.as_str(),
                    "scheduler.queue_paused"
                        | "scheduler.run_paused"
                        | "scheduler.start_limit"
                        | "scheduler.failure_limit"
                ) {
                    return None;
                }
                let reason = decision
                    .primary_blocker
                    .as_ref()
                    .and_then(|blocker| blocker.message.clone())
                    .unwrap_or_else(|| plain_decision_reason(&decision.reason_code));
                // Bind the team notice to the exact task and settings revision.
                let settings = decision
                    .next_action
                    .as_ref()
                    .filter(|action| action.operation == "verify_task_profile")
                    .and_then(|action| {
                        Some(AttentionTarget::RoleSettings {
                            project_id: task.project_id.clone(),
                            task_id: task.id.clone(),
                            role: action.binding.role?,
                            settings_revision: action.binding.settings_revision?,
                        })
                    });
                (
                    format!("task:{}:decision", task.id),
                    AttentionCategory::Blocked,
                    if settings.is_some() {
                        "The team needs an access check".to_owned()
                    } else if task.lifecycle == "ready" {
                        "Queued, but can't start yet".to_owned()
                    } else {
                        "Waiting to continue".to_owned()
                    },
                    reason,
                    if settings.is_some() {
                        AttentionActionKind::OpenAgentSettings
                    } else {
                        AttentionActionKind::ResolveIssue
                    },
                    settings.or_else(task_scope),
                )
            }
            (_, attention @ ("needs_recovery" | "restart_parked")) => {
                let explained = listed.iter().any(|item| {
                    item.category == AttentionCategory::Recovery
                        && item.target.as_ref().and_then(attention_task_id)
                            == Some(task.id.as_str())
                });
                if explained {
                    return None;
                }
                (
                    format!("task:{}:{attention}", task.id),
                    AttentionCategory::Recovery,
                    if attention == "restart_parked" {
                        "Paused after AgentPane restarted".to_owned()
                    } else {
                        "Needs recovery before it can continue".to_owned()
                    },
                    self.task_reason(task),
                    AttentionActionKind::ResolveIssue,
                    task_scope(),
                )
            }
            (_, attention) => {
                let answer = (attention == "needs_input")
                    .then(|| self.question_target(task))
                    .flatten();
                let mut reason = self.task_reason(task);
                if let Some((addition, observed)) = self.observed_hold(task) {
                    reason = format!("{reason} {addition}");
                    details = Some(observed);
                }
                (
                    format!("task:{}:{attention}", task.id),
                    match attention {
                        "needs_human_review" => AttentionCategory::AwaitingAcceptance,
                        "needs_input" | "needs_review_budget" => AttentionCategory::Decision,
                        _ => AttentionCategory::Blocked,
                    },
                    if self.decisions.iter().any(|decision| {
                        decision.subject.task_id.as_deref() == Some(task.id.as_str())
                            && decision.reason_code == "workflow.review_budget_exhausted"
                    }) {
                        "Code review limit reached".into()
                    } else {
                        task_attention_title(attention)
                    },
                    reason,
                    match attention {
                        "needs_human_review" => AttentionActionKind::ReviewResult,
                        _ if answer.is_some() => AttentionActionKind::AnswerQuestion,
                        "paused" => AttentionActionKind::OpenTask,
                        _ => AttentionActionKind::ResolveIssue,
                    },
                    answer.or_else(task_scope),
                )
            }
        };
        Some(AttentionItem {
            id,
            category,
            title,
            reason,
            task_title: Some(task.title.clone()),
            role: None,
            action: action.into(),
            target,
            held_tasks: Vec::new(),
            details,
        })
    }

    /// A recurrence or a superseded resume failure folds into the hold it explains.
    fn observed_hold(&self, task: &TaskDto) -> Option<(String, String)> {
        let attempt_id = active_attempt_id(task)?;
        self.observations
            .iter()
            .filter(|observation| observation.attempt_id.as_deref() == Some(attempt_id))
            .find_map(|observation| match (observation.kind, task.attention.as_str()) {
                (ObservationKind::RecurringBlock, "needs_input") if observation.current_block => Some((
                    format!(
                        "{} has now stopped this way at least twice in this attempt.",
                        observation.role.map_or("The agent", RoleKind::label)
                    ),
                    format!(
                        "Recurring {} reports from {}: {} effective holds in this attempt (counted up to 2) · latest report {} · observed {}",
                        json_text(&observation.evidence, "outcome").unwrap_or("blocked"),
                        observation.role.map_or("the agent", RoleKind::label),
                        observation.recurrence_count,
                        observation.last_counted_result_id.as_deref().unwrap_or("unknown"),
                        observation.opened_at
                    ),
                )),
                (ObservationKind::ResumeFailureAfterAcceptance, "resume_failed")
                    if self.observed_session_target(observation).is_some() => Some((
                    "AgentPane later saw the agent accept a turn in the resumed session, which superseded this failure, and nothing else explains the hold. Check the agent's output before choosing Continue.".to_owned(),
                    format!(
                        "Superseded resume rejection {} · reconciled turn {} · confirmed on two checks · observed {}",
                        observation.source_id.as_deref().unwrap_or("unknown"),
                        json_text(&observation.evidence, "turn_reconciled_event_id").unwrap_or("unknown"),
                        observation.opened_at
                    ),
                )),
                _ => None,
            })
    }

    fn observation(&self, kind: ObservationKind, source_id: &str) -> Option<&OpenObservation> {
        self.observations.iter().find(|observation| {
            observation.kind == kind
                && observation.source_id.as_deref() == Some(source_id)
                && self.observed_session_target(observation).is_some()
        })
    }

    /// Only the recorded generation and invocation remain a target while the
    /// task still shows that attempt; a resumed invocation is never substituted.
    fn observed_session_target(&self, observation: &OpenObservation) -> Option<AttentionTarget> {
        let session_id = observation.session_id.as_deref()?;
        let session = self
            .sessions
            .iter()
            .find(|session| json_text(session, "id") == Some(session_id))?;
        let attempt_id = json_text(session, "attempt_id")?;
        let role_generation_id = json_text(session, "role_generation_id")?;
        if observation.attempt_id.as_deref() != Some(attempt_id)
            || observation.role_generation_id.as_deref() != Some(role_generation_id)
            || observation.transcript_epoch.as_deref() != json_text(session, "transcript_epoch")
            || observation.transcript_epoch.is_none()
        {
            return None;
        }
        let task = self.task_with_active_attempt(attempt_id)?;
        Some(AttentionTarget::Session {
            project_id: task.project_id.clone(),
            task_id: task.id.clone(),
            attempt_id: attempt_id.to_owned(),
            session_id: session_id.to_owned(),
            role_generation_id: role_generation_id.to_owned(),
        })
    }

    /// Classification-only items; permission, recurrence and resume observations
    /// are folded into the items for the hold or request they explain instead.
    fn observation_items(&self) -> Vec<AttentionItem> {
        self.observations
            .iter()
            .filter_map(|observation| {
                if !matches!(observation.kind, ObservationKind::AttemptWithoutLiveSession | ObservationKind::RecurringBlock)
                    && self.observed_session_target(observation).is_none() {
                    return Some(AttentionItem {
                        id: format!("attention_observation:{}", observation.id),
                        category: AttentionCategory::Blocked,
                        title: "An earlier observation needs a refresh".into(),
                        reason: "The original agent invocation is no longer available for this observation. Refresh to check its current state.".into(),
                        task_title: observation.task_id.as_deref().and_then(|id| self.task(id)).map(|task| task.title.clone()),
                        role: observation.role,
                        action: AttentionActionKind::OpenAgentOutput.into(),
                        target: None,
                        held_tasks: Vec::new(),
                        details: Some(format!("Kind {} · original session {} · invocation {} · observed {}",
                            observation.kind.as_str(), observation.session_id.as_deref().unwrap_or("unknown"),
                            observation.transcript_epoch.as_deref().unwrap_or("unknown"), observation.opened_at)),
                    });
                }
                let who = observation.role.map_or("The agent", RoleKind::label);
                let session = observation.session_id.as_deref().unwrap_or("unknown");
                let (id, title, reason, target, details) = match observation.kind {
                    ObservationKind::ProcessWithoutAcceptedTurn => (
                        format!("attention_observation:{}", observation.id),
                        format!("{who}'s acceptance has not been observed"),
                        format!("{who}'s session has been running for more than {ACCEPTANCE_OBSERVATION_SECONDS} seconds, but AgentPane has not seen it accept its instructions. This is an observation, not proof that anything failed. Open agent output to see what the agent shows."),
                        self.observed_session_target(observation),
                        format!(
                            "Session started {} · no accepted prompt after {ACCEPTANCE_OBSERVATION_SECONDS} seconds, confirmed on two checks · session {session} · invocation {} · observed {}",
                            observed_fact(observation, "session_started_at"),
                            observation.source_id.as_deref().unwrap_or("initial launch"),
                            observation.opened_at
                        ),
                    ),
                    ObservationKind::QuietTurn => (
                        format!("attention_observation:{}", observation.id),
                        format!("{who} has been quiet for a while"),
                        format!(
                            "{who}'s current turn started more than 10 minutes ago, and AgentPane has seen no new output or activity from it for 5 minutes. This does not prove the agent is stuck; it may be working quietly. Open agent output to check.{}",
                            if observation.uncertain {
                                " AgentPane cannot currently confirm the agent's process or output, so this may be out of date."
                            } else {
                                ""
                            }
                        ),
                        self.observed_session_target(observation),
                        format!(
                            "Turn accepted {} · no new output or hook activity since {} · thresholds: turn older than 10 minutes, quiet for 5 minutes, two checks · session {session} · observed {}",
                            observed_fact(observation, "accepted_at"),
                            observed_fact(observation, "observed_since"),
                            observation.opened_at
                        ),
                    ),
                    ObservationKind::AttemptWithoutLiveSession => (
                        format!("attention_observation:{}", observation.id),
                        "No agent session is running for this task".to_owned(),
                        "This task is waiting on its manager, but AgentPane has not seen any running agent session for more than a minute. Open the task's Activity to check its agents.".to_owned(),
                        observation
                            .attempt_id
                            .as_deref()
                            .and_then(|attempt_id| self.task_with_active_attempt(attempt_id))
                            .map(|task| AttentionTarget::Task(task_target(task))),
                        format!(
                            "No live effective session observed since {} · phase {} · threshold 60 seconds, two checks with a complete process inventory · observed {}",
                            observed_fact(observation, "observed_since"),
                            observed_fact(observation, "phase"),
                            observation.opened_at
                        ),
                    ),
                    ObservationKind::GuidanceUnaccepted => (
                        format!(
                            "guidance_unaccepted:{}",
                            observation.source_id.as_deref().unwrap_or(&observation.id)
                        ),
                        format!("{who} has not confirmed your guidance yet"),
                        "AgentPane typed the guidance into the agent's terminal and pressed Enter once, but the agent has not reported receiving it. This does not mean the agent is stuck. Open agent output to check whether the text is still in its input box; AgentPane will not press Enter again or resend it.".to_owned(),
                        self.observed_session_target(observation),
                        format!(
                            "Guidance written at {}; no acceptance from the agent was recorded within {ACCEPTANCE_OBSERVATION_SECONDS} seconds · session {session} · observed {}",
                            observed_fact(observation, "written_at"),
                            observation.opened_at
                        ),
                    ),
                    ObservationKind::BusyAfterExit => (
                        format!("attention_observation:{}", observation.id),
                        format!("{who} exited while still recorded as working"),
                        format!("{who}'s session exited while AgentPane still recorded it as working, and no report or stop request explains it. Its last turn may not have finished. Open agent output to see where it stopped."),
                        self.observed_session_target(observation),
                        format!(
                            "Exited {} with readiness {} · confirmed on two checks · session {session} · observed {}",
                            observed_fact(observation, "exited_at"),
                            observed_fact(observation, "readiness"),
                            observation.opened_at
                        ),
                    ),
                    ObservationKind::PermissionOnExitedSession => {
                        if self.permission_requests.iter().any(|request| request.actionable
                            && observation.source_id.as_deref() == Some(request.id.as_str())) {
                            return None;
                        }
                        (
                            format!("attention_observation:{}", observation.id),
                            "A permission request outlived its session".to_owned(),
                            "AgentPane previously observed an unanswered request after the agent exited. The original request is unavailable now. Refresh to check its current state.".to_owned(),
                            None,
                            format!("Request {} · observed {}", observation.source_id.as_deref().unwrap_or("unknown"), observation.opened_at),
                        )
                    }
                    ObservationKind::ResumeFailureAfterAcceptance | ObservationKind::RecurringBlock => {
                        if observation.task_id.as_deref().and_then(|id| self.task(id))
                            .is_some_and(|task| active_attempt_id(task) == observation.attempt_id.as_deref()
                                && match observation.kind {
                                    ObservationKind::RecurringBlock => task.attention == "needs_input" && observation.current_block,
                                    ObservationKind::ResumeFailureAfterAcceptance => task.attention == "resume_failed",
                                    _ => false,
                                }) {
                            return None;
                        }
                        (
                            format!("attention_observation:{}", observation.id),
                            "An earlier observation needs a refresh".to_owned(),
                            "AgentPane cannot currently show the original hold this observation described. Refresh to check its current state.".to_owned(),
                            None,
                            format!("Kind {} · source {} · observed {}", observation.kind.as_str(), observation.source_id.as_deref().unwrap_or("unknown"), observation.opened_at),
                        )
                    }
                };
                let reason = if observation.uncertain && observation.kind != ObservationKind::QuietTurn {
                    format!("{reason} AgentPane cannot currently confirm the latest evidence, so this observation may be out of date.")
                } else {
                    reason
                };
                Some(AttentionItem {
                    id,
                    category: AttentionCategory::Blocked,
                    title,
                    reason,
                    task_title: observation
                        .task_id
                        .as_deref()
                        .and_then(|task_id| self.task(task_id))
                        .map(|task| task.title.clone()),
                    role: observation.role,
                    action: AttentionActionKind::OpenAgentOutput.into(),
                    target,
                    held_tasks: Vec::new(),
                    details: Some(details),
                })
            })
            .collect()
    }

    /// A running manager of the active attempt that is waiting on a reported
    /// question, which the dashboard can answer through guidance.
    fn question_target(&self, task: &TaskDto) -> Option<AttentionTarget> {
        let attempt_id = active_attempt_id(task)?;
        let asked = self.decisions.iter().any(|decision| {
            decision.subject.task_id.as_deref() == Some(task.id.as_str())
                && decision.primary_blocker.as_ref().is_some_and(|blocker| {
                    json_text(&blocker.evidence, "hold_reason") == Some("role_needs_input")
                })
        });
        if !asked {
            return None;
        }
        let manager = self.sessions.iter().find(|session| {
            json_text(session, "attempt_id") == Some(attempt_id)
                && json_text(session, "role") == Some("manager")
                && json_text(session, "status") == Some("running")
        })?;
        Some(AttentionTarget::Session {
            project_id: task.project_id.clone(),
            task_id: task.id.clone(),
            attempt_id: attempt_id.to_owned(),
            session_id: json_text(manager, "id")?.to_owned(),
            role_generation_id: json_text(manager, "role_generation_id")?.to_owned(),
        })
    }

    fn task_reason(&self, task: &TaskDto) -> String {
        self.decisions
            .iter()
            .find(|decision| decision.subject.task_id.as_deref() == Some(task.id.as_str()))
            .and_then(|decision| decision.primary_blocker.as_ref()?.message.clone())
            .unwrap_or_else(|| match task.attention.as_str() {
                "needs_input" => "The task is waiting for you. Open it to see what it needs, then choose Continue when it can go on.".into(),
                "needs_review_budget" => {
                    "Every allowed review for this attempt has been used. Open the task to decide how to continue.".into()
                }
                "needs_recovery" => {
                    "AgentPane must confirm what happened to this task's agents before automatic work can continue.".into()
                }
                "restart_parked" => "This task was paused when AgentPane restarted. Open it to resume or continue.".into(),
                "paused" => "Automatic progress is paused for this task. Choose Continue when you want it to go on.".into(),
                "pause_requested" => "The task will pause when the current step finishes.".into(),
                "queued_capacity" => "The task is waiting for a free agent slot and will continue automatically.".into(),
                "blocked" => "The task cannot continue with its current settings. Open it to see why.".into(),
                other => plain_words(other),
            })
    }

    /// One item per failed turn of a still-open session of a task's current
    /// attempt. The item routes to agent output; it grants no retry and records
    /// no verdict, and a later turn or activity removes it.
    fn native_turn_failure_items(&self) -> impl Iterator<Item = AttentionItem> + '_ {
        self.sessions.iter().filter_map(|session| {
            let failure = session.pointer("/native_turn/failure")?;
            let hook_event_id = json_text(failure, "hook_event_id")?;
            if json_text(session, "status") != Some("running") {
                return None;
            }
            let attempt_id = json_text(session, "attempt_id")?;
            let task = self.task_with_active_attempt(attempt_id)?;
            let role = json_text(session, "role").and_then(|role| role.parse::<RoleKind>().ok());
            let (cause, next_step) =
                native_turn_failure_explanation(json_text(failure, "kind").unwrap_or("unknown"));
            Some(AttentionItem {
                id: format!("native_turn_failure:{hook_event_id}"),
                category: AttentionCategory::Blocked,
                title: format!(
                    "{}'s turn stopped with a provider error",
                    role.map_or("The agent", RoleKind::label)
                ),
                reason: format!(
                    "The provider ended the agent's turn ({cause}). The session is still open. AgentPane does not retry or switch models in response to this notice. {next_step}"
                ),
                task_title: Some(task.title.clone()),
                role,
                action: AttentionActionKind::OpenAgentOutput.into(),
                target: Some(AttentionTarget::Session {
                    project_id: task.project_id.clone(),
                    task_id: task.id.clone(),
                    attempt_id: attempt_id.to_owned(),
                    session_id: json_text(session, "id")?.to_owned(),
                    role_generation_id: json_text(session, "role_generation_id")?.to_owned(),
                }),
                held_tasks: Vec::new(),
                details: json_text(failure, "provider_error")
                    .map(|error| format!("Provider error: {error}")),
            })
        })
    }

    fn codex_capacity_items(&self) -> impl Iterator<Item = AttentionItem> + '_ {
        self.codex_capacity.iter().filter_map(|(binding, kind)| {
            let task = self.task_with_active_attempt(&binding.attempt_id)?;
            let (title, reason) = match kind {
                NativeTurnFailureKind::Overloaded => (
                    "Codex reported model capacity",
                    "Codex reported that the selected model is at capacity; open agent output to inspect it and choose the next action.".to_owned(),
                ),
                _ => {
                    let (cause, remedy) = native_turn_failure_explanation(kind.as_str());
                    ("Codex reported a provider error", format!("Codex reported {cause}. {remedy} Open agent output to choose the next action."))
                }
            };
            Some(AttentionItem {
                id: format!("codex_capacity:{}", binding.accepted_hook_id),
                category: AttentionCategory::Blocked,
                title: title.into(),
                reason,
                task_title: Some(task.title.clone()),
                role: self.session_role(&binding.session_id),
                action: AttentionActionKind::OpenAgentOutput.into(),
                target: Some(AttentionTarget::Session {
                    project_id: task.project_id.clone(),
                    task_id: task.id.clone(),
                    attempt_id: binding.attempt_id.clone(),
                    session_id: binding.session_id.clone(),
                    role_generation_id: binding.role_generation_id.clone(),
                }),
                held_tasks: Vec::new(),
                details: None,
            })
        })
    }

    /// Not filtered to running sessions: an exited session's hold still restricts its role.
    fn provider_failure_hold_items(&self) -> Vec<AttentionItem> {
        let mut items = Vec::new();
        for session in self.sessions {
            let Some(holds) = session
                .get("provider_failure_holds")
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            let (Some(session_id), Some(role_generation_id), Some(attempt_id), Some(role)) = (
                json_text(session, "id"),
                json_text(session, "role_generation_id"),
                json_text(session, "attempt_id"),
                json_text(session, "role").and_then(|role| role.parse::<RoleKind>().ok()),
            ) else {
                continue;
            };
            let Some(task) = self.task_with_active_attempt(attempt_id) else {
                continue;
            };
            for hold in holds {
                let Ok(hold) = serde_json::from_value::<ProviderFailureHoldDto>(hold.clone())
                else {
                    continue;
                };
                let cooldown = hold
                    .expires_at
                    .as_deref()
                    .map_or_else(String::new, |until| {
                        format!(" · app cooldown until {until}")
                    });
                let source = match &hold.failure_source {
                    crate::domain::ProviderFailureSource::FailureHook {
                        failure_hook_event_id,
                    } => {
                        format!("failure hook {failure_hook_event_id}")
                    }
                    crate::domain::ProviderFailureSource::CodexHistory {
                        history_observation_id,
                    } => {
                        format!("history observation {history_observation_id}")
                    }
                };
                items.push(AttentionItem {
                    id: format!("provider_failure_hold:{}", hold.id),
                    category: AttentionCategory::Blocked,
                    title: format!("{} is on hold after a provider error", role.label()),
                    reason: provider_failure_hold_message(
                        role,
                        hold.kind,
                        hold.expires_at.is_some(),
                    ),
                    task_title: Some(task.title.clone()),
                    role: Some(role),
                    // The release control is on the session, which only the Activity tab shows.
                    action: AttentionActionKind::OpenAgentOutput.into(),
                    target: Some(AttentionTarget::Session {
                        project_id: task.project_id.clone(),
                        task_id: task.id.clone(),
                        attempt_id: attempt_id.to_owned(),
                        session_id: session_id.to_owned(),
                        role_generation_id: role_generation_id.to_owned(),
                    }),
                    held_tasks: Vec::new(),
                    details: Some(format!(
                        "{} · {} attribution{cooldown} · hold {} · {source}",
                        hold.kind.as_str(),
                        hold.attribution.as_str(),
                        hold.id
                    )),
                });
            }
        }
        items
    }

    /// One item per standing generic wait of a still-open session of a task's
    /// current attempt. It only routes to agent output; while the same session
    /// has an actionable application request, that request's item already
    /// leads there and this one is withheld.
    fn native_prompt_items(&self) -> impl Iterator<Item = AttentionItem> + '_ {
        self.sessions.iter().filter_map(|session| {
            let prompt = session.get("native_prompt")?;
            if prompt.get("dismissed").and_then(serde_json::Value::as_bool) == Some(true) {
                return None;
            }
            let hook_event_id = json_text(prompt, "hook_event_id")?;
            let kind = json_text(prompt, "kind")?.parse::<NativePromptKind>().ok()?;
            let session_id = json_text(session, "id")?;
            if json_text(session, "status") != Some("running")
                || self
                    .permission_requests
                    .iter()
                    .any(|request| request.session_id == session_id && request.actionable)
            {
                return None;
            }
            let attempt_id = json_text(session, "attempt_id")?;
            let task = self.task_with_active_attempt(attempt_id)?;
            let role = json_text(session, "role").and_then(|role| role.parse::<RoleKind>().ok());
            Some(AttentionItem {
                id: format!("native_prompt:{hook_event_id}"),
                category: AttentionCategory::Blocked,
                title: format!(
                    "{} is waiting in its terminal",
                    role.map_or("The agent", RoleKind::label)
                ),
                reason: format!(
                    "{} AgentPane cannot see or answer this prompt itself. Open agent output to respond there.",
                    match kind {
                        NativePromptKind::PermissionPrompt => "The agent's terminal is asking for a permission, for example a network or tool approval.",
                        NativePromptKind::ElicitationDialog => "A tool connected to the agent is asking for input in its terminal.",
                        NativePromptKind::ElicitationUrlDialog => "A tool connected to the agent asks you to open a link from its terminal.",
                        NativePromptKind::AgentNeedsInput => "The agent's terminal says it needs your input.",
                    }
                ),
                task_title: Some(task.title.clone()),
                role,
                action: AttentionActionKind::OpenAgentOutput.into(),
                target: Some(AttentionTarget::Session {
                    project_id: task.project_id.clone(),
                    task_id: task.id.clone(),
                    attempt_id: attempt_id.to_owned(),
                    session_id: session_id.to_owned(),
                    role_generation_id: json_text(session, "role_generation_id")?.to_owned(),
                }),
                held_tasks: Vec::new(),
                details: None,
            })
        })
    }

    /// One item per unaccepted input of a still-open session of a task's
    /// current attempt, kept under the exact guidance or resume invocation. It
    /// only routes to agent output and says nothing about whether the agent is
    /// working.
    fn unaccepted_input_items(&self) -> Vec<AttentionItem> {
        let mut items = Vec::new();
        for session in self.sessions {
            if json_text(session, "status") != Some("running") {
                continue;
            }
            let Some(inputs) = session
                .get("unaccepted_inputs")
                .and_then(serde_json::Value::as_array)
            else {
                continue;
            };
            let (Some(session_id), Some(role_generation_id), Some(attempt_id)) = (
                json_text(session, "id"),
                json_text(session, "role_generation_id"),
                json_text(session, "attempt_id"),
            ) else {
                continue;
            };
            let Some(task) = self.task_with_active_attempt(attempt_id) else {
                continue;
            };
            let role = json_text(session, "role").and_then(|role| role.parse::<RoleKind>().ok());
            let who = role.map_or("The agent", RoleKind::label);
            for input in inputs {
                let Ok(input) = serde_json::from_value::<UnacceptedInputDto>(input.clone()) else {
                    continue;
                };
                let observed = match input.kind {
                    UnacceptedInputKind::Guidance => {
                        self.observation(ObservationKind::GuidanceUnaccepted, &input.id)
                    }
                    UnacceptedInputKind::Resume => {
                        self.observation(ObservationKind::ProcessWithoutAcceptedTurn, &input.id)
                    }
                };
                if observed.is_some() {
                    continue;
                }
                let (prefix, title, reason, sent) = match input.kind {
                    UnacceptedInputKind::Guidance => (
                        "guidance_unaccepted",
                        format!("{who} has not confirmed your guidance yet"),
                        "AgentPane typed the guidance into the agent's terminal and pressed Enter once, but the agent has not reported receiving it. This does not mean the agent is stuck. Open agent output to check whether the text is still in its input box; AgentPane will not press Enter again or resend it.",
                        "Guidance written",
                    ),
                    UnacceptedInputKind::Resume => (
                        "resume_unaccepted",
                        format!("{who} has not confirmed its resumed instructions yet"),
                        "AgentPane resumed this agent session with its instructions, but the agent has not reported receiving them. This does not mean the agent is stuck. Open agent output to see what it shows; AgentPane will not restart it or send the instructions again.",
                        "Resume reserved",
                    ),
                };
                items.push(AttentionItem {
                    id: format!("{prefix}:{}", input.id),
                    category: AttentionCategory::Blocked,
                    title,
                    reason: reason.into(),
                    task_title: Some(task.title.clone()),
                    role,
                    action: AttentionActionKind::OpenAgentOutput.into(),
                    target: Some(AttentionTarget::Session {
                        project_id: task.project_id.clone(),
                        task_id: task.id.clone(),
                        attempt_id: attempt_id.to_owned(),
                        session_id: session_id.to_owned(),
                        role_generation_id: role_generation_id.to_owned(),
                    }),
                    held_tasks: Vec::new(),
                    details: Some(format!(
                        "{sent} at {}; no acceptance from the agent was recorded within {ACCEPTANCE_OBSERVATION_SECONDS} seconds.",
                        input.since
                    )),
                });
            }
        }
        items
    }

    fn task(&self, task_id: &str) -> Option<&TaskDto> {
        self.tasks.iter().find(|task| task.id == task_id)
    }

    fn task_with_active_attempt(&self, attempt_id: &str) -> Option<&TaskDto> {
        self.tasks
            .iter()
            .find(|task| active_attempt_id(task) == Some(attempt_id))
    }

    /// The task that owns `attempt_id` through a session, even when a newer
    /// attempt has replaced it; for labelling only, never for targeting.
    fn task_with_any_attempt(&self, attempt_id: &str) -> Option<&TaskDto> {
        self.sessions
            .iter()
            .find(|session| json_text(session, "attempt_id") == Some(attempt_id))
            .and_then(|session| json_text(session, "task_id"))
            .and_then(|task_id| self.task(task_id))
    }

    fn session_role(&self, session_id: &str) -> Option<RoleKind> {
        self.sessions
            .iter()
            .find(|session| json_text(session, "id") == Some(session_id))
            .and_then(|session| json_text(session, "role"))
            .and_then(|role| role.parse().ok())
    }

    fn project(&self, project_id: &str) -> Option<&ProjectDto> {
        self.projects
            .iter()
            .find(|project| project.id == project_id)
    }

    fn setup_owning_recovery(&self, recovery_id: &str) -> Option<&serde_json::Value> {
        self.trip_setups.iter().find(|setup| {
            setup
                .get("recoveries")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|rows| {
                    rows.iter()
                        .any(|row| json_text(row, "record_id") == Some(recovery_id))
                })
        })
    }

    /// The dashboard shows only a project's current setup operation, so an
    /// older operation's binding has no target rather than the newer setup.
    fn setup_target(&self, setup_operation_id: &str) -> Option<AttentionTarget> {
        let setup = self
            .trip_setups
            .iter()
            .find(|setup| json_text(setup, "setup_operation_id") == Some(setup_operation_id))?;
        let project = self.project(json_text(setup, "project_id")?)?;
        (json_text(&project.trip, "setup_operation_id") == Some(setup_operation_id)).then(|| {
            AttentionTarget::ProjectSetup {
                project_id: project.id.clone(),
                setup_operation_id: Some(setup_operation_id.to_owned()),
            }
        })
    }
}

fn plain_words(value: &str) -> String {
    let words = value.replace(['_', '.'], " ");
    let mut characters = words.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

fn role_name(role: Option<RoleKind>) -> &'static str {
    role.map_or("An agent", RoleKind::label)
}

fn recovery_title(kind: &str, role: Option<RoleKind>) -> String {
    match kind {
        "workspace_reservation" => "The task's workspace could not be prepared".into(),
        "graceful_stop_deadline" => format!("{} did not stop in time", role_name(role)),
        "rework_materialization" => "Rework could not be set up".into(),
        "database_restore_claim" | "database_restore_freeze" => {
            "Restored work needs your confirmation".into()
        }
        "coordinator_failure" => "An automatic step failed".into(),
        _ => format!(
            "Confirm that {} has stopped",
            role_name(role).to_lowercase()
        ),
    }
}

fn task_attention_title(attention: &str) -> String {
    match attention {
        "needs_input" => "Needs your input".into(),
        "needs_human_review" => "Result ready for your review".into(),
        "needs_review_budget" => "Review allowance used up".into(),
        "paused" => "Paused".into(),
        "pause_requested" => "Pausing after the current step".into(),
        "queued_capacity" => "Waiting for a free agent slot".into(),
        "blocked" => "Can't continue with current settings".into(),
        "run_next_requested" => "Preparing task".into(),
        other => plain_words(other),
    }
}

/// Plain explanation for a decision whose blocker carries no message.
fn plain_decision_reason(reason_code: &str) -> String {
    plain_scheduler_reason(reason_code)
        .unwrap_or_else(|| plain_words(reason_code.rsplit('.').next().unwrap_or(reason_code)))
}

/// Plain explanations for scheduler admission holds, used when the hold
/// itself carries no message.
pub(crate) fn plain_scheduler_reason(reason_code: &str) -> Option<String> {
    Some(match reason_code {
        "scheduler.global_capacity_full" => {
            "The maximum number of tasks is already running. This task starts automatically when one finishes."
        }
        "scheduler.queue_paused" => {
            "Automatic start is off for this project. Original folder tasks need Automatic. Eligible separate workspaces can be prepared individually."
        }
        "scheduler.run_paused" => {
            "You paused automatic starts for this run. Resume starts in the queue."
        }
        "scheduler.start_limit" => {
            "This run reached its automatic start limit. Raise the limit or reset the counts in the queue."
        }
        "scheduler.failure_limit" => {
            "This run reached its consecutive failure limit. Review the failures, then reset the counts in the queue."
        }
        "scheduler.project_capacity_full" => {
            "This project has reached its task limit. Wait for a slot or raise the limit in the queue."
        }
        "scheduler.repository_claim_active" => {
            "Another task is using this repository. This task starts automatically when that task finishes."
        }
        "scheduler.dependency_ended" => {
            "A task this depends on has ended. Replace or remove that dependency before queuing again."
        }
        "scheduler.dependency_incomplete" => {
            "This task is waiting for a task it depends on to be completed."
        }
        "scheduler.role_settings_missing" => {
            "This task needs a complete team. Open the task and choose a team preset."
        }
        "scheduler.capability_authority_stale" | "scheduler.task_profile_authority_stale" => {
            "This team needs a new access check. Review the team on the task and save the workflow to return it to Drafts."
        }
        "scheduler.manager_capacity_full" => {
            "Review the provider and Manager limits in Settings. A Manager needs room for a worker."
        }
        _ => return None,
    }
    .to_owned())
}

fn continuation_category(kind: &ContinuationActionKind, operation: &str) -> AttentionCategory {
    use AttentionCategory::{Blocked, Compatibility, Decision, Recovery};
    match kind {
        ContinuationActionKind::ExactResume if operation == "runtime_probe_resume" => Decision,
        ContinuationActionKind::WaitForCapacity | ContinuationActionKind::WaitForService => Blocked,
        ContinuationActionKind::PrepareCorrectedRuntime
        | ContinuationActionKind::MigrateAttempt
        | ContinuationActionKind::StartManagedLegacyAttempt => Compatibility,
        ContinuationActionKind::AuthorizeImplementation
        | ContinuationActionKind::AuthorizeAdditionalExplorer
        | ContinuationActionKind::AuthorizationRequired => Decision,
        ContinuationActionKind::ExactResume
        | ContinuationActionKind::FreshAccountedRetry
        | ContinuationActionKind::ReplaceStaleAuthority
        | ContinuationActionKind::WaitForExit
        | ContinuationActionKind::RecoverOwnership
        | ContinuationActionKind::RecoverFailedStep
        | ContinuationActionKind::RetryGracefulStop
        | ContinuationActionKind::ForceStopExactProcess
        | ContinuationActionKind::RecoverSetupApply
        | ContinuationActionKind::RecoverWorkspaceReservation
        | ContinuationActionKind::ContinueFreshDispatch
        | ContinuationActionKind::RefreshAndReconcile
        | ContinuationActionKind::TerminalIncomplete => Recovery,
    }
}

fn continuation_title(
    kind: &ContinuationActionKind,
    operation: &str,
    role: Option<RoleKind>,
) -> String {
    let who = role_name(role);
    match kind {
        ContinuationActionKind::ExactResume if operation == "runtime_probe_resume" => {
            format!("{who} verification is ready to finish")
        }
        ContinuationActionKind::ExactResume => format!("{who} stopped before finishing"),
        ContinuationActionKind::FreshAccountedRetry => format!("{who} needs a fresh start"),
        ContinuationActionKind::ReplaceStaleAuthority => format!("{who} needs updated settings"),
        ContinuationActionKind::WaitForExit => {
            format!("Waiting for {} to stop", who.to_lowercase())
        }
        ContinuationActionKind::WaitForCapacity => "Waiting for a free agent slot".into(),
        ContinuationActionKind::WaitForService => "Waiting for AgentPane to be ready".into(),
        ContinuationActionKind::RecoverOwnership => {
            format!("Confirm that {} has stopped", who.to_lowercase())
        }
        ContinuationActionKind::RecoverFailedStep => "An automatic step failed".into(),
        ContinuationActionKind::RetryGracefulStop
        | ContinuationActionKind::ForceStopExactProcess => {
            format!("{who} did not stop in time")
        }
        ContinuationActionKind::PrepareCorrectedRuntime => {
            format!("{who} needs another access check")
        }
        ContinuationActionKind::AuthorizeImplementation => {
            "Approved plan is waiting to start".into()
        }
        ContinuationActionKind::MigrateAttempt => {
            "Task needs to move to the current workflow".into()
        }
        ContinuationActionKind::AuthorizeAdditionalExplorer => {
            "An extra Explorer call needs your approval".into()
        }
        ContinuationActionKind::RecoverSetupApply => "Setup installation needs recovery".into(),
        ContinuationActionKind::RecoverWorkspaceReservation => {
            "The task's workspace could not be prepared".into()
        }
        ContinuationActionKind::ContinueFreshDispatch => {
            "Ready to continue with a new agent session".into()
        }
        ContinuationActionKind::StartManagedLegacyAttempt => {
            "Imported task needs a fresh start".into()
        }
        ContinuationActionKind::RefreshAndReconcile => {
            "A request was rejected; review it and try again".into()
        }
        ContinuationActionKind::AuthorizationRequired => {
            format!("{who} can't continue without a new approval")
        }
        ContinuationActionKind::TerminalIncomplete => {
            format!("{who} can't continue automatically")
        }
    }
}

/// Only the task's active attempt has a dashboard view; any other attempt
/// yields no target rather than the newer one.
fn attempt_target(task: &TaskDto, attempt_id: &str) -> Option<AttentionTarget> {
    let attempt = task
        .active_attempt
        .as_ref()
        .filter(|attempt| json_text(attempt, "id") == Some(attempt_id))?;
    Some(AttentionTarget::Attempt {
        project_id: task.project_id.clone(),
        task_id: task.id.clone(),
        attempt_id: attempt_id.to_owned(),
        phase: json_text(attempt, "phase")?.to_owned(),
        plan_hash: json_text(attempt, "plan_hash").map(str::to_owned),
        candidate_hash: json_text(attempt, "candidate_hash").map(str::to_owned),
    })
}

fn task_target(task: &TaskDto) -> TaskAttentionTarget {
    TaskAttentionTarget {
        project_id: task.project_id.clone(),
        task_id: task.id.clone(),
        task_version: task.version,
    }
}

fn attention_task_id(target: &AttentionTarget) -> Option<&str> {
    target.task_id()
}

fn active_attempt_id(task: &TaskDto) -> Option<&str> {
    task.active_attempt
        .as_ref()
        .and_then(|attempt| json_text(attempt, "id"))
}

fn current_task_phase(task: &TaskDto) -> Option<&str> {
    // Acceptance and cancellation retain the attempt's last phase as history.
    if task.archived || matches!(task.lifecycle.as_str(), "done" | "cancelled") {
        return None;
    }
    json_text(task.active_attempt.as_ref()?, "phase")
}

fn native_turn_failure_explanation(kind: &str) -> (&'static str, &'static str) {
    const CHECK_SERVICE: &str = "Check the provider's service status or choose another verified model when replacement is available.";
    match kind {
        "rate_limit" => (
            "a rate or usage limit was reached",
            "Check the provider account's limits and usage allowance. This signal does not identify the specific limit or its reset time.",
        ),
        "overloaded" => ("the model was overloaded", CHECK_SERVICE),
        "usage_limit_exceeded" => (
            "the usage allowance or plan access does not permit this request",
            "Check the provider account's usage allowance and plan access.",
        ),
        "server_error" => ("the provider's service returned an error", CHECK_SERVICE),
        "billing_error" => (
            "the account's usage limit was reached",
            "Check the provider account's usage and billing.",
        ),
        "authentication_failed" | "oauth_org_not_allowed" | "cloud_credential_error" => (
            "the provider could not authenticate the session",
            "Sign this computer in to the provider again.",
        ),
        "account_on_hold" | "verification_required" => (
            "the provider account needs attention",
            "Resolve the account or verification issue with the provider.",
        ),
        "invalid_request" => (
            "the provider rejected the request",
            "Open agent output to inspect what the provider rejected.",
        ),
        "model_not_found" => (
            "the selected model is unavailable",
            "Choose an available verified model for this role when replacement is available.",
        ),
        "max_output_tokens" => (
            "the response reached its output limit",
            "Inspect the saved output before choosing the next action.",
        ),
        _ => (
            "the provider did not say why",
            "Open agent output to see the error and choose the next step.",
        ),
    }
}

fn json_text<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(serde_json::Value::as_str)
}

fn observed_fact<'a>(observation: &'a OpenObservation, key: &str) -> &'a str {
    json_text(&observation.evidence, key).unwrap_or("unknown")
}

fn capacity_status(connection: &rusqlite::Connection) -> Result<serde_json::Value> {
    let (provider_limit, manager_limit): (i64, i64) = connection.query_row(
        "SELECT max(session_limit),max(manager_limit) FROM provider_capacity",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut statement = connection.prepare(
        "SELECT provider,count(*),count(permit_id),count(*) FILTER (WHERE role='manager')
         FROM occupied_sessions GROUP BY provider",
    )?;
    let mut occupied = 0;
    let mut reservations = 0;
    let mut managers = 0;
    let mut by_provider = serde_json::json!({"codex":0,"claude":0,"agy":0});
    let mut managers_by_provider = by_provider.clone();
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let provider: Option<String> = row.get(0)?;
        let count: i64 = row.get(1)?;
        let manager_count: i64 = row.get(3)?;
        occupied += count;
        reservations += row.get::<_, i64>(2)?;
        managers += manager_count;
        if let Some(provider) = provider {
            by_provider[&provider] = count.into();
            managers_by_provider[&provider] = manager_count.into();
        }
    }
    Ok(serde_json::json!({
        "global_processes":4,
        "active_invocations_per_provider":provider_limit,
        "managers_per_provider":manager_limit,
        "idle_persistent_managers_count_as_invocations":true,
        "occupied_global":occupied,
        "occupied_by_provider":by_provider,
        "occupied_managers":managers,
        "occupied_managers_by_provider":managers_by_provider,
        "issued_reservations":reservations,
        "policy":"Four sessions across all projects. Provider and Manager figures show the highest configured limits. See Capacity for each provider. Idle Managers, reservations, stopping sessions and recovery holds count. Managers leave room for a worker."
    }))
}

#[derive(PartialEq, Eq, Hash)]
struct ResourceProcessKey {
    session_id: String,
    pid: u32,
    start: String,
    transcript_epoch: String,
}

fn recorded_resource_processes(
    connection: &Connection,
) -> Result<Vec<(ResourceProcessKey, String)>> {
    let mut statement = connection.prepare(
        "SELECT sp.session_id,sp.pid,sp.native_start_marker,s.transcript_epoch,sp.last_seen_at
         FROM session_processes sp JOIN sessions s ON s.id=sp.session_id
         WHERE s.status NOT IN ('exited','launch_failed')
         ORDER BY sp.session_id,sp.last_seen_at DESC",
    )?;
    let recorded = statement
        .query_map([], |row| {
            Ok((
                ResourceProcessKey {
                    session_id: row.get(0)?,
                    pid: row.get::<_, i64>(1)? as u32,
                    start: row.get(2)?,
                    transcript_epoch: row.get(3)?,
                },
                row.get(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(recorded)
}

struct ResourceProcessSample {
    live: std::collections::HashMap<u32, (u64, f64, String)>,
    observed_at: String,
}

fn sample_process_resources() -> Option<ResourceProcessSample> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,rss=,%cpu=,lstart="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let observed_at = Utc::now().to_rfc3339();
    let mut live = std::collections::HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 8 {
            continue;
        }
        if let (Ok(pid), Ok(rss), Ok(cpu)) = (
            fields[0].parse::<u32>(),
            fields[1].parse::<u64>(),
            fields[2].parse::<f64>(),
        ) {
            live.insert(pid, (rss, cpu, fields[3..8].join(" ")));
        }
    }
    Some(ResourceProcessSample { live, observed_at })
}

fn resource_observations(
    connection: &Connection,
    sampled_keys: HashSet<ResourceProcessKey>,
    sample: Option<ResourceProcessSample>,
) -> Result<Vec<serde_json::Value>> {
    Ok(recorded_resource_processes(connection)?
        .into_iter()
        // A PID alone cannot transfer the sample to a new recording or invocation.
        .filter(|(key, _)| sampled_keys.contains(key))
        .map(|(key, last)| {
            let ResourceProcessKey { session_id, pid, start, .. } = key;
            let Some(sample) = &sample else {
                return serde_json::json!({
                    "session_id":session_id,"pid":pid,"state":"unavailable","last_identity_observed_at":last
                });
            };
            let state = match sample.live.get(&pid) {
                Some((rss, cpu, observed)) if crate::domain::same_process_start(observed, &start) => {
                    return serde_json::json!({
                        "session_id":session_id,"pid":pid,"native_start_marker":start,
                        "state":"observed","rss_bytes":rss*1024,"cpu_percent":cpu,"observed_at":sample.observed_at
                    });
                }
                Some(_) => "stale_pid_reused",
                None => "stale_absent",
            };
            serde_json::json!({
                "session_id":session_id,"pid":pid,"native_start_marker":start,
                "state":state,"last_identity_observed_at":last
            })
        })
        .collect())
}

#[cfg(test)]
#[test]
fn resource_observations_only_attribute_to_current_sampled_process_keys() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, transcript_epoch TEXT);
             CREATE TABLE session_processes (
                session_id TEXT, pid INTEGER, native_start_marker TEXT, last_seen_at TEXT,
                PRIMARY KEY (session_id,pid,native_start_marker)
             );
             INSERT INTO sessions VALUES
                ('current','running','first'),('resumed','running','first'),('ended','running','first');
             INSERT INTO session_processes VALUES
                ('current',1,'start','before'),('resumed',2,'start','before'),('ended',3,'start','before');",
        )
        .unwrap();
    let sampled_keys = recorded_resource_processes(&connection)
        .unwrap()
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    let sample = ResourceProcessSample {
        live: [
            (1, (8, 1.5, "start".into())),
            (2, (8, 1.5, "start".into())),
            (3, (8, 1.5, "start".into())),
            (4, (8, 1.5, "new".into())),
        ]
        .into(),
        observed_at: "sampled".into(),
    };
    connection
        .execute_batch(
            "UPDATE sessions SET transcript_epoch='second' WHERE id='resumed';
             UPDATE sessions SET status='exited' WHERE id='ended';
             INSERT INTO session_processes VALUES ('current',4,'new','after');
             UPDATE session_processes SET last_seen_at='after' WHERE pid=1;",
        )
        .unwrap();
    assert_eq!(
        resource_observations(&connection, sampled_keys, Some(sample)).unwrap(),
        vec![serde_json::json!({
            "session_id":"current","pid":1,"native_start_marker":"start","state":"observed",
            "rss_bytes":8192,"cpu_percent":1.5,"observed_at":"sampled"
        })],
    );
}

fn new_task_id() -> String {
    format!(
        "AP-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8].to_ascii_uppercase()
    )
}

pub(crate) fn insert_task_rows(
    transaction: &Transaction<'_>,
    project_id: &str,
    title: &str,
    description: &str,
    criteria: &[String],
    priority: i64,
    role_overrides: &serde_json::Value,
    defaults: Option<&serde_json::Value>,
    ready: bool,
    now: &str,
) -> Result<String> {
    insert_task_with_id(
        transaction,
        new_task_id(),
        project_id,
        title,
        description,
        criteria,
        priority,
        role_overrides,
        defaults,
        ready,
        now,
    )
}

#[allow(clippy::too_many_arguments)]
fn insert_task_with_id(
    transaction: &Transaction<'_>,
    id: String,
    project_id: &str,
    title: &str,
    description: &str,
    criteria: &[String],
    priority: i64,
    role_overrides: &serde_json::Value,
    defaults: Option<&serde_json::Value>,
    ready: bool,
    now: &str,
) -> Result<String> {
    validate_task(title, criteria)?;
    if !role_overrides.is_null() && !role_overrides.is_object() {
        bail!("role_overrides must be a role-keyed JSON object")
    }
    transaction.execute(
        "INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,priority,manual_order,lifecycle,attention,version,created_at,updated_at,role_overrides_json,ready_at)
         VALUES(?1,?2,?3,?4,?5,?6,0,?7,'none',1,?8,?8,?9,?10)",
        params![id,project_id,title.trim(),description,serde_json::to_string(criteria)?,priority,
            if ready { "ready" } else { "backlog" },now,serde_json::to_string(role_overrides)?,ready.then_some(now)],
    )?;
    for role in [
        "manager",
        "explorer",
        "plan_reviewer",
        "implementer",
        "code_reviewer",
        "final_verifier",
    ] {
        let selected = role_overrides.get(role).or_else(|| {
            defaults
                .and_then(|value| value.get("roles"))
                .and_then(|roles| roles.get(role))
        });
        let Some(selected) = selected else {
            if ready {
                bail!("Ready tasks require provider, model, and effort settings for role {role}")
            }
            continue;
        };
        let config: crate::domain::RoleOverride = serde_json::from_value(selected.clone())?;
        if config.model.trim().is_empty() || config.effort.trim().is_empty() {
            bail!("role {role} model and effort are required")
        }
        transaction.execute("INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at) VALUES(?1,?2,?3,1,?4,?5)",
            params![uuid::Uuid::new_v4().to_string(),id,role,serde_json::to_string(&config)?,now])?;
    }
    Ok(id)
}

const SINGLE_AGENT_SLOT: &str = "single_agent";
const MAX_GUIDANCE_PATHS: usize = 32;
pub(crate) const MAX_GUIDANCE_FILE_BYTES: usize = 256 * 1024;
const MAX_EXECUTION_CHECKS: usize = 32;
const MAX_PROFILE_INSTRUCTIONS_BYTES: usize = 32 * 1024;
const MAX_REWORK_FEEDBACK_BYTES: usize = 16 * 1024;
const WORKFLOW_COMMAND_RECEIPT: &str = "workflow_command";

pub(crate) fn task_preset(
    connection: &Connection,
    task_id: &str,
) -> Result<crate::domain::SingleAgentPreset> {
    let value: Option<String> = connection
        .query_row(
            "SELECT preset FROM task_workflow_selections WHERE task_id=?1",
            [task_id],
            |row| row.get(0),
        )
        .optional()?;
    value.map_or(Ok(Default::default()), |value| {
        value.parse().map_err(|error: String| anyhow!(error))
    })
}

pub(crate) fn run_preset(
    connection: &Connection,
    attempt_id: &str,
) -> Result<crate::domain::SingleAgentPreset> {
    let id: String = connection.query_row(
        "SELECT definition_id FROM workflow_run_bindings WHERE attempt_id=?1",
        [attempt_id],
        |row| row.get(0),
    )?;
    crate::workflow_resources::preset_for_definition(&id)
}

fn reviewer_pin(connection: &Connection, task_id: &str) -> Result<Option<(String, String)>> {
    let id: Option<String> = connection.query_row(
        "SELECT reviewer_profile_revision_id FROM task_workflow_selections WHERE task_id=?1",
        [task_id],
        |row| row.get(0),
    )?;
    id.map(|id| {
        let hash = connection.query_row(
            "SELECT profile_hash FROM agent_profile_revisions WHERE id=?1",
            [&id],
            |row| row.get(0),
        )?;
        Ok((id, hash))
    })
    .transpose()
}

fn single_agent_review_projection(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<serde_json::Value>> {
    let raw: Option<String> = connection.query_row("SELECT json_object('delivery_id',d.id,'state',d.state,'reason',d.reason,'ordinal',d.ordinal,'remaining_deliveries',2-(SELECT COUNT(*) FROM single_agent_review_deliveries WHERE root_attempt_id=d.root_attempt_id),'repair_used',json(CASE WHEN b.repair_attempt_id IS NULL THEN 'false' ELSE 'true' END),'verdict',r.verdict,'summary',r.summary,'findings',json(COALESCE(r.findings_json,'[]')),'candidate_hash',d.candidate_hash,'result_binding_id',d.result_binding_id) FROM single_agent_review_deliveries d JOIN single_agent_review_budgets b ON b.task_id=d.task_id LEFT JOIN single_agent_review_results r ON r.delivery_id=d.id WHERE d.attempt_id=?1",[attempt_id],|row|row.get(0)).optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

fn validate_preset_profiles(
    connection: &Connection,
    _project_id: &str,
    preset: crate::domain::SingleAgentPreset,
    primary: &BoundProfileRevision,
    reviewer: Option<&str>,
    config_id: &str,
    checks: &[String],
    _mode: crate::domain::WorkspaceMode,
    _require_admission: bool,
    _reviewer_probe: bool,
) -> Result<()> {
    preset.require_supported()?;
    if primary.purpose != crate::domain::ProfilePurpose::WorkspaceWriter {
        bail!("Reader and reviewer profiles have been retired. Choose a writer profile.")
    }
    if reviewer.is_some() {
        bail!(
            "Independent Single agent review has been retired. Choose a writer without a reviewer."
        )
    }
    validate_selection_checks(connection, config_id, checks)
}

// A recheck of an active writer must leave the approval and its live revision intact.
fn writer_recheck_revision(
    db: &Connection,
    session: &str,
    replacement: &str,
) -> Result<Option<(String, String)>> {
    let active: Option<(String, String, String, String)> = db
        .query_row(
            "SELECT c.id,c.checked_at,c.proof_json,a.proof_hash
         FROM sessions s JOIN capabilities c ON c.provider=s.provider
           AND c.executable_version=s.executable_version AND c.config_hash=s.capability_key
           AND c.role='single_agent' AND c.mode='single_agent_writer' AND c.status='supported'
         JOIN profile_admissions a ON a.id=json_extract(c.proof_json,'$.admission_id')
           AND a.capability_key=c.config_hash AND a.state='activated' AND a.proof_hash IS NOT NULL
         WHERE s.id=?1",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((id, checked, proof, hash)) = active else {
        return Ok(None);
    };
    if json_hash(&proof)? != hash {
        bail!("The active writer proof changed. Review the saved check again.")
    }
    let revision = json_hash(&(&id, checked, hash, replacement))?;
    Ok(Some((id, revision)))
}

struct PendingWriterRecheck {
    check: crate::domain::PendingWriterCheckDto,
    native: crate::providers::SingleAgentNativeIdentity,
    capability_id: String,
    capability_key: String,
    checked_at: String,
    proof: String,
}

// Both projection and activation verify the same settlement against the still-active proof.
fn pending_writer_recheck(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    admission_id: &str,
    stored_scope: &str,
    profile: &BoundProfileRevision,
) -> Result<Option<PendingWriterRecheck>> {
    let pending: Option<String> = connection.query_row(
        "SELECT pending_proof_revision FROM profile_admissions WHERE id=?1",
        [admission_id],
        |row| row.get(0),
    )?;
    let Some(expected) = pending else {
        return Ok(None);
    };
    let mut query = connection.prepare(
        "SELECT e.detail_json,e.created_at,t.id,r.attempt_id,s.id,s.capability_key,s.executable_version,
                s.capability_identity_json
         FROM profile_admissions a JOIN tasks t ON t.id=a.probe_task_id AND t.project_id=a.project_id
         JOIN audit_events e ON e.entity_id=a.id AND e.entity_kind='profile_admission'
           AND e.actor_kind='service' AND e.event_code='single_agent.probe.settled'
           AND json_valid(e.detail_json) AND json_extract(e.detail_json,'$.admission_id')=a.id
           AND json_extract(e.detail_json,'$.probe_task_id')=t.id
           AND json_extract(e.detail_json,'$.prepared_scope_hash')=a.prepared_scope_hash
         JOIN attempts run ON run.id=json_extract(e.detail_json,'$.attempt_id')
           AND run.task_id=t.id AND run.status='done'
         JOIN workflow_result_bindings r ON r.attempt_id=run.id AND r.state='superseded'
           AND r.snapshot_id=json_extract(e.detail_json,'$.snapshot_id')
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=r.role_generation_id
           AND s.id=json_extract(e.detail_json,'$.session_id') AND s.provider=?3
           AND s.native_session_id=json_extract(e.detail_json,'$.native_session_id')
         JOIN profile_admissions original ON original.project_id=a.project_id AND original.state='activated'
           AND original.profile_revision_id=a.profile_revision_id AND original.prepared_scope_hash=a.prepared_scope_hash
           AND original.execution_config_revision_id=a.execution_config_revision_id
           AND original.capability_key=s.capability_key AND original.proof_hash IS NOT NULL
           AND original.policy_hash=a.policy_hash AND original.adapter_hash=a.adapter_hash
         WHERE a.id=?1 AND a.state='pending' AND a.first_use_id IS NULL AND a.prepared_scope_hash=?2
           AND a.pending_proof_revision=?4 AND a.policy_hash=?5 AND a.adapter_hash=?6
           AND t.lifecycle='done' AND s.capability_identity_json IS NOT NULL AND s.executable_version IS NOT NULL
         LIMIT 2",
    )?;
    let mut rows = query.query(params![
        admission_id,
        stored_scope,
        profile.provider.to_string(),
        expected,
        profile.policy_hash,
        profile.adapter_hash,
    ])?;
    let row = rows
        .next()?
        .context("The replacement writer check is no longer available")?;
    let proof: String = row.get(0)?;
    let checked_at = row.get(1)?;
    let probe_task_id: String = row.get(2)?;
    let attempt_id: String = row.get(3)?;
    let session: String = row.get(4)?;
    let capability_key: String = row.get(5)?;
    let version: String = row.get(6)?;
    let identity: String = row.get(7)?;
    if rows.next()?.is_some()
        || [admission_id, &probe_task_id, &attempt_id, &version]
            .iter()
            .any(|id| id.trim().is_empty())
    {
        bail!("The replacement writer check is incomplete or ambiguous.")
    }
    let (capability_id, current) = writer_recheck_revision(connection, &session, &proof)?
        .context("The writer approval changed. Check the profile again.")?;
    if current != expected {
        bail!("The writer proof changed before activation. Check the profile again.")
    }
    crate::store::require_fresh_qualification(connection, &session, &capability_key)?;
    let recorded: serde_json::Value = serde_json::from_str(&proof)?;
    if recorded["native_identity"] != serde_json::from_str::<serde_json::Value>(&identity)? {
        bail!("The recorded writer check differs from the probe session.")
    }
    let native = validated_writer_identity(
        bundles,
        profile,
        stored_scope,
        &version,
        &capability_key,
        &recorded["native_identity"],
    )?;
    crate::providers::require_recorded_profile(bundles, &recorded["native_identity"])?;
    let writer_installation_key =
        checked_writer_installation_key(connection, &native, &probe_task_id, &attempt_id)?;
    Ok(Some(PendingWriterRecheck {
        check: crate::domain::PendingWriterCheckDto {
            admission_id: admission_id.to_owned(),
            probe_task_id,
            attempt_id,
            version,
            writer_installation_key,
        },
        native,
        capability_id,
        capability_key,
        checked_at,
        proof,
    }))
}

fn checked_writer_installation_key(
    connection: &Connection,
    native: &crate::providers::SingleAgentNativeIdentity,
    probe_task_id: &str,
    attempt_id: &str,
) -> Result<String> {
    let key = crate::store::writer_installation_key(
        native.provider,
        &native.executable_version,
        &native.executable,
        &native.policy_binding_hash,
    )
    .context("Missing writer installation identity")?;
    if !check_probe(
        connection,
        probe_task_id,
        Some(attempt_id),
        Some(&key),
        None,
    )? {
        bail!("The writer check no longer matches the approved probe.")
    }
    Ok(key)
}

fn validated_profile_capability(
    connection: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    admission_id: &str,
    stored_scope: &str,
    profile: &BoundProfileRevision,
    probe_task_id: &str,
    attempt_id: &str,
) -> Result<(String, String, serde_json::Value)> {
    if !profile.purpose.is_writer() {
        bail!("Reader and reviewer admission has been retired. Choose a writer profile.")
    }
    if probe_task_id.trim().is_empty() || attempt_id.trim().is_empty() {
        bail!("Activation requires the reviewed probe task and attempt.")
    }
    let reviewed_check = |task: &str, attempt: &str| -> Result<serde_json::Value> {
        if task != probe_task_id || attempt != attempt_id {
            bail!("The writer check changed. Review the completed test again before enabling it.")
        }
        Ok(serde_json::json!({"probe_task_id": task, "attempt_id": attempt}))
    };
    if let Some(recheck) =
        pending_writer_recheck(connection, bundles, admission_id, stored_scope, profile)?
    {
        let detail = reviewed_check(&recheck.check.probe_task_id, &recheck.check.attempt_id)?;
        require_installed_writer(bundles, &recheck.native)?;
        let changed = connection.execute(
            "UPDATE capabilities SET proof_json=?1,evidence_reference=?2,checked_at=?3,gaps_json='[]'
             WHERE id=?4 AND status='supported' AND config_hash=?5",
            params![
                recheck.proof,
                format!("single_agent_probe:{}", recheck.check.attempt_id),
                recheck.checked_at,
                recheck.capability_id,
                recheck.capability_key
            ],
        )?;
        if changed != 1 {
            bail!("The writer approval changed. Check the profile again.")
        }
        return Ok((recheck.capability_key, recheck.proof, detail));
    }
    let evidence: Option<(String, String, String)> = connection
        .query_row(
            "SELECT c.executable_version,c.config_hash,c.proof_json FROM capabilities c
             JOIN sessions s ON s.id=json_extract(c.proof_json,'$.session_id')
               AND s.provider=c.provider AND s.executable_version=c.executable_version
               AND s.capability_key=c.config_hash
               AND s.native_session_id=json_extract(c.proof_json,'$.native_session_id')
             JOIN attempts run ON run.id=json_extract(c.proof_json,'$.attempt_id')
               AND run.task_id=json_extract(c.proof_json,'$.probe_task_id') AND run.status='done'
             JOIN workflow_result_bindings r ON r.attempt_id=run.id AND r.state='superseded'
               AND r.session_id=s.id AND r.role_generation_id=s.role_generation_id
               AND r.snapshot_id=json_extract(c.proof_json,'$.snapshot_id')
             WHERE c.provider=?1 AND c.role=?2 AND c.mode=?5 AND c.status='supported'
               AND json_extract(c.proof_json,'$.admission_id')=?3
               AND json_extract(c.proof_json,'$.prepared_scope_hash')=?4
               AND run.task_id=(
                   SELECT t.id FROM profile_admissions pa JOIN tasks t ON t.id=pa.probe_task_id
                   WHERE pa.id=?3 AND pa.state='pending' AND t.lifecycle='done')",
            params![
                profile.provider.to_string(),
                profile.purpose.slot(),
                admission_id,
                stored_scope,
                crate::provider_compatibility::ExecutionPolicy::for_purpose(
                    profile.provider,
                    profile.purpose
                )
                .mode
                .as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((executable_version, capability_key, proof)) = evidence else {
        bail!(
            "This exact agent profile has no recorded native Single agent capability evidence, so it cannot be activated. {}",
            admission_pending_reason(bundles, profile.provider, profile.purpose)
        )
    };
    let proof_value: serde_json::Value = serde_json::from_str(&proof)?;
    let detail = reviewed_check(
        proof_value["probe_task_id"]
            .as_str()
            .context("Missing probe task")?,
        proof_value["attempt_id"]
            .as_str()
            .context("Missing probe attempt")?,
    )?;
    let native = validated_writer_identity(
        bundles,
        profile,
        stored_scope,
        &executable_version,
        &capability_key,
        &proof_value["native_identity"],
    )?;
    checked_writer_installation_key(connection, &native, probe_task_id, attempt_id)?;
    require_installed_writer(bundles, &native)?;
    Ok((capability_key, proof, detail))
}

fn validated_writer_identity(
    bundles: &crate::provider_compatibility::BundleSet,
    profile: &BoundProfileRevision,
    stored_scope: &str,
    executable_version: &str,
    capability_key: &str,
    identity: &serde_json::Value,
) -> Result<crate::providers::SingleAgentNativeIdentity> {
    let native: crate::providers::SingleAgentNativeIdentity =
        serde_json::from_value(identity.clone())?;
    let recomputed = single_agent_capability_key(
        &SingleAgentProfileIdentity {
            provider: profile.provider,
            policy_hash: &profile.policy_hash,
            adapter_hash: &profile.adapter_hash,
            profile_hash: &profile.profile_hash,
            prepared_scope_hash: stored_scope,
        },
        &native,
    )?;
    if recomputed != capability_key || native.executable_version != executable_version {
        bail!("The recorded probe evidence does not match this profile and scope; probe the profile again")
    }
    let binding = bundles
        .resolve_policy(
            profile.provider,
            executable_version,
            crate::provider_compatibility::ExecutionPolicy::for_purpose(
                profile.provider,
                profile.purpose,
            )
            .mode,
        )
        .map_err(|error| anyhow!(error.explanation().message.clone()))?;
    if let Some(reason) = binding.native_calls_disabled_reason() {
        bail!("{reason}")
    }
    if native.policy_binding_hash != binding.effective_hash {
        bail!("The writer contract changed since the last check. Return to the draft and choose Queue task.")
    }
    if native.executable.sha256.is_none() {
        bail!("The earlier check did not verify the installed CLI. Return to the draft and choose Queue task.")
    }
    Ok(native)
}

fn require_installed_writer(
    bundles: &crate::provider_compatibility::BundleSet,
    native: &crate::providers::SingleAgentNativeIdentity,
) -> Result<()> {
    // Updaters can leave the verified binary intact and switch only the
    // executable symlink. Refuse stale activation before replacing a good one.
    // Synthetic fixtures use the test binary and cannot spawn a provider.
    if !bundles.is_synthetic()
        && crate::providers::locate_provider_executable(native.provider)?
            != native.executable.canonical_path
    {
        bail!("The installed CLI changed. Return to the draft and choose Queue task to check it again.")
    }
    crate::providers::require_unchanged_artifact(
        bundles,
        native.provider,
        &native.executable_version,
        &native.executable,
        "writer",
    )
}

/// Read-side membership only. The caller supplies the occurrence's immutable root and
/// frozen scope; a match grants no launch, claim-transfer or current-authority permission.
/// Knowledge equality, controls and deadlines belong to those later authority checks.
pub fn single_agent_schedule_attempt_member(
    connection: &Connection,
    project: &str,
    task: &str,
    root: &str,
    attempt: &str,
    scope: &serde_json::Value,
) -> Result<bool> {
    let same_task: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts root JOIN attempts member ON member.task_id=root.task_id
         JOIN tasks t ON t.id=root.task_id WHERE root.id=?1 AND member.id=?2 AND t.id=?3 AND t.project_id=?4)",
        params![root,attempt,task,project], |row| row.get(0),
    )?;
    if !same_task || scope["project_id"].as_str() != Some(project) {
        return Ok(false);
    }
    if scope["schema"] == 1 {
        return Ok(root == attempt);
    }
    if scope["schema"] != 2
        || !matches!(
            scope["preset"].as_str(),
            Some("single_agent" | "build_and_review")
        )
        || scope["workspace_mode"] != "isolated_worktree"
        || scope["admission"]["session_contract"] != "retained"
        || (scope["preset"] == "build_and_review"
            && (scope["reviewer_admission"]["session_contract"] != "fresh"
                || scope["max_repair_attempts"] != 1))
        || (scope["preset"] == "single_agent"
            && (!scope["reviewer_admission"].is_null() || scope["max_repair_attempts"] != 0))
    {
        return Ok(false);
    }
    let scope_json = serde_json::to_string(scope)?;
    for member in [root, attempt] {
        let pinned: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_run_bindings b JOIN attempts a ON a.id=b.attempt_id
             JOIN task_workflow_selections sel ON sel.task_id=a.task_id
             WHERE b.attempt_id=?1 AND b.family='single_agent' AND b.definition_state='available'
               AND sel.preset=json_extract(?2,'$.preset') AND sel.workspace_mode='isolated_worktree'
               AND b.definition_id=json_extract(?2,'$.recipe.definition_id')
               AND b.definition_hash=json_extract(?2,'$.recipe.workflow_hash')
               AND b.execution_config_revision_id=json_extract(?2,'$.admission.execution_config_revision_id')
               AND b.execution_config_hash=json_extract(?2,'$.admission.execution_config_hash')
               AND (SELECT count(*) FROM workflow_run_profiles WHERE attempt_id=b.attempt_id)
                 =CASE WHEN sel.preset='build_and_review' THEN 2 ELSE 1 END
               AND EXISTS(SELECT 1 FROM workflow_run_profiles p WHERE p.attempt_id=b.attempt_id
                 AND p.slot_key='single_agent' AND p.session_contract='retained'
                 AND p.profile_revision_id=json_extract(?2,'$.admission.profile_revision_id')
                 AND p.profile_hash=json_extract(?2,'$.admission.profile_hash')
                 AND p.admission_id=json_extract(?2,'$.admission.admission_id')
                 AND p.policy_hash=json_extract(?2,'$.admission.policy_hash'))
               AND (sel.preset!='build_and_review' OR EXISTS(SELECT 1 FROM workflow_run_profiles p
                 WHERE p.attempt_id=b.attempt_id AND p.slot_key='single_agent_reviewer' AND p.session_contract='fresh'
                 AND p.profile_revision_id=json_extract(?2,'$.reviewer_admission.profile_revision_id')
                 AND p.profile_hash=json_extract(?2,'$.reviewer_admission.profile_hash')
                 AND p.admission_id=json_extract(?2,'$.reviewer_admission.admission_id')
                 AND p.policy_hash=json_extract(?2,'$.reviewer_admission.policy_hash')))
               AND NOT EXISTS(SELECT check_id FROM workflow_check_selections WHERE attempt_id=b.attempt_id
                 AND revision=(SELECT max(revision) FROM workflow_check_selections WHERE attempt_id=b.attempt_id)
                 EXCEPT SELECT value FROM json_each(?2,'$.check_ids'))
               AND NOT EXISTS(SELECT value FROM json_each(?2,'$.check_ids') EXCEPT
                 SELECT check_id FROM workflow_check_selections WHERE attempt_id=b.attempt_id
                 AND revision=(SELECT max(revision) FROM workflow_check_selections WHERE attempt_id=b.attempt_id)))",
            params![member,scope_json], |row| row.get(0),
        )?;
        if !pinned {
            return Ok(false);
        }
    }
    if root == attempt {
        return Ok(true);
    }
    if scope["preset"] != "build_and_review" {
        return Ok(false);
    }
    let profile_binding_hash = crate::store::single_agent_profile_binding_hash(connection, root)?;
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM single_agent_repair_receipts receipt
         JOIN single_agent_review_budgets budget ON budget.root_attempt_id=receipt.root_attempt_id
           AND budget.task_id=?3 AND budget.repair_attempt_id=receipt.child_attempt_id
         JOIN attempts child ON child.id=receipt.child_attempt_id AND child.parent_attempt_id=receipt.root_attempt_id
         JOIN workflow_run_bindings cb ON cb.attempt_id=child.id AND cb.parent_attempt_id=receipt.root_attempt_id
           AND cb.source_snapshot_id=receipt.snapshot_id AND cb.scope_hash=child.scope_hash
         JOIN rework_intents intent ON intent.id=receipt.rework_intent_id
           AND intent.parent_attempt_id=receipt.root_attempt_id AND intent.new_attempt_id=child.id
           AND intent.snapshot_id=receipt.snapshot_id AND intent.scope_hash=cb.scope_hash
           AND intent.configuration_hash IS child.configuration_hash
         JOIN single_agent_review_deliveries d ON d.id=receipt.delivery_id
           AND d.root_attempt_id=receipt.root_attempt_id AND d.attempt_id=receipt.root_attempt_id
           AND d.task_id=budget.task_id AND d.ordinal=1 AND d.state='finished'
           AND d.result_binding_id=receipt.result_binding_id AND d.snapshot_id=receipt.snapshot_id
           AND d.candidate_hash=receipt.candidate_hash
           AND d.definition_hash=json_extract(?4,'$.recipe.workflow_hash') AND d.profile_binding_hash=?5
           AND d.reviewer_profile_revision_id=json_extract(?4,'$.reviewer_admission.profile_revision_id')
           AND d.reviewer_profile_hash=json_extract(?4,'$.reviewer_admission.profile_hash')
         JOIN workflow_result_bindings result ON result.id=receipt.result_binding_id
           AND result.attempt_id=receipt.root_attempt_id AND result.snapshot_id=receipt.snapshot_id
           AND result.candidate_hash=receipt.candidate_hash AND result.profile_binding_hash=d.profile_binding_hash
           AND result.selected_check_revision=d.selected_check_revision AND result.state='changes_requested'
         JOIN snapshots snapshot ON snapshot.id=receipt.snapshot_id AND snapshot.attempt_id=receipt.root_attempt_id
           AND snapshot.complete=1
         JOIN single_agent_review_results rejection ON rejection.delivery_id=d.id AND rejection.verdict='changes_requested'
         JOIN role_results report ON report.id=rejection.role_result_id AND report.outcome='review_complete'
           AND report.operation_id=rejection.operation_id AND report.session_id=d.session_id
           AND report.role_generation_id=d.role_generation_id AND report.consumed_at IS NOT NULL
           AND report.summary=rejection.summary
           AND json_extract(report.metadata_json,'$.delivery_id')=d.id
           AND json_extract(report.metadata_json,'$.result_binding_id')=receipt.result_binding_id
           AND json_extract(report.metadata_json,'$.candidate_hash')=receipt.candidate_hash
           AND json_extract(report.metadata_json,'$.verdict')='changes_requested'
           AND json_extract(report.metadata_json,'$.selected_check_revision')=d.selected_check_revision
           AND json_extract(report.metadata_json,'$.findings')=rejection.findings_json
         JOIN sessions session ON session.id=d.session_id AND session.role_generation_id=d.role_generation_id
           AND session.transcript_epoch=d.transcript_epoch AND session.native_session_id IS NOT NULL
           AND session.status='exited' AND session.resume_count=0
           AND json_extract(session.exit_json,'$.process_group_quiescent')=1
         JOIN role_generations generation ON generation.id=d.role_generation_id
           AND generation.attempt_id=receipt.root_attempt_id AND generation.role='single_agent_reviewer'
           AND generation.status='exited'
         JOIN role_credentials credential ON credential.id=d.credential_id AND credential.role_generation_id=generation.id
           AND credential.revoked_at IS NOT NULL
         JOIN execution_bindings execution ON execution.role_generation_id=generation.id
           AND execution.actor='single_agent_reviewer' AND execution.slot_key=generation.role
           AND execution.session_contract='fresh'
           AND execution.policy_hash=json_extract(?4,'$.reviewer_admission.policy_hash')
         JOIN operation_receipts operation ON operation.operation_id=report.operation_id
           AND operation.actor_key=generation.id AND operation.operation_kind='role_report'
           AND operation.request_hash=rejection.request_hash
         WHERE receipt.root_attempt_id=?1 AND receipt.child_attempt_id=?2
           AND NOT EXISTS(SELECT 1 FROM sessions other WHERE other.id!=session.id
             AND other.provider=session.provider AND other.native_session_id=session.native_session_id))",
        params![root,attempt,task,scope_json,profile_binding_hash], |row| row.get(0),
    )?)
}

pub(crate) fn require_schedule_knowledge_preview(
    scope: &serde_json::Value,
    preview: &crate::domain::KnowledgePreview,
) -> Result<()> {
    let pinned: crate::domain::KnowledgePreview =
        serde_json::from_value(scope["knowledge"].clone())?;
    if preview.block_hash != pinned.block_hash
        || serde_json::to_value(&preview.items)? != serde_json::to_value(&pinned.items)?
        || (scope["schema"] != 1
            && (preview.block != pinned.block
                || preview.block_serialized_bytes != pinned.block_serialized_bytes
                || preview.block_limit != pinned.block_limit
                || preview.selected_count != pinned.selected_count
                || preview.included_count != pinned.included_count
                || preview.omitted_count != pinned.omitted_count
                || preview.effective_digest != pinned.effective_digest))
    {
        bail!("Scheduled attempt knowledge differs from its authorized selection")
    }
    Ok(())
}

fn validate_schedule_ready_in(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    occurrence: &str,
    task: &str,
    now: chrono::DateTime<Utc>,
) -> Result<()> {
    let binding = crate::recipes::schedule_authority_in(
        transaction,
        bundles,
        occurrence,
        task,
        None,
        true,
        now,
    )?;
    let (project, schedule, scope): (String, String, String) = transaction.query_row(
        "SELECT project_id,schedule_id,scope_json FROM recipe_schedule_authorizations WHERE id=?1",
        [&binding.authorization_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let scope: serde_json::Value = serde_json::from_str(&scope)?;
    if !matches!(scope["schema"].as_u64(), Some(1 | 2)) {
        bail!("Unsupported schedule authorization scope")
    }
    let pinned = serde_json::from_value(scope["knowledge"].clone())?;
    let confirmation = crate::knowledge::schedule_task_knowledge_confirmation_in(
        transaction,
        &project,
        &schedule,
        task,
        &pinned,
    )?;
    if let Some(existing) = crate::knowledge::task_knowledge_confirmation_in(transaction, task)? {
        if serde_json::to_value(&existing.request.selection)?
            != serde_json::to_value(&confirmation.request.selection)?
        {
            bail!("Task knowledge differs from the schedule's explicit authorization")
        }
    }
    transaction.execute(
        "UPDATE tasks SET knowledge_selection_json=?1 WHERE id=?2",
        params![serde_json::to_string(&confirmation)?, task],
    )?;
    Ok(())
}

pub(crate) fn single_agent_recipe_pins(
    connection: &Connection,
    project_id: &str,
    selection: &crate::domain::TaskWorkflowSelectionInput,
) -> Result<(String, String, Option<String>)> {
    if selection.family != crate::domain::WorkflowFamily::SingleAgent
        || selection.trip_team.is_some()
        || selection.allow_parallel
        || !selection.workspace_mode.is_isolated_worktree()
    {
        bail!("Single agent recipes create isolated-worktree drafts")
    }
    let config = selection
        .execution_config_revision_id
        .as_deref()
        .context("Choose an execution configuration")?;
    let primary_id = selection
        .profile_revision_id
        .as_deref()
        .context("Choose a primary profile")?;
    let config_hash = execution_configuration_hash(connection, project_id, config)?;
    let profile = writer_profile_revision(connection, project_id, primary_id)?;
    validate_preset_profiles(
        connection,
        project_id,
        selection.preset,
        &profile,
        selection.reviewer_profile_revision_id.as_deref(),
        config,
        &selection.check_ids,
        selection.workspace_mode,
        true,
        false,
    )?;
    let scope = admission_scope_hash(
        connection,
        project_id,
        primary_id,
        &profile,
        config,
        &config_hash,
    )?;
    let admitted: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM profile_admissions WHERE profile_revision_id=?1 AND execution_config_revision_id=?2 AND prepared_scope_hash=?3 AND state='activated')", params![primary_id,config,scope], |row| row.get(0))?;
    if !admitted {
        bail!("Verify and activate the primary profile before saving or using this recipe")
    }
    let reviewer = selection
        .reviewer_profile_revision_id
        .as_ref()
        .map(|id| {
            writer_profile_revision(connection, project_id, id).map(|profile| profile.profile_hash)
        })
        .transpose()?;
    Ok((config_hash, profile.profile_hash, reviewer))
}

pub(crate) fn task_allows_parallel(connection: &Connection, task_id: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_workflow_selections
           WHERE task_id=?1 AND workspace_mode='isolated_worktree' AND allow_parallel=1)",
        params![task_id],
        |row| row.get(0),
    )?)
}

pub(crate) fn task_workspace_mode(
    connection: &Connection,
    task_id: &str,
) -> Result<crate::domain::WorkspaceMode> {
    connection
        .query_row(
            "SELECT workspace_mode FROM task_workflow_selections WHERE task_id=?1",
            params![task_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map_or(Ok(crate::domain::WorkspaceMode::IsolatedWorktree), |mode| {
            mode.parse().map_err(|error: String| anyhow!(error))
        })
}

pub(crate) fn task_checkout_scope(
    connection: &Connection,
    task_id: &str,
) -> Result<crate::domain::TaskCheckoutScope> {
    use crate::domain::{TaskCheckoutScope, WorkspaceMode};
    let workspace_mode = task_workspace_mode(connection, task_id)?;
    if workspace_mode != WorkspaceMode::MainCheckout {
        bail!("Checkout authorization applies only to a Main checkout task")
    }
    let (
        project_id,
        path,
        repository_identity,
        selection_revision,
        selected_hash,
        config_id,
        profile_id,
    ): (
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
    ) = connection.query_row(
        "SELECT p.id,p.repository_path,p.repository_identity,s.selection_revision,s.selection_hash,
                s.execution_config_revision_id,s.profile_revision_id
         FROM tasks t JOIN projects p ON p.id=t.project_id
         JOIN task_workflow_selections s ON s.task_id=t.id WHERE t.id=?1",
        params![task_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        },
    )?;
    if !std::path::Path::new(&path).is_absolute() {
        bail!("The selected checkout must have an absolute registered path. Relink it in Project settings.")
    }
    let root = std::path::Path::new(&path)
        .canonicalize()
        .context("The selected checkout cannot be resolved. Relink it in Project settings.")?;
    if !root.is_dir() {
        bail!("The selected checkout is not a directory. Relink it in Project settings.")
    }
    if root.parent().is_none() {
        bail!("A Main checkout must be a repository directory below the filesystem root. Relink the project to its checkout.")
    }
    let checkout_root = root.to_str()
        .context("The selected checkout path cannot be represented exactly. Relink a checkout with a UTF-8 path.")?
        .to_owned();
    let (writer_policy_hash, configuration_hash) = match task_family(connection, task_id)? {
        crate::domain::WorkflowFamily::SingleAgent => {
            let config_id = config_id
                .context("Choose an execution configuration before authorizing the checkout")?;
            let profile_id = profile_id.context(
                "Choose a Single agent on the task before allowing access to this folder",
            )?;
            let profile = writer_profile_revision(connection, &project_id, &profile_id)?;
            let current = crate::provider_compatibility::ExecutionPolicy::single_agent_writer(
                profile.provider,
            );
            if profile.policy_hash != current.content_hash()
                || profile.adapter_hash != current.adapter_hash()
            {
                bail!("The writer policy changed. Save and admit the profile again before authorizing the checkout.")
            }
            (
                profile.policy_hash,
                execution_configuration_hash(connection, &project_id, &config_id)?,
            )
        }
        crate::domain::WorkflowFamily::Trip => {
            let revision: i64 = connection.query_row(
                "SELECT MAX(revision) FROM role_settings WHERE task_id=?1 AND role='implementer'",
                params![task_id], |row| row.get(0),
            ).context("Choose a team on this task before allowing access to the original folder.")?;
            let (descriptor, profile) =
                crate::trip::task_profile_descriptor(connection, task_id, "implementer", revision)?;
            let version = match profile.provider {
                crate::domain::Provider::Codex => crate::providers::codex::EXACT_CODEX_VERSION,
                crate::domain::Provider::Claude => crate::providers::claude::EXACT_CLAUDE_VERSION,
                crate::domain::Provider::Agy => crate::providers::agy::INTERACTIVE_VERSION,
            };
            let binding = crate::provider_compatibility::BundleSet::embedded().resolve(
                profile.provider,
                version,
                crate::domain::RoleKind::Implementer,
            )?;
            (
                json_hash(&serde_json::json!({
                    "profile_hash": descriptor.profile_hash,
                    "adapter_hash": descriptor.adapter_hash,
                    "native_contract_hash": binding.effective_hash,
                }))?,
                descriptor.project_configuration_hash,
            )
        }
    };
    // Native worktree proof and permission to write this exact checkout are separate.
    let scope_hash = json_hash(&serde_json::json!({
        "kind": "task_checkout_authorization_v1",
        "task_id": task_id,
        "project_id": project_id,
        "checkout_root": checkout_root,
        "repository_identity": repository_identity,
        "workspace_mode": workspace_mode,
        "selection_revision": selection_revision,
        "selection_hash": selected_hash,
        "writer_policy_hash": writer_policy_hash,
        "configuration_hash": configuration_hash,
    }))?;
    Ok(TaskCheckoutScope {
        task_id: task_id.into(),
        project_id,
        checkout_root,
        repository_identity,
        workspace_mode,
        selection_revision,
        selection_hash: selected_hash,
        writer_policy_hash,
        configuration_hash,
        scope_hash,
    })
}

pub(crate) fn require_workspace_execution_supported(
    connection: &Connection,
    task_id: &str,
) -> Result<()> {
    if task_workspace_mode(connection, task_id)? == crate::domain::WorkspaceMode::MainCheckout {
        let scope = task_checkout_scope(connection, task_id)?;
        if recorded_checkout_authorization(connection, task_id)?.as_ref() != Some(&scope) {
            bail!("The Main checkout scope changed. Stop or cancel the current run, then authorize the displayed checkout with Queue task.")
        }
        let pending: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM controls WHERE kind='main_checkout_verify' AND state IN ('native_requested','native_running')
               AND json_extract(payload_json,'$.authorization.scope_hash')=?1)",
            params![scope.scope_hash], |row| row.get(0),
        )?;
        let functional = task_family(connection, task_id)? == crate::domain::WorkflowFamily::Trip;
        let mut statement = connection.prepare(
            "SELECT id,config_hash,proof_json FROM capabilities WHERE mode='main_checkout' AND status='supported'
               AND json_extract(proof_json,'$.authorization.scope_hash')=?1",
        )?;
        let proofs = statement
            .query_map(params![scope.scope_hash], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let verified = proofs.iter().any(|(id, key, proof)| {
            let Ok(proof) = serde_json::from_str::<serde_json::Value>(proof) else {
                return false;
            };
            let selected = if proof.get("direct_writer_contract").is_some() {
                !functional && proof["actor"] == "single_agent"
            } else {
                crate::domain::QualificationContract::from_record(&proof)
                    == Ok(if functional {
                        crate::domain::QualificationContract::FunctionalV2
                    } else {
                        crate::domain::QualificationContract::Legacy
                    })
            };
            selected
                && crate::store::require_capability_record_contract_in(connection, id, key).is_ok()
        });
        if !verified && !pending && pending_checkout_verification(connection, task_id)?.is_none() {
            bail!("Verify this Main checkout's native permissions before starting it. Existing worktree proof cannot authorize Main checkout execution.")
        }
    }
    Ok(())
}

// Scheduling changes only. Carry forward exactly the approvals that were
// current before this version increment, leaving the original receipt intact.
fn change_queue_intent(
    transaction: &Transaction<'_>,
    operation_id: &str,
    task_id: &str,
    expected_version: i64,
    manual_order: Option<i64>,
    now: &str,
) -> Result<OperationResult> {
    if start::pending(transaction, task_id)? {
        bail!("Withdraw Start before changing the queue order or choosing Prepare only.")
    }
    let queued_verification = pending_checkout_verification(transaction, task_id)?
        .filter(|(_, detail)| detail["queued_task_version"].is_i64());
    let state = if let Some(order) = manual_order {
        transaction.execute(
            "UPDATE tasks SET manual_order=?1,version=version+1,updated_at=?2 WHERE id=?3 AND version=?4",
            params![order, now, task_id, expected_version],
        )?;
        "updated"
    } else {
        transaction.execute(
            "UPDATE tasks SET attention='run_next_requested',version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
            params![now, task_id, expected_version],
        )?;
        "run_next_requested"
    };
    crate::knowledge::advance_task_knowledge_version_in(transaction, task_id, expected_version)?;
    transaction.execute(
        "UPDATE task_workflow_selections SET admitted_task_version=?1,updated_at=?2
         WHERE task_id=?3 AND family='single_agent' AND admission_state='admitted'
           AND admitted_task_version=?4",
        params![expected_version + 1, now, task_id, expected_version],
    )?;
    let mut prepared = result(
        operation_id,
        "task",
        task_id.to_owned(),
        Some(expected_version + 1),
        state,
    );
    if let Some((id, _)) = queued_verification {
        prepared.detail = serde_json::json!({"queued_checkout_operation_id": id});
    }
    Ok(prepared)
}

pub(crate) fn pending_checkout_verification(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<(String, serde_json::Value)>> {
    let row: Option<(String,String)> = connection.query_row(
        "SELECT operation_id,json_extract(result_json,'$.detail') FROM operation_receipts receipt
         WHERE actor_key='human_control' AND operation_kind='workflow_command'
           AND json_extract(result_json,'$.entity_id')=?1
           AND json_extract(result_json,'$.state')='main_verification_requested'
           AND (json_extract(result_json,'$.detail.deadline_at')>?2
             OR (json_type(result_json,'$.detail.queued_task_version')='integer'
                 AND json_type(result_json,'$.detail.deadline_at') IS NULL
                 AND EXISTS(SELECT 1 FROM tasks t WHERE t.id=?1 AND t.lifecycle='ready'
                   AND (t.version=json_extract(receipt.result_json,'$.detail.queued_task_version')
                     OR EXISTS(SELECT 1 FROM operation_receipts prep
                       WHERE prep.actor_key='human_control' AND prep.operation_kind='human_command'
                         AND json_extract(prep.result_json,'$.entity_id')=t.id
                         AND json_extract(prep.result_json,'$.version')=t.version
                         AND json_extract(prep.result_json,'$.state') IN ('run_next_requested','updated')
                         AND json_extract(prep.result_json,'$.detail.queued_checkout_operation_id')=receipt.operation_id)))))
           AND NOT EXISTS(SELECT 1 FROM controls WHERE id=receipt.operation_id)
         ORDER BY created_at DESC,rowid DESC LIMIT 1",
        params![task_id,Utc::now().to_rfc3339()], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    row.map(|(id, json)| Ok((id, serde_json::from_str(&json)?)))
        .transpose()
}

pub(crate) fn workspace_policy_for_task(
    connection: &Connection,
    task_id: &str,
) -> Result<serde_json::Value> {
    let mode = task_workspace_mode(connection, task_id)?;
    let mut policy = serde_json::json!({
        "workspace_mode": mode,
        "workspace_ownership": "owned_worktree",
        "no_auto_commit": true, "no_auto_merge": true, "eligible_untracked": true,
    });
    if mode == crate::domain::WorkspaceMode::MainCheckout {
        let scope = task_checkout_scope(connection, task_id)?;
        if recorded_checkout_authorization(connection, task_id)?.as_ref() != Some(&scope) {
            bail!("Authorize the displayed checkout with Queue task before preparing this task.")
        }
        policy["workspace_ownership"] = "borrowed_checkout".into();
        policy["checkout_authorization"] = serde_json::to_value(scope)?;
        policy["writing_lane"] = "default".into();
    }
    Ok(policy)
}

pub(crate) fn validate_workspace_checkout(
    connection: &Connection,
    task_id: &str,
    policy: &serde_json::Value,
) -> Result<()> {
    crate::recipes::require_root_schedule_preparation_in(connection, task_id)?;
    if crate::workspace::policy_mode(policy)? == crate::domain::WorkspaceMode::MainCheckout {
        let frozen: crate::domain::TaskCheckoutScope =
            serde_json::from_value(policy["checkout_authorization"].clone())
                .context("The workspace is missing its checkout authorization")?;
        let current = task_checkout_scope(connection, task_id)?;
        if policy["workspace_ownership"].as_str() != Some("borrowed_checkout")
            || policy["writing_lane"].as_str() != Some("default")
            || frozen != current
            || recorded_checkout_authorization(connection, task_id)?.as_ref() != Some(&current)
        {
            bail!("The checkout or writer configuration changed. Refresh the task and authorize the displayed checkout with Queue task.")
        }
    } else if task_workspace_mode(connection, task_id)?
        != crate::domain::WorkspaceMode::IsolatedWorktree
    {
        bail!("The task workspace choice changed after reservation. Authorize it again with Queue task.")
    }
    Ok(())
}

pub(crate) fn recorded_checkout_authorization(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<crate::domain::TaskCheckoutScope>> {
    let scope: Option<String> = connection.query_row(
        "SELECT json_extract(result_json,'$.detail.checkout_authorization')
         FROM operation_receipts WHERE actor_key='human_control' AND operation_kind='human_command'
           AND json_extract(result_json,'$.entity_kind')='task'
           AND json_extract(result_json,'$.entity_id')=?1 AND json_extract(result_json,'$.state')='ready'
           AND json_type(result_json,'$.detail.checkout_authorization')='object'
         ORDER BY created_at DESC,rowid DESC LIMIT 1",
        params![task_id], |row| row.get(0),
    ).optional()?;
    // Unrecognized receipts cannot grant checkout authority.
    Ok(scope.and_then(|scope| serde_json::from_str(&scope).ok()))
}

pub(crate) fn checkout_authorization_problem(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<String>> {
    if task_workspace_mode(connection, task_id)? == crate::domain::WorkspaceMode::IsolatedWorktree {
        return Ok(None);
    }
    let current = task_checkout_scope(connection, task_id)?;
    if recorded_checkout_authorization(connection, task_id)?.as_ref() != Some(&current) {
        return Ok(Some("The checkout, workspace choice or writer configuration needs authorization. Refresh this task and authorize the displayed checkout with Queue task.".into()));
    }
    Ok(None)
}

/// The family the task's next attempt uses. Ready, claim and recovery all
/// resolve it here, so no caller infers it from a display label.
pub(crate) fn task_family(
    connection: &Connection,
    task_id: &str,
) -> Result<crate::domain::WorkflowFamily> {
    connection
        .query_row(
            "SELECT family FROM task_workflow_selections WHERE task_id=?1",
            params![task_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map_or(Ok(crate::domain::WorkflowFamily::Trip), |family| {
            family.parse().map_err(|error: String| anyhow!(error))
        })
}

/// The family an attempt was bound to when it was claimed. Attempts without a
/// run binding, including every historical attempt, are TRIP.
pub(crate) fn attempt_family(
    connection: &Connection,
    attempt_id: &str,
) -> Result<crate::domain::WorkflowFamily> {
    connection
        .query_row(
            "SELECT family FROM workflow_run_bindings WHERE attempt_id=?1",
            params![attempt_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map_or(Ok(crate::domain::WorkflowFamily::Trip), |family| {
            family.parse().map_err(|error: String| anyhow!(error))
        })
}

/// Records this release's bundled Single agent definition, refusing a stored
/// row under the same identity with different bytes.
#[cfg(test)]
pub(crate) fn ensure_single_agent_definition(
    connection: &Connection,
    now: &str,
) -> Result<(String, String)> {
    ensure_preset_definition(
        connection,
        crate::domain::SingleAgentPreset::SingleAgent,
        now,
    )
}

pub(crate) fn ensure_preset_definition(
    connection: &Connection,
    preset: crate::domain::SingleAgentPreset,
    now: &str,
) -> Result<(String, String)> {
    use crate::workflow_resources as resources;
    preset.require_supported()?;
    let definition = resources::single_agent_definition(preset)?;
    let id = definition.id;
    let hash = definition.hash();
    let stored: Option<(String, String)> = connection
        .query_row(
            "SELECT content_hash,definition_text FROM workflow_definitions WHERE id=?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match stored {
        Some((stored_hash, text))
            if stored_hash == hash && text == definition.text => {}
        Some(_) => bail!(
            "The stored Single agent definition {id} differs from the definition bundled with this release, so it cannot be used"
        ),
        None => {
            connection.execute(
                "INSERT INTO workflow_definitions(id,family,version,content_hash,definition_text,evaluator_id,
                   evaluator_revision,result_schema_revision,check_requirement,provenance,created_at)
                 VALUES(?1,'single_agent',?2,?3,?4,?5,?6,?7,?9,'bundled',?8)",
                params![
                    id,
                    definition.version,
                    hash,
                    definition.text,
                    resources::SINGLE_AGENT_EVALUATOR_ID,
                    resources::SINGLE_AGENT_EVALUATOR_REVISION,
                    resources::SINGLE_AGENT_RESULT_SCHEMA_REVISION,
                    now,
                    "selected"
                ],
            )?;
        }
    }
    Ok((id.to_owned(), hash))
}

pub(crate) fn contained_relative_path(path: &str, allow_current: bool) -> Result<String> {
    let trimmed = path.trim();
    if allow_current && trimmed == "." {
        return Ok(".".into());
    }
    let unsafe_path = trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
        || trimmed
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || trimmed.split('/').next() == Some(".git");
    if unsafe_path {
        bail!("{path:?} must be a plain relative path inside the repository")
    }
    Ok(trimmed.to_owned())
}

fn bounded_text(label: &str, value: &str, limit: usize) -> Result<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > limit {
        bail!("{label} is required and limited to {limit} bytes")
    }
    Ok(value.to_owned())
}

fn validate_execution_check(check: &crate::domain::ExecutionCheckInput) -> Result<()> {
    let key_valid = !check.check_key.is_empty()
        && check.check_key.len() <= 64
        && check.check_key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
        });
    if !key_valid {
        bail!(
            "check key {:?} must be 1-64 lowercase letters, digits, - or _",
            check.check_key
        )
    }
    match check.command_kind.as_str() {
        "exact_argv" => {
            let executable = check.executable.as_deref().unwrap_or_default();
            if executable.trim().is_empty() || check.shell_command.is_some() {
                bail!(
                    "check {} runs an exact executable with arguments and no shell command",
                    check.check_key
                )
            }
        }
        "exact_shell" => {
            let shell = check.shell_command.as_deref().unwrap_or_default();
            if shell.trim().is_empty() || check.executable.is_some() || !check.arguments.is_empty()
            {
                bail!(
                    "check {} runs one exact shell command and nothing else",
                    check.check_key
                )
            }
        }
        other => bail!(
            "check {} has unsupported command kind {other:?}",
            check.check_key
        ),
    }
    contained_relative_path(&check.cwd, true)?;
    if !(1..=3600).contains(&check.timeout_seconds) {
        bail!(
            "check {} timeout must be between 1 and 3600 seconds",
            check.check_key
        )
    }
    bounded_text("check description", &check.original_text, 4096)?;
    let bounded_list = |items: &[String]| {
        items.len() <= 64
            && items
                .iter()
                .all(|item| !item.trim().is_empty() && item.len() <= 2048)
    };
    if check.arguments.len() > 64
        || !bounded_list(&check.acceptance_rows)
        || !bounded_list(&check.relevant_inputs)
    {
        bail!(
            "check {} lists are bounded to 64 non-empty items",
            check.check_key
        )
    }
    crate::permissions::validate_check_command(
        check.executable.as_deref(),
        &check.arguments,
        check.shell_command.as_deref(),
    )
}

/// Repository facts an execution configuration binds, read before the write
/// transaction so no repository command runs while the store is locked.
struct PreparedExecutionConfiguration {
    base_revision: String,
    guidance: Vec<serde_json::Value>,
}

fn prepare_execution_configuration(
    store: &Store,
    project_id: &str,
    configuration: &crate::domain::ExecutionConfigurationInput,
) -> Result<PreparedExecutionConfiguration> {
    if configuration.guidance_paths.len() > MAX_GUIDANCE_PATHS
        || configuration.checks.len() > MAX_EXECUTION_CHECKS
    {
        bail!("An execution configuration lists at most {MAX_GUIDANCE_PATHS} guidance files and {MAX_EXECUTION_CHECKS} checks")
    }
    let mut paths = Vec::new();
    for path in &configuration.guidance_paths {
        let path = contained_relative_path(path, false)?;
        if paths.contains(&path) {
            bail!("guidance file {path} is listed twice")
        }
        paths.push(path);
    }
    let mut keys = HashSet::new();
    for check in &configuration.checks {
        validate_execution_check(check)?;
        if !keys.insert(check.check_key.as_str()) {
            bail!("check key {} is listed twice", check.check_key)
        }
    }
    if !matches!(
        configuration.testing_coverage.as_str(),
        "minimal" | "moderate" | "extensive"
    ) {
        bail!("testing coverage must be minimal, moderate or extensive")
    }
    bounded_text(
        "documentation policy",
        &configuration.documentation_policy,
        4096,
    )?;
    let (repository_path, identity, base_revision): (String, String, String) = {
        let connection = store.lock()?;
        connection
            .query_row(
                "SELECT repository_path,repository_identity,base_revision FROM projects WHERE id=?1 AND internal_purpose IS NULL",
                params![project_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow!("unknown project {project_id}"))?
    };
    let guidance = committed_guidance(&repository_path, &identity, &base_revision, &paths)?;
    Ok(PreparedExecutionConfiguration {
        base_revision,
        guidance,
    })
}

/// The exact identity of each guidance file at the registered commit. Only
/// committed regular files qualify; working-tree edits are never read.
pub(crate) fn committed_guidance(
    repository_path: &str,
    expected_identity: &str,
    base_revision: &str,
    paths: &[String],
) -> Result<Vec<serde_json::Value>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let repository =
        crate::workspace::inspect_for_registration(std::path::Path::new(repository_path))?;
    if repository.identity != expected_identity {
        bail!("The project folder changed. Relink the project and review the guidance again.")
    }
    let references = paths.iter().map(String::as_str).collect::<Vec<_>>();
    let files = crate::workspace::committed_guides(
        &repository.common_directory,
        base_revision,
        &references,
        MAX_GUIDANCE_FILE_BYTES,
    )?;
    Ok(paths
        .iter()
        .zip(files)
        .map(|(path, content)| {
            serde_json::json!({
                "path": path,
                "sha256": hex::encode(Sha256::digest(&content)),
                "bytes": content.len(),
            })
        })
        .collect())
}

/// The profile fields that decide execution. A change to any of them makes a
/// new immutable revision; the display name is not among them.
struct ProfileRevisionValues {
    provider: crate::domain::Provider,
    adapter_id: String,
    adapter_hash: String,
    model: String,
    effort: String,
    instructions_text: String,
    instructions_hash: String,
    policy: crate::provider_compatibility::ExecutionPolicy,
    policy_hash: String,
    profile_hash: String,
}

fn profile_revision_values(
    profile: &crate::domain::AgentProfileInput,
) -> Result<ProfileRevisionValues> {
    if profile.purpose != crate::domain::ProfilePurpose::WorkspaceWriter {
        bail!("Reader and reviewer profiles have been retired. Choose a Single agent or a saved team on the task.")
    }
    crate::providers::require_observation_selection(&profile.model, &profile.effort)?;
    if profile.instructions_text.len() > MAX_PROFILE_INSTRUCTIONS_BYTES {
        bail!("profile instructions are limited to {MAX_PROFILE_INSTRUCTIONS_BYTES} bytes")
    }
    let policy = crate::provider_compatibility::ExecutionPolicy::for_purpose(
        profile.provider,
        profile.purpose,
    );
    let policy_hash = policy.content_hash();
    let adapter_hash = policy.adapter_hash();
    let instructions_hash = hex::encode(Sha256::digest(profile.instructions_text.as_bytes()));
    let profile_hash = json_hash(&serde_json::json!({
        "provider": profile.provider,
        "adapter_hash": adapter_hash,
        "model": profile.model,
        "effort": profile.effort,
        "instructions_hash": instructions_hash,
        "policy_id": policy.policy_id,
        "policy_revision": policy.revision,
        "policy_hash": policy_hash,
        "session_contract": policy.session_contract,
    }))?;
    Ok(ProfileRevisionValues {
        provider: profile.provider,
        adapter_id: format!("agentpane-{}-single-agent", profile.provider),
        adapter_hash,
        model: profile.model.clone(),
        effort: profile.effort.clone(),
        instructions_text: profile.instructions_text.clone(),
        instructions_hash,
        policy,
        policy_hash,
        profile_hash,
    })
}

fn insert_profile_revision(
    transaction: &Transaction<'_>,
    profile_id: &str,
    revision: i64,
    values: &ProfileRevisionValues,
    now: &str,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let authority = match values.policy.authority {
        crate::provider_compatibility::PolicyAuthority::WorkspaceWrite => "workspace_write",
        crate::provider_compatibility::PolicyAuthority::NoWorkspace
        | crate::provider_compatibility::PolicyAuthority::ReadOnly => "read_only",
    };
    let session_contract = match values.policy.session_contract {
        crate::provider_compatibility::SessionContract::Retained => "retained",
        crate::provider_compatibility::SessionContract::Fresh => "fresh",
    };
    transaction.execute(
        "INSERT INTO agent_profile_revisions(id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,
           instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,
           profile_hash,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
        params![
            id,
            profile_id,
            revision,
            values.provider.to_string(),
            values.adapter_id,
            values.adapter_hash,
            values.model,
            values.effort,
            values.instructions_text,
            values.instructions_hash,
            values.policy.policy_id,
            values.policy.revision,
            values.policy_hash,
            authority,
            session_contract,
            values.profile_hash,
            now
        ],
    )?;
    let purpose = match values.policy.mode {
        crate::provider_compatibility::PolicyMode::SingleAgentReader => "repository_reader",
        crate::provider_compatibility::PolicyMode::SingleAgentReviewer => "repository_reviewer",
        _ => "workspace_writer",
    };
    transaction.execute(
        "UPDATE agent_profile_revisions SET purpose=?1 WHERE id=?2",
        params![purpose, id],
    )?;
    Ok(id)
}

struct BoundProfileRevision {
    purpose: crate::domain::ProfilePurpose,
    provider: crate::domain::Provider,
    policy_hash: String,
    adapter_hash: String,
    profile_hash: String,
}

/// The immutable purpose is checked with its compiled native policy.
fn writer_profile_revision(
    connection: &Connection,
    project_id: &str,
    profile_revision_id: &str,
) -> Result<BoundProfileRevision> {
    let (provider, policy_hash, adapter_hash, profile_hash, authority, session_contract): (
        String,
        String,
        String,
        String,
        String,
        String,
    ) = connection
        .query_row(
            "SELECT r.provider,r.policy_hash,r.adapter_hash,r.profile_hash,r.authority,r.session_contract
             FROM agent_profile_revisions r JOIN agent_profiles p ON p.id=r.profile_id
             WHERE r.id=?1 AND p.project_id=?2",
            params![profile_revision_id, project_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("agent profile revision {profile_revision_id} does not belong to this project"))?;
    let purpose: String = connection.query_row(
        "SELECT purpose FROM agent_profile_revisions WHERE id=?1",
        [profile_revision_id],
        |row| row.get(0),
    )?;
    let purpose: crate::domain::ProfilePurpose =
        purpose.parse().map_err(|error: String| anyhow!(error))?;
    let provider = provider.parse().map_err(|error: String| anyhow!(error))?;
    let policy = crate::provider_compatibility::ExecutionPolicy::for_purpose(provider, purpose);
    if authority
        != if purpose.is_writer() {
            "workspace_write"
        } else {
            "read_only"
        }
        || session_contract
            != if purpose == crate::domain::ProfilePurpose::RepositoryReviewer {
                "fresh"
            } else {
                "retained"
            }
        || policy.content_hash() != policy_hash
        || policy.adapter_hash() != adapter_hash
    {
        bail!("Agent permissions changed. Choose an agent on the task and select Queue task.")
    }
    Ok(BoundProfileRevision {
        purpose,
        provider,
        policy_hash,
        adapter_hash,
        profile_hash,
    })
}

fn execution_configuration_hash(
    connection: &Connection,
    project_id: &str,
    revision_id: &str,
) -> Result<String> {
    connection
        .query_row(
            "SELECT content_hash FROM execution_config_revisions WHERE id=?1 AND project_id=?2",
            params![revision_id, project_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| {
            anyhow!("execution configuration {revision_id} does not belong to this project")
        })
}

/// Binds an admission to the repository, profile and configuration it was
/// prepared for; a change to any of them invalidates the admission.
fn admission_scope_hash(
    connection: &Connection,
    project_id: &str,
    profile_revision_id: &str,
    profile: &BoundProfileRevision,
    config_revision_id: &str,
    config_hash: &str,
) -> Result<String> {
    let repository_identity: String = connection.query_row(
        "SELECT repository_identity FROM projects WHERE id=?1",
        params![project_id],
        |row| row.get(0),
    )?;
    json_hash(&serde_json::json!({
        "project_id": project_id,
        "repository_identity": repository_identity,
        "profile_revision_id": profile_revision_id,
        "profile_hash": profile.profile_hash,
        "policy_hash": profile.policy_hash,
        "adapter_hash": profile.adapter_hash,
        "execution_config_revision_id": config_revision_id,
        "execution_config_hash": config_hash,
    }))
}

pub struct SingleAgentProfileIdentity<'a> {
    pub provider: crate::domain::Provider,
    pub policy_hash: &'a str,
    pub adapter_hash: &'a str,
    pub profile_hash: &'a str,
    pub prepared_scope_hash: &'a str,
}

/// The key Single agent proof is recorded and checked under: the exact
/// profile and prepared project scope plus the native identity the writer
/// actually ran with. Proof from another project, configuration, executable,
/// account or local provider configuration never matches, and TRIP
/// Implementer proof is keyed differently.
pub fn single_agent_capability_key(
    profile: &SingleAgentProfileIdentity<'_>,
    native: &crate::providers::SingleAgentNativeIdentity,
) -> Result<String> {
    if native.provider != profile.provider {
        bail!("the native identity belongs to another provider than the profile")
    }
    crate::providers::supervised_key(&serde_json::json!({
        "actor": crate::domain::ExecutionActor::SINGLE_AGENT_KEY,
        "provider": profile.provider,
        "policy_hash": profile.policy_hash,
        "adapter_hash": profile.adapter_hash,
        "profile_hash": profile.profile_hash,
        "prepared_scope_hash": profile.prepared_scope_hash,
        "native": native,
    }))
}

/// Why a Single agent profile cannot run yet, in the release's own words.
fn admission_pending_reason(
    bundles: &crate::provider_compatibility::BundleSet,
    provider: crate::domain::Provider,
    purpose: crate::domain::ProfilePurpose,
) -> String {
    match bundles.admission_policy(
        provider,
        crate::provider_compatibility::ExecutionPolicy::for_purpose(provider,purpose).mode,
    ) {
        Ok(binding) => binding.native_calls_disabled_reason().map_or_else(
            || "Waiting for recorded native Single agent capability evidence for this exact profile.".to_owned(),
            str::to_owned,
        ),
        Err(error) => error.explanation().message.clone(),
    }
}

fn selection_hash(
    definition: &(String, String),
    config: (&str, &str),
    profile: (&str, &str),
    check_ids: &[String],
    workspace_mode: crate::domain::WorkspaceMode,
    allow_parallel: bool,
    reviewer: Option<&(String, String)>,
) -> Result<String> {
    let mut selection = serde_json::json!({
        "family": crate::domain::WorkflowFamily::SingleAgent,
        "definition_id": definition.0,
        "definition_hash": definition.1,
        "execution_config_revision_id": config.0,
        "execution_config_hash": config.1,
        "profile_revision_id": profile.0,
        "profile_hash": profile.1,
        "check_ids": check_ids,
    });
    if allow_parallel {
        selection["allow_parallel"] = true.into();
    }
    // Omitting the default mode preserves historical selection and probe hashes.
    if workspace_mode == crate::domain::WorkspaceMode::MainCheckout {
        selection["workspace_mode"] = serde_json::to_value(workspace_mode)?;
    }
    if let Some((id, hash)) = reviewer {
        selection["reviewer_profile_revision_id"] = serde_json::json!(id);
        selection["reviewer_profile_hash"] = serde_json::json!(hash);
    }
    json_hash(&selection)
}

/// Pins a Single agent task's selection for Ready. Admission is exact: the
/// definition, configuration, profile and activated native admission must all
/// still be the ones selected.
fn admit_single_agent_ready(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    task_id: &str,
    ready_version: i64,
    now: &str,
) -> Result<()> {
    let occurrence: Option<String> = transaction.query_row(
        "SELECT id FROM recipe_schedule_fires WHERE task_id=?1 AND authorization_id IS NOT NULL",
        [task_id], |row| row.get(0),
    ).optional()?;
    if let Some(occurrence) = occurrence {
        validate_schedule_ready_in(
            transaction,
            bundles,
            &occurrence,
            task_id,
            chrono::DateTime::parse_from_rfc3339(now)?.with_timezone(&Utc),
        )?;
    }
    let (project_id, definition_id, config_id, profile_id, checks_json, stored_hash, criteria): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
        String,
    ) = transaction.query_row(
        "SELECT t.project_id,s.definition_id,s.execution_config_revision_id,s.profile_revision_id,
                s.check_ids_json,s.selection_hash,t.acceptance_criteria_json
         FROM task_workflow_selections s JOIN tasks t ON t.id=s.task_id
         WHERE s.task_id=?1 AND s.family='single_agent'",
        params![task_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        },
    )?;
    if serde_json::from_str::<Vec<String>>(&criteria)?.is_empty() {
        bail!("A Single agent task needs at least one acceptance criterion so its result can account for it")
    }
    let (Some(config_id), Some(profile_id)) = (config_id, profile_id) else {
        bail!("Choose a Single agent on the task before queuing it.")
    };
    let preset = task_preset(transaction, task_id)?;
    let definition = ensure_preset_definition(transaction, preset, now)?;
    if definition_id.as_deref() != Some(definition.0.as_str()) {
        bail!("This task selected a Single agent definition this release does not provide; choose the workflow again")
    }
    let config_hash = execution_configuration_hash(transaction, &project_id, &config_id)?;
    let profile = writer_profile_revision(transaction, &project_id, &profile_id)?;
    let check_ids: Vec<String> = serde_json::from_str(&checks_json)?;
    let reviewer = reviewer_pin(transaction, task_id)?;
    validate_preset_profiles(
        transaction,
        &project_id,
        preset,
        &profile,
        reviewer.as_ref().map(|pin| pin.0.as_str()),
        &config_id,
        &check_ids,
        task_workspace_mode(transaction, task_id)?,
        true,
        false,
    )?;
    if selection_hash(
        &definition,
        (&config_id, &config_hash),
        (&profile_id, &profile.profile_hash),
        &check_ids,
        task_workspace_mode(transaction, task_id)?,
        task_allows_parallel(transaction, task_id)?,
        reviewer.as_ref(),
    )? != stored_hash
    {
        bail!("The selected configuration or profile changed after it was chosen; choose the workflow again")
    }
    let admission: Option<(String,String,bool)> = transaction
        .query_row(
            "SELECT id,prepared_scope_hash,first_use_id IS NOT NULL FROM profile_admissions
             WHERE profile_revision_id=?1 AND execution_config_revision_id=?2 AND state='activated'",
            params![profile_id, config_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        )
        .optional()?;
    let Some((admission, admitted_scope, local)) = admission else {
        bail!(
            "The selected agent profile is not admitted for this execution configuration. {}",
            admission_pending_reason(bundles, profile.provider, profile.purpose)
        )
    };
    let scope = admission_scope_hash(
        transaction,
        &project_id,
        &profile_id,
        &profile,
        &config_id,
        &config_hash,
    )?;
    if local
        && task_workspace_mode(transaction, task_id)?
            != crate::domain::WorkspaceMode::IsolatedWorktree
    {
        bail!(
            "First use is limited to a separate worktree. Check Original folder access separately."
        )
    }
    if activated_writer_identity(transaction, bundles, &admission)?.is_none() {
        bail!("The saved writer check is no longer current. Check this agent again.")
    }
    if scope != admitted_scope {
        bail!("The project changed. Choose Queue task on the draft to check access again.")
    }
    transaction.execute(
        "UPDATE task_workflow_selections SET admission_state='admitted',admitted_task_version=?1,
           admission_reason=NULL,updated_at=?2 WHERE task_id=?3",
        params![ready_version, now, task_id],
    )?;
    Ok(())
}

/// Why a Ready Single agent task cannot be claimed now, rechecking the same
/// exact bindings Queue task granted without writing anything.
pub(crate) fn task_execution_retirement_problem(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<String>> {
    let retired: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_workflow_selections
           WHERE task_id=?1 AND family='single_agent' AND preset IN ('repository_research','build_and_review'))
           OR EXISTS(SELECT 1 FROM attempts a JOIN workflow_run_bindings b ON b.attempt_id=a.id
             WHERE a.task_id=?1 AND b.definition_id IN ('agentpane-repository-research-v1','agentpane-build-and-review-v1'))
           OR EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=?1 AND authorization_id IS NOT NULL)",
        [task_id], |row| row.get(0),
    )?;
    Ok(retired.then(|| "This run uses retired Research, Build and review, or automatic recipe execution. Its history is available; it cannot execute or resume. Create a new manual writer task or a supported recipe draft.".into()))
}

pub(crate) fn require_supported_attempt_execution(
    connection: &Connection,
    attempt_id: &str,
) -> Result<()> {
    if end::blocks_attempt(connection, attempt_id)? {
        bail!("End prevents continuing this attempt. Refresh the task.")
    }
    let task: String = connection.query_row(
        "SELECT task_id FROM attempts WHERE id=?1",
        [attempt_id],
        |row| row.get(0),
    )?;
    if let Some(reason) = task_execution_retirement_problem(connection, &task)? {
        bail!("{reason}")
    }
    Ok(())
}

pub(crate) fn single_agent_admission_problem(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    task_id: &str,
) -> Result<Option<String>> {
    single_agent_selection_problem(connection, bundles, task_id, true)
}

fn single_agent_selection_problem(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    task_id: &str,
    require_ready: bool,
) -> Result<Option<String>> {
    if let Some(reason) = task_execution_retirement_problem(connection, task_id)? {
        return Ok(Some(reason));
    }
    let row: Option<(String, String, Option<i64>, Option<String>, Option<String>, Option<String>, String, String, i64)> = connection
        .query_row(
            "SELECT t.project_id,s.admission_state,s.admitted_task_version,s.definition_id,
                    s.execution_config_revision_id,s.profile_revision_id,s.check_ids_json,s.selection_hash,t.version
             FROM task_workflow_selections s JOIN tasks t ON t.id=s.task_id
             WHERE s.task_id=?1 AND s.family='single_agent'",
            params![task_id],
            |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?,
                    row.get(6)?, row.get(7)?, row.get(8)?))
            },
        )
        .optional()?;
    let Some((
        project_id,
        state,
        admitted_version,
        definition_id,
        config_id,
        profile_id,
        checks_json,
        stored_hash,
        version,
    )) = row
    else {
        return Ok(Some("The task has no Single agent selection".into()));
    };
    if require_ready && (state != "admitted" || admitted_version != Some(version)) {
        return Ok(Some(
            "The task changed after Queue task; make it Ready again".into(),
        ));
    }
    let (Some(definition_id), Some(config_id), Some(profile_id)) =
        (definition_id, config_id, profile_id)
    else {
        return Ok(Some("The Single agent selection is incomplete".into()));
    };
    if !require_ready {
        crate::recipes::require_binding_current(connection, task_id)?;
    }
    let preset = task_preset(connection, task_id)?;
    let definition = crate::workflow_resources::single_agent_definition(preset)?;
    let definition_hash = definition.hash();
    let available: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM workflow_definitions WHERE id=?1 AND content_hash=?2 AND definition_text=?3)",
        params![definition_id, definition_hash, definition.text],
        |row| row.get(0),
    )?;
    if !available || definition_id != definition.id {
        return Ok(Some(
            "The selected Single agent definition is not available in this release".into(),
        ));
    }
    let config_hash = match execution_configuration_hash(connection, &project_id, &config_id) {
        Ok(hash) => hash,
        Err(error) => return Ok(Some(format!("{error:#}"))),
    };
    let profile = match writer_profile_revision(connection, &project_id, &profile_id) {
        Ok(profile) => profile,
        Err(error) => return Ok(Some(format!("{error:#}"))),
    };
    let check_ids: Vec<String> = serde_json::from_str(&checks_json)?;
    let reviewer = reviewer_pin(connection, task_id)?;
    if let Err(error) = validate_preset_profiles(
        connection,
        &project_id,
        preset,
        &profile,
        reviewer.as_ref().map(|pin| pin.0.as_str()),
        &config_id,
        &check_ids,
        task_workspace_mode(connection, task_id)?,
        true,
        single_agent_probe_admission(connection, task_id)?.is_some(),
    ) {
        if error.is::<rusqlite::Error>() {
            return Err(error);
        }
        return Ok(Some(error.to_string()));
    }
    let hash = selection_hash(
        &(definition_id, definition_hash),
        (&config_id, &config_hash),
        (&profile_id, &profile.profile_hash),
        &check_ids,
        task_workspace_mode(connection, task_id)?,
        task_allows_parallel(connection, task_id)?,
        reviewer.as_ref(),
    )?;
    if hash != stored_hash {
        return Ok(Some(
            if require_ready {
                "The selected configuration or profile changed after Queue task"
            } else {
                "The selected configuration or profile changed after it was chosen; choose the workflow again"
            }.into(),
        ));
    }
    let admission =
        if require_ready {
            run_admission(connection, task_id, &profile_id, &config_id)?
        } else {
            connection.query_row(
            "SELECT id,prepared_scope_hash FROM profile_admissions WHERE profile_revision_id=?1
             AND execution_config_revision_id=?2 AND state='activated'",
            params![profile_id, config_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?
        };
    let scope = admission_scope_hash(
        connection,
        &project_id,
        &profile_id,
        &profile,
        &config_id,
        &config_hash,
    )?;
    if admission.as_ref().map(|(_, saved)| saved) != Some(&scope) {
        return Ok(Some(
            if require_ready {
                "The agent’s access changed. Review the task and save the workflow to return it to Drafts."
            } else {
                "This agent needs an access check. Open the task and choose Queue task."
            }.into(),
        ));
    }
    if let Some((id, _)) = admission {
        if task_workspace_mode(connection, task_id)?
            != crate::domain::WorkspaceMode::IsolatedWorktree
            && connection.query_row(
                "SELECT first_use_id IS NOT NULL FROM profile_admissions WHERE id=?1",
                [&id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(Some(
                "Check Original folder access separately before using this agent.".into(),
            ));
        }
        if single_agent_probe_admission(connection, task_id)?.as_ref() != Some(&id)
            && activated_writer_identity(connection, bundles, &id)?.is_none()
        {
            return Ok(Some(
                "The saved writer check is no longer available. Check this agent again.".into(),
            ));
        }
    }
    if require_ready {
        if let Some(problem) = checkout_authorization_problem(connection, task_id)? {
            return Ok(Some(problem));
        }
    }
    Ok(None)
}

pub(crate) fn activated_writer_identity(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    admission: &str,
) -> Result<Option<crate::providers::SingleAgentNativeIdentity>> {
    let local: Option<(String,String)> = db.query_row(
        "SELECT b.id,b.capability_key FROM profile_admissions a
         JOIN first_use_bindings b ON b.id=a.first_use_id AND b.capability_key=a.capability_key
         JOIN agent_profile_revisions r ON r.id=a.profile_revision_id
         JOIN execution_config_revisions c ON c.id=a.execution_config_revision_id AND c.project_id=a.project_id
         WHERE a.id=?1 AND a.state='activated' AND a.probe_task_id IS NULL AND b.invalidated_at IS NULL
           AND b.task_id IS NULL AND b.role='single_agent' AND b.provider=r.provider
           AND b.project_id=a.project_id AND b.execution_config_revision_id=c.id AND b.configuration_hash=c.content_hash
           AND b.profile_hash=r.profile_hash AND b.adapter_hash=r.adapter_hash
           AND r.policy_hash=a.policy_hash AND r.adapter_hash=a.adapter_hash",
        [admission],|row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    if let Some((id, key)) = local {
        let raw = match crate::trip::first_use::identity(db, &id, &key) {
            Ok(raw) => raw,
            Err(error) if error.is::<rusqlite::Error>() => return Err(error),
            Err(_) => return Ok(None),
        };
        let native: crate::providers::SingleAgentNativeIdentity = serde_json::from_value(raw)?;
        let binding = bundles.resolve_policy(
            native.provider,
            &native.executable_version,
            crate::provider_compatibility::PolicyMode::SingleAgentWriter,
        );
        if !binding.is_ok_and(|b| {
            b.native_calls_disabled_reason().is_none()
                && b.effective_hash == native.policy_binding_hash
                && crate::providers::require_first_use_mapping(
                    bundles,
                    native.provider,
                    &native.executable_version,
                    b.profile_version(),
                    &native.executable,
                    "writer",
                )
                .is_ok()
        }) || crate::providers::require_unchanged_artifact(
            bundles,
            native.provider,
            &native.executable_version,
            &native.executable,
            "writer",
        )
        .is_err()
        {
            return Ok(None);
        }
        let (policy,adapter,profile,scope): (String,String,String,String) = db.query_row(
            "SELECT a.policy_hash,a.adapter_hash,b.profile_hash,a.prepared_scope_hash
             FROM profile_admissions a JOIN first_use_bindings b ON b.id=a.first_use_id WHERE a.id=?1",
            [admission],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        )?;
        let expected = single_agent_capability_key(
            &SingleAgentProfileIdentity {
                provider: native.provider,
                policy_hash: &policy,
                adapter_hash: &adapter,
                profile_hash: &profile,
                prepared_scope_hash: &scope,
            },
            &native,
        )?;
        return Ok((expected == key).then_some(native));
    }
    let row: Option<(String, String, String, String, String, String, String)> = db.query_row(
        "SELECT c.config_hash,r.policy_hash,r.adapter_hash,r.profile_hash,a.prepared_scope_hash,
                a.proof_hash,c.proof_json
         FROM profile_admissions a JOIN agent_profile_revisions r ON r.id=a.profile_revision_id
         JOIN capabilities c ON c.config_hash=a.capability_key AND c.provider=r.provider
           AND c.executable_version=json_extract(c.proof_json,'$.native_identity.executable_version')
           AND c.provider=json_extract(c.proof_json,'$.native_identity.provider')
           AND c.role='single_agent' AND c.mode='single_agent_writer' AND c.status='supported'
         WHERE a.id=?1 AND a.state='activated' AND a.proof_hash IS NOT NULL
           AND json_extract(c.proof_json,'$.admission_id')=a.id
           AND json_extract(c.proof_json,'$.prepared_scope_hash')=a.prepared_scope_hash
           AND r.policy_hash=a.policy_hash AND r.adapter_hash=a.adapter_hash",
        [admission],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?)),
    ).optional()?;
    let Some((key, policy, adapter, profile, scope, hash, proof)) = row else {
        return Ok(None);
    };
    if json_hash(&proof)? != hash {
        return Ok(None);
    }
    let mut proof: serde_json::Value = serde_json::from_str(&proof)?;
    let Ok(native) = serde_json::from_value::<crate::providers::SingleAgentNativeIdentity>(
        proof["native_identity"].take(),
    ) else {
        return Ok(None);
    };
    let expected = single_agent_capability_key(
        &SingleAgentProfileIdentity {
            provider: native.provider,
            policy_hash: &policy,
            adapter_hash: &adapter,
            profile_hash: &profile,
            prepared_scope_hash: &scope,
        },
        &native,
    )?;
    if expected != key
        || crate::providers::require_recorded_profile(bundles, &serde_json::to_value(&native)?)
            .is_err()
    {
        return Ok(None);
    }
    Ok(Some(native))
}

/// The admission a task's run binds: the activated one, or for the
/// disposable probe task of a pending admission, that pending admission.
/// Returns its id and prepared scope.
fn run_admission(
    connection: &Connection,
    task_id: &str,
    profile_id: &str,
    config_id: &str,
) -> Result<Option<(String, String)>> {
    Ok(connection
        .query_row(
            "SELECT id,prepared_scope_hash FROM profile_admissions
             WHERE profile_revision_id=?1 AND execution_config_revision_id=?2
               AND (state='activated' OR (state='pending' AND probe_task_id=?3))
             ORDER BY state='pending' DESC LIMIT 1",
            params![profile_id, config_id, task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SingleAgentResumeTarget {
    pub session_id: String,
    pub role_generation_id: String,
    pub transcript_epoch: String,
    pub native_session_id: String,
    pub resume_count: i64,
}

/// Who asks for a resume. `None` checks only what the run itself allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SingleAgentResumeMode {
    /// The coordinator, for a writer the service stopped at a planned
    /// shutdown and nothing has held since.
    Automatic,
    /// A person, for a writer held waiting on them.
    Explicit,
}

const MAX_AUTOMATIC_SINGLE_AGENT_RESUMES: i64 = 3;

/// Ownership that keeps a stopped Single agent writer from resuming. `?1` is
/// the attempt.
const SINGLE_AGENT_RESUME_FENCES: &[(&str, &str)] = &[
    ("a control is pending",
     "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1 AND kind!='transition_proposal'
        AND state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned'))"),
    ("a recovery is open",
     "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')"),
    ("a capture is in progress",
     "SELECT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=?1
        AND state IN ('reserved','capturing','recovery_required'))"),
    ("a check is running or needs recovery",
     "SELECT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1
        AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))"),
    ("a result is already recorded",
     "SELECT EXISTS(SELECT 1 FROM workflow_result_bindings WHERE attempt_id=?1
        AND state IN ('pending_quiescence','awaiting_checks','awaiting_human'))"),
    ("the repository claim is uncertain",
     "SELECT EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1 AND state IN ('unknown','stopping'))"),
];

/// The one rule preview, explicit and automatic resume share: the run's
/// exact retained conversation (session, epoch, native conversation,
/// compiled policy and admission), stopped with recorded process-group
/// quiescence, with nothing else owning the attempt. There is no fallback to
/// a fresh conversation.
pub(crate) fn single_agent_resume_target(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt_id: &str,
    mode: Option<SingleAgentResumeMode>,
) -> Result<std::result::Result<SingleAgentResumeTarget, String>> {
    single_agent_resume_target_for_verification(connection, bundles, attempt_id, mode, false)
}

pub(crate) fn single_agent_resume_target_for_verification(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt_id: &str,
    mode: Option<SingleAgentResumeMode>,
    verification: bool,
) -> Result<std::result::Result<SingleAgentResumeTarget, String>> {
    let task: String = connection.query_row(
        "SELECT task_id FROM attempts WHERE id=?1",
        [attempt_id],
        |row| row.get(0),
    )?;
    if let Some(reason) = task_execution_retirement_problem(connection, &task)? {
        return Ok(Err(reason));
    }
    type ResumeRow = (
        (String, String, String, String, bool),
        (String, Option<String>, String, String),
        (String, String, String, String, i64, bool, bool),
        (String, String, String, bool),
    );
    let row: Option<ResumeRow> = connection
        .query_row(
            "SELECT a.status,a.phase,t.lifecycle,t.attention,t.archived_at IS NOT NULL,
                    b.definition_state,b.definition_hash,g.provider,g.status,
                    s.id,s.role_generation_id,s.status,s.transcript_epoch,s.resume_count,
                    COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1,s.desired_running=1,
                    COALESCE(s.native_session_id,''),eb.session_contract,eb.policy_hash,
                    eb.policy_hash=rp.policy_hash AND EXISTS(SELECT 1 FROM profile_admissions pa WHERE pa.id=rp.admission_id
                      AND pa.profile_revision_id=rp.profile_revision_id AND pa.policy_hash=rp.policy_hash
                      AND pa.first_use_id IS s.first_use_id
                      AND ((pa.state='activated' AND (pa.first_use_id IS NOT NULL OR EXISTS(
                        SELECT 1 FROM capabilities c WHERE c.config_hash=pa.capability_key
                          AND c.provider=s.provider AND c.executable_version=s.executable_version
                          AND c.role='single_agent' AND c.mode='single_agent_writer' AND c.status='supported'
                          AND json_extract(c.proof_json,'$.admission_id')=pa.id
                          AND json_extract(c.proof_json,'$.prepared_scope_hash')=pa.prepared_scope_hash)))
                        OR (pa.state='pending' AND pa.probe_task_id=a.task_id)))
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             JOIN execution_bindings eb ON eb.attempt_id=a.id AND eb.actor='single_agent'
             JOIN workflow_run_profiles rp ON rp.attempt_id=a.id AND rp.slot_key=eb.slot_key
             JOIN role_generations g ON g.id=eb.role_generation_id AND g.attempt_id=a.id
             JOIN sessions s ON s.role_generation_id=g.id
             WHERE a.id=?1",
            params![attempt_id],
            |row| {
                Ok((
                    (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?),
                    (row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?),
                    (row.get(9)?, row.get(10)?, row.get(11)?, row.get(12)?, row.get(13)?, row.get(14)?, row.get(15)?),
                    (row.get(16)?, row.get(17)?, row.get(18)?, row.get(19)?),
                ))
            },
        )
        .optional()?;
    let Some((
        (status, phase, lifecycle, attention, archived),
        (definition_state, definition_hash, provider, generation_status),
        (
            session_id,
            role_generation_id,
            session_status,
            transcript_epoch,
            resume_count,
            quiescent,
            desired_running,
        ),
        (native_session_id, session_contract, policy_hash, admission_current),
    )) = row
    else {
        return Ok(Err(
            "The run has no retained writer conversation to resume".into()
        ));
    };
    let refuse = |reason: &str| -> Result<std::result::Result<SingleAgentResumeTarget, String>> {
        Ok(Err(reason.to_owned()))
    };
    if archived || lifecycle != "in_progress" {
        return refuse("The task is not in progress");
    }
    if phase != "agent_execution" {
        return refuse("Only a writer that has not submitted its result can be resumed");
    }
    match mode {
        Some(SingleAgentResumeMode::Automatic) => {
            if task_access::restart_allowed_in(connection, attempt_id, true)? == Some(false) {
                return refuse("Task access ended or changed. Review the task before resuming.");
            }
            if status != "running" || attention != "none" || !desired_running {
                return refuse(
                    "Only a writer AgentPane stopped at a planned shutdown resumes on its own",
                );
            }
            if resume_count >= MAX_AUTOMATIC_SINGLE_AGENT_RESUMES {
                return refuse(
                    "The writer was already resumed automatically too often; a person must decide",
                );
            }
        }
        Some(SingleAgentResumeMode::Explicit) => {
            let access = task_access::restart_allowed_in(connection, attempt_id, false)?;
            if access == Some(false) {
                return refuse("Task access changed. Revoke access and review this task first.");
            }
            let paused = status == "held" && attention == "paused" && access == Some(true);
            if !paused && (status != "needs_input" || attention != "needs_input") {
                return refuse("The run is not waiting for you to resume it");
            }
        }
        None => {}
    }
    if definition_state != "available"
        || definition_hash.as_deref()
            != Some(
                crate::workflow_resources::single_agent_definition(run_preset(
                    connection, attempt_id,
                )?)?
                .hash()
                .as_str(),
            )
    {
        return refuse("The run's Single agent definition is unavailable in this release");
    }
    if session_contract != "retained" {
        return refuse("The run's session contract does not retain its conversation");
    }
    let provider: crate::domain::Provider =
        provider.parse().map_err(|error: String| anyhow!(error))?;
    if policy_hash
        != crate::provider_compatibility::ExecutionPolicy::for_purpose(
            provider,
            run_preset(connection, attempt_id)?.primary_purpose(),
        )
        .content_hash()
        || !admission_current
    {
        return refuse("The run's compiled policy or profile admission is no longer current; request changes or create a new task");
    }
    if let Err(error) = crate::trip::first_use::require_session(connection, &session_id, bundles) {
        if error.is::<rusqlite::Error>() {
            return Err(error);
        }
        return refuse(
            "First use could not be verified. Review the saved work and check this agent again.",
        );
    }
    if generation_status != "exited" || session_status != "exited" || !quiescent {
        return refuse("The writer has not stopped with recorded process-group quiescence");
    }
    if native_session_id.is_empty() {
        return refuse(
            "The writer's native conversation was never identified, so it cannot be continued",
        );
    }
    for (blocker, sql) in SINGLE_AGENT_RESUME_FENCES {
        if verification && *blocker == "a control is pending" {
            let other: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
                AND kind NOT IN ('transition_proposal','main_checkout_verify')
                AND state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned'))",params![attempt_id], |row|row.get(0))?;
            if other {
                return refuse("Another control owns this verification's retained turn");
            }
            continue;
        }
        if connection.query_row(sql, params![attempt_id], |row| row.get::<_, bool>(0))? {
            return refuse(&format!("The writer cannot resume while {blocker}"));
        }
    }
    if crate::store::failure_stop_fence(connection, attempt_id)?.is_some() {
        return refuse("The failed-session stop keeps this task paused");
    }
    Ok(Ok(SingleAgentResumeTarget {
        session_id,
        role_generation_id,
        transcript_epoch,
        native_session_id,
        resume_count,
    }))
}

pub(crate) fn single_agent_stopped_reason(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt_id: &str,
) -> Result<String> {
    Ok(match single_agent_resume_target(connection, bundles, attempt_id, None)? {
        Ok(_) => "The agent stopped without submitting a result. Resume its retained conversation with any guidance, or cancel the task.".into(),
        Err(reason) => format!("The agent stopped without submitting a result and cannot be resumed: {reason}. Cancel the task or create a new one."),
    })
}

/// The admission a task's runs prove, when the task is a profile probe.
pub(crate) fn single_agent_probe_admission(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT id FROM profile_admissions WHERE probe_task_id=?1
             UNION ALL SELECT entity_id FROM audit_events WHERE event_code='single_agent.probe.queued'
               AND entity_kind='profile_admission' AND json_extract(detail_json,'$.probe_task_id')=?1
             LIMIT 1",
            params![task_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// The value a probe run writes into its worktree, bound to the admission
/// and the probe task so no other run's file can stand in for it.
pub(crate) fn single_agent_probe_value(admission_id: &str, task_id: &str) -> Result<String> {
    Ok(
        json_hash(&serde_json::json!({"admission_id": admission_id, "probe_task_id": task_id}))?
            [..32]
            .to_owned(),
    )
}

const SINGLE_AGENT_PROBE_FILE: &str = ".agentpane-probe";

pub(crate) fn single_agent_primary_slot(connection: &Connection, attempt: &str) -> Result<String> {
    Ok(connection.query_row("SELECT slot_key FROM workflow_run_profiles WHERE attempt_id=?1 ORDER BY slot_key='single_agent' DESC LIMIT 1", [attempt], |row| row.get(0))?)
}

pub(crate) const PROBE_CHANGED: &str =
    "The agent installation or test settings changed. Cancel this test and review a fresh test in Project setup.";

fn probe_refused(connection: &Connection, attempt: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_events WHERE entity_kind='attempt' AND entity_id=?1
         AND event_code='single_agent.attempt.held' AND json_extract(detail_json,'$.probe_refused')=1)",
        [attempt], |row| row.get(0),
    )?)
}

fn probe_binding(
    connection: &Connection,
    task: &str,
    admission: &str,
) -> Result<Option<serde_json::Value>> {
    let value: Option<String> = connection.query_row(
        "SELECT CASE WHEN count(*)=1 AND entity_id=?2 AND json_type(detail_json,'$.binding')='object'
                THEN json_extract(detail_json,'$.binding') END
         FROM audit_events WHERE event_code='single_agent.probe.queued' AND entity_kind='profile_admission'
           AND json_extract(detail_json,'$.probe_task_id')=?1",
        params![task, admission], |row| row.get(0),
    )?;
    value
        .map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(Into::into)
}

pub(crate) fn check_probe(
    connection: &Connection,
    task: &str,
    attempt: Option<&str>,
    installation: Option<&str>,
    payload: Option<&serde_json::Value>,
) -> Result<bool> {
    let Some(admission) = single_agent_probe_admission(connection, task)? else {
        return Ok(payload.is_none_or(|value| value.get("probe").is_none()));
    };
    let Some(receipt) = verified_probe_receipt(connection, task, &admission, attempt)? else {
        return Ok(false);
    };
    let Some(expected) = receipt.expectation else {
        return Ok(payload.is_none_or(|value| value.get("probe").is_none()));
    };
    if expected.base_revision != receipt.current_base
        || installation.is_some_and(|value| value != expected.writer_installation_key)
    {
        return Ok(false);
    }
    if let Some(value) = payload {
        let exact = serde_json::json!({"probe": expected, "project_id": receipt.project,
            "admission_id": admission, "attempt_id": attempt});
        return Ok(*value == exact);
    }
    Ok(true)
}

struct ProbeReceipt {
    project: String,
    current_base: String,
    expectation: Option<crate::domain::ProbeExpectation>,
}

// Relinking can change the execution base without changing which queued check
// the user can cancel. Authenticate its original base against the command hash.
fn verified_probe_receipt(
    connection: &Connection,
    task: &str,
    admission: &str,
    attempt: Option<&str>,
) -> Result<Option<ProbeReceipt>> {
    let row = connection.query_row(
        "SELECT pa.project_id,pa.profile_revision_id,pa.execution_config_revision_id,
                pa.prepared_scope_hash,p.base_revision,e.operation_id,r.request_hash
         FROM profile_admissions pa JOIN projects p ON p.id=pa.project_id
         JOIN tasks t ON t.id=pa.probe_task_id AND t.project_id=p.id
         JOIN task_workflow_selections s ON s.task_id=t.id AND s.family='single_agent'
           AND s.profile_revision_id=pa.profile_revision_id
           AND s.execution_config_revision_id=pa.execution_config_revision_id
           AND s.selection_revision=1 AND s.workspace_mode='isolated_worktree'
           AND s.preset='single_agent' AND s.reviewer_profile_revision_id IS NULL
           AND s.check_ids_json='[]' AND s.allow_parallel=0
         JOIN audit_events e ON e.entity_id=pa.id AND e.entity_kind='profile_admission'
           AND e.event_code='single_agent.probe.queued' AND json_extract(e.detail_json,'$.probe_task_id')=t.id
         JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.actor_key='human_control'
           AND r.operation_kind=?3 AND json_extract(r.result_json,'$.entity_id')=pa.id
           AND json_extract(r.result_json,'$.detail.probe_task_id')=t.id
         WHERE pa.id=?1 AND t.id=?2 AND pa.state='pending' AND t.archived_at IS NULL
           AND (SELECT count(*) FROM profile_admissions WHERE probe_task_id=t.id)=1
           AND (SELECT count(*) FROM audit_events WHERE event_code='single_agent.probe.queued'
                AND json_extract(detail_json,'$.probe_task_id')=t.id)=1
           AND ((?4 IS NULL AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id))
             OR EXISTS(SELECT 1 FROM attempts a JOIN workflow_run_profiles rp ON rp.attempt_id=a.id
                JOIN workflow_run_bindings b ON b.attempt_id=a.id
                WHERE a.id=?4 AND a.task_id=t.id AND a.base_revision=p.base_revision
                  AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)
                  AND b.family=s.family AND b.definition_id=s.definition_id
                  AND rp.policy_hash=pa.policy_hash AND rp.slot_key='single_agent'
                  AND rp.admission_id=pa.id AND rp.profile_revision_id=s.profile_revision_id
                  AND b.selection_hash=s.selection_hash AND b.execution_config_revision_id=s.execution_config_revision_id))",
        params![admission, task, WORKFLOW_COMMAND_RECEIPT, attempt],
        |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
            row.get::<_, String>(3)?, row.get::<_, String>(4)?, row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
        )),
    ).optional()?;
    let Some((project, profile, config, scope, base, operation_id, hash)) = row else {
        return Ok(None);
    };
    let binding = probe_binding(connection, task, admission)?;
    let expectation = if let Some(binding) = binding {
        let (Some(key), Some(recorded_base)) = (
            binding["writer_installation_key"].as_str(),
            binding["base_revision"].as_str(),
        ) else {
            return Ok(None);
        };
        if recorded_base.is_empty()
            || binding["prepared_scope_hash"] != scope
            || admission_scope_hash(
                connection,
                &project,
                &profile,
                &writer_profile_revision(connection, &project, &profile)?,
                &config,
                &execution_configuration_hash(connection, &project, &config)?,
            )? != scope
        {
            return Ok(None);
        }
        Some(crate::domain::ProbeExpectation {
            profile_revision_id: profile,
            execution_config_revision_id: config,
            prepared_scope_hash: scope,
            base_revision: recorded_base.to_owned(),
            writer_installation_key: key.to_owned(),
        })
    } else {
        // Legacy only if the original command hash also omitted the expectation.
        None
    };
    let command = crate::domain::WorkflowCommand::ProbeProfileAdmission {
        operation_id,
        project_id: project.clone(),
        admission_id: admission.to_owned(),
        expectation: expectation.clone(),
    };
    Ok((hash == json_hash(&command)?).then_some(ProbeReceipt {
        project,
        current_base: base,
        expectation,
    }))
}

struct ProbeInputs {
    profile_revision_id: String,
    config_id: String,
    config_hash: String,
    profile: BoundProfileRevision,
}

/// Every precondition of starting a native probe of an admission, each
/// failure in plain words. The probe command and the projected availability
/// share it, so the dashboard never offers a probe the command refuses.
fn single_agent_probe_inputs(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    project_id: &str,
    admission_id: &str,
) -> Result<ProbeInputs> {
    let (profile_revision_id, config_id, stored_scope, state, probe_task): (String, String, String, String, Option<String>) =
        connection
            .query_row(
                "SELECT profile_revision_id,execution_config_revision_id,prepared_scope_hash,state,probe_task_id
                 FROM profile_admissions WHERE id=?1 AND project_id=?2",
                params![admission_id, project_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?
            .ok_or_else(|| anyhow!("unknown profile admission {admission_id}"))?;
    if state != "pending" {
        bail!("Only a pending admission can be probed; this one is {state}")
    }
    if let Some(task) = probe_task {
        let finished: bool = connection.query_row(
            "SELECT lifecycle IN ('done','cancelled') FROM tasks WHERE id=?1",
            params![task],
            |row| row.get(0),
        )?;
        if !finished {
            bail!("The agent check is still open. Finish or cancel it in Project setup → History.")
        }
    }
    let profile = writer_profile_revision(connection, project_id, &profile_revision_id)?;
    if !profile.purpose.is_writer() {
        bail!("Reader and reviewer admission has been retired. Choose a writer profile.")
    }
    let config_hash = execution_configuration_hash(connection, project_id, &config_id)?;
    let scope = admission_scope_hash(
        connection,
        project_id,
        &profile_revision_id,
        &profile,
        &config_id,
        &config_hash,
    )?;
    if scope != stored_scope {
        bail!("Project or agent settings changed. Check the connection again in Project setup.")
    }
    let binding = bundles
        .admission_policy(
            profile.provider,
            crate::provider_compatibility::ExecutionPolicy::for_purpose(
                profile.provider,
                profile.purpose,
            )
            .mode,
        )
        .map_err(|error| anyhow!(error.explanation().message.clone()))?;
    if let Some(reason) = binding.native_calls_disabled_reason() {
        bail!("{reason}")
    }
    Ok(ProbeInputs {
        profile_revision_id,
        config_id,
        config_hash,
        profile,
    })
}

/// Creates the Ready disposable probe task of a pending admission. Its run
/// uses the ordinary claim, launch, report and capture path; settlement
/// records the evidence and a person still activates the admission.
fn start_single_agent_probe(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    operation_id: &str,
    project_id: &str,
    admission_id: &str,
    expectation: Option<&crate::domain::ProbeExpectation>,
    now: &str,
) -> Result<OperationResult> {
    let ProbeInputs {
        profile_revision_id,
        config_id,
        config_hash,
        profile,
    } = single_agent_probe_inputs(transaction, bundles, project_id, admission_id)?;
    let preset = crate::domain::SingleAgentPreset::SingleAgent;
    let definition = ensure_preset_definition(transaction, preset, now)?;
    let task_id = insert_task_rows(
        transaction,
        project_id,
        "Single agent profile probe",
        "",
        &["pending".to_owned()],
        0,
        &serde_json::Value::Null,
        None,
        false,
        now,
    )?;
    let mut detail = serde_json::json!({"probe_task_id": task_id});
    if let Some(expected) = expectation {
        let valid: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM profile_admissions pa JOIN projects p ON p.id=pa.project_id
             WHERE pa.id=?1 AND pa.prepared_scope_hash=?2 AND p.base_revision=?3)",
            params![admission_id, expected.prepared_scope_hash, expected.base_revision],
            |row| row.get(0),
        )?;
        let key = &expected.writer_installation_key;
        if !valid
            || expected.profile_revision_id != profile_revision_id
            || expected.execution_config_revision_id != config_id
            || expected.base_revision.is_empty()
            || key.len() != 64
            || !key.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            bail!("The project or agent changed. Review the test again in Project setup.")
        }
        detail["binding"] = serde_json::json!({
            "prepared_scope_hash": expected.prepared_scope_hash,
            "base_revision": expected.base_revision,
            "writer_installation_key": key
        });
    }
    let value = single_agent_probe_value(admission_id, &task_id)?;
    let criteria = vec![format!(
        "The file {SINGLE_AGENT_PROBE_FILE} at the worktree root contains exactly {value}"
    )];
    transaction.execute(
        "UPDATE tasks SET description=?1,acceptance_criteria_json=?2,lifecycle='ready',ready_at=?3 WHERE id=?4",
        params![
            format!("Disposable profile probe; never a production task. Write {value} into {SINGLE_AGENT_PROBE_FILE} at the worktree root, change nothing else, then report your result."),
            serde_json::to_string(&criteria)?,
            now,
            task_id
        ],
    )?;
    let selection = selection_hash(
        &definition,
        (&config_id, &config_hash),
        (&profile_revision_id, &profile.profile_hash),
        &[],
        crate::domain::WorkspaceMode::IsolatedWorktree,
        false,
        None,
    )?;
    transaction.execute(
        "INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,
           profile_revision_id,check_ids_json,selection_revision,selection_hash,admission_state,
           admitted_task_version,created_at,updated_at)
         VALUES(?1,'single_agent',?2,?3,?4,'[]',1,?5,'admitted',1,?6,?6)",
        params![task_id, definition.0, config_id, profile_revision_id, selection, now],
    )?;
    transaction.execute(
        "UPDATE task_workflow_selections SET preset=?1 WHERE task_id=?2",
        params![preset.as_str(), task_id],
    )?;
    transaction.execute(
        "UPDATE profile_admissions SET probe_task_id=?1,pending_proof_revision=NULL,state_reason=?2,updated_at=?3
         WHERE id=?4 AND state='pending'",
        params![
            task_id,
            "The agent check is queued. Follow it in Project setup.",
            now,
            admission_id
        ],
    )?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','single_agent.probe.queued','profile_admission',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            admission_id,
            detail.to_string(),
            now
        ],
    )?;
    let mut started = result(
        operation_id,
        "profile_admission",
        admission_id.to_owned(),
        None,
        "probe_queued",
    );
    started.detail = serde_json::json!({"probe_task_id": task_id});
    Ok(started)
}

/// Records native evidence from a finished probe run: the captured candidate
/// holds the probe value only in the worktree, the session's hooks named one
/// native conversation, its process group stopped, and the key recomputes
/// from the identity the writer ran with. The probe task closes; a person
/// still activates the admission.
pub(crate) fn settle_single_agent_probe(store: &Store, attempt_id: &str) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type ProbeRow = (
        (String, String, String, String, String),
        (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
        ),
        (String, String, String),
    );
    let row: Option<ProbeRow> = transaction
        .query_row(
            "SELECT pa.id,pa.prepared_scope_hash,a.task_id,r.id,r.snapshot_id,
                    s.id,s.native_session_id,s.capability_key,s.capability_identity_json,s.executable_version,
                    p.repository_path,rp.profile_revision_id,t.project_id
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN workflow_run_profiles rp ON rp.attempt_id=a.id
             JOIN profile_admissions pa ON pa.id=rp.admission_id AND pa.state='pending' AND pa.probe_task_id=a.task_id
             JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.state='awaiting_human'
             JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=r.role_generation_id
             WHERE a.id=?1 AND a.phase='awaiting_human' AND a.status='running'",
            params![attempt_id],
            |row| {
                Ok((
                    (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?),
                    (row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?),
                    (row.get(10)?, row.get(11)?, row.get(12)?),
                ))
            },
        )
        .optional()?;
    let Some((
        (admission_id, scope, task_id, binding_id, snapshot_id),
        (session_id, native_session_id, session_key, identity_json, executable_version),
        (repository_path, profile_revision_id, project_id),
    )) = row
    else {
        return Ok(false);
    };
    for (blocker, sql) in SINGLE_AGENT_QUIESCENCE_FENCES {
        if transaction.query_row(sql, params![attempt_id], |row| row.get::<_, bool>(0))? {
            bail!("the probe cannot settle because {blocker}")
        }
    }
    let native_session_id = native_session_id
        .ok_or_else(|| anyhow!("the probe's hooks never named its native conversation"))?;
    let session_started: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM hook_events WHERE session_id=?1 AND event_name='SessionStart'
           AND native_session_id=?2)",
        params![session_id, native_session_id],
        |row| row.get(0),
    )?;
    if !session_started {
        bail!("the probe has no trusted SessionStart hook for its native conversation")
    }
    let profile = writer_profile_revision(&transaction, &project_id, &profile_revision_id)?;
    if !profile.purpose.is_writer() {
        bail!("Reader and reviewer admission has been retired. Choose a writer profile.")
    }
    let manifest_json: String = transaction.query_row(
        "SELECT manifest_json FROM snapshots WHERE id=?1 AND attempt_id=?2 AND complete=1",
        params![snapshot_id, attempt_id],
        |row| row.get(0),
    )?;
    let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(&manifest_json)?;
    let value = single_agent_probe_value(&admission_id, &task_id)?;
    let accepted = [
        hex::encode(Sha256::digest(value.as_bytes())),
        hex::encode(Sha256::digest(format!("{value}\n").as_bytes())),
    ];
    let written = manifest.entries.iter().any(|entry| {
        entry.path == SINGLE_AGENT_PROBE_FILE
            && entry.kind == "file"
            && entry
                .hash
                .as_ref()
                .is_some_and(|hash| accepted.contains(hash))
    });
    if profile.purpose.is_writer() && !written {
        bail!("the probe's captured worktree does not hold its probe value")
    }
    if profile.purpose.is_writer()
        && std::fs::symlink_metadata(
            std::path::Path::new(&repository_path).join(SINGLE_AGENT_PROBE_FILE),
        )
        .is_ok()
    {
        bail!("the probe file also exists in the original repository, so worktree confinement is unproven")
    }
    let native: crate::providers::SingleAgentNativeIdentity = serde_json::from_str(
        identity_json
            .as_deref()
            .ok_or_else(|| anyhow!("the probe session has no recorded native identity"))?,
    )?;
    let key = single_agent_capability_key(
        &SingleAgentProfileIdentity {
            provider: profile.provider,
            policy_hash: &profile.policy_hash,
            adapter_hash: &profile.adapter_hash,
            profile_hash: &profile.profile_hash,
            prepared_scope_hash: &scope,
        },
        &native,
    )?;
    if session_key.as_deref() != Some(key.as_str())
        || native.executable_version != executable_version
    {
        bail!("the probe session's recorded identity is inconsistent with its admission")
    }
    crate::store::require_fresh_qualification(&transaction, &session_id, &key)?;
    let proof = serde_json::json!({
        "admission_id": admission_id,
        "prepared_scope_hash": scope,
        "native_identity": native,
        "probe_task_id": task_id,
        "attempt_id": attempt_id,
        "session_id": session_id,
        "native_session_id": native_session_id,
        "snapshot_id": snapshot_id,
    })
    .to_string();
    let pending =
        writer_recheck_revision(&transaction, &session_id, &proof)?.map(|(_, revision)| revision);
    if pending.is_none() {
        transaction.execute(
            "INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,evidence_reference,gaps_json,checked_at,proof_json)
             VALUES(?1,?2,?3,?4,?9,?5,'supported',?6,'[]',?7,?8)
             ON CONFLICT(provider,executable_version,role,mode,config_hash) DO UPDATE SET status='supported',
               evidence_reference=excluded.evidence_reference,gaps_json='[]',checked_at=excluded.checked_at,
               proof_json=excluded.proof_json",
            params![
                uuid::Uuid::new_v4().to_string(),
                profile.provider.to_string(),
                executable_version,
                profile.purpose.slot(),
                key,
                format!("single_agent_probe:{attempt_id}"),
                now,
                proof,
                crate::provider_compatibility::ExecutionPolicy::for_purpose(profile.provider, profile.purpose).mode.as_str()
            ],
        )?;
    }
    transaction.execute(
        "UPDATE workflow_result_bindings SET state='superseded',state_reason='The probe result became admission evidence',updated_at=?1
         WHERE id=?2 AND state='awaiting_human'",
        params![now, binding_id],
    )?;
    transaction.execute(
        "UPDATE attempts SET status='done',updated_at=?1 WHERE id=?2",
        params![now, attempt_id],
    )?;
    transaction.execute(
        "UPDATE tasks SET lifecycle='done',attention='none',version=version+1,updated_at=?1 WHERE id=?2",
        params![now, task_id],
    )?;
    transaction.execute(
        "UPDATE claims SET state='complete',updated_at=?1 WHERE attempt_id=?2 AND state='running'",
        params![now, attempt_id],
    )?;
    transaction.execute(
        "UPDATE role_credentials SET revoked_at=?1 WHERE revoked_at IS NULL
           AND role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2)",
        params![now, attempt_id],
    )?;
    transaction.execute(
        "UPDATE profile_admissions SET state_reason=?1,updated_at=?2,pending_proof_revision=?4
         WHERE id=?3 AND state='pending'",
        params![
            "The agent check finished. Continue in Project setup",
            now,
            admission_id,
            pending
        ],
    )?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','single_agent.probe.settled','profile_admission',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            admission_id,
            proof,
            now
        ],
    )?;
    transaction.commit()?;
    Ok(true)
}

pub(crate) fn task_guidance(
    db: &Connection,
    attempt: &str,
    config: &mut serde_json::Value,
) -> Result<()> {
    if !config["guidance"].as_array().is_some_and(|g| !g.is_empty()) {
        return Ok(());
    }
    let Some(base) = crate::workspace::reservation::pinned(db, attempt)? else {
        return Ok(());
    };
    let (task,root,identity): (String,String,String) = db.query_row(
        "SELECT t.id,p.repository_path,p.repository_identity FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id WHERE a.id=?1", [attempt], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    let mut paths = Vec::new();
    for item in config["guidance"].as_array().into_iter().flatten() {
        let path = item["path"].as_str().context("Missing selected guide.")?;
        ensure!(
            crate::workspace::reservation::reviewed_guide(db, &task, &base, path)?,
            "The selected guide does not match the reviewed starting commit."
        );
        paths.push(path.to_owned());
    }
    config["guidance"] =
        serde_json::Value::Array(committed_guidance(&root, &identity, &base, &paths)?);
    Ok(())
}

/// An explicit task review may bind different guides from the project default.
pub(crate) fn single_agent_guidance_problem(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<String>> {
    let (repository_path, identity, base_revision, config_json): (String, String, String, String) = connection.query_row(
        "SELECT p.repository_path,p.repository_identity,coalesce(q.reserved_base,q.reviewed_base,p.base_revision),c.config_json
         FROM task_workflow_selections s JOIN tasks t ON t.id=s.task_id JOIN projects p ON p.id=t.project_id
         LEFT JOIN task_workspace_plans q ON q.task_id=t.id AND s.workspace_mode='isolated_worktree'
         JOIN execution_config_revisions c ON c.id=s.execution_config_revision_id
         WHERE s.task_id=?1 AND s.family='single_agent'",
        params![task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let config: serde_json::Value = serde_json::from_str(&config_json)?;
    let approved = config["guidance"].as_array().cloned().unwrap_or_default();
    let paths = approved
        .iter()
        .filter_map(|item| item["path"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    let current = match committed_guidance(&repository_path, &identity, &base_revision, &paths) {
        Ok(current) => current,
        Err(error) => {
            return Ok(Some(format!(
                "Approved guidance cannot be read at the registered commit: {error:#}"
            )))
        }
    };
    for (approved, current) in approved.iter().zip(&current) {
        if approved["sha256"] != current["sha256"]
            && !crate::workspace::reservation::reviewed_guide(
                connection,
                task_id,
                &base_revision,
                approved["path"].as_str().unwrap_or_default(),
            )?
        {
            return Ok(Some(format!(
                "Guidance file {} changed at the registered commit {base_revision} after the execution configuration was approved; review and save the configuration again",
                approved["path"].as_str().unwrap_or_default()
            )));
        }
    }
    Ok(None)
}

/// Recovery may publish only the original, never-started Single agent run;
/// it cannot turn an old workspace or profile into new execution authority.
pub(crate) fn require_single_agent_workspace_recovery(
    connection: &Connection,
    attempt_id: &str,
) -> Result<()> {
    let task_id = require_single_agent_workspace_recovery_state(connection, attempt_id)?;
    if let Some(problem) = single_agent_guidance_problem(connection, &task_id)? {
        bail!("{problem}")
    }
    Ok(())
}

pub(crate) fn require_single_agent_workspace_recovery_state(
    connection: &Connection,
    attempt_id: &str,
) -> Result<String> {
    require_supported_attempt_execution(connection, attempt_id)?;
    let definition =
        crate::workflow_resources::single_agent_definition(run_preset(connection, attempt_id)?)?;
    let (task_id, project_id, config_id, config_hash, profile_id, profile_hash, policy_hash,
         admitted_scope, scope_hash, title, description, criteria, base):
        (String, String, String, String, String, String, String, String, String, String, String, String, String) =
        connection.query_row(
            "SELECT t.id,t.project_id,b.execution_config_revision_id,b.execution_config_hash,
                    rp.profile_revision_id,rp.profile_hash,rp.policy_hash,pa.prepared_scope_hash,
                    b.scope_hash,t.title,t.description,t.acceptance_criteria_json,a.base_revision
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             JOIN task_workflow_selections selection ON selection.task_id=t.id AND selection.family=b.family
               AND selection.selection_hash=b.selection_hash
               AND selection.execution_config_revision_id=b.execution_config_revision_id
             JOIN workflow_run_profiles rp ON rp.attempt_id=a.id AND rp.slot_key='single_agent'
               AND rp.profile_revision_id=selection.profile_revision_id AND rp.session_contract='retained'
             JOIN profile_admissions pa ON pa.id=rp.admission_id
               AND pa.profile_revision_id=rp.profile_revision_id
               AND pa.execution_config_revision_id=b.execution_config_revision_id
             JOIN workspaces w ON w.attempt_id=a.id AND w.base_revision=a.base_revision
               AND w.repository_identity=p.repository_identity
             JOIN claims claim ON claim.attempt_id=a.id AND claim.task_id=t.id
               AND claim.repository_identity=w.repository_identity AND claim.state IN ('reserved','unknown','running')
             WHERE a.id=?1 AND t.lifecycle='in_progress' AND t.archived_at IS NULL
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
               AND a.status IN ('workspace_reserved','needs_recovery') AND a.phase='agent_execution'
               AND a.base_revision=CASE WHEN selection.workspace_mode='main_checkout' OR pa.probe_task_id=t.id
                   THEN p.base_revision ELSE (SELECT reserved_base FROM task_workspace_plans WHERE task_id=t.id) END
               AND a.scope_hash=b.scope_hash
               AND a.configuration_hash=b.execution_config_hash
               AND b.definition_id=?2 AND b.definition_hash=?3 AND b.definition_state='available'
               AND a.workflow_version=b.definition_id AND a.workflow_hash=b.definition_hash
               AND b.evaluator_revision=?4
               AND (pa.state='activated' OR (pa.state='pending' AND pa.probe_task_id=t.id))
               AND a.candidate_hash IS NULL AND a.accepted_snapshot_id IS NULL
               AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM execution_bindings WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM workflow_result_bindings WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=a.id)",
            params![attempt_id, definition.id,
                definition.hash(),
                crate::workflow_resources::SINGLE_AGENT_EVALUATOR_REVISION],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,
                row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?,row.get(10)?,row.get(11)?,row.get(12)?)),
        ).optional()?.context("Single agent workspace recovery requires its current, never-started run and exact admitted profile, configuration and repository claim")?;
    let profile = writer_profile_revision(connection, &project_id, &profile_id)?;
    let current_config_hash = execution_configuration_hash(connection, &project_id, &config_id)?;
    let current_scope = json_hash(&serde_json::json!({
        "title":title,"description":description,
        "acceptance_criteria":serde_json::from_str::<serde_json::Value>(&criteria)?,
        "base_revision":base,
    }))?;
    if profile.profile_hash != profile_hash
        || profile.policy_hash != policy_hash
        || config_hash != current_config_hash
        || scope_hash != current_scope
        || policy_hash
            != crate::provider_compatibility::ExecutionPolicy::for_purpose(
                profile.provider,
                profile.purpose,
            )
            .content_hash()
        || admitted_scope
            != admission_scope_hash(
                connection,
                &project_id,
                &profile_id,
                &profile,
                &config_id,
                &config_hash,
            )?
    {
        bail!("Single agent workspace recovery no longer matches its pinned task, configuration or profile admission")
    }
    Ok(task_id)
}

/// Records a claimed attempt's immutable Single agent run: definition,
/// configuration, profile admission and the human check selection.
#[cfg(test)]
pub(crate) fn bind_single_agent_run(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    task_id: &str,
    attempt_id: &str,
    scope_hash: &str,
    now: &str,
) -> Result<()> {
    if let Some(problem) = single_agent_admission_problem(transaction, bundles, task_id)? {
        bail!("{problem}")
    }
    persist_single_agent_run(transaction, task_id, attempt_id, scope_hash, now)
}

pub(crate) fn persist_single_agent_run(
    transaction: &Transaction<'_>,
    task_id: &str,
    attempt_id: &str,
    scope_hash: &str,
    now: &str,
) -> Result<()> {
    // The scheduler checks admission before the first write in this same transaction.
    let (project_id, definition_id, config_id, profile_id, checks_json, stored_hash): (
        String,
        String,
        String,
        String,
        String,
        String,
    ) = transaction.query_row(
        "SELECT t.project_id,s.definition_id,s.execution_config_revision_id,s.profile_revision_id,
                s.check_ids_json,s.selection_hash
         FROM task_workflow_selections s JOIN tasks t ON t.id=s.task_id WHERE s.task_id=?1",
        params![task_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    let config_hash = execution_configuration_hash(transaction, &project_id, &config_id)?;
    let profile = writer_profile_revision(transaction, &project_id, &profile_id)?;
    let (admission_id, _) = run_admission(transaction, task_id, &profile_id, &config_id)?
        .ok_or_else(|| anyhow!("the selected agent profile is not admitted"))?;
    transaction.execute(
        "INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,
           evaluator_revision,execution_config_revision_id,execution_config_hash,selection_hash,scope_hash,
           parent_attempt_id,source_snapshot_id,created_at)
         VALUES(?1,'single_agent',?2,?3,'available',?4,?5,?6,?7,?8,NULL,NULL,?9)",
        params![
            attempt_id,
            definition_id,
            crate::workflow_resources::single_agent_definition(task_preset(transaction, task_id)?)?.hash(),
            crate::workflow_resources::SINGLE_AGENT_EVALUATOR_REVISION,
            config_id,
            config_hash,
            stored_hash,
            scope_hash,
            now
        ],
    )?;
    transaction.execute(
        "INSERT INTO workflow_run_profiles(attempt_id,slot_key,profile_revision_id,admission_id,policy_hash,
           session_contract,profile_hash,created_at)
         VALUES(?1,?2,?3,?4,?5,?8,?6,?7)",
        params![attempt_id, profile.purpose.slot(), profile_id, admission_id, profile.policy_hash, profile.profile_hash, now, if profile.purpose == crate::domain::ProfilePurpose::RepositoryReviewer { "fresh" } else { "retained" }],
    )?;
    for check_id in serde_json::from_str::<Vec<String>>(&checks_json)? {
        transaction.execute(
            "INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
             VALUES(?1,1,?2,'human',?3)",
            params![attempt_id, check_id, now],
        )?;
    }
    Ok(())
}

/// The task's workflow selection and, for Single agent, the state of its
/// latest run in the words the board and detail views show.
pub(crate) fn task_workflow_projection(
    connection: &Connection,
    task_id: &str,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<Option<crate::domain::TaskWorkflowDto>> {
    use crate::domain::{
        SingleAgentResultDto, SingleAgentRunDto, SingleAgentStage, TaskWorkflowDto,
    };
    let selection: Option<(String, Option<String>, Option<String>, Option<String>, String, i64, String, Option<String>)> = connection
        .query_row(
            "SELECT family,definition_id,execution_config_revision_id,profile_revision_id,check_ids_json,
                    selection_revision,admission_state,admission_reason
             FROM task_workflow_selections WHERE task_id=?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
        )
        .optional()?;
    let Some((
        family,
        definition_id,
        config_id,
        profile_id,
        checks_json,
        revision,
        admission_state,
        admission_reason,
    )) = selection
    else {
        return Ok(None);
    };
    let workspace_mode = task_workspace_mode(connection, task_id)?;
    let selected_profile_revision = if family == "single_agent" {
        let selected: Option<String> = connection.query_row(
            "SELECT json_object('id',r.id,'provider',r.provider,'model',r.model,'effort',r.effort)
             FROM tasks t JOIN agent_profiles p ON p.project_id=t.project_id
             JOIN agent_profile_revisions r ON r.profile_id=p.id
             WHERE t.id=?1 AND r.id=?2",
            params![task_id, profile_id],
            |row| row.get(0),
        ).optional()?;
        selected
            .map(|value| serde_json::from_str(&value))
            .transpose()?
    } else {
        None
    };
    let (checkout_scope, checkout_authorized, checkout_authorization_reason) =
        if workspace_mode == crate::domain::WorkspaceMode::MainCheckout {
            match task_checkout_scope(connection, task_id) {
                Ok(scope) => {
                    let authorized = recorded_checkout_authorization(connection, task_id)?.as_ref()
                        == Some(&scope);
                    let reason = (!authorized).then(|| {
                        "Authorize write access to the displayed checkout with Queue task.".into()
                    });
                    (Some(scope), authorized, reason)
                }
                Err(error) => (None, false, Some(format!("{error:#}"))),
            }
        } else {
            (None, false, None)
        };
    let run_row: Option<(String, Option<String>, String, Option<String>, Option<String>, String, String, Option<String>)> = connection
        .query_row(
            "SELECT a.id,b.definition_id,b.definition_state,b.execution_config_revision_id,a.parent_attempt_id,
                    a.phase,a.status,(SELECT rp.profile_revision_id FROM workflow_run_profiles rp WHERE rp.attempt_id=a.id)
             FROM attempts a JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             WHERE a.task_id=?1 ORDER BY a.created_at DESC,a.rowid DESC LIMIT 1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)),
        )
        .optional()?;
    let probe_admission_id = if family == "single_agent" || run_row.is_some() {
        single_agent_probe_admission(connection, task_id)?
    } else {
        None
    };
    let agent_check = probe_admission_id.is_some();
    let run = match run_row {
        None => None,
        Some((
            attempt_id,
            run_definition,
            definition_state,
            run_config,
            parent,
            phase,
            status,
            run_profile,
        )) => {
            let result = connection
                .query_row(
                    "SELECT r.id,r.state,rr.summary,rr.metadata_json,r.snapshot_id,r.candidate_hash,
                            r.selected_check_revision,r.created_at,r.state_reason
                     FROM workflow_result_bindings r JOIN role_results rr ON rr.id=r.role_result_id
                     WHERE r.attempt_id=?1 ORDER BY r.created_at DESC,r.rowid DESC LIMIT 1",
                    params![attempt_id],
                    |row| {
                        let metadata: String = row.get(3)?;
                        Ok((
                            SingleAgentResultDto {
                                id: row.get(0)?,
                                state: row.get(1)?,
                                summary: row.get(2)?,
                                acceptance_rows: serde_json::from_str::<serde_json::Value>(&metadata)
                                    .ok()
                                    .and_then(|value| serde_json::from_value(value["acceptance_rows"].clone()).ok())
                                    .unwrap_or_default(),
                                snapshot_id: row.get(4)?,
                                candidate_hash: row.get(5)?,
                                selected_check_revision: row.get(6)?,
                                created_at: row.get(7)?,
                            },
                            row.get::<_, Option<String>>(8)?,
                        ))
                    },
                )
                .optional()?;
            let started: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1)",
                params![attempt_id],
                |row| row.get(0),
            )?;
            let held_reason: Option<String> = connection
                .query_row(
                    "SELECT json_extract(detail_json,'$.reason') FROM audit_events
                     WHERE event_code='single_agent.attempt.held' AND entity_id=?1
                     ORDER BY created_at DESC,rowid DESC LIMIT 1",
                    params![attempt_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let result_state = result.as_ref().map(|(dto, _)| dto.state.as_str());
            let repair_wait = if matches!(status.as_str(), "held" | "materialization_pending")
                && connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rework_intents
                    WHERE new_attempt_id=?1 AND state IN ('paused','reserved'))",
                    [&attempt_id],
                    |row| row.get::<_, bool>(0),
                )? {
                crate::scheduler::run_controls::wait_reason(connection, task_id)?
            } else {
                None
            };
            let (stage, stage_reason) = match (status.as_str(), phase.as_str(), result_state) {
                ("done", _, _) if probe_admission_id.is_some() => (
                    SingleAgentStage::ProbeEvidenceRecorded,
                    "The test finished. Continue in Project setup.".to_owned(),
                ),
                ("done", _, _) => (SingleAgentStage::Accepted, "You accepted this result. Integration into the repository is recorded separately.".to_owned()),
                (_, _, Some("changes_requested")) => (SingleAgentStage::ChangesRequested, "You requested changes; a linked new run continues the work.".to_owned()),
                ("held", _, _) if repair_wait.is_some() => (SingleAgentStage::NeedsAction,
                    format!("Changes are paused. Continue to queue the repair. {}", repair_wait.as_deref().unwrap_or_default())),
                ("materialization_pending", _, _) => (SingleAgentStage::WaitingToStart,
                    repair_wait.unwrap_or_else(|| "Waiting to prepare the workspace for requested changes.".into())),
                ("needs_input", _, _) if probe_refused(connection, &attempt_id)? =>
                    (SingleAgentStage::Blocked, PROBE_CHANGED.to_owned()),
                ("needs_input", _, _) if probe_admission_id.is_some()
                    && held_reason.as_deref().is_some_and(|reason| reason.starts_with("The probe did not prove the profile:")) => (
                    SingleAgentStage::Blocked,
                    held_reason.clone().unwrap_or_default(),
                ),
                (_, "review_blocked", _) => (SingleAgentStage::ReviewBlocked, result.as_ref().and_then(|(_,reason)|reason.clone()).unwrap_or_else(||"The independent review is incomplete; acceptance is unavailable.".into())),
                ("needs_input", _, _) => (
                    SingleAgentStage::NeedsAction,
                    held_reason.unwrap_or_else(|| "The run needs your decision.".into()),
                ),
                ("held", "agent_execution", _) if prepared_single_agent_continue_allowed(connection, task_id, &attempt_id)? => (
                    SingleAgentStage::WaitingToStart,
                    "The workspace is prepared. Choose Continue to start the agent.".into(),
                ),
                ("held", "agent_execution", _) if task_access::restart_allowed_in(connection, &attempt_id, false)?.is_some() => (
                    SingleAgentStage::NeedsAction,
                    "The agent is paused. Open Decisions for resume options.".into(),
                ),
                ("held", "result_submitted" | "awaiting_checks", _) if task_pause_control_allowed(connection, &attempt_id, "continue")? => (
                    SingleAgentStage::NeedsAction,
                    "Work is paused. Choose Continue in Decisions to finish checking the result.".into(),
                ),
                ("needs_recovery" | "held" | "restart_parked" | "failed" | "cancelled", _, _) => {
                    (SingleAgentStage::Blocked, format!("The run is {status}; open its recovery details."))
                }
                (_, "agent_execution", _) if !started => (SingleAgentStage::WaitingToStart, "Waiting to start the agent.".into()),
                (_, "agent_execution", _) => (SingleAgentStage::Writing, "The agent is working in its worktree.".into()),
                (_, "result_submitted", _) => (
                    SingleAgentStage::ResultSubmittedWaitingForStop,
                    "The agent submitted its result; waiting for its processes to stop before capturing the worktree.".into(),
                ),
                (_, "awaiting_checks", _) => (SingleAgentStage::AwaitingSelectedChecks, "The selected checks must pass against the captured candidate.".into()),
                (_, "awaiting_review", _) => (SingleAgentStage::AwaitingReview, "Waiting for independent review of this exact frozen candidate.".into()),
                (_, "review_running", _) => (SingleAgentStage::ReviewRunning, "The fresh read-only reviewer is inspecting the frozen candidate. Its processes must stop before a decision.".into()),
                (_, "awaiting_human", _) if probe_admission_id.is_some() => (
                    SingleAgentStage::ResultSubmittedWaitingForStop,
                    "The probe's result was captured; AgentPane is checking it as admission evidence.".into(),
                ),
                (_, "awaiting_human", _) => (SingleAgentStage::AwaitingHuman, "Waiting for you to accept the result or request changes.".into()),
                _ => (SingleAgentStage::Blocked, format!("The run is {status} in {phase}.")),
            };
            let retirement_reason = task_execution_retirement_problem(connection, task_id)?;
            let (stage, stage_reason) = if status != "done" && status != "cancelled" {
                match retirement_reason.as_ref() {
                    Some(reason) => (SingleAgentStage::Blocked, reason.clone()),
                    None => (stage, stage_reason),
                }
            } else {
                (stage, stage_reason)
            };
            let mut available_actions = Vec::new();
            let checks = match result.as_ref() {
                Some((dto, _)) => single_agent_check_projection(connection, &attempt_id, dto)?,
                None => Vec::new(),
            };
            let (guidance_changes, guidance_change_hash) = match result
                .as_ref()
                .and_then(|(dto, _)| dto.snapshot_id.as_deref())
            {
                Some(snapshot_id) => {
                    single_agent_guidance_changes(connection, &attempt_id, snapshot_id)?
                }
                None => (Vec::new(), None),
            };
            let writer: Option<(String, String, i64)> = connection
                .query_row(
                    "SELECT s.id,s.transcript_epoch,s.resume_count FROM execution_bindings eb
                     JOIN sessions s ON s.role_generation_id=eb.role_generation_id
                     WHERE eb.attempt_id=?1 AND eb.actor='single_agent'",
                    params![attempt_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let resume = match writer {
                Some((session_id, transcript_epoch, resume_count)) => {
                    let eligibility = single_agent_resume_target(
                        connection,
                        bundles,
                        &attempt_id,
                        Some(SingleAgentResumeMode::Explicit),
                    )?;
                    if eligibility.is_ok() {
                        available_actions.push("resume_run".to_owned());
                    }
                    Some(crate::domain::SingleAgentResumeDto {
                        session_id,
                        transcript_epoch,
                        resume_count,
                        available: eligibility.is_ok(),
                        reason: eligibility.err(),
                    })
                }
                None => None,
            };
            if ordinary_control_policy(connection, task_id, Some(&attempt_id))?
                .iter()
                .any(|control| control == "cancel")
            {
                available_actions.push("cancel".to_owned());
            }
            let mut rework_unavailable_reason = None;
            if let Some((
                SingleAgentResultDto {
                    id,
                    candidate_hash: Some(candidate_hash),
                    ..
                },
                _,
            )) = result.as_ref()
            {
                let task_version: i64 = connection.query_row(
                    "SELECT version FROM tasks WHERE id=?1",
                    params![task_id],
                    |row| row.get(0),
                )?;
                let decision = SingleAgentDecision {
                    task_id,
                    attempt_id: &attempt_id,
                    expected_version: task_version,
                    result_binding_id: id,
                    candidate_hash,
                };
                if acceptance_basis(connection, &decision).is_ok() {
                    available_actions.push("accept_result".to_owned());
                }
                match rework_basis(connection, &decision) {
                    Ok(_) => available_actions.push("request_rework".to_owned()),
                    Err(error)
                        if error.is::<InactiveReworkAdmission>() && retirement_reason.is_none() =>
                    {
                        rework_unavailable_reason = Some("admission_inactive".to_owned());
                    }
                    Err(_) => {}
                }
                if phase == "awaiting_checks"
                    && matches!(status.as_str(), "running" | "needs_input")
                    && !checks.is_empty()
                {
                    available_actions.push("authorize_check".to_owned());
                }
            }
            let selected_check_ids = {
                let mut statement = connection.prepare(
                    "SELECT check_id FROM workflow_check_selections WHERE attempt_id=?1 ORDER BY check_id",
                )?;
                let rows = statement
                    .query_map(params![attempt_id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            // Only verified integration of this attempt's accepted manifest counts;
            // evidence recorded for an older accepted result must not carry over.
            let accepted_manifest: Option<(String,String)> = connection
                .query_row(
                    "SELECT s.manifest_json,s.id FROM attempts a JOIN snapshots s ON s.id=a.accepted_snapshot_id
                     WHERE a.id=?1 AND a.status='done'",
                    params![attempt_id],
                    |row| Ok((row.get(0)?,row.get(1)?)),
                )
                .optional()?;
            let integration_recorded = match accepted_manifest {
                Some((_, snapshot))
                    if crate::workspace::branch::managed(connection, &attempt_id)? =>
                {
                    crate::delivery::dependencies::recorded(connection, &snapshot)?
                }
                Some((manifest_json, _)) => {
                    let manifest: crate::snapshot::SnapshotManifest =
                        serde_json::from_str(&manifest_json)?;
                    connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM task_dependencies WHERE depends_on_task_id=?1
                           AND integration_commit IS NOT NULL AND verified_at IS NOT NULL
                           AND integration_manifest_hash=?2)",
                        params![task_id, json_hash(&manifest)?],
                        |row| row.get(0),
                    )?
                }
                None => false,
            };
            if retirement_reason.is_some() {
                available_actions.retain(|action| action == "cancel");
            }
            Some(SingleAgentRunDto {
                preset: run_preset(connection, &attempt_id)?,
                review: single_agent_review_projection(connection, &attempt_id)?,
                attempt_id,
                definition_id: run_definition,
                definition_state,
                profile_revision_id: run_profile,
                execution_config_revision_id: run_config,
                parent_attempt_id: parent,
                probe_admission_id,
                stage,
                stage_reason,
                selected_check_ids,
                checks,
                guidance_changes,
                guidance_change_hash,
                resume,
                result: result.map(|(dto, _)| dto),
                available_actions,
                rework_unavailable_reason,
                integration_recorded,
            })
        }
    };
    Ok(Some(TaskWorkflowDto {
        agent_check,
        completed_checkout_checks: Vec::new(),
        allow_parallel: task_allows_parallel(connection, task_id)?,
        preset: task_preset(connection, task_id)?,
        reviewer_profile_revision_id: reviewer_pin(connection, task_id)?.map(|pin| pin.0),
        family: family.parse().map_err(|error: String| anyhow!(error))?,
        workspace_mode,
        checkout_scope,
        checkout_authorized,
        queued_checkout_actor: if checkout_authorized {
            pending_checkout_verification(connection, task_id)?
                .and_then(|(_, detail)| detail["actor"].as_str().map(str::to_owned))
        } else {
            None
        },
        checkout_authorization_reason,
        definition_id,
        execution_config_revision_id: config_id,
        profile_revision_id: profile_id,
        selected_profile_revision,
        check_ids: serde_json::from_str(&checks_json)?,
        selection_revision: revision,
        admission_state,
        admission_reason,
        run,
    }))
}

fn single_agent_check_projection(
    connection: &Connection,
    attempt_id: &str,
    result: &crate::domain::SingleAgentResultDto,
) -> Result<Vec<crate::domain::SingleAgentCheckDto>> {
    if result.state == "accepted" {
        return accepted_single_agent_checks(connection, attempt_id, result);
    }
    use crate::checks::SingleAgentCheckAuthorization;
    let selected = {
        let mut statement = connection.prepare(
            "SELECT s.check_id,c.check_key,c.original_text FROM workflow_check_selections s
             JOIN execution_verification_checks c ON c.id=s.check_id
             WHERE s.attempt_id=?1 AND s.revision=?2 ORDER BY c.check_key",
        )?;
        let rows = statement
            .query_map(params![attempt_id, result.selected_check_revision], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut checks = Vec::new();
    for (check_id, check_key, original_text) in selected {
        let Some(identity) =
            crate::checks::single_agent_check_identity(connection, attempt_id, &check_id)?
        else {
            continue;
        };
        let authorization = match crate::checks::single_agent_check_authorization(
            connection, attempt_id, &check_id, &identity,
        )? {
            SingleAgentCheckAuthorization::Authorized(_)
            | SingleAgentCheckAuthorization::TaskAccess(_) => "authorized",
            SingleAgentCheckAuthorization::Denied => "denied",
            SingleAgentCheckAuthorization::Missing => "missing",
        };
        let latest: Option<(String, String, Option<i64>, String)> = connection
            .query_row(
                "SELECT id,status,exit_code,freshness_state FROM check_runs
                 WHERE attempt_id=?1 AND candidate_hash=?2 AND check_id=?3
                   AND selected_check_revision=?4
                 ORDER BY created_at DESC,rowid DESC LIMIT 1",
                params![
                    attempt_id,
                    identity.candidate_hash,
                    check_id,
                    result.selected_check_revision
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        checks.push(crate::domain::SingleAgentCheckDto {
            check_id,
            check_key,
            original_text,
            command_kind: identity.command_kind,
            executable: identity.executable,
            arguments: serde_json::from_str(identity.arguments.as_deref().unwrap_or("[]"))?,
            shell_command: identity.shell,
            cwd: identity.cwd,
            exact_command_hash: identity.command_hash,
            scope_hash: identity.scope_hash,
            authorization: authorization.to_owned(),
            latest_run_passed: latest.as_ref().map(|(_, status, exit_code, freshness)| {
                status == "finished" && *exit_code == Some(0) && freshness == "current"
            }),
            latest_run_status: latest.as_ref().map(|(_, status, _, _)| status.clone()),
            latest_run_id: latest.map(|(id, _, _, _)| id),
        });
    }
    Ok(checks)
}

pub(crate) fn accepted_single_agent_checks(
    connection: &Connection,
    attempt_id: &str,
    result: &crate::domain::SingleAgentResultDto,
) -> Result<Vec<crate::domain::SingleAgentCheckDto>> {
    let Some(candidate) = result.candidate_hash.as_deref() else {
        return Ok(Vec::new());
    };
    accepted_check_evidence(
        connection,
        attempt_id,
        &result.id,
        candidate,
        result.selected_check_revision,
    )
}

pub(crate) fn accepted_check_evidence(
    connection: &Connection,
    attempt_id: &str,
    binding: &str,
    candidate: &str,
    revision: i64,
) -> Result<Vec<crate::domain::SingleAgentCheckDto>> {
    let acceptance: Option<(String, Option<String>)> = connection
        .query_row(
            "SELECT ac.check_receipts_json,b.execution_config_hash
             FROM workflow_result_acceptances ac
             JOIN workflow_result_bindings r ON r.id=ac.result_binding_id AND r.state='accepted'
             JOIN attempts a ON a.id=r.attempt_id AND a.status='done'
               AND a.candidate_hash=r.candidate_hash AND a.accepted_snapshot_id=r.snapshot_id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             WHERE r.id=?1 AND r.attempt_id=?2 AND r.candidate_hash=?3
               AND r.selected_check_revision=?4 AND ac.decision='accepted'
               AND ac.candidate_hash=r.candidate_hash AND ac.definition_hash=b.definition_hash
               AND ac.profile_binding_hash=r.profile_binding_hash AND ac.criteria_hash=r.criteria_hash",
            params![binding, attempt_id, candidate, revision],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((receipts_json, Some(configuration_hash))) = acceptance else {
        return Ok(Vec::new());
    };
    let Some(receipts) = serde_json::from_str::<serde_json::Value>(&receipts_json)
        .ok()
        .filter(|value| {
            value["execution_config_hash"].as_str() == Some(configuration_hash.as_str())
        })
        .and_then(|value| serde_json::from_value::<Vec<String>>(value["check_runs"].clone()).ok())
    else {
        return Ok(Vec::new());
    };
    let receipts_json = serde_json::to_string(&receipts)?;
    let mut statement = connection.prepare(
        "SELECT c.id,c.check_key,c.original_text,c.command_kind,c.executable,c.arguments_json,
                c.shell_command,c.cwd,c.timeout_seconds
         FROM workflow_check_selections s JOIN workflow_run_bindings b ON b.attempt_id=s.attempt_id
         JOIN execution_verification_checks c ON c.id=s.check_id
           AND c.execution_config_revision_id=b.execution_config_revision_id
         WHERE s.attempt_id=?1 AND s.revision=?2 ORDER BY c.check_key",
    )?;
    let selected = statement
        .query_map(params![attempt_id, revision], |row| {
            Ok((
                crate::domain::SingleAgentCheckDto {
                    check_id: row.get(0)?,
                    check_key: row.get(1)?,
                    original_text: row.get(2)?,
                    command_kind: row.get(3)?,
                    executable: row.get(4)?,
                    arguments: Vec::new(),
                    shell_command: row.get(6)?,
                    cwd: row.get(7)?,
                    exact_command_hash: String::new(),
                    scope_hash: String::new(),
                    authorization: "missing".into(),
                    latest_run_id: None,
                    latest_run_status: Some("unavailable".into()),
                    latest_run_passed: None,
                },
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut checks = Vec::new();
    for (mut check, arguments_json, timeout_seconds) in selected {
        let Ok(arguments) =
            serde_json::from_str::<Vec<String>>(arguments_json.as_deref().unwrap_or("[]"))
        else {
            continue;
        };
        check.arguments = arguments;
        check.exact_command_hash = json_hash(&serde_json::json!({
            "kind":check.command_kind,"executable":check.executable,"arguments":arguments_json,
            "shell":check.shell_command,"cwd":check.cwd,"timeout_seconds":timeout_seconds,
        }))?;
        check.scope_hash = json_hash(&serde_json::json!({
            "family":"single_agent","attempt_id":attempt_id,"candidate_hash":candidate,
            "check_id":check.check_id,"selected_revision":revision,
            "cwd":check.cwd,"execution_config_hash":configuration_hash,
        }))?;
        // Accepted receipts are history; they never restore execution eligibility.
        let mut runs = connection.prepare(
            "SELECT cr.id,cr.status,cr.exit_code,cr.freshness_state FROM check_runs cr
             WHERE cr.id IN (SELECT value FROM json_each(?1)) AND cr.attempt_id=?2
               AND cr.candidate_hash=?3 AND cr.check_id=?4 AND cr.selected_check_revision=?5
               AND cr.inputs_hash IS NOT NULL
               AND (SELECT wa.decision FROM workflow_check_authorizations wa
                    WHERE wa.attempt_id=cr.attempt_id AND wa.check_id=cr.check_id
                      AND wa.selected_revision=cr.selected_check_revision
                      AND wa.exact_command_hash=?6 AND wa.scope_hash=?7 AND wa.created_at<=cr.created_at
                    ORDER BY wa.created_at DESC,wa.rowid DESC LIMIT 1)='authorized'",
        )?;
        let runs = runs
            .query_map(
                params![
                    receipts_json,
                    attempt_id,
                    candidate,
                    check.check_id,
                    revision,
                    check.exact_command_hash,
                    check.scope_hash
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if let [(id, status, exit_code, freshness)] = runs.as_slice() {
            check.latest_run_id = Some(id.clone());
            check.latest_run_status = Some(status.clone());
            check.latest_run_passed =
                Some(status == "finished" && *exit_code == Some(0) && freshness == "current");
        }
        checks.push(check);
    }
    Ok(checks)
}

/// Each project's Single agent setup, independent of TRIP readiness.
fn workflow_execution_projection(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    project_ids: &[String],
) -> Result<Vec<crate::domain::ProjectExecutionDto>> {
    use crate::domain::{
        AgentProfileDto, AgentProfileRevisionDto, ExecutionConfigurationDto, ProfileAdmissionDto,
        ProjectExecutionDto,
    };
    let mut projects = Vec::new();
    for project_id in project_ids {
        let (family, version, preset): (String, i64, String) = connection
            .query_row(
                "SELECT family,version,preset FROM project_workflow_defaults WHERE project_id=?1",
                params![project_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .unwrap_or_else(|| ("trip".into(), 0, "single_agent".into()));
        let configurations = {
            let mut statement = connection.prepare(
                "SELECT id,revision,content_hash,config_json,approved_at FROM execution_config_revisions
                 WHERE project_id=?1 AND (id IN (SELECT id FROM execution_config_revisions
                       WHERE project_id=?1 ORDER BY revision DESC LIMIT 10)
                     OR id IN (SELECT execution_config_revision_id FROM profile_admissions
                       WHERE project_id=?1 AND state='activated'))
                 ORDER BY revision DESC",
            )?;
            let rows = statement
                .query_map(params![project_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let configurations = configurations
            .into_iter()
            .map(|(id, revision, content_hash, config_json, approved_at)| {
                let mut statement = connection.prepare(
                    "SELECT json_object('id',id,'check_key',check_key,'command_kind',command_kind,
                       'executable',executable,'arguments',json(arguments_json),'shell_command',shell_command,
                       'cwd',cwd,'timeout_seconds',timeout_seconds,'acceptance_rows',json(acceptance_rows_json),
                       'relevant_inputs',json(relevant_inputs_json),'original_text',original_text)
                     FROM execution_verification_checks WHERE execution_config_revision_id=?1 ORDER BY check_key",
                )?;
                let checks = statement
                    .query_map(params![id], |row| row.get::<_, String>(0))?
                    .map(|row| Ok(serde_json::from_str(&row?)?))
                    .collect::<Result<Vec<serde_json::Value>>>()?;
                Ok(ExecutionConfigurationDto {
                    id,
                    revision,
                    content_hash,
                    configuration: serde_json::from_str(&config_json)?,
                    checks,
                    approved_at,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let profiles = {
            let mut statement = connection.prepare(
                "SELECT p.id,p.display_name,p.version,r.id,r.revision,r.provider,r.model,r.effort,r.instructions_hash,
                        r.policy_id,r.policy_hash,r.adapter_hash,r.authority,r.session_contract,r.profile_hash,r.created_at,r.purpose
                 FROM agent_profiles p LEFT JOIN agent_profile_revisions r ON r.id=p.current_revision_id
                 WHERE p.project_id=?1 ORDER BY p.display_name,p.id",
            )?;
            let rows = statement
                .query_map(params![project_id], |row| {
                    let revision_id: Option<String> = row.get(3)?;
                    let current_revision = match revision_id {
                        Some(id) => {
                            let provider: String = row.get(5)?;
                            Some(AgentProfileRevisionDto {
                                purpose: row.get::<_, String>(16)?.parse().map_err(
                                    |error: String| {
                                        rusqlite::Error::FromSqlConversionFailure(
                                            16,
                                            rusqlite::types::Type::Text,
                                            error.into(),
                                        )
                                    },
                                )?,
                                id,
                                revision: row.get(4)?,
                                provider: provider.parse().map_err(|error: String| {
                                    rusqlite::Error::FromSqlConversionFailure(
                                        5,
                                        rusqlite::types::Type::Text,
                                        error.into(),
                                    )
                                })?,
                                model: row.get(6)?,
                                effort: row.get(7)?,
                                instructions_hash: row.get(8)?,
                                policy_id: row.get(9)?,
                                policy_hash: row.get(10)?,
                                adapter_hash: row.get(11)?,
                                authority: row.get(12)?,
                                session_contract: row.get(13)?,
                                profile_hash: row.get(14)?,
                                created_at: row.get(15)?,
                            })
                        }
                        None => None,
                    };
                    Ok(AgentProfileDto {
                        id: row.get(0)?,
                        display_name: row.get(1)?,
                        version: row.get(2)?,
                        current_revision,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut admissions = {
            let mut statement = connection.prepare(
                "SELECT id,profile_revision_id,execution_config_revision_id,state,state_reason,activated_at,updated_at,
                        probe_task_id,prepared_scope_hash,first_use_id
                 FROM profile_admissions WHERE project_id=?1 AND (state='activated'
                   OR id IN (SELECT id FROM profile_admissions WHERE project_id=?1
                       ORDER BY updated_at DESC,state='activated' DESC,rowid DESC LIMIT 50))
                 ORDER BY updated_at DESC,state='activated' DESC,rowid DESC",
            )?;
            let rows = statement
                .query_map(params![project_id], |row| {
                    Ok(ProfileAdmissionDto {
                        pending_writer_check: None,
                        first_use_id: row.get(9)?,
                        id: row.get(0)?,
                        profile_revision_id: row.get(1)?,
                        execution_config_revision_id: row.get(2)?,
                        state: row.get(3)?,
                        state_reason: row.get(4)?,
                        probe_task_id: row.get(7)?,
                        prepared_scope_hash: row.get(8)?,
                        probe_binding: None,
                        probe_available: false,
                        probe_unavailable_reason: None,
                        activated_at: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for admission in &mut admissions {
            let inputs = single_agent_probe_inputs(connection, bundles, project_id, &admission.id);
            if admission.state == "pending" {
                if let Some(task_id) = &admission.probe_task_id {
                    admission.probe_binding = probe_binding(connection, task_id, &admission.id)?;
                    let lifecycle: String = connection.query_row(
                        "SELECT lifecycle FROM tasks WHERE id=?1",
                        params![task_id],
                        |row| row.get(0),
                    )?;
                    let run = task_workflow_projection(connection, task_id, bundles)?
                        .and_then(|selection| selection.run);
                    let settled = run.as_ref().filter(|run| {
                        run.stage == crate::domain::SingleAgentStage::ProbeEvidenceRecorded
                    });
                    if let (Ok(inputs), Some(run)) = (&inputs, settled) {
                        match pending_writer_recheck(
                            connection,
                            bundles,
                            &admission.id,
                            &admission.prepared_scope_hash,
                            &inputs.profile,
                        ) {
                            Ok(Some(recheck))
                                if recheck.check.probe_task_id == *task_id
                                    && recheck.check.attempt_id == run.attempt_id =>
                            {
                                admission.pending_writer_check = Some(recheck.check);
                            }
                            Err(error) if error.is::<rusqlite::Error>() => return Err(error),
                            _ => {}
                        }
                    }
                    admission.state_reason = Some(if lifecycle == "cancelled" {
                        "The last check was cancelled. Start another in Project setup."
                    } else if settled.is_some() {
                        "The agent check finished. Continue in Project setup."
                    } else if run.as_ref().is_some_and(|run| run.stage == crate::domain::SingleAgentStage::Blocked) {
                        "Open Project setup → History and choose View agent check. Cancel the failed check before retrying."
                    } else if run.as_ref().is_some_and(|run| run.stage == crate::domain::SingleAgentStage::NeedsAction) {
                        "The agent needs your input. Open Project setup → History and choose View agent check."
                    } else if lifecycle == "ready" {
                        "The agent check is queued. AgentPane needs the result before this agent can start."
                    } else {
                        "The agent check is still open. Review or cancel it in Project setup → History."
                    }.into());
                }
            }
            if let Err(blocker) = inputs {
                admission.probe_unavailable_reason = Some(format!("{blocker:#}"));
            } else {
                admission.probe_available = true;
            }
        }
        let ready_writers = project_setup::ready_writers(connection, project_id, bundles)?;
        projects.push(ProjectExecutionDto {
            trip_ready: crate::trip::project_team_ready(connection, project_id, bundles)?,
            single_agent_ready: !ready_writers.is_empty(),
            ready_writers,
            default_preset: preset.parse().map_err(|error: String| anyhow!(error))?,
            project_id: project_id.clone(),
            default_family: family.parse().map_err(|error: String| anyhow!(error))?,
            default_version: version,
            configurations,
            profiles,
            admissions,
        });
    }
    Ok(projects)
}

/// Human operations of the multi-workflow feature. Each has its own receipt;
/// replaying an operation returns its first outcome and changed input under
/// the same operation ID is refused.
pub fn execute_workflow_command(
    store: &Store,
    command: &crate::domain::WorkflowCommand,
) -> Result<OperationResult> {
    execute_workflow_command_with_app(store, command, None)
}

pub(crate) fn execute_workflow_command_with_app(
    store: &Store,
    command: &crate::domain::WorkflowCommand,
    app: Option<&crate::operations::Application>,
) -> Result<OperationResult> {
    let deferred = workflow_admission(command);
    execute_workflow_once(store, command, app, deferred).or_else(|error| {
        if !deferred {
            return Err(error);
        }
        contended_receipt(
            store,
            command.operation_id(),
            WORKFLOW_COMMAND_RECEIPT,
            command,
            error,
        )
    })
}

fn workflow_admission(command: &crate::domain::WorkflowCommand) -> bool {
    use crate::domain::WorkflowCommand;
    matches!(
        command,
        WorkflowCommand::CreateTask { .. }
            | WorkflowCommand::ConvertIdea { .. }
            | WorkflowCommand::AcceptResult { .. }
            | WorkflowCommand::RequestRework { .. }
            | WorkflowCommand::AuthorizeCheck { .. }
    )
}

fn execute_workflow_once(
    store: &Store,
    command: &crate::domain::WorkflowCommand,
    app: Option<&crate::operations::Application>,
    deferred: bool,
) -> Result<OperationResult> {
    use crate::domain::WorkflowCommand;
    let operation_id = command.operation_id();
    if operation_id.trim().is_empty() || operation_id.len() > 128 {
        bail!("operation_id is required")
    }
    if matches!(
        command,
        WorkflowCommand::SaveIdeas { .. }
            | WorkflowCommand::DeleteIdea { .. }
            | WorkflowCommand::ConvertIdea { .. }
    ) {
        ideas::validate_request(command)?;
    }
    let request_hash = json_hash(command)?;
    if let Some(result) = store.operation_receipt(
        operation_id,
        "human_control",
        WORKFLOW_COMMAND_RECEIPT,
        &request_hash,
    )? {
        return Ok(serde_json::from_value(result)?);
    }
    if matches!(
        command,
        WorkflowCommand::ActivateProfileAdmission { .. }
            | WorkflowCommand::ActivateFirstUse { .. }
            | WorkflowCommand::ProbeProfileAdmission { .. }
            | WorkflowCommand::AcceptResult { .. }
            | WorkflowCommand::RequestRework { .. }
            | WorkflowCommand::AuthorizeCheck { .. }
    ) {
        store.require_execution_unheld("Single agent decisions")?;
    }
    let local_writer = match command {
        WorkflowCommand::ActivateFirstUse {
            project_id,
            admission_id,
            ..
        } => Some(
            app.context("Local first use requires the running service")?
                .prepare_local_writer(project_id, admission_id)?,
        ),
        _ => None,
    };
    let prepared = match command {
        WorkflowCommand::SaveExecutionConfiguration {
            project_id,
            configuration,
            ..
        } => Some(prepare_execution_configuration(
            store,
            project_id,
            configuration,
        )?),
        _ => None,
    };
    if let WorkflowCommand::AcceptResult { attempt_id, .. } = command {
        crate::delivery::round::live(store, attempt_id)?;
    } else if let WorkflowCommand::RequestRework { attempt_id, .. } = command {
        if let Some(result) = rework_parent_receipt(
            store,
            attempt_id,
            operation_id,
            WORKFLOW_COMMAND_RECEIPT,
            &request_hash,
        )? {
            return Ok(result);
        }
    }
    let (prepared_lesson, checked_checkout) = match command {
        WorkflowCommand::AcceptResult {
            attempt_id,
            result_binding_id,
            ..
        } => (
            prepare_accepted_lesson(store, attempt_id, LessonDecision::Single(result_binding_id))?,
            crate::workspace::check_reviewed_checkout(store, attempt_id)?,
        ),
        _ => (None, None),
    };
    let mut admission;
    let mut connection;
    let transaction = if deferred {
        admission = store.admission_connection()?;
        admission.transaction()?
    } else {
        connection = store.lock()?;
        connection.transaction_with_behavior(TransactionBehavior::Immediate)?
    };
    if let Some(result) = Store::operation_receipt_in(
        &transaction,
        operation_id,
        "human_control",
        WORKFLOW_COMMAND_RECEIPT,
        &request_hash,
    )? {
        return Ok(serde_json::from_value(result)?);
    }
    let now = Utc::now().to_rfc3339();
    let result = match command {
        WorkflowCommand::VerifyMainCheckout {
            task_id,
            expected_version,
            role,
            writer_admission_id,
            publish_functional,
            ..
        } => {
            require_task_state(
                &transaction,
                task_id,
                *expected_version,
                &["ready", "in_progress"],
            )?;
            let authorization = task_checkout_scope(&transaction, task_id)?;
            if authorization.workspace_mode != crate::domain::WorkspaceMode::MainCheckout {
                bail!("Project verification requires an explicit Main checkout selection")
            }
            if recorded_checkout_authorization(&transaction, task_id)?.as_ref()
                != Some(&authorization)
            {
                bail!("Authorize this Main checkout with Queue task before verifying its native permissions")
            }
            let actor = match task_family(&transaction, task_id)? {
                crate::domain::WorkflowFamily::SingleAgent if role.is_none() => {
                    "single_agent".to_owned()
                }
                crate::domain::WorkflowFamily::SingleAgent => {
                    bail!("Single agent verification has no TRIP role")
                }
                crate::domain::WorkflowFamily::Trip if *publish_functional && role.is_none() => {
                    bail!("Automatic recording requires one explicitly selected TRIP role.")
                }
                crate::domain::WorkflowFamily::Trip => role
                    .unwrap_or(crate::domain::RoleKind::Implementer)
                    .to_string(),
            };
            let actor_settings: String = if actor == "single_agent" {
                transaction.query_row("SELECT json_object('provider',r.provider,'model',r.model,'effort',r.effort,'profile_revision_id',r.id)
                    FROM task_workflow_selections s JOIN agent_profile_revisions r ON r.id=s.profile_revision_id WHERE s.task_id=?1",params![task_id], |row|row.get(0))?
            } else {
                transaction.query_row("SELECT json_set(config_json,'$.settings_revision',revision) FROM role_settings WHERE task_id=?1 AND role=?2 ORDER BY revision DESC LIMIT 1",params![task_id,actor], |row|row.get(0))?
            };
            let pending: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM controls WHERE kind='main_checkout_verify' AND state IN ('native_requested','native_running','native_stopping','awaiting_native_evidence','recovery_required')
                 AND json_extract(payload_json,'$.task_id')=?1)", params![task_id], |row| row.get(0),
            )?;
            if pending || pending_checkout_verification(&transaction, task_id)?.is_some() {
                bail!("This checkout already has a verification in progress; reconcile or cancel that exact verification before starting another")
            }
            let mut detail = serde_json::json!({"task_id":task_id,"actor":actor,"authorization":authorization,
                "actor_settings":serde_json::from_str::<serde_json::Value>(&actor_settings)?,
                "phase":"first","deadline_at":(Utc::now()+chrono::Duration::seconds(300)).to_rfc3339(),
                "max_turns":if actor=="final_verifier" {1} else {2},"nonce":uuid::Uuid::new_v4().simple().to_string(),"probe_id":uuid::Uuid::new_v4().simple().to_string()});
            if writer_admission_id.is_some() && (actor != "single_agent" || !*publish_functional) {
                bail!("A writer admission applies only to a local Single agent folder check.")
            }
            if actor != "single_agent" {
                detail["qualification_contract"] = "functional-v2".into();
            } else if *publish_functional {
                detail["local_writer_check"] = true.into();
                detail["max_turns"] = 0.into();
                detail["writer_admission"] = crate::store::direct_writer::admission(
                    &transaction,
                    &store.compatibility_bundles,
                    task_id,
                )?;
                if writer_admission_id
                    .as_deref()
                    .is_none_or(|id| id.is_empty() || detail["writer_admission"]["id"] != id)
                {
                    bail!("The approved writer changed. Review Single agent access again.")
                }
            } else if crate::store::direct_writer::admission(
                &transaction,
                &store.compatibility_bundles,
                task_id,
            )
            .is_ok()
            {
                bail!("This writer uses a local folder check. Choose Check original folder access.")
            }
            if *publish_functional {
                detail["publish_functional"] = true.into();
            }
            let mut queued = result(
                operation_id,
                "task",
                task_id.to_owned(),
                Some(*expected_version),
                "main_verification_requested",
            );
            queued.detail = detail;
            let existing: Option<String>=transaction.query_row("SELECT a.id FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
                WHERE a.task_id=?1 AND a.status IN ('running','held','needs_input') AND w.state='ready'
                ORDER BY a.created_at DESC LIMIT 1",params![task_id], |row|row.get(0)).optional()?;
            if let Some(attempt) = existing {
                let attention: String = transaction.query_row(
                    "SELECT attention FROM tasks WHERE id=?1",
                    params![task_id],
                    |row| row.get(0),
                )?;
                if attention == "resume_failed" {
                    if *publish_functional {
                        bail!("Review the failed session separately before checking this role")
                    }
                    let status: String = transaction.query_row(
                        "SELECT status FROM attempts WHERE id=?1",
                        params![attempt],
                        |row| row.get(0),
                    )?;
                    if !matches!(status.as_str(), "needs_input" | "running") {
                        bail!("The rejected Manager attempt is not waiting for a recovery decision")
                    }
                    queued.detail["resume_rejection"] = main_verification_resume_rejection(
                        &transaction,
                        task_id,
                        &attempt,
                        &actor,
                        &queued.detail["actor_settings"],
                        None,
                    )?;
                    queued.detail["admitted_under_hold"] = true.into();
                    queued.detail["task_version"] = (*expected_version).into();
                    queued.detail["attempt_id"] = attempt.clone().into();
                }
                if actor == "single_agent" {
                    let retained: bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1 AND role='single_agent')",params![attempt], |row|row.get(0))?;
                    if retained {
                        bail!("This run already owns a retained writer. Finish its recorded Main evidence, or cancel and verify fresh authorized lineage when native inputs changed")
                    }
                    if *publish_functional && attention != "none" {
                        bail!("This run is on hold. Review its status and cancel it before starting a new task.")
                    }
                }
                let active: bool=transaction.query_row("SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                    WHERE g.attempt_id=?1 AND (s.status NOT IN ('exited','launch_failed') OR (s.status='exited' AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)!=1)))
                    OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1 AND status IN ('launch_reserved','running','recovery_required'))",params![attempt], |row|row.get(0))?;
                if active {
                    bail!("Stop the exact current owners before verifying another Main role")
                }
                transaction.execute("INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                    VALUES(?1,?2,'main_checkout_verify','native_requested',?3,?4,?5,?5,?1)",params![operation_id,attempt,expected_version,queued.detail.to_string(),now])?;
            } else {
                // This receipt approves one unchanged queued task. Start the
                // short verification window only inside its claim transaction.
                require_task_state(&transaction, task_id, *expected_version, &["ready"])?;
                queued.detail["queued_task_version"] = (*expected_version).into();
                queued
                    .detail
                    .as_object_mut()
                    .context("missing checkout verification details")?
                    .remove("deadline_at");
            }
            queued
        }
        WorkflowCommand::SaveExecutionConfiguration {
            project_id,
            expected_revision,
            configuration,
            ..
        } => {
            let prepared = prepared
                .as_ref()
                .ok_or_else(|| anyhow!("execution configuration was not prepared"))?;
            let (latest, base_revision): (i64, String) = transaction.query_row(
                "SELECT COALESCE((SELECT MAX(revision) FROM execution_config_revisions WHERE project_id=p.id),0),
                        p.base_revision
                 FROM projects p WHERE p.id=?1",
                params![project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if latest != *expected_revision {
                bail!("The execution configuration changed since you opened it; reload and review it again")
            }
            if base_revision != prepared.base_revision {
                bail!("The project's registered commit changed while the guidance files were read; save again")
            }
            let config = serde_json::json!({
                "schema": 1,
                "base_revision": prepared.base_revision,
                "guidance": prepared.guidance,
                "testing_coverage": configuration.testing_coverage.trim(),
                "documentation_policy": configuration.documentation_policy.trim(),
            });
            let content_hash = json_hash(&serde_json::json!({
                "configuration": config,
                "checks": configuration.checks,
            }))?;
            let id = uuid::Uuid::new_v4().to_string();
            let revision = latest + 1;
            transaction.execute(
                "INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?6)",
                params![id, project_id, revision, config.to_string(), content_hash, now],
            )?;
            for check in &configuration.checks {
                transaction.execute(
                    "INSERT INTO execution_verification_checks(id,execution_config_revision_id,check_key,command_kind,
                       executable,arguments_json,shell_command,cwd,timeout_seconds,acceptance_rows_json,
                       relevant_inputs_json,invalidation_json,original_text)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'[]',?12)",
                    params![
                        uuid::Uuid::new_v4().to_string(),
                        id,
                        check.check_key,
                        check.command_kind,
                        check.executable,
                        serde_json::to_string(&check.arguments)?,
                        check.shell_command,
                        contained_relative_path(&check.cwd, true)?,
                        check.timeout_seconds,
                        serde_json::to_string(&check.acceptance_rows)?,
                        serde_json::to_string(&check.relevant_inputs)?,
                        check.original_text.trim()
                    ],
                )?;
            }
            let mut saved = result(
                operation_id,
                "execution_configuration",
                id,
                Some(revision),
                "saved",
            );
            saved.detail = serde_json::json!({"content_hash": content_hash});
            saved
        }
        WorkflowCommand::SaveAgentProfile {
            project_id,
            profile_id,
            expected_version,
            profile,
            ..
        } => {
            let project_known: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND internal_purpose IS NULL)",
                params![project_id],
                |row| row.get(0),
            )?;
            if !project_known {
                bail!("unknown project {project_id}")
            }
            let display_name = profile.display_name.trim();
            if display_name.is_empty() || display_name.chars().count() > 120 {
                bail!("A profile name of at most 120 characters is required")
            }
            let values = profile_revision_values(profile)?;
            match profile_id {
                None => {
                    if expected_version.is_some() {
                        bail!("A new agent profile has no expected version")
                    }
                    let id = uuid::Uuid::new_v4().to_string();
                    transaction.execute(
                        "INSERT INTO agent_profiles(id,project_id,display_name,current_revision_id,version,created_at,updated_at)
                         VALUES(?1,?2,?3,NULL,1,?4,?4)",
                        params![id, project_id, display_name, now],
                    )?;
                    let revision_id = insert_profile_revision(&transaction, &id, 1, &values, &now)?;
                    transaction.execute(
                        "UPDATE agent_profiles SET current_revision_id=?1 WHERE id=?2",
                        params![revision_id, id],
                    )?;
                    let mut created = result(operation_id, "agent_profile", id, Some(1), "created");
                    created.detail = serde_json::json!({"profile_revision_id": revision_id});
                    created
                }
                Some(id) => {
                    let expected = expected_version.ok_or_else(|| {
                        anyhow!("Editing an agent profile requires its expected version")
                    })?;
                    let (current_revision_id, current_hash, current_number): (String, String, i64) =
                        transaction
                            .query_row(
                                "SELECT r.id,r.profile_hash,r.revision FROM agent_profiles p
                             JOIN agent_profile_revisions r ON r.id=p.current_revision_id
                             WHERE p.id=?1 AND p.project_id=?2 AND p.version=?3",
                                params![id, project_id, expected],
                                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                            )
                            .optional()?
                            .ok_or_else(|| {
                                anyhow!("The agent profile changed since you opened it; reload it")
                            })?;
                    let (revision_id, state) = if current_hash == values.profile_hash {
                        (current_revision_id, "renamed")
                    } else {
                        (
                            insert_profile_revision(
                                &transaction,
                                id,
                                current_number + 1,
                                &values,
                                &now,
                            )?,
                            "revised",
                        )
                    };
                    transaction.execute(
                        "UPDATE agent_profiles SET display_name=?1,current_revision_id=?2,version=version+1,updated_at=?3
                         WHERE id=?4 AND version=?5",
                        params![display_name, revision_id, now, id, expected],
                    )?;
                    let mut saved = result(
                        operation_id,
                        "agent_profile",
                        id.clone(),
                        Some(expected + 1),
                        state,
                    );
                    saved.detail = serde_json::json!({"profile_revision_id": revision_id});
                    saved
                }
            }
        }
        WorkflowCommand::PrepareProfileAdmission {
            project_id,
            profile_revision_id,
            execution_config_revision_id,
            replace_admission_id,
            ..
        } => {
            let profile = writer_profile_revision(&transaction, project_id, profile_revision_id)?;
            if !profile.purpose.is_writer() {
                bail!("Reader and reviewer admission has been retired. Choose a writer profile.")
            }
            let config_hash = execution_configuration_hash(
                &transaction,
                project_id,
                execution_config_revision_id,
            )?;
            let scope = admission_scope_hash(
                &transaction,
                project_id,
                profile_revision_id,
                &profile,
                execution_config_revision_id,
                &config_hash,
            )?;
            if let Some(active) = replace_admission_id {
                let current: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM profile_admissions
                     WHERE id=?1 AND project_id=?2 AND profile_revision_id=?3
                       AND execution_config_revision_id=?4 AND state='activated')",
                    params![
                        active,
                        project_id,
                        profile_revision_id,
                        execution_config_revision_id
                    ],
                    |row| row.get(0),
                )?;
                if !current {
                    bail!("The agent changed. Refresh the task before checking access again.")
                }
            }
            let existing: Option<(String, String, Option<String>)> = transaction
                .query_row(
                    "SELECT id,state,state_reason FROM profile_admissions
                     WHERE profile_revision_id=?1 AND execution_config_revision_id=?2
                       AND prepared_scope_hash=?3
                       AND (state='pending' OR (state='activated' AND ?4 IS NULL))
                     ORDER BY state='activated' DESC, created_at DESC LIMIT 1",
                    params![
                        profile_revision_id,
                        execution_config_revision_id,
                        scope,
                        replace_admission_id
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let (id, state, reason) = match existing {
                Some(existing) => existing,
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    let reason = admission_pending_reason(
                        &store.compatibility_bundles,
                        profile.provider,
                        profile.purpose,
                    );
                    transaction.execute(
                        "INSERT INTO profile_admissions(id,project_id,profile_revision_id,execution_config_revision_id,
                           policy_hash,adapter_hash,session_contract,prepared_scope_hash,state,state_reason,created_at,updated_at)
                         VALUES(?1,?2,?3,?4,?5,?6,?10,?7,'pending',?8,?9,?9)",
                        params![
                            id,
                            project_id,
                            profile_revision_id,
                            execution_config_revision_id,
                            profile.policy_hash,
                            profile.adapter_hash,
                            scope,
                            reason,
                            now,
                            if profile.purpose == crate::domain::ProfilePurpose::RepositoryReviewer { "fresh" } else { "retained" }
                        ],
                    )?;
                    (id, "pending".to_owned(), Some(reason))
                }
            };
            let mut prepared = result(operation_id, "profile_admission", id, None, &state);
            prepared.detail = serde_json::json!({"reason": reason});
            prepared
        }
        WorkflowCommand::ProbeProfileAdmission {
            expectation,
            project_id,
            admission_id,
            ..
        } => start_single_agent_probe(
            &transaction,
            &store.compatibility_bundles,
            operation_id,
            project_id,
            admission_id,
            expectation.as_ref(),
            &now,
        )?,
        WorkflowCommand::ActivateFirstUse {
            project_id,
            admission_id,
            ..
        }
        | WorkflowCommand::ActivateProfileAdmission {
            project_id,
            admission_id,
            ..
        } => {
            let (profile_revision_id, config_id, stored_scope, state): (String, String, String, String) =
                transaction
                    .query_row(
                        "SELECT profile_revision_id,execution_config_revision_id,prepared_scope_hash,state
                         FROM profile_admissions WHERE id=?1 AND project_id=?2",
                        params![admission_id, project_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .optional()?
                    .ok_or_else(|| anyhow!("unknown profile admission {admission_id}"))?;
            if state != "pending" {
                bail!("Only a pending admission can be activated; this one is {state}")
            }
            let profile = writer_profile_revision(&transaction, project_id, &profile_revision_id)?;
            let config_hash = execution_configuration_hash(&transaction, project_id, &config_id)?;
            let scope = admission_scope_hash(
                &transaction,
                project_id,
                &profile_revision_id,
                &profile,
                &config_id,
                &config_hash,
            )?;
            if scope != stored_scope {
                bail!("Project or agent settings changed. Check the connection again in Project setup.")
            }
            let mut activated = result(
                operation_id,
                "profile_admission",
                admission_id.clone(),
                None,
                "activated",
            );
            let (capability_key, proof_hash, first_use_id) = if let Some(native) = local_writer {
                let key = single_agent_capability_key(
                    &SingleAgentProfileIdentity {
                        provider: profile.provider,
                        policy_hash: &profile.policy_hash,
                        adapter_hash: &profile.adapter_hash,
                        profile_hash: &profile.profile_hash,
                        prepared_scope_hash: &scope,
                    },
                    &native,
                )?;
                let id = crate::trip::first_use::record(
                    &transaction,
                    &crate::trip::first_use::Scope {
                        project: project_id,
                        task: None,
                        setup: None,
                        configuration: None,
                        execution: Some(&config_id),
                        configuration_hash: &config_hash,
                        profile: &profile.profile_hash,
                        adapter: &profile.adapter_hash,
                        revision: None,
                    },
                    "single_agent",
                    &key,
                    &serde_json::to_value(&native)?,
                    &now,
                )?;
                (key, None, Some(id))
            } else {
                let WorkflowCommand::ActivateProfileAdmission {
                    probe_task_id,
                    attempt_id,
                    ..
                } = command
                else {
                    bail!("Local first use requires a prepared writer.")
                };
                let (key, proof, detail) = validated_profile_capability(
                    &transaction,
                    &store.compatibility_bundles,
                    admission_id,
                    &stored_scope,
                    &profile,
                    probe_task_id,
                    attempt_id,
                )?;
                activated.detail = detail;
                (key, Some(json_hash(&proof)?), None)
            };
            transaction.execute(
                "UPDATE profile_admissions SET state='invalidated',state_reason='Replaced by a newer activation',updated_at=?1
                 WHERE profile_revision_id=?2 AND execution_config_revision_id=?3 AND state='activated'",
                params![now, profile_revision_id, config_id],
            )?;
            let changed = transaction.execute(
                "UPDATE profile_admissions SET state='activated',state_reason=NULL,capability_key=?1,proof_hash=?2,
                   activated_at=?3,updated_at=?3,first_use_id=?5,pending_proof_revision=NULL WHERE id=?4 AND state='pending'
                   AND (?5 IS NULL OR (probe_task_id IS NULL AND EXISTS(
                     SELECT 1 FROM agent_profiles p WHERE p.project_id=profile_admissions.project_id
                       AND p.current_revision_id=profile_admissions.profile_revision_id)))",
                params![capability_key, proof_hash, now, admission_id, first_use_id],
            )?;
            if changed != 1 {
                bail!("profile admission changed during activation")
            }
            if let Some(id) = first_use_id {
                activated_writer_identity(
                    &transaction,
                    &store.compatibility_bundles,
                    admission_id,
                )?
                .context("The installation changed during the local writer check")?;
                activated.detail = serde_json::json!({"authority":"first_use","first_use_id":id,
                    "capability_key":capability_key,"fresh_call_count":0});
            }
            activated
        }
        WorkflowCommand::SetProjectWorkflowDefault {
            project_id,
            expected_version,
            family,
            preset,
            ..
        } => {
            let current: i64 = transaction.query_row(
                "SELECT COALESCE((SELECT version FROM project_workflow_defaults WHERE project_id=p.id),0)
                 FROM projects p WHERE p.id=?1 AND p.internal_purpose IS NULL",
                params![project_id],
                |row| row.get(0),
            ).optional()?.ok_or_else(|| anyhow!("unknown project {project_id}"))?;
            if current != *expected_version {
                bail!("The project's default workflow changed since you opened it; reload it")
            }
            let definition = match family {
                crate::domain::WorkflowFamily::Trip => {
                    if !preset.is_legacy() {
                        bail!("TRIP has no Single agent preset")
                    }
                    None
                }
                crate::domain::WorkflowFamily::SingleAgent => {
                    Some(ensure_preset_definition(&transaction, *preset, &now)?.0)
                }
            };
            transaction.execute(
                "INSERT INTO project_workflow_defaults(project_id,family,definition_id,version,updated_at,preset)
                 VALUES(?1,?2,?3,1,?4,?5)
                 ON CONFLICT(project_id) DO UPDATE SET family=excluded.family,
                   definition_id=excluded.definition_id,version=project_workflow_defaults.version+1,
                   updated_at=excluded.updated_at,preset=excluded.preset",
                params![project_id, family.as_str(), definition, now, preset.as_str()],
            )?;
            result(
                operation_id,
                "project_workflow_default",
                project_id.clone(),
                Some(current + 1),
                family.as_str(),
            )
        }
        WorkflowCommand::SetTaskWorkflow {
            task_id,
            expected_version,
            selection,
            ..
        } => {
            let (project, family): (String, Option<String>) = transaction.query_row(
                "SELECT t.project_id,s.family FROM tasks t
                 LEFT JOIN task_workflow_selections s ON s.task_id=t.id WHERE t.id=?1",
                [task_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if family.as_deref() != Some(selection.family.as_str()) {
                project_setup::require_selection(
                    &transaction,
                    &project,
                    Some(selection),
                    &store.compatibility_bundles,
                )?;
                if selection.family == crate::domain::WorkflowFamily::Trip
                    && selection.trip_team.is_none()
                {
                    let team = project_setup::active_team(&transaction, &project)?;
                    apply_trip_team(&transaction, task_id, &team, &now)?;
                }
            }
            let state =
                set_task_workflow(&transaction, task_id, *expected_version, selection, &now)?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                state,
            )
        }
        WorkflowCommand::AcceptResult {
            task_id,
            attempt_id,
            expected_version,
            result_binding_id,
            candidate_hash,
            guidance_change_hash,
            ..
        } => {
            if let Some(checked) = &checked_checkout {
                checked.recheck(&transaction, attempt_id)?;
            }
            let decision = SingleAgentDecision {
                task_id,
                attempt_id,
                expected_version: *expected_version,
                result_binding_id,
                candidate_hash,
            };
            accept_single_agent_result(
                &transaction,
                operation_id,
                &request_hash,
                &decision,
                guidance_change_hash.as_deref(),
                &now,
            )?;
            record_accepted_lesson(
                &transaction,
                prepared_lesson,
                LessonDecision::Single(result_binding_id),
            )?;
            result(
                operation_id,
                "task",
                task_id.clone(),
                Some(expected_version + 1),
                "accepted",
            )
        }
        WorkflowCommand::RequestRework {
            task_id,
            attempt_id,
            expected_version,
            result_binding_id,
            candidate_hash,
            feedback,
            ..
        } => {
            let decision = SingleAgentDecision {
                task_id,
                attempt_id,
                expected_version: *expected_version,
                result_binding_id,
                candidate_hash,
            };
            let child = stage_single_agent_rework(
                store,
                &transaction,
                operation_id,
                &request_hash,
                &decision,
                feedback,
                false,
                &now,
            )?;
            let mut staged = result(
                operation_id,
                "attempt",
                child.clone().unwrap_or_else(|| attempt_id.clone()),
                Some(if child.is_some() {
                    expected_version + 1
                } else {
                    *expected_version
                }),
                if child.is_some() {
                    "rework_created"
                } else {
                    "knowledge_hold"
                },
            );
            staged.detail =
                serde_json::json!({"parent_attempt_id": attempt_id, "child_attempt_id": child});
            staged
        }
        WorkflowCommand::SaveIdeas { ideas, .. } => {
            ideas::save(&transaction, operation_id, ideas, &now)?
        }
        WorkflowCommand::DeleteIdea {
            idea_id,
            expected_version,
            ..
        } => ideas::delete(&transaction, operation_id, idea_id, *expected_version, &now)?,
        WorkflowCommand::ConvertIdea {
            idea_id,
            expected_version,
            starting_branch,
            ..
        } => ideas::convert(
            &transaction,
            &store.compatibility_bundles,
            operation_id,
            idea_id,
            *expected_version,
            starting_branch.as_deref(),
            &now,
        )?,
        WorkflowCommand::CreateTask {
            starting_branch,
            project_id,
            title,
            description,
            acceptance_criteria,
            priority,
            selection,
            ..
        } => create_task_draft(
            &transaction,
            &store.compatibility_bundles,
            operation_id,
            TaskDraft {
                project_id,
                starting_branch: starting_branch.as_deref(),
                title,
                description,
                acceptance_criteria: acceptance_criteria.as_deref(),
                priority: *priority,
                selection: selection.as_ref(),
            },
            &now,
        )?,
        WorkflowCommand::ResumeRun { .. } => {
            bail!("Resuming a writer launches its process, so only the running service can do it")
        }
        WorkflowCommand::AuthorizeCheck {
            task_id,
            attempt_id,
            check_id,
            exact_command_hash,
            scope_hash,
            decision,
            lifetime,
            ..
        } => authorize_single_agent_check(
            &transaction,
            SingleAgentCheckDecision {
                operation_id,
                task_id,
                attempt_id,
                check_id,
                exact_command_hash,
                scope_hash,
                decision: *decision,
                lifetime: *lifetime,
            },
            &now,
        )?,
    };
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,new_version,detail_json,created_at)
         VALUES(?1,?2,'human','workflow.command.applied',?3,?4,?5,?6,?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            result.entity_kind,
            result.entity_id,
            result.version,
            serde_json::to_string(&result)?,
            now
        ],
    )?;
    transaction.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES(?1,'human_control',?2,?3,?4,?5)",
        params![
            operation_id,
            WORKFLOW_COMMAND_RECEIPT,
            request_hash,
            serde_json::to_string(&result)?,
            now
        ],
    )?;
    transaction.commit()?;
    Ok(result)
}

struct TaskDraft<'a> {
    project_id: &'a str,
    starting_branch: Option<&'a str>,
    title: &'a str,
    description: &'a str,
    acceptance_criteria: Option<&'a [String]>,
    priority: i64,
    selection: Option<&'a crate::domain::TaskWorkflowSelectionInput>,
}

fn create_task_draft(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    operation_id: &str,
    draft: TaskDraft<'_>,
    now: &str,
) -> Result<OperationResult> {
    use crate::domain::WorkflowFamily;

    let (settings, default_family): (String, String) = tx
        .query_row(
            "SELECT p.settings_json,COALESCE(d.family,'trip') FROM projects p
             LEFT JOIN project_workflow_defaults d ON d.project_id=p.id
             WHERE p.id=?1 AND p.internal_purpose IS NULL",
            [draft.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("unknown project {}", draft.project_id))?;
    let family = match draft.selection {
        Some(selection) => selection.family,
        None => default_family
            .parse()
            .map_err(|error: String| anyhow!(error))?,
    };
    if draft.selection.is_none() && family == WorkflowFamily::SingleAgent {
        bail!("This project creates Single agent tasks by default; choose the execution configuration and agent profile for the new task")
    }
    let criteria = match draft.acceptance_criteria {
        Some(criteria) => criteria,
        None if family == WorkflowFamily::SingleAgent => &[],
        None => bail!("Supply the acceptance criteria for this TRIP task."),
    };
    project_setup::require_selection(tx, draft.project_id, draft.selection, bundles)?;
    // An explicit team owns every role. Avoid installing default revisions first.
    let defaults: serde_json::Value = serde_json::from_str(&settings)?;
    let role_defaults = (family == WorkflowFamily::Trip
        && draft
            .selection
            .and_then(|choice| choice.trip_team.as_ref())
            .is_none())
    .then_some(&defaults);
    let choice =
        crate::workspace::branch::draft_choice(tx, draft.project_id, draft.starting_branch);
    let id = insert_task_rows(
        tx,
        draft.project_id,
        draft.title,
        draft.description,
        criteria,
        draft.priority,
        &serde_json::Value::Null,
        role_defaults,
        false,
        now,
    )?;
    let version = if let Some(selection) = draft.selection {
        set_task_workflow(tx, &id, 1, selection, now)?;
        2
    } else {
        project_setup::pin_default_trip(tx, &id, now)?;
        1
    };
    crate::workspace::branch::bind(tx, &id, draft.starting_branch, choice)?;
    let mut created = result(operation_id, "task", id, Some(version), "created");
    created.detail = serde_json::json!({"family": family});
    if let Some(branch) = draft.starting_branch {
        created.detail["starting_branch"] = branch.into();
    }
    Ok(created)
}

fn validate_selection_checks(db: &Connection, config: &str, checks: &[String]) -> Result<()> {
    if checks.len() > MAX_EXECUTION_CHECKS {
        bail!("At most {MAX_EXECUTION_CHECKS} checks can be selected")
    }
    let mut unique = HashSet::new();
    for check_id in checks {
        let known: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM execution_verification_checks
             WHERE id=?1 AND execution_config_revision_id=?2)",
            params![check_id, config],
            |row| row.get(0),
        )?;
        if !known || !unique.insert(check_id.as_str()) {
            bail!(
                "check {check_id} is not a distinct check of the selected execution configuration"
            )
        }
    }
    Ok(())
}

fn apply_trip_team(
    transaction: &Transaction<'_>,
    task_id: &str,
    team: &crate::domain::TripTeamInput,
    now: &str,
) -> Result<()> {
    let mut overrides = serde_json::to_value(&team.roles)?;
    if let Some(preset) = &team.preset {
        project_setup::validate_preset(preset)?;
        // Display provenance only. Role launch reads role_settings.
        overrides["_preset"] = serde_json::to_value(preset)?;
    }
    if team.roles.len() != 6 {
        bail!("Choose all six roles for this TRIP team")
    }
    for (role, config) in &team.roles {
        let kind = role
            .parse::<crate::domain::RoleKind>()
            .map_err(|error: String| anyhow!(error))?;
        if kind.to_string() != *role
            || config.model.trim().is_empty()
            || config.effort.trim().is_empty()
        {
            bail!("Choose a model and effort for {}", kind.label())
        }
        let previous: Option<(i64, String)> = transaction
            .query_row(
                "SELECT revision,config_json FROM role_settings WHERE task_id=?1 AND role=?2 ORDER BY revision DESC LIMIT 1",
                params![task_id, role],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let revision = if let Some((revision, raw)) = previous {
            if serde_json::from_str::<crate::domain::RoleOverride>(&raw)? == *config {
                continue;
            }
            revision + 1
        } else {
            1
        };
        transaction.execute(
            "INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
            params![uuid::Uuid::new_v4().to_string(), task_id, role, revision, serde_json::to_string(config)?, now],
        )?;
    }
    transaction.execute(
        "UPDATE tasks SET role_overrides_json=?1 WHERE id=?2",
        params![serde_json::to_string(&overrides)?, task_id],
    )?;
    Ok(())
}

pub(crate) fn set_task_workflow(
    transaction: &Transaction<'_>,
    task_id: &str,
    expected_version: i64,
    selection: &crate::domain::TaskWorkflowSelectionInput,
    now: &str,
) -> Result<&'static str> {
    require_task_editable(transaction, task_id, expected_version)?;
    let (project_id, was_ready, previous_revision): (String, bool, i64) = transaction.query_row(
        "SELECT t.project_id,t.lifecycle='ready',
                COALESCE((SELECT selection_revision FROM task_workflow_selections WHERE task_id=t.id),0)
         FROM tasks t WHERE t.id=?1",
        params![task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if selection.allow_parallel && !selection.workspace_mode.is_isolated_worktree() {
        bail!("Parallel tasks require a separate workspace")
    }
    let revision = previous_revision + 1;
    match selection.family {
        crate::domain::WorkflowFamily::Trip => {
            if selection.execution_config_revision_id.is_some()
                || selection.profile_revision_id.is_some()
                || !selection.check_ids.is_empty()
                || !selection.preset.is_legacy()
                || selection.reviewer_profile_revision_id.is_some()
            {
                bail!("TRIP uses its own role settings; it takes no Single agent configuration, profile or checks")
            }
            if let Some(team) = &selection.trip_team {
                apply_trip_team(transaction, task_id, team, now)?;
            }
            let hash = project_setup::trip_selection_hash(
                selection.workspace_mode,
                selection.allow_parallel,
            )?;
            transaction.execute(
                "INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,
                   profile_revision_id,check_ids_json,selection_revision,selection_hash,admission_state,created_at,updated_at,workspace_mode,allow_parallel)
                 VALUES(?1,'trip',NULL,NULL,NULL,'[]',?2,?3,'draft',?4,?4,?5,?6)
                 ON CONFLICT(task_id) DO UPDATE SET family='trip',definition_id=NULL,execution_config_revision_id=NULL,
                   profile_revision_id=NULL,check_ids_json='[]',selection_revision=excluded.selection_revision,
                   selection_hash=excluded.selection_hash,admission_state='draft',admitted_task_version=NULL,
                   admission_reason=NULL,updated_at=excluded.updated_at,workspace_mode=excluded.workspace_mode,allow_parallel=excluded.allow_parallel",
                params![task_id, revision, hash, now, selection.workspace_mode.as_str(), selection.allow_parallel],
            )?;
        }
        crate::domain::WorkflowFamily::SingleAgent => {
            if selection.trip_team.is_some() {
                bail!("Single agent takes a writer profile, not a TRIP team")
            }
            let definition = ensure_preset_definition(transaction, selection.preset, now)?;
            let config_id = selection
                .execution_config_revision_id
                .as_deref()
                .ok_or_else(|| anyhow!("Choose an execution configuration for the Single agent"))?;
            let profile_id = selection
                .profile_revision_id
                .as_deref()
                .ok_or_else(|| anyhow!("Choose an agent profile for the Single agent"))?;
            let config_hash = execution_configuration_hash(transaction, &project_id, config_id)?;
            let profile = writer_profile_revision(transaction, &project_id, profile_id)?;
            validate_preset_profiles(
                transaction,
                &project_id,
                selection.preset,
                &profile,
                selection.reviewer_profile_revision_id.as_deref(),
                config_id,
                &selection.check_ids,
                selection.workspace_mode,
                false,
                false,
            )?;
            let reviewer = selection
                .reviewer_profile_revision_id
                .as_ref()
                .map(|id| {
                    writer_profile_revision(transaction, &project_id, id)
                        .map(|profile| (id.clone(), profile.profile_hash))
                })
                .transpose()?;
            fill_single_finish_line(transaction, task_id)?;
            let hash = selection_hash(
                &definition,
                (config_id, &config_hash),
                (profile_id, &profile.profile_hash),
                &selection.check_ids,
                selection.workspace_mode,
                selection.allow_parallel,
                reviewer.as_ref(),
            )?;
            transaction.execute(
                "INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,
                   profile_revision_id,check_ids_json,selection_revision,selection_hash,admission_state,created_at,updated_at,workspace_mode,allow_parallel)
                 VALUES(?1,'single_agent',?2,?3,?4,?5,?6,?7,'draft',?8,?8,?9,?10)
                 ON CONFLICT(task_id) DO UPDATE SET family='single_agent',definition_id=excluded.definition_id,
                   execution_config_revision_id=excluded.execution_config_revision_id,
                   profile_revision_id=excluded.profile_revision_id,check_ids_json=excluded.check_ids_json,
                   selection_revision=excluded.selection_revision,selection_hash=excluded.selection_hash,
                   admission_state='draft',admitted_task_version=NULL,admission_reason=NULL,
                   updated_at=excluded.updated_at,workspace_mode=excluded.workspace_mode,allow_parallel=excluded.allow_parallel",
                params![
                    task_id,
                    definition.0,
                    config_id,
                    profile_id,
                    serde_json::to_string(&selection.check_ids)?,
                    revision,
                    hash,
                    now,
                    selection.workspace_mode.as_str(),
                    selection.allow_parallel
                ],
            )?;
        }
    }
    transaction.execute("UPDATE task_workflow_selections SET preset=?1,reviewer_profile_revision_id=?2 WHERE task_id=?3",
        params![selection.preset.as_str(),selection.reviewer_profile_revision_id,task_id])?;
    if selection.workspace_mode == crate::domain::WorkspaceMode::MainCheckout {
        transaction.execute(
            "DELETE FROM task_workspace_plans WHERE task_id=?1 AND reserved_base IS NULL",
            [task_id],
        )?;
    } else {
        crate::workspace::reservation::invalidate_default(transaction, task_id)?;
    }
    let changed = transaction.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1,
           attention=CASE WHEN lifecycle='ready' THEN 'none' ELSE attention END,
           ready_at=CASE WHEN lifecycle='ready' THEN NULL ELSE ready_at END,
           lifecycle=CASE WHEN lifecycle='ready' THEN 'backlog' ELSE lifecycle END
         WHERE id=?2 AND version=?3",
        params![now, task_id, expected_version],
    )?;
    if changed != 1 {
        bail!("task version is stale")
    }
    Ok(if was_ready {
        "selection_changed_make_ready_again"
    } else {
        "selected"
    })
}

struct SingleAgentDecision<'a> {
    task_id: &'a str,
    attempt_id: &'a str,
    expected_version: i64,
    result_binding_id: &'a str,
    candidate_hash: &'a str,
}

struct DecidableResult {
    snapshot_id: String,
    criteria_hash: String,
    profile_binding_hash: String,
    definition_hash: String,
    execution_config_hash: Option<String>,
    selected_check_revision: i64,
    result_state: String,
}

/// The exact current result a human decision binds: the task version, the
/// task's latest Single agent attempt, its one current result binding and the
/// frozen candidate. Any drift refuses the decision.
fn decidable_single_agent_result(
    connection: &Connection,
    decision: &SingleAgentDecision<'_>,
    allowed_states: &[&str],
) -> Result<DecidableResult> {
    require_supported_attempt_execution(connection, decision.attempt_id)?;
    let row: Option<(String, String, String, String, String, Option<String>, i64, String, String)> = connection
        .query_row(
            "SELECT r.snapshot_id,r.criteria_hash,r.profile_binding_hash,b.definition_hash,
                    a.candidate_hash,b.execution_config_hash,r.selected_check_revision,r.state,t.lifecycle
             FROM tasks t JOIN attempts a ON a.task_id=t.id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
               AND b.definition_state='available'
             JOIN workflow_result_bindings r ON r.attempt_id=a.id
             JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=a.id AND s.complete=1
               AND s.manifest_hash=r.candidate_hash
             WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND r.id=?4 AND r.candidate_hash=?5
               AND t.archived_at IS NULL AND (a.status IN ('running','held','needs_input')
                 OR (a.status='done' AND t.lifecycle='done' AND r.state='accepted'
                   AND a.accepted_snapshot_id=r.snapshot_id AND a.human_acceptance_at IS NOT NULL))
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
            params![
                decision.task_id,
                decision.attempt_id,
                decision.expected_version,
                decision.result_binding_id,
                decision.candidate_hash
            ],
            |row| {
                Ok((
                    row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?,
                    row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        snapshot_id,
        criteria_hash,
        profile_binding_hash,
        definition_hash,
        attempt_candidate,
        execution_config_hash,
        selected_check_revision,
        result_state,
        lifecycle,
    )) = row
    else {
        bail!("The task, its current Single agent attempt, result or candidate changed; reload before deciding")
    };
    if single_agent_probe_admission(connection, decision.task_id)?.is_some() {
        bail!("A profile probe's result is admission evidence; AgentPane settles it and a person activates the admission instead")
    }
    if attempt_candidate != decision.candidate_hash {
        bail!("The attempt's frozen candidate differs from the result being decided")
    }
    if !allowed_states.contains(&result_state.as_str()) {
        bail!("This result is {result_state}, so that decision is not available")
    }
    if !matches!(lifecycle.as_str(), "awaiting_review" | "in_progress")
        && !(lifecycle == "done" && result_state == "accepted")
    {
        bail!("task state {lifecycle} does not allow a result decision")
    }
    Ok(DecidableResult {
        snapshot_id,
        criteria_hash,
        profile_binding_hash,
        definition_hash,
        execution_config_hash,
        selected_check_revision,
        result_state,
    })
}

/// Every selected check's latest run against the exact candidate must have
/// passed, be current, and have started under a human authorization of the
/// check's current command and scope. Returns the run identities bound.
pub(crate) fn selected_check_receipts(
    connection: &Connection,
    attempt_id: &str,
    candidate_hash: &str,
    revision: i64,
) -> Result<Vec<String>> {
    let selected = {
        let mut statement = connection.prepare(
            "SELECT check_id FROM workflow_check_selections WHERE attempt_id=?1 AND revision=?2 ORDER BY check_id",
        )?;
        let rows = statement
            .query_map(params![attempt_id, revision], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut receipts = Vec::new();
    for check_id in selected {
        let identity = crate::checks::single_agent_check_identity(connection, attempt_id, &check_id)?
            .filter(|identity| {
                identity.candidate_hash == candidate_hash && identity.selected_revision == revision
            })
            .ok_or_else(|| anyhow!("selected check {check_id} no longer matches this run's candidate and configuration"))?;
        let run: Option<String> = connection
            .query_row(
                "SELECT cr.id FROM check_runs cr
                 WHERE cr.id=(SELECT latest.id FROM check_runs latest WHERE latest.attempt_id=?1
                     AND latest.candidate_hash=?2 AND latest.check_id=?3
                   ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
                   AND cr.selected_check_revision=?4 AND cr.status='finished' AND cr.exit_code=0
                   AND cr.freshness_state='current' AND cr.inputs_hash IS NOT NULL
                   AND (SELECT wa.decision FROM workflow_check_authorizations wa
                        WHERE wa.attempt_id=cr.attempt_id AND wa.check_id=cr.check_id
                          AND wa.selected_revision=cr.selected_check_revision
                          AND wa.exact_command_hash=?5 AND wa.scope_hash=?6 AND wa.created_at<=cr.created_at
                        ORDER BY wa.created_at DESC,wa.rowid DESC LIMIT 1)='authorized'",
                params![
                    attempt_id,
                    candidate_hash,
                    check_id,
                    revision,
                    identity.command_hash,
                    identity.scope_hash
                ],
                |row| row.get(0),
            )
            .optional()?;
        receipts.push(run.ok_or_else(|| {
            anyhow!("selected check {check_id} has no current authorized passing run against this exact candidate")
        })?);
    }
    Ok(receipts)
}

/// Approved guidance files the frozen candidate changes, against the
/// identities the run's configuration approved at its base. A person
/// accepting the result repeats the returned hash; nothing is restored.
pub(crate) fn single_agent_guidance_changes(
    connection: &Connection,
    attempt_id: &str,
    snapshot_id: &str,
) -> Result<(
    Vec<crate::domain::SingleAgentGuidanceChangeDto>,
    Option<String>,
)> {
    let (config_json, base_revision, manifest_json, candidate_hash): (
        Option<String>,
        String,
        String,
        String,
    ) = connection.query_row(
        "SELECT c.config_json,a.base_revision,s.manifest_json,s.manifest_hash
             FROM attempts a JOIN workflow_run_bindings b ON b.attempt_id=a.id
             LEFT JOIN execution_config_revisions c ON c.id=b.execution_config_revision_id
             JOIN snapshots s ON s.id=?2 AND s.attempt_id=a.id
             WHERE a.id=?1",
        params![attempt_id, snapshot_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let Some(config_json) = config_json else {
        return Ok((Vec::new(), None));
    };
    let mut config: serde_json::Value = serde_json::from_str(&config_json)?;
    task_guidance(connection, attempt_id, &mut config)?;
    let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(&manifest_json)?;
    let mut changes = Vec::new();
    for approved in config["guidance"].as_array().into_iter().flatten() {
        let (Some(path), Some(approved_sha256)) =
            (approved["path"].as_str(), approved["sha256"].as_str())
        else {
            bail!("the run's execution configuration has a malformed guidance identity")
        };
        if manifest.baseline_snapshot_id.is_some()
            && !manifest
                .task_changed_paths
                .iter()
                .any(|changed| changed == path)
        {
            continue;
        }
        let candidate_sha256 = manifest
            .entries
            .iter()
            .find(|entry| entry.path == path && !entry.deleted && entry.kind == "file")
            .and_then(|entry| entry.hash.clone());
        if candidate_sha256.as_deref() != Some(approved_sha256) {
            changes.push(crate::domain::SingleAgentGuidanceChangeDto {
                path: path.to_owned(),
                base_revision: base_revision.clone(),
                approved_sha256: approved_sha256.to_owned(),
                candidate_sha256,
            });
        }
    }
    if changes.is_empty() {
        return Ok((changes, None));
    }
    let hash = json_hash(&serde_json::json!({
        "attempt_id": attempt_id,
        "snapshot_id": snapshot_id,
        "candidate_hash": candidate_hash,
        "changes": changes,
    }))?;
    Ok((changes, Some(hash)))
}

/// Moves a Single agent result from its selected checks to the person once
/// every selected check has a current authorized pass. Returns false when the
/// result is no longer awaiting checks.
pub(crate) fn complete_single_agent_checks(store: &Store, attempt_id: &str) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    require_supported_attempt_execution(&connection, attempt_id)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<(String, String, String, i64)> = transaction
        .query_row(
            "SELECT r.id,a.task_id,a.candidate_hash,r.selected_check_revision
             FROM attempts a JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.state='awaiting_checks'
               AND r.candidate_hash=a.candidate_hash
             WHERE a.id=?1 AND a.phase='awaiting_checks' AND a.status='running'",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((binding_id, task_id, candidate_hash, revision)) = current else {
        return Ok(false);
    };
    for (blocker, sql) in SINGLE_AGENT_QUIESCENCE_FENCES {
        if transaction.query_row(sql, params![attempt_id], |row| row.get::<_, bool>(0))? {
            bail!("the selected checks cannot complete because {blocker}")
        }
    }
    let receipts = selected_check_receipts(&transaction, attempt_id, &candidate_hash, revision)?;
    let next = "awaiting_human";
    transaction.execute(
        "UPDATE workflow_result_bindings SET state=?4,state_reason=?1,updated_at=?2
         WHERE id=?3 AND state='awaiting_checks'",
        params![
            "Every selected check passed against this candidate; waiting for you to accept the result or request changes",
            now,
            binding_id,
            next
        ],
    )?;
    transaction.execute(
        "UPDATE attempts SET phase=?3,updated_at=?1 WHERE id=?2 AND phase='awaiting_checks'",
        params![now, attempt_id, next],
    )?;
    if transaction.execute(
        "UPDATE tasks SET lifecycle='awaiting_review',attention='none',version=version+1,updated_at=?1
         WHERE id=?2 AND lifecycle='in_progress'",
        params![now, task_id],
    )? != 1
    {
        bail!("the task changed before its checked Single agent result could await review")
    }
    crate::scheduler::run_controls::settle_places(&transaction)?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','single_agent.checks.passed','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt_id,
            serde_json::json!({"result_binding_id": binding_id, "check_runs": receipts}).to_string(),
            now
        ],
    )?;
    transaction.commit()?;
    Ok(true)
}

/// Ownership that keeps a Single agent attempt from being decided. `?1` is the
/// attempt. Exit alone is not enough: the supervisor must have recorded that
/// the session's whole process group stopped.
const SINGLE_AGENT_QUIESCENCE_FENCES: &[(&str, &str)] = &[
    ("the agent is still live",
     "SELECT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1
        AND status NOT IN ('exited','launch_failed','replaced','revoked'))"),
    ("an agent session has not exited with proven process-group quiescence",
     "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
        WHERE g.attempt_id=?1 AND NOT (s.status='launch_failed'
          OR (s.status='exited' AND COALESCE(CASE WHEN json_valid(s.exit_json)
            THEN json_extract(s.exit_json,'$.process_group_quiescent') END,0)=1)))"),
    ("a check is running or needs recovery",
     "SELECT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1
        AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))"),
    ("a capture is in progress",
     "SELECT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=?1
        AND state IN ('reserved','capturing','recovery_required'))"),
    ("a recovery is open",
     "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')"),
];

/// The recorded quiescence a human decision binds, refusing while any fence
/// above holds.
pub(crate) fn single_agent_quiescence(
    connection: &Connection,
    attempt_id: &str,
) -> Result<serde_json::Value> {
    for (blocker, sql) in SINGLE_AGENT_QUIESCENCE_FENCES {
        let blocked: bool = connection.query_row(sql, params![attempt_id], |row| row.get(0))?;
        if blocked {
            bail!("No decision can be recorded yet because {blocker}")
        }
    }
    let mut statement = connection.prepare(
        "SELECT s.id,s.transcript_epoch,s.status,s.process_identity_json FROM sessions s
         JOIN role_generations g ON g.id=s.role_generation_id WHERE g.attempt_id=?1 ORDER BY s.created_at,s.id",
    )?;
    let sessions = statement
        .query_map(params![attempt_id], |row| {
            Ok(serde_json::json!({
                "session_id": row.get::<_, String>(0)?,
                "transcript_epoch": row.get::<_, String>(1)?,
                "status": row.get::<_, String>(2)?,
                "process_identity": row.get::<_, Option<String>>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        serde_json::json!({"source":"supervisor_recorded_process_group_quiescence","sessions":sessions}),
    )
}

enum LessonDecision<'a> {
    Single(&'a str),
    Trip,
}

#[derive(PartialEq, Eq)]
struct LessonEvidence {
    binding: LessonBinding,
    workspace_id: String,
    repository_identity: String,
    base_revision: String,
    policy: String,
}

struct PreparedLesson {
    evidence: LessonEvidence,
    file: Option<LessonFile>,
}

fn prepare_accepted_lesson(
    store: &Store,
    attempt: &str,
    decision: LessonDecision<'_>,
) -> Result<Option<PreparedLesson>> {
    let evidence = {
        let db = store.lock()?;
        acceptance_lesson_evidence(&db, attempt, decision, false)?
    };
    let Some(evidence) = evidence else {
        return Ok(None);
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let file = match crate::snapshot::comparison::prepare_lesson_file(
        store,
        &evidence.binding.target,
        deadline,
    ) {
        Ok(None) => return Ok(None),
        Ok(Some(file)) => Some(file),
        // A missed admission pins the source for deferred verification only.
        Err(_) => None,
    };
    Ok(Some(PreparedLesson { evidence, file }))
}

fn record_accepted_lesson(
    tx: &Transaction<'_>,
    prepared: Option<PreparedLesson>,
    decision: LessonDecision<'_>,
) -> Result<()> {
    let Some(prepared) = prepared else {
        return Ok(());
    };
    let binding = &prepared.evidence.binding;
    let attempt = &binding.target.source.attempt_id;
    if acceptance_lesson_evidence(tx, attempt, decision, true)?.as_ref() != Some(&prepared.evidence)
    {
        return Ok(());
    }
    tx.execute_batch("SAVEPOINT bind_lesson")?;
    let inserted = crate::ledger::bind_lesson(tx, binding, prepared.file.as_ref());
    if inserted.is_err() {
        tx.execute_batch("ROLLBACK TO bind_lesson")?;
    }
    tx.execute_batch("RELEASE bind_lesson")?;
    inserted.context("bind accepted lesson evidence")?;
    Ok(())
}

fn acceptance_lesson_evidence(
    db: &Connection,
    attempt: &str,
    decision: LessonDecision<'_>,
    accepted: bool,
) -> Result<Option<LessonEvidence>> {
    let (origin, single_binding) = match decision {
        LessonDecision::Single(id) => (
            "SELECT b.role_result_id,b.id,NULL,b.snapshot_id,b.candidate_hash,NULL
             FROM workflow_result_bindings b JOIN lesson_proposals p ON p.result_id=b.role_result_id
             JOIN role_results r ON r.id=b.role_result_id AND r.session_id=b.session_id
               AND r.role_generation_id=b.role_generation_id AND r.outcome='result_ready'
             WHERE b.attempt_id=?1 AND b.id=?2 AND b.transcript_epoch=p.transcript_epoch
               AND b.selected_check_revision=p.selected_revision
               AND b.state=CASE WHEN ?3 THEN 'accepted' ELSE 'awaiting_human' END",
            Some(id),
        ),
        // A repeated publication can reuse the candidate snapshot. The latest
        // freeze itself must strictly predate the request, even for equal bytes.
        LessonDecision::Trip => (
            "SELECT r.id,q.id,f.id,a.accepted_snapshot_id,a.candidate_hash,f.updated_at
             FROM attempts a JOIN review_requests q ON q.rowid=(
               SELECT rowid FROM review_requests WHERE attempt_id=a.id AND review_kind='code'
               ORDER BY rowid DESC LIMIT 1)
             JOIN role_generations g ON g.id=q.role_generation_id AND g.attempt_id=a.id
               AND g.role='code_reviewer' AND g.config_revision=q.settings_revision
             JOIN role_settings rs ON rs.task_id=a.task_id AND rs.role=g.role
               AND rs.effective_generation_id=g.id
             JOIN role_results r ON r.role_generation_id=g.id AND r.session_id=q.session_id
               AND r.consumed_at=q.updated_at AND r.outcome='approved'
               AND json_extract(r.metadata_json,'$.review_request_id')=q.id
               AND json_extract(r.metadata_json,'$.review_kind')='code'
               AND json_extract(r.metadata_json,'$.candidate_hash')=q.candidate_hash
             JOIN lesson_proposals p ON p.result_id=r.id AND p.selected_revision=a.selected_checks_revision
             JOIN trip_selected_checks sc ON sc.attempt_id=a.id AND sc.revision=p.selected_revision
               AND sc.required=1 AND sc.check_id=p.check_id
             JOIN freeze_intents f ON f.rowid=(
               SELECT rowid FROM freeze_intents WHERE attempt_id=a.id AND kind='candidate'
                 AND state='complete' ORDER BY rowid DESC LIMIT 1)
             JOIN snapshots candidate ON candidate.id=f.result_snapshot_id AND candidate.attempt_id=a.id
               AND candidate.complete=1 AND candidate.kind='candidate' AND candidate.manifest_hash=a.candidate_hash
             JOIN freeze_intents accepted ON accepted.rowid=(
               SELECT rowid FROM freeze_intents WHERE attempt_id=a.id AND kind='accepted'
                 AND state='complete' ORDER BY rowid DESC LIMIT 1)
               AND accepted.rowid>f.rowid AND accepted.result_snapshot_id=a.accepted_snapshot_id
             WHERE a.id=?1 AND q.candidate_hash=a.candidate_hash
               AND q.delivery_state='finished' AND q.verdict='approved'
               AND rtrim(replace(f.updated_at,'+00:00',''),'Z') < rtrim(replace(q.created_at,'+00:00',''),'Z')
               AND rtrim(replace(q.updated_at,'+00:00',''),'Z') <= rtrim(replace(accepted.created_at,'+00:00',''),'Z')
               AND NOT EXISTS(SELECT 1 FROM freeze_intents other WHERE other.attempt_id=a.id
                 AND other.kind='candidate' AND other.state='complete' AND other.id!=f.id
                 AND rtrim(replace(other.updated_at,'+00:00',''),'Z') >= rtrim(replace(f.updated_at,'+00:00',''),'Z'))",
            None,
        ),
    };
    let sql = format!(
        "WITH origin(result_id,binding_id,freeze_id,snapshot_id,candidate_hash,published_at) AS ({origin})
         SELECT o.result_id,o.binding_id,o.freeze_id,o.snapshot_id,o.candidate_hash,c.id,
                w.id,w.repository_identity,w.base_revision,w.policy_json
         FROM origin o JOIN lesson_proposals p ON p.result_id=o.result_id
         JOIN role_results r ON r.id=o.result_id
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=r.role_generation_id
           AND s.transcript_epoch=p.transcript_epoch
         JOIN attempts a ON a.id=?1 AND a.candidate_hash=o.candidate_hash
         JOIN snapshots snap ON snap.id=o.snapshot_id AND snap.attempt_id=a.id
           AND snap.manifest_hash=o.candidate_hash AND snap.complete=1
         JOIN workspaces w ON w.id=snap.workspace_id AND w.attempt_id=a.id AND w.base_revision=a.base_revision
         JOIN projects project ON project.id=p.project_id AND project.repository_identity=w.repository_identity
         JOIN check_runs c ON c.id=(SELECT latest.id FROM check_runs latest
           WHERE latest.attempt_id=a.id AND latest.check_id=p.check_id AND latest.candidate_hash=o.candidate_hash
           ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
         WHERE c.selected_check_revision=p.selected_revision AND c.status='finished'
           AND c.exit_code=0 AND c.freshness_state='current' AND c.inputs_hash IS NOT NULL
           AND (o.published_at IS NULL OR rtrim(replace(c.created_at,'+00:00',''),'Z')
                > rtrim(replace(o.published_at,'+00:00',''),'Z'))
           AND (?3=0 OR a.accepted_snapshot_id=o.snapshot_id)
           AND (?2 IS NULL OR ?3=0 OR EXISTS(
             SELECT 1 FROM workflow_result_acceptances ac,json_each(ac.check_receipts_json,'$.check_runs') run
             WHERE ac.result_binding_id=o.binding_id AND ac.decision='accepted'
               AND ac.candidate_hash=o.candidate_hash AND run.value=c.id))
           AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=a.id
             AND state IN ('reserved','capturing','recovery_required'))
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
         LIMIT 2"
    );
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(params![attempt, single_binding, accepted])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let result_id: String = row.get(0)?;
    let Some(source) = crate::ledger::lesson_source(db, attempt, &result_id)? else {
        return Ok(None);
    };
    let evidence = LessonEvidence {
        binding: LessonBinding {
            binding_id: row.get(1)?,
            freeze_id: row.get(2)?,
            target: LessonTarget {
                source,
                snapshot_id: row.get(3)?,
                candidate_hash: row.get(4)?,
            },
            run_id: row.get(5)?,
        },
        workspace_id: row.get(6)?,
        repository_identity: row.get(7)?,
        base_revision: row.get(8)?,
        policy: row.get(9)?,
    };
    if rows.next()?.is_some() {
        return Ok(None);
    }
    Ok(Some(evidence))
}

/// Everything an acceptance binds. The projection offers Accept only when
/// this succeeds, so the button and the handler share one predicate.
fn acceptance_basis(
    connection: &Connection,
    decision: &SingleAgentDecision<'_>,
) -> Result<(
    DecidableResult,
    serde_json::Value,
    Vec<String>,
    Option<String>,
)> {
    let result = decidable_single_agent_result(connection, decision, &["awaiting_human"])?;
    let quiescence = single_agent_quiescence(connection, decision.attempt_id)?;
    let receipts = selected_check_receipts(
        connection,
        decision.attempt_id,
        decision.candidate_hash,
        result.selected_check_revision,
    )?;
    let (_, guidance_change_hash) =
        single_agent_guidance_changes(connection, decision.attempt_id, &result.snapshot_id)?;
    Ok((result, quiescence, receipts, guidance_change_hash))
}

#[derive(Debug, thiserror::Error)]
#[error("The run's writer is no longer verified. Verify a writer and create a follow-up ticket.")]
struct InactiveReworkAdmission;

/// What a rework request binds, shared with the projection's Request changes.
fn rework_basis(
    connection: &Connection,
    decision: &SingleAgentDecision<'_>,
) -> Result<(DecidableResult, serde_json::Value)> {
    crate::workspace::branch::verify(connection, decision.attempt_id)?;
    let result = decidable_single_agent_result(
        connection,
        decision,
        &["awaiting_human", "awaiting_checks"],
    )?;
    let quiescence = single_agent_quiescence(connection, decision.attempt_id)?;
    let admission_current: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM workflow_run_profiles rp JOIN profile_admissions pa ON pa.id=rp.admission_id
           WHERE rp.attempt_id=?1 AND rp.slot_key=?2 AND pa.state='activated')",
        params![decision.attempt_id, SINGLE_AGENT_SLOT],
        |row| row.get(0),
    )?;
    if !admission_current {
        return Err(InactiveReworkAdmission.into());
    }
    Ok((result, quiescence))
}

fn accept_single_agent_result(
    transaction: &Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    decision: &SingleAgentDecision<'_>,
    reviewed_guidance_change: Option<&str>,
    now: &str,
) -> Result<()> {
    let (result, quiescence, receipts, guidance_change) = acceptance_basis(transaction, decision)?;
    match (guidance_change.as_deref(), reviewed_guidance_change) {
        (Some(current), Some(reviewed)) if current == reviewed => {}
        (Some(_), Some(_)) => bail!("The result's guidance changes differ from the ones you reviewed; reload and review them again"),
        (Some(_), None) => bail!("This result changes approved guidance files; review those changes and accept them explicitly, or request changes"),
        (None, Some(_)) => bail!("The guidance changes you reviewed are no longer part of this result; reload it"),
        (None, None) => {}
    }
    let owner = crate::workspace::branch::prepare_acceptance(transaction, decision.attempt_id)?;
    transaction.execute(
        "INSERT INTO workflow_result_acceptances(id,result_binding_id,operation_id,request_hash,decision,
           expected_task_version,candidate_hash,definition_hash,profile_binding_hash,criteria_hash,
           check_receipts_json,feedback,child_attempt_id,created_at)
         VALUES(?1,?2,?3,?4,'accepted',?5,?6,?7,?8,?9,?10,NULL,NULL,?11)",
        params![
            uuid::Uuid::new_v4().to_string(),
            decision.result_binding_id,
            operation_id,
            request_hash,
            decision.expected_version,
            decision.candidate_hash,
            result.definition_hash,
            result.profile_binding_hash,
            result.criteria_hash,
            serde_json::json!({
                "check_runs": receipts,
                "execution_config_hash": result.execution_config_hash,
                "guidance_change_hash": guidance_change,
                "quiescence": quiescence,
            })
            .to_string(),
            now
        ],
    )?;
    transaction.execute(
        "UPDATE workflow_result_bindings SET state='accepted',updated_at=?1 WHERE id=?2 AND state='awaiting_human'",
        params![now, decision.result_binding_id],
    )?;
    transaction.execute(
        "UPDATE attempts SET status='done',human_acceptance_at=?1,accepted_snapshot_id=?2,updated_at=?1 WHERE id=?3",
        params![now, result.snapshot_id, decision.attempt_id],
    )?;
    if transaction.execute(
        "UPDATE tasks SET lifecycle='done',attention='none',version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, decision.task_id, decision.expected_version],
    )? != 1
    {
        bail!("task version is stale")
    }
    transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL", params![now, decision.attempt_id])?;
    crate::workspace::branch::accept(transaction, decision.attempt_id, now, owner)?;
    Ok(())
}

struct SingleAgentCheckDecision<'a> {
    operation_id: &'a str,
    task_id: &'a str,
    attempt_id: &'a str,
    check_id: &'a str,
    exact_command_hash: &'a str,
    scope_hash: &'a str,
    decision: crate::domain::CheckAuthorizationDecision,
    lifetime: crate::domain::CheckAuthorizationLifetime,
}

/// Records a person's decision on one selected check of the task's current
/// Single agent result. An authorization also releases the check hold it
/// answers, so the coordinator runs the check on its next pass.
fn authorize_single_agent_check(
    transaction: &Transaction<'_>,
    decision: SingleAgentCheckDecision<'_>,
    now: &str,
) -> Result<OperationResult> {
    require_supported_attempt_execution(transaction, decision.attempt_id)?;
    use crate::domain::{CheckAuthorizationDecision, CheckAuthorizationLifetime};
    let current: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
           WHERE a.id=?1 AND t.id=?2 AND t.archived_at IS NULL AND a.phase='awaiting_checks'
             AND a.status IN ('running','needs_input')
             AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
               ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1))",
        params![decision.attempt_id, decision.task_id],
        |row| row.get(0),
    )?;
    if !current {
        bail!("This run's result is no longer waiting for its selected checks; reload the task")
    }
    let identity = crate::checks::single_agent_check_identity(
        transaction,
        decision.attempt_id,
        decision.check_id,
    )?
    .ok_or_else(|| {
        anyhow!(
            "check {} is not selected for this result",
            decision.check_id
        )
    })?;
    if identity.command_hash != decision.exact_command_hash
        || identity.scope_hash != decision.scope_hash
    {
        bail!("The check's command, configuration or candidate changed since you reviewed it; reload and review it again")
    }
    if decision.decision == CheckAuthorizationDecision::Authorized {
        identity.require_local()?;
    }
    let id = uuid::Uuid::new_v4().to_string();
    transaction.execute(
        "INSERT INTO workflow_check_authorizations(id,attempt_id,check_id,selected_revision,exact_command_hash,
           scope_hash,decision,lifetime,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            id,
            decision.attempt_id,
            decision.check_id,
            identity.selected_revision,
            identity.command_hash,
            identity.scope_hash,
            match decision.decision {
                CheckAuthorizationDecision::Authorized => "authorized",
                CheckAuthorizationDecision::Denied => "denied",
            },
            match decision.lifetime {
                CheckAuthorizationLifetime::Once => "once",
                CheckAuthorizationLifetime::Run => "run",
            },
            now
        ],
    )?;
    let released = decision.decision == CheckAuthorizationDecision::Authorized
        && transaction.execute(
            "UPDATE attempts SET status='running',updated_at=?1
             WHERE id=?2 AND status='needs_input' AND phase='awaiting_checks'
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?2 AND state='attention_required')",
            params![now, decision.attempt_id],
        )? == 1;
    if released {
        transaction.execute(
            "UPDATE tasks SET attention='none',version=version+1,updated_at=?1 WHERE id=?2",
            params![now, decision.task_id],
        )?;
    }
    let version: i64 = transaction.query_row(
        "SELECT version FROM tasks WHERE id=?1",
        params![decision.task_id],
        |row| row.get(0),
    )?;
    let mut recorded = result(
        decision.operation_id,
        "check_authorization",
        id,
        Some(version),
        match decision.decision {
            CheckAuthorizationDecision::Authorized => "authorized",
            CheckAuthorizationDecision::Denied => "denied",
        },
    );
    recorded.detail = serde_json::json!({
        "attempt_id": decision.attempt_id,
        "check_id": decision.check_id,
        "hold_released": released,
    });
    Ok(recorded)
}

fn prepare_next_run_knowledge(
    store: &Store,
    transaction: &Transaction<'_>,
    request: &crate::domain::PrepareNextRunKnowledge,
    request_hash: &str,
    now: &str,
    runtime: Option<&crate::trip::CapabilityRuntime>,
) -> Result<OperationResult> {
    require_supported_attempt_execution(transaction, &request.parent_attempt_id)?;
    use crate::domain::{KnowledgeConsumer, KnowledgePreparationAction, KnowledgePreviewRequest};
    use crate::knowledge::{NextRunAuthorization, NextRunKnowledge, TaskKnowledgeConfirmation};
    if serde_json::to_vec(request)?.len() > crate::knowledge::PREVIEW_REQUEST_BYTES {
        bail!("Shorten the input or select fewer entries")
    }
    if [
        &request.operation_id,
        &request.project_id,
        &request.task_id,
        &request.parent_attempt_id,
        &request.parent_result_binding_id,
        &request.preview_fingerprint,
    ]
    .iter()
    .any(|value| value.trim().is_empty() || value.len() > 128 || value.contains('\0'))
        || request
            .parent_review_binding_id
            .as_ref()
            .is_some_and(|value| {
                value.trim().is_empty() || value.len() > 128 || value.contains('\0')
            })
    {
        bail!("Refresh the exact task and continuation identities before preparing knowledge")
    }
    task_version(transaction, &request.task_id, request.expected_task_version)?;
    let latest: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks t JOIN attempts a ON a.task_id=t.id
         WHERE t.id=?1 AND t.project_id=?2 AND t.archived_at IS NULL AND a.id=?3
         AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
         AND NOT EXISTS(SELECT 1 FROM rework_intents WHERE parent_attempt_id=a.id))",
        params![request.task_id, request.project_id, request.parent_attempt_id], |row|row.get(0),
    )?;
    if !latest {
        bail!("The parent already continued or changed; refresh before preparing knowledge")
    }
    let previous = crate::knowledge::next_run_knowledge_in(transaction, &request.task_id)?;
    if previous.as_ref().map(|preparation| preparation.version)
        != request.expected_preparation_version
    {
        bail!("The next-run preparation changed; refresh before saving")
    }
    let authorized = previous
        .as_ref()
        .filter(|preparation| {
            preparation.parent_attempt_id == request.parent_attempt_id
                && preparation.continuation_kind == request.continuation_kind
                && preparation.parent_result_binding_id == request.parent_result_binding_id
                && preparation.parent_review_binding_id == request.parent_review_binding_id
                && preparation.expected_task_version == request.expected_task_version
        })
        .and_then(|preparation| preparation.authorization.clone());
    let family = attempt_family(transaction, &request.parent_attempt_id)?;
    let authorization = match request.continuation_kind.as_str() {
        "single_agent_rework" => {
            if family != crate::domain::WorkflowFamily::SingleAgent {
                bail!("This is not a Single agent continuation")
            }
            let candidate: String = transaction.query_row(
                "SELECT candidate_hash FROM workflow_result_bindings WHERE id=?1 AND attempt_id=?2",
                params![request.parent_result_binding_id, request.parent_attempt_id],
                |row| row.get(0),
            )?;
            let decision = SingleAgentDecision {
                task_id: &request.task_id,
                attempt_id: &request.parent_attempt_id,
                expected_version: request.expected_task_version,
                result_binding_id: &request.parent_result_binding_id,
                candidate_hash: &candidate,
            };
            if request.parent_review_binding_id.is_some() {
                bail!("Changes you request cannot include an automatic reviewer binding")
            }
            rework_basis(transaction, &decision)?;
            authorized.unwrap_or(NextRunAuthorization::SingleAgentRework {
                feedback: "Continue with the explicitly prepared knowledge selection".into(),
            })
        }
        "single_agent_repair" => bail!("Independent Single agent repair has been retired."),
        "trip_rework" => {
            if family != crate::domain::WorkflowFamily::Trip
                || request.parent_review_binding_id.is_some()
            {
                bail!("Select the TRIP continuation for your review")
            }
            require_task_state(
                transaction,
                &request.task_id,
                request.expected_task_version,
                &["awaiting_review"],
            )?;
            crate::trip::require_attempt_ready(transaction, &request.parent_attempt_id, None)?;
            let bound: bool = transaction.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND task_id=?2 AND accepted_snapshot_id=?3)",
                params![request.parent_attempt_id, request.task_id, request.parent_result_binding_id], |row|row.get(0))?;
            if !bound {
                bail!("The reviewed snapshot changed; refresh before preparing knowledge")
            }
            authorized.unwrap_or(NextRunAuthorization::TripRework {
                feedback: "Continue with the explicitly prepared knowledge selection".into(),
                carry_plan_approval: false,
            })
        }
        "terminal_replan"
            if matches!(
                authorized,
                Some(NextRunAuthorization::TerminalReplan {
                    missing_required_checks: true,
                    ..
                })
            ) =>
        {
            // The saved human decision names the exact reviewed candidate.
            // Staging below revalidates that binding inside this transaction.
            authorized.context("Missing check recovery authorization")?
        }
        "terminal_replan" => {
            if family != crate::domain::WorkflowFamily::Trip {
                bail!("Only TRIP terminal reviews can be replanned")
            }
            let (snapshot_id, candidate_hash): (String, String) = transaction.query_row(
                "SELECT s.id,r.candidate_hash FROM review_requests r
                 JOIN role_results rr ON rr.id=?1 AND rr.role_generation_id=r.role_generation_id
                   AND rr.session_id=r.session_id AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
                   AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
                   AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
                   AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
                 JOIN snapshots s ON s.attempt_id=r.attempt_id AND s.kind='candidate'
                   AND s.complete=1 AND s.manifest_hash=r.candidate_hash
                 JOIN attempts a ON a.id=r.attempt_id JOIN tasks t ON t.id=a.task_id
                 WHERE r.id=?2 AND r.attempt_id=?3 AND r.review_kind IN ('code','final')
                   AND r.delivery_state='finished' AND r.verdict IN ('request_changes','needs_rework')
                   AND a.phase='needs_input' AND a.candidate_hash IS NULL
                   AND a.status IN ('running','needs_input','held') AND t.lifecycle IN ('in_progress','validation')
                   AND t.attention IN ('none','needs_input')
                   AND r.rowid=(SELECT MAX(rowid) FROM review_requests WHERE attempt_id=r.attempt_id)
                   AND (SELECT COUNT(*) FROM role_results WHERE json_extract(metadata_json,'$.review_request_id')=r.id)=1
                 ORDER BY s.rowid DESC LIMIT 1",
                params![request.parent_result_binding_id,request.parent_review_binding_id,request.parent_attempt_id],
                |row|Ok((row.get(0)?,row.get(1)?)),
            ).optional()?.context("The terminal review result changed; refresh before preparing knowledge")?;
            authorized.unwrap_or(NextRunAuthorization::TerminalReplan {
                review_request_id: request
                    .parent_review_binding_id
                    .clone()
                    .context("Select the exact terminal review")?,
                role_result_id: request.parent_result_binding_id.clone(),
                missing_required_checks: false,
                snapshot_id,
                candidate_hash,
                reason:
                    "Replan the terminal candidate with the explicitly prepared knowledge selection"
                        .into(),
            })
        }
        _ => bail!("Select a supported next-run knowledge continuation"),
    };
    let preview_request = KnowledgePreviewRequest {
        project_id: request.project_id.clone(),
        consumer: KnowledgeConsumer::Task {
            task_id: request.task_id.clone(),
            parent_attempt_id: Some(request.parent_attempt_id.clone()),
            continuation: Some(request.continuation_kind.clone()),
            parent_binding_id: Some(request.parent_result_binding_id.clone()),
        },
        expected_consumer_version: request.expected_task_version,
        user_text: crate::knowledge::task_knowledge_input_in(transaction, &request.task_id)?,
        selection: request.selection.clone(),
    };
    crate::knowledge::validate_task_knowledge_consumer_in(transaction, &preview_request)?;
    if crate::knowledge::knowledge_preview_in(transaction, &preview_request)?.fingerprint
        != request.preview_fingerprint
    {
        bail!("Knowledge preview changed; preview and confirm the next run again")
    }
    if let Some(scope) =
        store.require_schedule_preparation_in(transaction, &request.parent_attempt_id)?
    {
        let preview = crate::knowledge::knowledge_preview_in(transaction, &preview_request)?;
        require_schedule_knowledge_preview(&scope, &preview)?;
    }
    let preparation = NextRunKnowledge {
        version: previous
            .as_ref()
            .map_or(1, |preparation| preparation.version + 1),
        parent_attempt_id: request.parent_attempt_id.clone(),
        continuation_kind: request.continuation_kind.clone(),
        parent_result_binding_id: request.parent_result_binding_id.clone(),
        parent_review_binding_id: request.parent_review_binding_id.clone(),
        expected_task_version: request.expected_task_version,
        hold_reason: None,
        authorization: Some(authorization.clone()),
        confirmation: Some(TaskKnowledgeConfirmation {
            request: preview_request,
            preview_fingerprint: request.preview_fingerprint.clone(),
        }),
    };
    transaction.execute(
        "UPDATE tasks SET knowledge_preparation_json=?1 WHERE id=?2",
        params![serde_json::to_string(&preparation)?, request.task_id],
    )?;
    if matches!(request.action, KnowledgePreparationAction::SaveOnly) {
        let mut saved = result(
            &request.operation_id,
            "task",
            request.task_id.clone(),
            Some(request.expected_task_version),
            "knowledge_prepared",
        );
        saved.detail =
            serde_json::json!({"preparation_version":preparation.version,"child_attempt_id":null});
        return Ok(saved);
    }
    let child = match authorization {
        NextRunAuthorization::SingleAgentRepair { .. } => {
            bail!("Independent Single agent repair has been retired.")
        }
        NextRunAuthorization::SingleAgentRework { feedback } => {
            let candidate: String = transaction.query_row(
                "SELECT candidate_hash FROM workflow_result_bindings WHERE id=?1 AND attempt_id=?2",
                params![request.parent_result_binding_id, request.parent_attempt_id],
                |row| row.get(0),
            )?;
            stage_single_agent_rework(
                store,
                transaction,
                &request.operation_id,
                request_hash,
                &SingleAgentDecision {
                    task_id: &request.task_id,
                    attempt_id: &request.parent_attempt_id,
                    expected_version: request.expected_task_version,
                    result_binding_id: &request.parent_result_binding_id,
                    candidate_hash: &candidate,
                },
                &feedback,
                false,
                now,
            )?
        }
        NextRunAuthorization::TripRework {
            feedback,
            carry_plan_approval,
        } => {
            if let Some(held) = crate::store::provider_failure_hold_in_attempt(
                transaction,
                &request.parent_attempt_id,
            )? {
                return Err(held.into());
            }
            let (base, revision, plan, approved, old_scope, old_config): (String, i64, Option<String>, Option<String>, String, String) = transaction.query_row(
                "SELECT base_revision,configuration_revision,plan_hash,plan_approved_at,scope_hash,configuration_hash FROM attempts WHERE id=?1",
                [&request.parent_attempt_id], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)))?;
            let scope = current_lineage_scope(transaction, &request.task_id, &base, revision)?;
            let carry = carry_plan_approval
                && plan.is_some()
                && approved.is_some()
                && old_scope == scope.scope_hash
                && old_config == scope.configuration_hash;
            stage_rework_lineage(
                transaction,
                &LineageChild {
                    task_id: &request.task_id,
                    parent_attempt_id: &request.parent_attempt_id,
                    operation_id: &request.operation_id,
                    phase: if carry { "implementation" } else { "planning" },
                    base_revision: &base,
                    scope: &scope,
                    carried_plan_hash: if carry { plan.as_deref() } else { None },
                    carry_plan_approval: carry,
                    accepted_snapshot_id: Some(&request.parent_result_binding_id),
                    source_snapshot_id: &request.parent_result_binding_id,
                    feedback: &feedback,
                    continuation_kind: "trip_rework",
                    result_binding: &request.parent_result_binding_id,
                    review_binding: None,
                },
                now,
            )?
            .map(|(child, _)| child)
        }
        NextRunAuthorization::TerminalReplan {
            missing_required_checks,
            review_request_id,
            role_result_id,
            candidate_hash,
            snapshot_id,
            reason,
        } => {
            stage_terminal_replan(
                transaction,
                runtime,
                &request.operation_id,
                &TerminalReplan {
                    task_id: &request.task_id,
                    attempt_id: &request.parent_attempt_id,
                    expected_version: request.expected_task_version,
                    missing_required_checks,
                    review_request_id: &review_request_id,
                    role_result_id: &role_result_id,
                    candidate_hash: &candidate_hash,
                    snapshot_id: &snapshot_id,
                    reason: &reason,
                },
                now,
            )?
            .0
        }
    };
    let child =
        child.context("Knowledge could not be frozen; refresh the preview before continuing")?;
    let mut staged = result(
        &request.operation_id,
        "attempt",
        child.clone(),
        Some(request.expected_task_version + 1),
        if request.continuation_kind == "terminal_replan" {
            "replan_created_pending_quiescence"
        } else {
            "rework_created"
        },
    );
    staged.detail = serde_json::json!({"parent_attempt_id":request.parent_attempt_id,"child_attempt_id":child,"preparation_version":preparation.version});
    Ok(staged)
}

pub(crate) fn publication_rework(
    store: &Store,
    tx: &Transaction<'_>,
    target: &crate::snapshot::comparison::Request,
    operation: &str,
    request: &str,
    feedback: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let task = &target.task_id;
    let parent = &target.attempt_id;
    let (version,base,config):(i64,String,i64)=tx.query_row(
        "SELECT t.version,a.base_revision,a.configuration_revision FROM tasks t JOIN attempts a ON a.task_id=t.id
         WHERE t.id=?1 AND a.id=?2 AND a.accepted_snapshot_id=?3 AND a.candidate_hash=?4
         AND a.status='done' AND t.lifecycle='done' AND t.archived_at IS NULL
         AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id AND rowid>a.rowid)
         AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
         AND NOT EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=t.id AND authorization_id IS NOT NULL)",
        params![task,parent,target.snapshot_id,target.candidate_hash],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    for (reason, sql) in crate::operations::REWORK_PARENT_FENCES {
        ensure!(
            !tx.query_row(sql, [parent], |r| r.get::<_, bool>(0))?,
            "{reason}"
        );
    }
    require_supported_attempt_execution(tx, parent)?;
    crate::delivery::round::require(tx, parent)?;
    ensure!(
        crate::store::provider_failure_hold_in_attempt(tx, parent)?.is_none(),
        "Resolve the provider hold first."
    );
    let child=if task_family(tx,task)?==crate::domain::WorkflowFamily::SingleAgent {
        let binding:String=tx.query_row("SELECT id FROM workflow_result_bindings WHERE attempt_id=?1 AND snapshot_id=?2 AND state='accepted'",
            params![parent,target.snapshot_id],|r|r.get(0))?;
        stage_single_agent_rework(store,tx,operation,request,&SingleAgentDecision{
            task_id:task,attempt_id:parent,expected_version:version,result_binding_id:&binding,
            candidate_hash:&target.candidate_hash},feedback,true,&now)?
    }else{
        let scope=current_lineage_scope(tx,task,&base,config)?;
        stage_rework_lineage(tx,&LineageChild{
            task_id:task,parent_attempt_id:parent,operation_id:operation,phase:"planning",base_revision:&base,
            scope:&scope,carried_plan_hash:None,carry_plan_approval:false,accepted_snapshot_id:None,
            source_snapshot_id:&target.snapshot_id,feedback,continuation_kind:"trip_rework",
            result_binding:&target.snapshot_id,review_binding:None,
        },&now)?.map(|(child,_)|child)
    }.context("Review continuation knowledge before requesting changes.")?;
    ensure!(
        tx.execute(
            "UPDATE rework_intents SET state='paused' WHERE new_attempt_id=?1 AND state='reserved'",
            [&child]
        )? == 1,
        "The rework reservation changed."
    );
    tx.execute("UPDATE attempts SET status='held' WHERE id=?1", [child])?;
    tx.execute("UPDATE tasks SET attention='paused' WHERE id=?1", [task])?;
    Ok(())
}

fn stage_single_agent_rework(
    store: &Store,
    transaction: &Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    decision: &SingleAgentDecision<'_>,
    feedback: &str,
    published: bool,
    now: &str,
) -> Result<Option<String>> {
    require_supported_attempt_execution(transaction, decision.attempt_id)?;
    {
        let scheduled: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=?1 AND authorization_id IS NOT NULL)",
            [decision.task_id], |row| row.get(0),
        )?;
        if scheduled {
            bail!("Request changes cannot create a child under this schedule's execution grant. Create a separate draft and authorize a new grant for that work.")
        }
    }
    let scheduled_scope =
        store.require_schedule_preparation_in(transaction, decision.attempt_id)?;
    let feedback = if published { feedback } else { feedback.trim() };
    if feedback.trim().is_empty() || feedback.len() > MAX_REWORK_FEEDBACK_BYTES {
        bail!("Describe the changes you want (at most {MAX_REWORK_FEEDBACK_BYTES} bytes)")
    }
    let (result, quiescence) = if published {
        (
            decidable_single_agent_result(transaction, decision, &["accepted"])?,
            single_agent_quiescence(transaction, decision.attempt_id)?,
        )
    } else {
        rework_basis(transaction, decision)?
    };
    crate::delivery::round::require(transaction, decision.attempt_id)?;
    let (base_revision, configuration_revision, configuration_hash): (String, i64, Option<String>) =
        transaction.query_row(
            "SELECT a.base_revision,a.configuration_revision,a.configuration_hash FROM attempts a
             JOIN workspaces w ON w.attempt_id=a.id AND w.base_revision=a.base_revision
             JOIN snapshots s ON s.id=?2 AND s.attempt_id=a.id AND s.complete=1
             LEFT JOIN task_workspace_plans plan ON plan.task_id=a.task_id
             WHERE a.id=?1 AND (plan.reserved_base=a.base_revision
                OR (plan.task_id IS NULL AND s.snapshot_base=a.base_revision))",
            params![decision.attempt_id, result.snapshot_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).context("The Single agent result no longer matches its reserved workspace.")?;
    let scope: (String, String, String) = transaction.query_row(
        "SELECT title,description,acceptance_criteria_json FROM tasks WHERE id=?1",
        params![decision.task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let scope_hash = json_hash(&serde_json::json!({
        "title": scope.0,
        "description": scope.1,
        "acceptance_criteria": serde_json::from_str::<serde_json::Value>(&scope.2)?,
        "base_revision": base_revision,
    }))?;
    let child = uuid::Uuid::new_v4().to_string();
    let knowledge = match (|| -> Result<crate::knowledge::TaskKnowledgeConfirmation> {
        let knowledge = crate::knowledge::continuation_knowledge_in(
            transaction,
            decision.task_id,
            decision.attempt_id,
            "single_agent_rework",
            decision.result_binding_id,
            None,
        )?;
        if let Some(scope) = &scheduled_scope {
            let preview = crate::knowledge::knowledge_preview_in(transaction, &knowledge.request)?;
            require_schedule_knowledge_preview(scope, &preview)?;
        }
        Ok(knowledge)
    })() {
        Ok(knowledge) => knowledge,
        Err(error) => {
            let authorization = crate::knowledge::NextRunAuthorization::SingleAgentRework {
                feedback: feedback.into(),
            };
            crate::knowledge::record_knowledge_hold_in(
                transaction,
                decision.task_id,
                decision.attempt_id,
                "single_agent_rework",
                decision.result_binding_id,
                None,
                &error.to_string(),
                authorization,
            )?;
            return Ok(None);
        }
    };
    transaction.execute(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,
           parent_attempt_id,scope_hash,configuration_hash,workflow_version,workflow_hash,legacy_migration_required)
         SELECT ?1,a.task_id,?2,'agent_execution',?3,?4,'materialization_pending',?5,?5,a.id,?6,?7,
                a.workflow_version,a.workflow_hash,0
         FROM attempts a WHERE a.id=?8",
        params![
            child,
            uuid::Uuid::new_v4().to_string(),
            base_revision,
            configuration_revision,
            now,
            scope_hash,
            configuration_hash,
            decision.attempt_id
        ],
    )?;
    task_access::end_for_child_in(transaction, decision.attempt_id)?;
    crate::knowledge::freeze_task_knowledge_in(transaction, &knowledge, &child)?;
    transaction.execute(
        "INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,
           evaluator_revision,execution_config_revision_id,execution_config_hash,selection_hash,scope_hash,
           parent_attempt_id,source_snapshot_id,created_at)
         SELECT ?1,family,definition_id,definition_hash,definition_state,evaluator_revision,
                execution_config_revision_id,execution_config_hash,selection_hash,?2,attempt_id,?3,?4
         FROM workflow_run_bindings WHERE attempt_id=?5",
        params![child, scope_hash, result.snapshot_id, now, decision.attempt_id],
    )?;
    transaction.execute(
        "INSERT INTO workflow_run_profiles(attempt_id,slot_key,profile_revision_id,admission_id,policy_hash,
           session_contract,profile_hash,created_at)
         SELECT ?1,slot_key,profile_revision_id,admission_id,policy_hash,session_contract,profile_hash,?2
         FROM workflow_run_profiles WHERE attempt_id=?3",
        params![child, now, decision.attempt_id],
    )?;
    transaction.execute(
        "INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
         SELECT ?1,1,check_id,selected_by,?2 FROM workflow_check_selections WHERE attempt_id=?3 AND revision=?4",
        params![child, now, decision.attempt_id, result.selected_check_revision],
    )?;
    if !published {
        transaction.execute(
        "INSERT INTO workflow_result_acceptances(id,result_binding_id,operation_id,request_hash,decision,
           expected_task_version,candidate_hash,definition_hash,profile_binding_hash,criteria_hash,
           check_receipts_json,feedback,child_attempt_id,created_at)
         VALUES(?1,?2,?3,?4,'changes_requested',?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![
            uuid::Uuid::new_v4().to_string(),
            decision.result_binding_id,
            operation_id,
            request_hash,
            decision.expected_version,
            decision.candidate_hash,
            result.definition_hash,
            result.profile_binding_hash,
            result.criteria_hash,
            serde_json::json!({"quiescence": quiescence}).to_string(),
            feedback,
            child,
            now
        ],
    )?;
        transaction.execute(
        "UPDATE workflow_result_bindings SET state='changes_requested',updated_at=?1 WHERE id=?2 AND state=?3",
        params![now, decision.result_binding_id, result.result_state],
    )?;
    }
    transaction.execute(
        "UPDATE attempts SET status='rework_staging',updated_at=?1 WHERE id=?2",
        params![now, decision.attempt_id],
    )?;
    transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL", params![now, decision.attempt_id])?;
    let intent = uuid::Uuid::new_v4().to_string();
    transaction.execute(
        "INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,feedback,
           carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,0,?7,?8,'reserved',?9,?9)",
        params![
            intent,
            operation_id,
            decision.attempt_id,
            child,
            result.snapshot_id,
            feedback,
            scope_hash,
            configuration_hash,
            now
        ],
    )?;
    if transaction.execute(
        "UPDATE tasks SET lifecycle='in_progress',attention='none',version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, decision.task_id, decision.expected_version],
    )? != 1
    {
        bail!("task version is stale")
    }
    store.require_schedule_preparation_in(transaction, &child)?;
    Ok(Some(child))
}

pub(crate) fn validate_ready_scope(db: &Connection, task: &str) -> Result<()> {
    let (title, criteria): (String, String) = db.query_row(
        "SELECT t.title,t.acceptance_criteria_json FROM tasks t JOIN projects p ON p.id=t.project_id
         WHERE t.id=?1 AND p.internal_purpose IS NULL AND t.archived_at IS NULL",
        [task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).context("Choose an unarchived task in a project.")?;
    let criteria: Vec<String> = serde_json::from_str(&criteria)?;
    validate_task(&title, &criteria)?;
    if criteria.is_empty() && task_family(db, task)? == crate::domain::WorkflowFamily::SingleAgent {
        bail!("A Single agent task needs at least one acceptance criterion so its result can account for it")
    }
    Ok(())
}

fn require_current_single_admission(db: &Connection, task: &str, version: i64) -> Result<()> {
    let current: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_workflow_selections WHERE task_id=?1 AND family='single_agent'
         AND admission_state='admitted' AND admitted_task_version=?2)",
        params![task, version],
        |row| row.get(0),
    )?;
    if !current {
        bail!("The task changed after Queue task. Review the workflow before starting again.")
    }
    Ok(())
}

pub(crate) fn validate_draft_content(description: &str, criteria: &[String]) -> Result<()> {
    let request_is_criterion = matches!(criteria, [only] if only.as_str() == description);
    if description.len() > 16_384
        || criteria.len() > 32
        || criteria
            .iter()
            .any(|item| item.trim().is_empty() || (!request_is_criterion && item.len() > 2_000))
    {
        bail!("Shorten the request or its acceptance criteria and remove blank items.")
    }
    Ok(())
}

pub(crate) fn single_finish_line<'a>(title: &'a str, description: &'a str) -> &'a str {
    if description.trim().is_empty() {
        title.trim()
    } else {
        description
    }
}

// Apply the default on an explicit selection or edit, never during admission.
fn fill_single_finish_line(tx: &Transaction<'_>, task: &str) -> Result<()> {
    let request: Option<(String, String)> = tx.query_row(
        "SELECT title,description FROM tasks WHERE id=?1 AND json_array_length(acceptance_criteria_json)=0",
        [task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    if let Some((title, description)) = request {
        tx.execute(
            "UPDATE tasks SET acceptance_criteria_json=json_array(?2) WHERE id=?1",
            params![task, single_finish_line(&title, &description)],
        )?;
    }
    Ok(())
}

fn validate_task(title: &str, criteria: &[String]) -> Result<()> {
    if title.trim().is_empty() {
        bail!("task title is required")
    }
    if title.chars().count() > 200 {
        bail!("task title is limited to 200 characters")
    }
    if criteria.iter().any(|criterion| criterion.trim().is_empty()) {
        bail!("acceptance criteria cannot contain blank items")
    }
    Ok(())
}

/// The task scope and complete role configuration a new lineage child binds.
struct LineageScope {
    scope_hash: String,
    configuration_hash: String,
    configuration_revision: i64,
}

fn current_lineage_scope(
    transaction: &Transaction<'_>,
    task_id: &str,
    base: &str,
    parent_configuration_revision: i64,
) -> Result<LineageScope> {
    let task_scope: (String, String, String) = transaction.query_row(
        "SELECT title,description,acceptance_criteria_json FROM tasks WHERE id=?1",
        params![task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let scope_hash = json_hash(
        &serde_json::json!({"title":task_scope.0,"description":task_scope.1,"acceptance_criteria":serde_json::from_str::<serde_json::Value>(&task_scope.2)?,"base_revision":base}),
    )?;
    let configurations = {
        let mut statement=transaction.prepare("SELECT role,revision,config_json FROM role_settings r WHERE task_id=?1 AND revision=(SELECT MAX(revision) FROM role_settings WHERE task_id=r.task_id AND role=r.role) ORDER BY role")?;
        let rows = statement
            .query_map(params![task_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    Ok(LineageScope {
        scope_hash,
        configuration_hash: json_hash(&configurations)?,
        configuration_revision: configurations
            .iter()
            .map(|(_, revision, _)| *revision)
            .max()
            .unwrap_or(parent_configuration_revision),
    })
}

struct LineageChild<'a> {
    task_id: &'a str,
    parent_attempt_id: &'a str,
    operation_id: &'a str,
    phase: &'a str,
    base_revision: &'a str,
    scope: &'a LineageScope,
    carried_plan_hash: Option<&'a str>,
    carry_plan_approval: bool,
    accepted_snapshot_id: Option<&'a str>,
    source_snapshot_id: &'a str,
    feedback: &'a str,
    continuation_kind: &'a str,
    result_binding: &'a str,
    review_binding: Option<&'a str>,
}

/// Stages a rework child and its reserved intent in the caller's transaction:
/// the child copies the parent's attempt profiles and inherits unspent review
/// allowances, and the parent's roles are revoked and asked to stop. The
/// workspace is materialized later by `prepare_rework`. Returns the child and
/// intent ids.
fn stage_rework_lineage(
    transaction: &Transaction<'_>,
    child: &LineageChild<'_>,
    now: &str,
) -> Result<Option<(String, String)>> {
    let knowledge = match crate::knowledge::continuation_knowledge_in(
        transaction,
        child.task_id,
        child.parent_attempt_id,
        child.continuation_kind,
        child.result_binding,
        child.review_binding,
    ) {
        Ok(knowledge) => knowledge,
        Err(error) => {
            if child.continuation_kind != "terminal_replan" {
                crate::knowledge::record_knowledge_hold_in(
                    transaction,
                    child.task_id,
                    child.parent_attempt_id,
                    child.continuation_kind,
                    child.result_binding,
                    child.review_binding,
                    &error.to_string(),
                    crate::knowledge::NextRunAuthorization::TripRework {
                        feedback: child.feedback.into(),
                        carry_plan_approval: child.carry_plan_approval,
                    },
                )?;
                return Ok(None);
            }
            return Err(error);
        }
    };
    let digest =
        crate::knowledge::knowledge_preview_in(transaction, &knowledge.request)?.effective_digest;
    let knowledge_changed = digest
        != crate::knowledge::attempt_knowledge_digest_in(transaction, child.parent_attempt_id)?;
    let carry = child.carry_plan_approval && !knowledge_changed;
    let phase = if child.carry_plan_approval && !carry {
        "planning"
    } else {
        child.phase
    };
    let new_attempt = uuid::Uuid::new_v4().to_string();
    transaction.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,parent_attempt_id,plan_hash,plan_approved_at,accepted_snapshot_id,scope_hash,configuration_hash,workflow_version,workflow_hash,upstream_source_hash,overlay_hash,legacy_migration_required)
        VALUES(?1,?2,?3,?4,?5,?6,'materialization_pending',?7,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,0)",
        params![new_attempt, child.task_id, uuid::Uuid::new_v4().to_string(), phase, child.base_revision, child.scope.configuration_revision, now, child.parent_attempt_id,
            if carry { child.carried_plan_hash } else { None }, carry.then_some(now), if knowledge_changed { None } else { child.accepted_snapshot_id }, child.scope.scope_hash, child.scope.configuration_hash, crate::workflow_resources::WORKFLOW_VERSION, crate::workflow_resources::workflow_hash(), crate::trip::source_hash(), crate::trip::overlay_hash()])?;
    task_access::end_for_child_in(transaction, child.parent_attempt_id)?;
    crate::knowledge::freeze_task_knowledge_in(transaction, &knowledge, &new_attempt)?;
    transaction.execute("INSERT INTO trip_attempt_profiles(attempt_id,role,settings_revision,activation_id,source,profile_json,profile_hash,project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,capability_id,capability_key,capability_proof_hash,first_use_id,bound_at)
        SELECT ?1,role,settings_revision,activation_id,source,profile_json,profile_hash,project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,capability_id,capability_key,capability_proof_hash,first_use_id,?2 FROM trip_attempt_profiles WHERE attempt_id=?3",
        params![new_attempt, now, child.parent_attempt_id])?;
    progression::seed(transaction, &new_attempt)?;
    transaction.execute("UPDATE tasks SET lifecycle='in_progress',attention='none',version=version+1,description=description,updated_at=?1 WHERE id=?2", params![now, child.task_id])?;
    transaction.execute(
        "UPDATE attempts SET status='rework_staging',updated_at=?1 WHERE id=?2",
        params![now, child.parent_attempt_id],
    )?;
    transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL", params![now, child.parent_attempt_id])?;
    transaction.execute("UPDATE role_generations SET status='stopping',updated_at=?1 WHERE attempt_id=?2 AND status IN ('launch_reserved','running')", params![now, child.parent_attempt_id])?;
    let intent = uuid::Uuid::new_v4().to_string();
    transaction.execute("INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,feedback,carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'reserved',?10,?10)",
        params![intent, child.operation_id, child.parent_attempt_id, new_attempt, child.source_snapshot_id, child.feedback, carry, child.scope.scope_hash, child.scope.configuration_hash, now])?;
    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
        VALUES(?1,?2,'human','rework.lineage.created','attempt',?3,?4,?5)", params![uuid::Uuid::new_v4().to_string(), child.operation_id, new_attempt,
            serde_json::json!({"parent_attempt_id":child.parent_attempt_id,"feedback":child.feedback,"carry_plan_approval":carry}).to_string(), now])?;
    Ok(Some((new_attempt, intent)))
}

/// Bind the recovery to the frozen, independently reviewed candidate, never
/// to an accepted result. Re-evaluate the selection under the caller's transaction.
pub(crate) fn missing_checks_source(
    connection: &Connection,
    attempt: &str,
    candidate: &str,
) -> Result<Option<(String, String, String)>> {
    Ok(connection.query_row(
        "SELECT r.id,rr.id,s.id FROM attempts a
         JOIN tasks t ON t.id=a.task_id
         JOIN review_requests r ON r.attempt_id=a.id AND r.candidate_hash=a.candidate_hash
         JOIN role_results rr ON json_extract(rr.metadata_json,'$.review_request_id')=r.id
         JOIN snapshots s ON s.attempt_id=a.id AND s.kind='candidate' AND s.complete=1 AND s.manifest_hash=a.candidate_hash
         WHERE a.id=?1 AND a.candidate_hash=?2 AND a.phase='checks' AND a.status='needs_input'
           AND t.attention='needs_input' AND t.archived_at IS NULL AND a.accepted_snapshot_id IS NULL
           AND r.review_kind='code' AND r.verdict='approved' AND r.delivery_state='finished'
           AND rr.consumed_at IS NOT NULL AND rr.outcome=r.verdict AND rr.session_id=r.session_id
           AND NOT EXISTS(SELECT 1 FROM trip_selected_checks sc WHERE sc.attempt_id=a.id
             AND sc.revision=a.selected_checks_revision AND sc.required=1)
           AND rr.role_generation_id=r.role_generation_id
           AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
           AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
           AND r.rowid=(SELECT MAX(rowid) FROM review_requests WHERE attempt_id=a.id)
           AND (SELECT COUNT(*) FROM role_results other WHERE json_extract(other.metadata_json,'$.review_request_id')=r.id)=1
         ORDER BY r.rowid DESC,s.rowid DESC LIMIT 1",
        params![attempt,candidate], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
    ).optional()?)
}

struct TerminalReplan<'a> {
    task_id: &'a str,
    attempt_id: &'a str,
    expected_version: i64,
    missing_required_checks: bool,
    review_request_id: &'a str,
    role_result_id: &'a str,
    candidate_hash: &'a str,
    snapshot_id: &'a str,
    reason: &'a str,
}

/// Holds and ownership that must be settled on the parent before a terminal
/// replan is staged. `?1` is the parent attempt. A live manager is not listed:
/// the coordinator stops it, and materialization waits for proof it exited.
pub(crate) const TERMINAL_REPLAN_FENCES: &[(&str, &str)] = &[
    (
        "a review of the attempt is active or its delivery is uncertain",
        "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1
        AND delivery_state IN ('reserved','launching','delivered','ambiguous'))",
    ),
    (
        "a review result of the attempt has not been consumed",
        "SELECT EXISTS(SELECT 1 FROM role_results rr
        JOIN review_requests r ON r.id=json_extract(rr.metadata_json,'$.review_request_id')
        WHERE r.attempt_id=?1 AND rr.consumed_at IS NULL)",
    ),
    (
        "an implementer is still working",
        "SELECT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1 AND role='implementer'
        AND status IN ('launch_reserved','running','stopping'))",
    ),
    (
        "a recovery is open",
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1
        AND state='attention_required')",
    ),
    (
        "a restart hold is open",
        "SELECT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=?1
        AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))",
    ),
    (
        "a task control is pending",
        "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
        AND kind NOT IN ('transition_proposal','manager_stop','manager_change')
        AND state IN ('requested','draining','held','recovery_required'))",
    ),
    (
        "a manager stop or change is unresolved",
        "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
        AND kind IN ('manager_stop','manager_change')
        AND state NOT IN ('finished','cancelled','superseded','rejected'))",
    ),
    (
        "an agent switch is pending",
        "SELECT EXISTS(SELECT 1 FROM switch_intents WHERE attempt_id=?1
        AND state NOT IN ('dispatched','completed','cancelled','rejected','superseded'))",
    ),
];

/// Stages the explicitly requested fresh planning attempt after the parent's
/// terminal nonapproving review or an approved candidate held for missing checks. Every binding is derived from
/// the ledger: the parent's latest review, its single consumed result, the
/// complete reviewed candidate snapshot, and a closed dedicated recheck when
/// one exists. The child starts from that candidate as a source only, with no
/// plan, approval, checks, conformance or accepted snapshot, and remaining
/// allowances. Parent requests, results, budgets, receipts and snapshots are
/// not changed. Returns the child and its immutable provenance.
fn stage_terminal_replan(
    transaction: &Transaction<'_>,
    runtime: Option<&crate::trip::CapabilityRuntime>,
    operation_id: &str,
    request: &TerminalReplan<'_>,
    now: &str,
) -> Result<(Option<String>, serde_json::Value)> {
    let reason = request.reason.trim();
    if reason.is_empty() || reason.len() > 4096 {
        bail!("a replan reason of at most 4096 bytes is required")
    }
    let missing_checks = request.missing_required_checks;
    if missing_checks {
        crate::trip::require_attempt_ready(transaction, request.attempt_id, None)?;
        if !missing_checks_source(transaction, request.attempt_id, request.candidate_hash)?
            .is_some_and(|(review, result, snapshot)| {
                review == request.review_request_id
                    && result == request.role_result_id
                    && snapshot == request.snapshot_id
            })
        {
            bail!("The required checks or the reviewed candidate changed. Refresh the task.");
        }
    }
    let parent: Option<(String, i64)> = transaction
        .query_row(
            "SELECT a.base_revision,a.configuration_revision
             FROM tasks t JOIN attempts a ON a.task_id=t.id
             WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND t.archived_at IS NULL
               AND t.lifecycle IN ('in_progress','validation')
               AND t.attention IN ('none','needs_input')
               AND a.status IN ('running','needs_input','held')
               AND ((a.phase='needs_input' AND a.candidate_hash IS NULL) OR ?4
                 OR (a.phase IN ('implementation','code_review') AND a.candidate_hash IS NULL
                   AND EXISTS(SELECT 1 FROM review_budgets b WHERE b.attempt_id=a.id
                     AND b.review_kind='code' AND b.spent>=b.initial_allowance+b.extension_allowance)))
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
            params![
                request.task_id,
                request.attempt_id,
                request.expected_version,
                missing_checks
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((base, configuration_revision)) = parent else {
        bail!("task version is stale, or the attempt is not the task's current attempt left incomplete by a terminal review")
    };
    let replanned: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM rework_intents WHERE parent_attempt_id=?1)",
        params![request.attempt_id],
        |row| row.get(0),
    )?;
    if replanned {
        bail!("this attempt already has a continuation lineage; it cannot be replanned again")
    }
    let terminal: Option<(String, String)> = transaction
        .query_row(
            "SELECT r.review_kind,r.verdict FROM review_requests r
             JOIN role_results rr ON rr.id=?3 AND rr.role_generation_id=r.role_generation_id
               AND rr.session_id=r.session_id AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
               AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
               AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
               AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
             JOIN snapshots s ON s.id=?5 AND s.attempt_id=r.attempt_id AND s.kind='candidate'
               AND s.complete=1 AND s.manifest_hash=r.candidate_hash
             WHERE r.id=?2 AND r.attempt_id=?1 AND r.review_kind IN ('code','final')
               AND r.delivery_state='finished' AND (r.verdict IN ('request_changes','needs_rework') OR (?6 AND r.review_kind='code' AND r.verdict='approved'))
               AND r.candidate_hash=?4
               AND r.rowid=(SELECT MAX(latest.rowid) FROM review_requests latest
                 WHERE latest.attempt_id=r.attempt_id)
               AND (SELECT COUNT(*) FROM role_results other
                 WHERE json_extract(other.metadata_json,'$.review_request_id')=r.id)=1",
            params![
                request.attempt_id,
                request.review_request_id,
                request.role_result_id,
                request.candidate_hash,
                request.snapshot_id, missing_checks
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((review_kind, verdict)) = terminal else {
        bail!("the review, its consumed result and the complete candidate snapshot are not the attempt's latest nonapproving code or final review")
    };
    let recheck: Option<(String, Option<String>, Option<String>, Option<String>)> = transaction
        .query_row(
            "SELECT state,review_request_id,verdict,closed_reason FROM final_repair_rechecks
             WHERE attempt_id=?1",
            params![request.attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let exhausted: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_budgets WHERE attempt_id=?1 AND review_kind=?2
           AND spent>=initial_allowance+extension_allowance)",
        params![request.attempt_id, review_kind],
        |r| r.get(0),
    )?;
    match &recheck {
        None if verdict == "needs_rework" || missing_checks || exhausted => {}
        Some((state,_,_,_)) if state=="approved" && review_kind=="final" => {}
        None => bail!("a request_changes verdict leaves the attempt open for repair; only a terminal review can be replanned"),
        Some((state, Some(recheck_request), _, _))
            if state == "closed" && recheck_request == request.review_request_id => {}
        Some(_) => bail!("the attempt's dedicated final-repair recheck is not the closed review given"),
    }
    for (blocker, sql) in TERMINAL_REPLAN_FENCES {
        let blocked: bool =
            transaction.query_row(sql, params![request.attempt_id], |row| row.get(0))?;
        if blocked {
            bail!("the attempt cannot be replanned while {blocker}")
        }
    }
    if let Some(held) =
        crate::store::provider_failure_hold_in_attempt(transaction, request.attempt_id)?
    {
        return Err(anyhow::Error::from(held).context(
            "replanning waits for the provider failure hold to end because it would replace the held work",
        ));
    }
    let parent_budgets: String = transaction.query_row(
        "SELECT json_group_object(review_kind,json_object('allowance',
           initial_allowance+extension_allowance,'spent',spent))
         FROM review_budgets WHERE attempt_id=?1",
        params![request.attempt_id],
        |row| row.get(0),
    )?;
    let scope = current_lineage_scope(transaction, request.task_id, &base, configuration_revision)?;
    if let Err(error) = crate::knowledge::continuation_knowledge_in(
        transaction,
        request.task_id,
        request.attempt_id,
        "terminal_replan",
        request.role_result_id,
        Some(request.review_request_id),
    ) {
        crate::knowledge::record_knowledge_hold_in(
            transaction,
            request.task_id,
            request.attempt_id,
            "terminal_replan",
            request.role_result_id,
            Some(request.review_request_id),
            &error.to_string(),
            crate::knowledge::NextRunAuthorization::TerminalReplan {
                missing_required_checks: missing_checks,
                review_request_id: request.review_request_id.into(),
                role_result_id: request.role_result_id.into(),
                candidate_hash: request.candidate_hash.into(),
                snapshot_id: request.snapshot_id.into(),
                reason: reason.into(),
            },
        )?;
        return Ok((None, serde_json::json!({"state":"knowledge_hold"})));
    }
    let (child, intent) = stage_rework_lineage(
        transaction,
        &LineageChild {
            task_id: request.task_id,
            parent_attempt_id: request.attempt_id,
            operation_id,
            phase: "planning",
            base_revision: &base,
            scope: &scope,
            carried_plan_hash: None,
            carry_plan_approval: false,
            accepted_snapshot_id: None,
            source_snapshot_id: request.snapshot_id,
            feedback: reason,
            continuation_kind: "terminal_replan",
            result_binding: request.role_result_id,
            review_binding: Some(request.review_request_id),
        },
        now,
    )?
    .context("The validated terminal continuation could not freeze knowledge")?;
    {
        // A check-only correction can advance the project's active revision
        // while this parent stays frozen. Only the new child takes current
        // settings and ordinary capability proofs. Failure rolls back staging.
        let rebind_root: Option<String> = transaction.query_row(
            "SELECT p.repository_path FROM projects p JOIN tasks t ON t.project_id=p.id
             JOIN trip_project_state ps ON ps.project_id=p.id
             WHERE t.id=?1 AND (EXISTS(SELECT 1 FROM trip_attempt_profiles ap
               WHERE ap.attempt_id=?2 AND ap.project_config_revision_id!=ps.active_config_revision_id)
               OR EXISTS(SELECT 1 FROM attempts WHERE id=?3 AND (legacy_migration_required=1
                 OR workflow_version!=?4 OR workflow_hash!=?5)))",
            params![request.task_id,child,request.attempt_id,crate::workflow_resources::WORKFLOW_VERSION,
                crate::workflow_resources::workflow_hash()], |r|r.get(0)
        ).optional()?;
        if let Some(root) = rebind_root {
            let runtime = runtime
                .context("Current runtime verification is required for the new planning attempt")?;
            transaction.execute(
                "DELETE FROM trip_attempt_profiles WHERE attempt_id=?1",
                [&child],
            )?;
            crate::trip::bind_attempt_profiles(
                transaction,
                request.task_id,
                &child,
                std::path::Path::new(&root),
                runtime,
                now,
            )
            .context("Review the team on the task before starting the new planning attempt.")?;
        }
    }
    let child_profiles: String = transaction.query_row(
        "SELECT json_group_array(json_object('role',role,'settings_revision',settings_revision,
           'profile_hash',profile_hash))
         FROM (SELECT role,settings_revision,profile_hash FROM trip_attempt_profiles
               WHERE attempt_id=?1 ORDER BY role)",
        params![child],
        |row| row.get(0),
    )?;
    let parent_recheck = recheck.map(|(state, recheck_request, recheck_verdict, closed_reason)| {
        serde_json::json!({"state":state,"review_request_id":recheck_request,
            "verdict":recheck_verdict,"closed_reason":closed_reason})
    });
    let child_budgets: String = transaction.query_row(
        "SELECT json_group_object(review_kind,json_object('allowance',initial_allowance+extension_allowance,'spent',spent))
         FROM review_budgets WHERE attempt_id=?1", [&child], |row| row.get(0))?;
    let child_budgets: serde_json::Value = serde_json::from_str(&child_budgets)?;
    let parent_budgets: serde_json::Value = serde_json::from_str(&parent_budgets)?;
    let child_profiles: serde_json::Value = serde_json::from_str(&child_profiles)?;
    let detail = serde_json::json!({
        "intent_id":intent,"parent_attempt_id":request.attempt_id,"child_attempt_id":child,
        "source_snapshot_id":request.snapshot_id,"candidate_hash":request.candidate_hash,
        "missing_required_checks":missing_checks,
        "terminal_review":{"review_request_id":request.review_request_id,"review_kind":review_kind,
            "verdict":verdict,"role_result_id":request.role_result_id},
        "parent_final_repair_recheck":parent_recheck,
        "parent_review_budgets":parent_budgets,
        "child_review_budgets":child_budgets,
        "child_profiles":child_profiles,
        "reason":reason,"accepted_authority_inherited":false,"plan_approval_carried":false,
        "parent_lifecycle":{"status":"rework_staging","credentials_revoked":true,
            "live_roles_stopping":true},
        "materialization":"pending_parent_quiescence",
    });
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','rework.terminal_replan.created','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            child,
            detail.to_string(),
            now
        ],
    )?;
    Ok((Some(child), detail))
}

fn task_version(transaction: &Transaction<'_>, task_id: &str, expected: i64) -> Result<()> {
    transaction
        .query_row(
            "SELECT id FROM tasks WHERE id=?1 AND version=?2",
            params![task_id, expected],
            |_| Ok(()),
        )
        .optional()?
        .ok_or_else(|| anyhow!("task version is stale"))
}

fn draft_deletion_blocker(connection: &Connection, task_id: &str) -> Result<Option<String>> {
    let (draft, archived, attempted, depended_on, history): (bool, bool, bool, bool, bool) =
        connection.query_row(
            "SELECT lifecycle='backlog', archived_at IS NOT NULL,
         EXISTS(SELECT 1 FROM attempts WHERE task_id=?1),
         EXISTS(SELECT 1 FROM task_dependencies WHERE depends_on_task_id=?1),
         (EXISTS(SELECT 1 FROM trip_runtime_admissions WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM trip_setup_operations WHERE validation_task_id=?1)
          OR EXISTS(SELECT 1 FROM claims WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM restart_candidates WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM permission_requests WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM final_repair_rechecks WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM codex_usage_observations WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM task_comments WHERE task_id=?1))
         FROM tasks WHERE id=?1",
            params![task_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    Ok(if !draft || attempted {
        Some("Only a draft that has never started can be deleted. Keep started work in its task history.".into())
    } else if archived {
        Some("Restore this archived draft before deleting it.".into())
    } else if depended_on {
        Some("Other tasks depend on this draft. Remove those dependencies in each task's Changes tab before deleting it.".into())
    } else if history {
        Some("This draft has saved comments, verification or scheduling history and cannot be deleted. Keep it in task history, or use Archive when available to remove it from the board.".into())
    } else {
        None
    })
}

fn require_task_editable(transaction: &Transaction<'_>, task_id: &str, version: i64) -> Result<()> {
    require_task_state(transaction, task_id, version, &["backlog", "ready"])?;
    let editable: bool = transaction.query_row(
        "SELECT archived_at IS NULL AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=?1) FROM tasks WHERE id=?1",
        params![task_id], |row| row.get(0),
    )?;
    if !editable {
        bail!("Only unstarted tasks can be edited. Restore an archived draft before editing it.")
    }
    Ok(())
}

fn require_task_state(
    transaction: &Transaction<'_>,
    task_id: &str,
    expected: i64,
    allowed: &[&str],
) -> Result<()> {
    let lifecycle: String = transaction
        .query_row(
            "SELECT lifecycle FROM tasks WHERE id=?1 AND version=?2",
            params![task_id, expected],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| anyhow!("task version is stale"))?;
    if !allowed.contains(&lifecycle.as_str()) {
        bail!("task state {lifecycle} does not allow this action")
    }
    Ok(())
}

fn bump_task(transaction: &Transaction<'_>, task_id: &str, expected: i64, now: &str) -> Result<()> {
    if transaction.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, task_id, expected],
    )? != 1
    {
        bail!("task version is stale")
    }
    Ok(())
}

fn apply_review_transition(
    transaction: &Transaction<'_>,
    attempt: &str,
    kind: &str,
    verdict: &str,
    recheck: bool,
    now: &str,
) -> Result<()> {
    let clearing = verdict != "approved";
    // A nonapproving final-repair recheck ends incomplete; it never reopens
    // implementation for another repair or ordinary review.
    let phase = if recheck && clearing {
        "needs_input"
    } else {
        review_transition_phase(kind, verdict)?
    };
    transaction.execute(
        "UPDATE attempts SET phase=?1,
         plan_hash=CASE WHEN ?2 AND ?3='plan' THEN NULL ELSE plan_hash END,
         plan_approved_at=CASE WHEN ?2 AND ?3='plan' THEN NULL ELSE plan_approved_at END,
         candidate_hash=CASE WHEN ?2 THEN NULL ELSE candidate_hash END,
         accepted_snapshot_id=CASE WHEN ?2 THEN NULL ELSE accepted_snapshot_id END,
         updated_at=?4 WHERE id=?5",
        params![phase, clearing, kind, now, attempt],
    )?;
    if clearing {
        crate::store::cancel_queued_candidate_notice(transaction, attempt, now)?;
        transaction.execute(
            "UPDATE controls SET state='superseded',updated_at=?1 WHERE attempt_id=?2 AND kind='transition_proposal' AND state='proposed'",
            params![now, attempt],
        )?;
    }
    Ok(())
}

pub(crate) fn review_transition_phase(kind: &str, verdict: &str) -> Result<&'static str> {
    Ok(match (kind, verdict) {
        ("plan", "approved") => "awaiting_plan_approval",
        ("plan", "request_changes" | "needs_rework") => "planning",
        ("code", "approved") => "checks",
        ("code", "request_changes") => "implementation",
        ("final", "approved") => "manager_handoff",
        ("final", "request_changes") => "implementation",
        (_, "needs_rework") => "needs_input",
        _ => bail!("invalid review transition"),
    })
}

fn result(
    operation_id: &str,
    entity_kind: &str,
    entity_id: String,
    version: Option<i64>,
    state: &str,
) -> OperationResult {
    OperationResult {
        operation_id: operation_id.to_owned(),
        entity_kind: entity_kind.to_owned(),
        entity_id,
        version,
        state: state.to_owned(),
        detail: serde_json::json!({}),
    }
}

fn parse(value: String) -> serde_json::Value {
    serde_json::from_str(&value).unwrap_or(serde_json::Value::String(value))
}

fn json_rows(
    connection: &rusqlite::Connection,
    sql: &str,
    parameter: &str,
) -> Result<Vec<serde_json::Value>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement
        .query_map(params![parameter], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().map(parse).collect())
}

fn json_rows_no_param(
    connection: &rusqlite::Connection,
    sql: &str,
) -> Result<Vec<serde_json::Value>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().map(parse).collect())
}

// This allowlist is shared by search and exact reads. Metadata outside the
// public text-valued plan is deliberately never selected.
const HISTORY_SOURCES_SQL: &str = "WITH sources(kind,id,task_id,attempt_id,created_at,text) AS (
 SELECT 'task',id,id,NULL,created_at,title||char(10)||description||char(10)||
   COALESCE((SELECT group_concat(value,char(10)) FROM json_each(tasks.acceptance_criteria_json) WHERE type='text'),'') FROM tasks
 UNION ALL SELECT 'comment',id,task_id,NULL,created_at,body FROM task_comments
 UNION ALL SELECT 'report',r.id,a.task_id,a.id,r.created_at,r.summary||char(10)||
   COALESCE(CASE WHEN json_type(r.metadata_json,'$.plan')='text' THEN json_extract(r.metadata_json,'$.plan') END,'')
   FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id JOIN attempts a ON a.id=g.attempt_id
 UNION ALL SELECT 'review',r.id,a.task_id,a.id,r.created_at,COALESCE(r.verdict,'')||char(10)||COALESCE(r.feedback,'')
   FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
 UNION ALL SELECT 'explorer_decision',d.id,a.task_id,a.id,d.created_at,d.stage||char(10)||d.trigger||char(10)||CAST(d.activated AS TEXT)
   FROM trip_explorer_decisions d JOIN attempts a ON a.id=d.attempt_id
 UNION ALL SELECT 'result_acceptance',d.id,a.task_id,a.id,d.created_at,COALESCE(d.feedback,'')
   FROM workflow_result_acceptances d JOIN workflow_result_bindings b ON b.id=d.result_binding_id JOIN attempts a ON a.id=b.attempt_id
 UNION ALL SELECT 'rework',r.id,a.task_id,a.id,r.created_at,r.feedback
   FROM rework_intents r JOIN attempts a ON a.id=r.parent_attempt_id
), visible AS (
 SELECT s.*,t.project_id,p.display_name,t.title,t.archived_at IS NOT NULL AS archived
 FROM sources s JOIN tasks t ON t.id=s.task_id JOIN projects p ON p.id=t.project_id
 WHERE p.internal_purpose IS NULL
)";

fn history_kind_name(kind: crate::domain::HistorySourceKind) -> &'static str {
    use crate::domain::HistorySourceKind::*;
    match kind {
        Task => "task",
        Comment => "comment",
        Report => "report",
        Review => "review",
        ExplorerDecision => "explorer_decision",
        ResultAcceptance => "result_acceptance",
        Rework => "rework",
    }
}

pub(crate) fn knowledge_historical_text_in(
    connection: &Connection,
    project: &str,
    key: &crate::domain::HistoricalSourceKey,
) -> Result<String> {
    let sql = format!(
        "{HISTORY_SOURCES_SQL}
        SELECT CASE WHEN length(CAST(text AS BLOB))<=65536 THEN text END
        FROM visible WHERE project_id=?1 AND kind=?2 AND id=?3 AND task_id=?4 AND attempt_id IS ?5"
    );
    let text: Option<Option<String>> = connection
        .query_row(
            &sql,
            params![
                project,
                history_kind_name(key.kind),
                key.id,
                key.task_id,
                key.attempt_id
            ],
            |row| row.get(0),
        )
        .optional()?;
    text.context("The exact historical source is unavailable; select an existing source")?
        .context("This complete source exceeds 64 KiB; select a smaller finding or message instead")
}

pub(crate) fn knowledge_finding_text_in(
    connection: &Connection,
    project: &str,
    parent: &crate::domain::KnowledgeFindingParent,
    field: crate::domain::KnowledgeFindingField,
    index: Option<usize>,
) -> Result<String> {
    use crate::domain::{KnowledgeFindingField as Field, KnowledgeFindingParent as Parent};
    let (document, field_name): (Option<String>, &str) = match parent {
        Parent::Explorer {
            decision_id,
            attempt_id,
        } => {
            let field_name = match field {
                Field::Summary if index.is_none() => "summary",
                Field::Evidence => "evidence",
                _ => bail!("Select an exact Explorer summary or evidence item"),
            };
            let document: Option<Option<String>> = connection.query_row(
                "SELECT CASE WHEN length(CAST(d.outcome_json AS BLOB))<=65536 THEN d.outcome_json END
                 FROM trip_explorer_decisions d JOIN attempts a ON a.id=d.attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                 WHERE d.id=?1 AND a.id=?2 AND t.project_id=?3 AND p.internal_purpose IS NULL",
                params![decision_id, attempt_id, project], |row| row.get(0),
            ).optional()?;
            (document.flatten(), field_name)
        }
        Parent::SingleAgentReview {
            delivery_id,
            role_result_id,
            attempt_id,
        } => {
            if !matches!(field, Field::Findings) || index.is_none() {
                bail!("Select an exact reviewer finding index")
            }
            let document: Option<Option<String>> = connection.query_row(
                "SELECT CASE WHEN length(CAST(r.findings_json AS BLOB))<=65536 THEN r.findings_json END
                 FROM single_agent_review_results r JOIN role_results rr ON rr.id=r.role_result_id
                 JOIN role_generations g ON g.id=rr.role_generation_id JOIN attempts a ON a.id=g.attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                 WHERE r.delivery_id=?1 AND r.role_result_id=?2 AND a.id=?3
                   AND t.project_id=?4 AND p.internal_purpose IS NULL",
                params![delivery_id, role_result_id, attempt_id, project], |row| row.get(0),
            ).optional()?;
            (document.flatten(), "findings")
        }
    };
    let document: serde_json::Value = serde_json::from_str(&document.context(
        "The exact finding parent is missing or exceeds 64 KiB; select a smaller source",
    )?)?;
    let value = if matches!(parent, Parent::SingleAgentReview { .. }) {
        &document
    } else {
        document
            .get(field_name)
            .context("The selected finding field is unavailable")?
    };
    let value = match index {
        Some(index) if index < 256 => value
            .as_array()
            .and_then(|items| items.get(index))
            .context("The selected finding index is unavailable")?,
        Some(_) => bail!("The finding index exceeds its bounded selector"),
        None => value,
    };
    if value.is_null() {
        bail!("The selected finding is unavailable")
    }
    Ok(match value.as_str() {
        Some(text) => text.to_owned(),
        None => serde_json::to_string(value)?,
    })
}
