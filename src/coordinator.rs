use crate::checks::{CheckChanged, CheckFilesUnavailable, CheckObservation};
use crate::delivery::target::gate::{self, Step as TargetStep};
use crate::domain::{
    CurrentInputKind, CurrentInputUnavailableReason, DecisionActionBinding, DecisionControlPolicy,
    DecisionDisposition, DecisionEvidenceState, DecisionExplanation, DecisionNextAction,
    DecisionObservedRevision, DecisionOwner, DecisionOwnership, DecisionPrerequisite,
    DecisionSubject, RoleKind, DECISION_SCHEMA_V1,
};
use crate::operations::{Application, ReworkPreparation, ReworkSource};
use crate::scheduler::run_controls::{checks_held, ChecksHeld};
use crate::store::ProviderFailureHeld;
use crate::workflow::task_access;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

mod failure_containment;
mod final_review;
mod stale_access;
mod target_admission;

#[cfg(test)]
pub(crate) use final_review::advance as advance_to_final_review;

use stale_access::pause_one_stale_task;

#[cfg(test)]
use failure_containment::record_coordinator_failure;
pub(crate) use failure_containment::{
    coordinator_hold_absent, coordinator_hold_open, hold_failed_subject, open_tick_deferral,
    shared_infrastructure_failure, subject_failure, StepEffect, SubjectStep, TickDeferral,
};
use failure_containment::{
    dispose_coordinator_failures, open_coordinator_failure, release_one_settled_hold,
};
pub use failure_containment::{record_tick_deferred, record_tick_recovered, TickSubject};

/// Executes at most one durable workflow action. The foreground server calls this
/// repeatedly; the public scheduler command calls the same seam for deterministic
/// inspection and capability exercises. A step that fails for one identified
/// attempt holds that attempt and ends the tick; other work continues on later
/// ticks.
pub fn tick(app: &Application) -> Result<serde_json::Value> {
    tick_steps(app).or_else(|error| hold_failed_subject(app, error))
}

fn tick_steps(app: &Application) -> Result<serde_json::Value> {
    if let Some(value) =
        reconcile_one_setup_retained_first_turn_stop_timeout(&app.store, &app.supervisor)?
    {
        return Ok(value);
    }
    let inventory = app.supervisor.reconcile_inventory()?;
    crate::permissions::expire_deadlines(&app.store)?;
    if let Some(value) = app.settle_one_provider_check()? {
        return Ok(value);
    }
    if !app.dispatch_enabled() {
        return Ok(serde_json::json!({"action":"draining","status":app.drain_status()?}));
    }
    if let Some(value) = crate::trip::reconcile_integration_dispatch(&app.store, None)? {
        return Ok(value);
    }
    if let crate::supervisor::ProcessInventory::Unavailable(cause) = inventory {
        return process_independent_control(app, cause);
    }
    if let Some(value) = pause_one_stale_task(&app.store)? {
        return Ok(value);
    }
    if let Some(value) = release_one_check_obligation_hold(&app.store)? {
        return Ok(value);
    }
    if let Some(value) = release_one_settled_hold(&app.store)? {
        return Ok(value);
    }
    if let Some(value) = app.dispatch_one_provider_check()? {
        return Ok(value);
    }
    if let Some(value) = advance_one_single_agent_attempt(app)? {
        return Ok(value);
    }
    if let Some(value) = reconcile_one_codex_stop_idle(app)? {
        return Ok(value);
    }
    if let Some(value) = quiesce_one_resolved_implementer_turn(app)? {
        return Ok(value);
    }
    if let Some(value) = quiesce_one_completed_probe_report(app)? {
        return Ok(value);
    }
    if let Some(value) = complete_one_setup_retained_first_turn(app)? {
        return Ok(value);
    }
    let mut control_waits = ControlWaits::default();
    if let Some(value) = process_one_manager_control(app, &mut control_waits)? {
        return Ok(value);
    }
    if let Some(value) = app.auto_resume_one(&control_waits.deferred_attempts)? {
        return Ok(value);
    }
    if let Some(value) = quiesce_retired_attempt_role(app)? {
        return Ok(value);
    }
    if let Some(value) = process_one_control(app, true, &mut control_waits)? {
        return served_control(app, value);
    }
    if let Some(value) = advance_one_switch(app, &mut control_waits)? {
        return Ok(value);
    }
    if let Some(value) = reserve_one_report_reminder(app, &control_waits.deferred_attempts)? {
        return Ok(value);
    }
    if let Some(value) = retry_one_guidance(app, &control_waits.deferred_attempts)? {
        if value
            .get("engine_generated")
            .and_then(|value| value.as_bool())
            == Some(true)
            && value
                .get("report_reminder")
                .and_then(|value| value.as_bool())
                != Some(true)
            && !matches!(
                value.get("state").and_then(|value| value.as_str()),
                Some("queued" | "cancelled")
            )
        {
            if let Some(attempt) = value.get("attempt_id").and_then(|value| value.as_str()) {
                mark_attempt_served_for(app, attempt, &value)?;
            }
        }
        return Ok(value);
    }
    if let Some(value) = retry_one_rework(app, &control_waits.deferred_attempts)? {
        return Ok(value);
    }
    if let Some(value) =
        supersede_stale_blocked_results_excluding(&app.store, &control_waits.deferred_attempts)?
    {
        return Ok(value);
    }
    if let Some(value) =
        reconcile_superseded_role_hold_excluding(&app.store, &control_waits.deferred_attempts)?
    {
        return Ok(value);
    }
    let mut visible_wait: Option<(serde_json::Value, DecisionExplanation)> = None;
    let mut fallback_decision: Option<DecisionExplanation> = None;
    let attempt_ids = active_attempts(app)?
        .into_iter()
        .map(|attempt| attempt.id)
        .collect::<Vec<_>>();
    for attempt_id in attempt_ids {
        if control_waits.is_deferred(&attempt_id) {
            continue;
        }
        let Some((attempt, evaluated)) = classify_attempt_for_tick(app, &attempt_id)? else {
            continue;
        };
        let AttemptDecision {
            legacy,
            explanation,
            flow,
            advance,
        } = evaluated;
        match flow {
            AttemptDecisionFlow::Skip => {
                if matches!(advance, AttemptAdvance::TargetHold) {
                    if let Some(value) = target_admission::settle(app, &attempt)? {
                        return Ok(value);
                    }
                    if visible_wait.is_none() {
                        visible_wait = Some((legacy, explanation));
                    }
                    continue;
                }
                if explanation.reason_code == "workflow.manager_control_active"
                    && visible_wait.is_none()
                {
                    visible_wait = Some((legacy, explanation));
                } else if fallback_decision.is_none() {
                    fallback_decision = Some(explanation);
                }
                continue;
            }
            AttemptDecisionFlow::Observe => {}
        }
        let effect = advance.effect();
        let causal = serde_json::json!({"phase":attempt.phase,"advance":advance.label()});
        let advance_failure = |error: anyhow::Error| {
            subject_failure(
                error,
                &attempt.id,
                SubjectStep::AttemptAdvance,
                effect,
                causal.clone(),
            )
        };
        let advanced = match advance {
            AttemptAdvance::None | AttemptAdvance::TargetHold => Ok(legacy),
            AttemptAdvance::DispatchExplorer {
                decision_id,
                prompt,
            } => match app.dispatch_explorer(&attempt.id, &decision_id, &prompt) {
                Ok(launch) => Ok(
                    serde_json::json!({"action":"explorer_dispatched","attempt_id":attempt.id,"session_id":launch.session_id}),
                ),
                Err(error) if format!("{error:#}").contains("profile change pending") => Ok(
                    serde_json::json!({"action":"waiting","for":"role_profile_change","attempt_id":attempt.id,"role":RoleKind::Explorer}),
                ),
                Err(error) => Err(error),
            },
            AttemptAdvance::QuiesceExplorer { session_id } => {
                app.interrupt_completed_role(&session_id)
                    .map_err(&advance_failure)?;
                Ok(
                    serde_json::json!({"action":"completed_explorer_interrupt","attempt_id":attempt.id,"session_id":session_id}),
                )
            }
            AttemptAdvance::ConsumeBlockedResult => Ok(consume_blocked_result(app, &attempt.id)
                .map_err(&advance_failure)?
                .unwrap_or(legacy)),
            AttemptAdvance::Planning(selection) => advance_planning(app, &attempt, selection),
            AttemptAdvance::SupersedeUnapprovedPlan { result_id } => {
                supersede_unapproved_plan(app, &attempt, &result_id)
            }
            AttemptAdvance::TaskApproval(approval) => {
                advance_task_approval(app, &attempt, approval)
            }
            AttemptAdvance::Review(selection) => advance_review(app, &attempt, selection),
            AttemptAdvance::Implementation(selection) => {
                advance_implementation(app, &attempt, selection)
            }
            AttemptAdvance::Checks(selection) => advance_checks(app, &attempt, selection),
            AttemptAdvance::Handoff(selection) => advance_handoff(app, &attempt, selection),
        };
        let value = match advanced {
            Ok(value) => value,
            Err(error) if gate::held(&error) => {
                let held = target_admission::hold(
                    &attempt,
                    gate::poll(&*app.store.lock()?, &attempt.id, TargetStep::FreshWork),
                );
                if let Some(value) = target_admission::settle(app, &attempt)? {
                    return Ok(value);
                }
                if visible_wait.is_none() {
                    visible_wait = Some((held.legacy, held.explanation));
                }
                continue;
            }
            Err(error) if error.is::<ChecksHeld>() || error.is::<CheckChanged>() => continue,
            Err(error) if ProviderFailureHeld::in_error(&error).is_some() => {
                let refreshed = refreshed_attempt_decision(app, &attempt.id)?;
                if fallback_decision.is_none() {
                    fallback_decision = refreshed;
                }
                continue;
            }
            Err(error) if format!("{error:#}").contains("capacity") => {
                let refreshed = refreshed_attempt_decision(app, &attempt.id)?;
                if fallback_decision.is_none() {
                    fallback_decision = refreshed;
                }
                continue;
            }
            Err(error) if format!("{error:#}").contains("attempt is not dispatchable") => {
                let refreshed = refreshed_attempt_decision(app, &attempt.id)?;
                if fallback_decision.is_none() {
                    fallback_decision = refreshed;
                }
                continue;
            }
            Err(error)
                if error.is::<crate::trip::UnverifiedRoleProfile>()
                    || error.is::<crate::providers::ProviderFilesChanged>()
                    || format!("{error:#}").contains("capability") =>
            {
                let manager = error
                    .chain()
                    .any(|cause| cause.to_string() == MANAGER_RESUME_UNAVAILABLE);
                let reason = if manager {
                    "manager_resume_unavailable"
                } else {
                    "agent_profile_unverified"
                };
                set_attention(
                    app,
                    &attempt.task_id,
                    &attempt.id,
                    "blocked",
                    AttentionHold {
                        code: reason,
                        message: if manager {
                            "The previous Manager session can’t resume. Verify the Manager profile, then use Change manager after the previous session stops.".into()
                        } else {
                            "AgentPane needs to check this team again. Review the task and check provider access before continuing.".into()
                        },
                    },
                )
                .map_err(&advance_failure)?;
                serde_json::json!({
                    "action":"held",
                    "hold_recorded":true,
                    "reason":reason,
                    "attempt_id":attempt.id,
                })
            }
            Err(error) => return Err(advance_failure(error)),
        };
        if is_committed_action(&value) {
            mark_attempt_served_for(app, &attempt.id, &value)?;
            return Ok(value);
        }
        let explanation = refreshed_attempt_decision(app, &attempt.id)?.unwrap_or_else(|| {
            unknown_phase_decision(&attempt, Vec::new(), "workflow.attempt_no_longer_active")
                .explanation
        });
        if legacy_wait_is_visible(&value) {
            if visible_wait.is_none() {
                visible_wait = Some((value, explanation));
            }
        } else if fallback_decision.is_none() {
            fallback_decision = Some(explanation);
        }
    }
    let scheduler = app.scheduler.claim_next_with_decision()?;
    if let Some(plan) = scheduler.plan {
        return Ok(
            serde_json::json!({"action":"workspace_created","task_id":plan.task_id,"attempt_id":plan.attempt_id}),
        );
    }
    if let Some(value) = control_waits.first_wait {
        return Ok(value);
    }
    if let Some((legacy, explanation)) = visible_wait {
        return attach_decision(legacy, &explanation);
    }
    if let Some(explanation) = fallback_decision {
        return attach_decision(serde_json::json!({"action":"idle"}), &explanation);
    }
    if let Some(explanation) = scheduler.decision {
        return attach_decision(serde_json::json!({"action":"idle"}), &explanation);
    }
    Ok(serde_json::json!({"action":"idle"}))
}

pub(crate) fn reconcile_one_setup_retained_first_turn_stop_timeout(
    store: &crate::store::Store,
    supervisor: &crate::supervisor::Supervisor,
) -> Result<Option<serde_json::Value>> {
    let Some(receipt) = store.setup_retained_first_turn_stop_timeout_candidate()? else {
        return Ok(None);
    };
    // Observing a timed-out stop only records state; it never signals again.
    let outcome = supervisor
        .reconcile_setup_retained_first_turn_stop_timeout(&receipt)
        .map_err(|error| {
            subject_failure(
                error,
                &receipt.attempt_id,
                SubjectStep::SetupStopTimeout,
                StepEffect::None,
                serde_json::json!({"session_id":receipt.session_id}),
            )
        })?;
    Ok(match outcome {
        crate::supervisor::SetupRetainedFirstTurnStopTimeoutOutcome::Quiescent => {
            Some(serde_json::json!({
                "action":"setup_retained_first_turn_stop_quiescent",
                "session_id":receipt.session_id,
                "state":"exited",
                "automatic_resignal":false
            }))
        }
        crate::supervisor::SetupRetainedFirstTurnStopTimeoutOutcome::TimedOut => {
            Some(serde_json::json!({
                "action":"setup_retained_first_turn_stop_timed_out",
                "session_id":receipt.session_id,
                "state":"recovery_required",
                "automatic_resignal":false
            }))
        }
        crate::supervisor::SetupRetainedFirstTurnStopTimeoutOutcome::Stale => None,
    })
}

fn reconcile_one_codex_stop_idle(app: &Application) -> Result<Option<serde_json::Value>> {
    let receipt = {
        let connection = app.store.lock()?;
        crate::store::eligible_codex_stop_idle_reconciliation(&connection, None)?
    };
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if !matches!(
        app.retained_session_native_idle_ready(&receipt.session_id),
        Ok(true)
    ) {
        return Ok(None);
    }
    let marked = app.store.mark_codex_stop_idle_candidate(&receipt).map_err(|error| {
        subject_failure(
            error,
            &receipt.attempt_id,
            SubjectStep::CodexStopReconciliation,
            StepEffect::None,
            serde_json::json!({"session_id":receipt.session_id,"stop_event_rowid":receipt.stop_rowid}),
        )
    })?;
    if !marked {
        return Ok(None);
    }
    Ok(Some(serde_json::json!({
        "action":"codex_stop_idle_reconciled",
        "scope":receipt.scope,
        "attempt_id":receipt.attempt_id,
        "accepted_result_id":receipt.accepted_result_id,
        "session_id":receipt.session_id,
        "role_generation_id":receipt.generation_id,
        "transcript_epoch":receipt.transcript_epoch,
        "stop_event_rowid":receipt.stop_rowid,
        "state":"idle_candidate",
        "completion_inferred":false
    })))
}

fn quiesce_one_resolved_implementer_turn(app: &Application) -> Result<Option<serde_json::Value>> {
    let receipt = {
        let connection = app.store.lock()?;
        crate::store::eligible_resolved_implementer_turn(&connection, None)?
    };
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if !matches!(
        app.retained_session_native_idle_ready(&receipt.session_id),
        Ok(true)
    ) {
        return Ok(None);
    }
    let stopped = app.interrupt_resolved_implementer(&receipt).map_err(|error| {
        subject_failure(error, &receipt.attempt_id, SubjectStep::AttemptAdvance, StepEffect::Possible,
            serde_json::json!({"operation":"resolved_implementer_stop","session_id":receipt.session_id,
                "transcript_epoch":receipt.transcript_epoch,"stop_event_rowid":receipt.stop_rowid}))
    })?;
    if !stopped {
        return Ok(None);
    }
    Ok(Some(serde_json::json!({
        "action":"quiescing_resolved_implementer_turn","attempt_id":receipt.attempt_id,
        "session_id":receipt.session_id,"accepted_result_id":receipt.accepted_result_id,
        "replacement_started":false
    })))
}

fn quiesce_one_completed_probe_report(app: &Application) -> Result<Option<serde_json::Value>> {
    stop_one_completed_probe(
        &app.store,
        |id| app.retained_session_native_idle_ready(id),
        |receipt| app.interrupt_completed_probe_report(receipt),
    )
}

pub(crate) fn stop_one_completed_probe(
    store: &crate::store::Store,
    mut native_idle: impl FnMut(&str) -> Result<bool>,
    mut interrupt: impl FnMut(&crate::store::StoppedTurnReceipt) -> Result<bool>,
) -> Result<Option<serde_json::Value>> {
    // Release the database lock before native inspection. Reservation rechecks
    // each exact receipt, and new candidates wait for the next tick.
    let receipts = {
        let connection = store.lock()?;
        crate::store::eligible_completed_probe_reports(&connection)?
    };
    for receipt in receipts {
        match native_idle(&receipt.session_id) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                tracing::warn!(session_id = %receipt.session_id, error = %error, "could not verify completed probe idle");
                continue;
            }
        }
        let stopped = interrupt(&receipt).map_err(|error| {
            subject_failure(error, &receipt.attempt_id, SubjectStep::AttemptAdvance, StepEffect::Possible,
                serde_json::json!({"operation":"completed_probe_report_stop","session_id":receipt.session_id,
                    "transcript_epoch":receipt.transcript_epoch,"stop_event_rowid":receipt.stop_rowid}))
        })?;
        if stopped {
            return Ok(Some(serde_json::json!({
                "action":if receipt.scope == "runtime_report" { "quiescing_completed_runtime_report" } else { "quiescing_completed_setup_report" },"attempt_id":receipt.attempt_id,
                "session_id":receipt.session_id,"accepted_result_id":receipt.accepted_result_id,
                "replacement_started":false
            })));
        }
    }
    Ok(None)
}

fn complete_one_setup_retained_first_turn(app: &Application) -> Result<Option<serde_json::Value>> {
    let receipt = {
        let connection = app.store.lock()?;
        crate::store::eligible_setup_retained_first_turn_stop(&connection, None)?
    };
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if !matches!(
        app.retained_session_native_idle_ready(&receipt.session_id),
        Ok(true)
    ) {
        return Ok(None);
    }
    let outcome = app.request_setup_retained_first_turn_stop(&receipt).map_err(|error| {
        subject_failure(
            error,
            &receipt.attempt_id,
            SubjectStep::SetupFirstTurnStop,
            StepEffect::Possible,
            serde_json::json!({"session_id":receipt.session_id,"stop_event_rowid":receipt.stop_rowid}),
        )
    })?;
    if outcome == crate::supervisor::InterruptOutcome::Stale {
        return Ok(None);
    }
    Ok(Some(serde_json::json!({
        "action":if outcome == crate::supervisor::InterruptOutcome::Requested {
            "setup_retained_first_turn_stop_requested"
        } else {
            "setup_retained_first_turn_stop_already_requested"
        },
        "session_id":receipt.session_id,
        "role_generation_id":receipt.generation_id,
        "transcript_epoch":receipt.transcript_epoch,
        "stop_event_rowid":receipt.stop_rowid,
        "state":"interrupt_requested",
        "resume_spent":false,
        "replacement_control_created":false,
        "signal_attempted":outcome == crate::supervisor::InterruptOutcome::Requested
    })))
}

fn quiesce_retired_attempt_role(app: &Application) -> Result<Option<serde_json::Value>> {
    let retired = {
        let connection = app.store.lock()?;
        connection.query_row(
            &format!("SELECT s.id,a.id,rg.role FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id JOIN attempts a ON a.id=rg.attempt_id WHERE a.status IN ('done','cancelled','rework_staging','reworked') AND s.status='running' AND {} ORDER BY s.created_at LIMIT 1", coordinator_hold_absent("a.id")),
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
        ).optional()?
    };
    let Some((session, attempt, role)) = retired else {
        return Ok(None);
    };
    app.supervisor.interrupt(&session).map_err(|error| {
        subject_failure(
            error,
            &attempt,
            SubjectStep::RetiredRoleInterrupt,
            StepEffect::Possible,
            serde_json::json!({"session_id":session,"role":role}),
        )
    })?;
    Ok(Some(
        serde_json::json!({"action":"retired_role_interrupt","session_id":session,"attempt_id":attempt,"role":role}),
    ))
}

#[derive(Clone, PartialEq)]
struct Attempt {
    id: String,
    task_id: String,
    project_id: String,
    phase: String,
    status: String,
    attention: String,
    task_version: i64,
    configuration_revision: i64,
    selected_checks_revision: i64,
    title: String,
    description: String,
    criteria: serde_json::Value,
    plan_hash: Option<String>,
    candidate_hash: Option<String>,
}

struct LaneDispatch {
    lane_key: String,
    profile_session: String,
    prompt_context: serde_json::Value,
}

struct ImplementationLaneState {
    configured: i64,
    unyielded: i64,
    integration: Option<IntegrationRequest>,
}

enum IntegrationRequest {
    Dispatchable { request_id: String, capsule: String },
    Uncertain { request_id: String },
    Dispatched,
}

const INTEGRATION_READY_NOTICE: &str = "All required implementation lanes have accepted persisted yield receipts and their exact current writers are positively quiescent. The exact ordered integration request can now proceed through request-integration; do not fabricate a request, report, or approval.";
pub(crate) const CANDIDATE_FROZEN_NOTICE: &str =
    "Implementation candidate is frozen. Inspect the evidence and propose phase code_review.";
const CONFORMANCE_NOTICE: &str = "Required checks are current. Load current role context and submit exact candidate-bound manager conformance after confirming every required lane is yielded and writer-quiescent. Do not fabricate evidence or clear a human hold.";
const FINAL_EXPLORER_NOTICE: &str = "Manager conformance is current. Load current role context and record the exact candidate-bound final Explorer activation decision. Do not bypass an activated Explorer or any human authorization gate.";

fn active_attempts(app: &Application) -> Result<Vec<Attempt>> {
    let connection = app.store.lock()?;
    active_attempts_from_connection(&connection)
}

fn active_attempts_from_connection(connection: &Connection) -> Result<Vec<Attempt>> {
    attempts_from_connection(connection, false)
}

/// The review-phase decision for one attempt, without the earlier readiness
/// gates, so unit tests can observe how a review is classified.
#[cfg(test)]
pub(crate) fn review_decision_for_tests(
    connection: &Connection,
    attempt_id: &str,
) -> DecisionExplanation {
    let attempt = attempts_from_connection(connection, true)
        .unwrap()
        .into_iter()
        .find(|attempt| attempt.id == attempt_id)
        .unwrap();
    evaluate_review(connection, &attempt, Vec::new())
        .unwrap()
        .explanation
}

fn attempts_from_connection(
    connection: &Connection,
    include_skipped: bool,
) -> Result<Vec<Attempt>> {
    // Automatic classification skips a held attempt before its fallible audit; projections keep it.
    let mut statement = connection.prepare(&format!(
        "SELECT a.id,a.task_id,t.project_id,a.phase,a.status,t.attention,t.version,
                a.configuration_revision,a.selected_checks_revision,t.title,t.description,
                t.acceptance_criteria_json,a.plan_hash,a.candidate_hash
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         WHERE t.lifecycle IN ('in_progress','validation','awaiting_review')
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings run
             WHERE run.attempt_id=a.id AND run.family='single_agent')
           AND (?1=1 OR {})
           AND (a.status IN ('running','workspace_reserved','needs_input')
             OR (?1=1 AND a.status='materialization_pending'
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=a.task_id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
               AND EXISTS(SELECT 1 FROM rework_intents ri WHERE ri.new_attempt_id=a.id
                 AND ri.state NOT IN ('completed','cancelled')))
             OR (?1=1 AND a.status='restart_parked'
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=a.task_id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1))
             OR (a.status IN ('held','needs_recovery')
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=a.task_id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
               AND (?1=1 OR t.attention!='none'
                 OR EXISTS(SELECT 1 FROM restart_candidates candidate
                   WHERE candidate.attempt_id=a.id
                     AND candidate.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
                 OR EXISTS(SELECT 1 FROM controls control WHERE control.attempt_id=a.id
                   AND control.kind IN ('manager_stop','manager_change')
                   AND control.state NOT IN ('finished','cancelled','superseded','rejected')))))
         ORDER BY COALESCE(a.last_coordinator_at,''),a.created_at",
        coordinator_hold_absent("a.id")
    ))?;
    let rows = statement
        .query_map(params![include_skipped], |row| {
            Ok(Attempt {
                id: row.get(0)?,
                task_id: row.get(1)?,
                project_id: row.get(2)?,
                phase: row.get(3)?,
                status: row.get(4)?,
                attention: row.get(5)?,
                task_version: row.get(6)?,
                configuration_revision: row.get(7)?,
                selected_checks_revision: row.get(8)?,
                title: row.get(9)?,
                description: row.get(10)?,
                criteria: serde_json::from_str(&row.get::<_, String>(11)?).unwrap_or_default(),
                plan_hash: row.get(12)?,
                candidate_hash: row.get(13)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AttemptDecisionFlow {
    Skip,
    Observe,
}

enum AttemptAdvance {
    TargetHold,
    None,
    DispatchExplorer { decision_id: String, prompt: String },
    QuiesceExplorer { session_id: String },
    ConsumeBlockedResult,
    SupersedeUnapprovedPlan { result_id: String },
    TaskApproval(TaskApproval),
    Planning(PlanningSelection),
    Review(ReviewSelection),
    Implementation(ImplementationSelection),
    Checks(ChecksSelection),
    Handoff(HandoffSelection),
}

enum TaskApproval {
    Plan(String),
    Implementation(String),
}

impl AttemptAdvance {
    fn label(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::TargetHold => "target_hold",
            Self::DispatchExplorer { .. } => "dispatch_explorer",
            Self::QuiesceExplorer { .. } => "quiesce_explorer",
            Self::ConsumeBlockedResult => "consume_blocked_result",
            Self::SupersedeUnapprovedPlan { .. } => "supersede_unapproved_plan",
            Self::TaskApproval(TaskApproval::Plan(_)) => "task_plan_approval",
            Self::TaskApproval(TaskApproval::Implementation(_)) => {
                "task_implementation_authorization"
            }
            Self::Planning(_) => "planning",
            Self::Review(_) => "review",
            Self::Implementation(_) => "implementation",
            Self::Checks(_) => "checks",
            Self::Handoff(_) => "handoff",
        }
    }

    /// Only pure database transitions cannot have started an external effect.
    fn effect(&self) -> StepEffect {
        match self {
            Self::None
            | Self::TargetHold
            | Self::ConsumeBlockedResult
            | Self::SupersedeUnapprovedPlan { .. }
            | Self::TaskApproval(_) => StepEffect::None,
            Self::DispatchExplorer { .. }
            | Self::QuiesceExplorer { .. }
            | Self::Planning(_)
            | Self::Review(_)
            | Self::Implementation(_)
            | Self::Checks(_)
            | Self::Handoff(_) => StepEffect::Possible,
        }
    }
}

enum PlanningSelection {
    FreezePlan,
    QuiesceCompletedManager { session_id: String },
    NotifyManagerOfExplorerEvidence { decision_id: String },
    WaitForManagerPlan,
    DispatchManager,
    ProviderHeld(ProviderFailureHeld),
    ApplyManagerProposal,
    WaitForManagerProposal,
}

struct ReviewSelection {
    kind: &'static str,
    role: RoleKind,
    action: ReviewAction,
}

enum ReviewAction {
    QuiesceCompleted {
        session_id: String,
    },
    ConsumeResult,
    ReconcileUnanswered(crate::review::UnansweredReview),
    Dispatch,
    CloseUnansweredRecheck {
        request_id: String,
    },
    Wait {
        request_id: String,
        state: String,
    },
    /// Newer reviewer settings exist but cannot be applied yet; no request is
    /// launched for the replaced settings meanwhile.
    WaitForProfileChange {
        boundary: &'static str,
        message: String,
        needs_person: bool,
        settings_revision: i64,
    },
    ProviderHeld(ProviderFailureHeld),
}

enum ImplementationSelection {
    ApplyManagerProposal,
    WaitForManagerStop {
        session_id: String,
    },
    DispatchManager,
    WaitForLaneAdmission {
        reviewed_lanes: usize,
    },
    HandleYieldedWriter(YieldedLaneWriterState),
    DispatchLane {
        dispatch: LaneDispatch,
        configured: i64,
        unyielded: i64,
    },
    WaitForRequiredYields {
        configured: i64,
        unyielded: i64,
    },
    NotifyIntegrationReady,
    RepairHandoffBlocked {
        notice: String,
        notify: bool,
    },
    WaitForIntegrationRequest {
        configured: i64,
    },
    HoldUncertainIntegrationDispatch {
        request_id: String,
    },
    DispatchIntegration {
        request_id: String,
        capsule: String,
    },
    QuiesceCompletedImplementer {
        session_id: String,
    },
    WaitForImplementerStop {
        session_id: String,
    },
    FreezeCandidate,
    DispatchImplementer,
    ProviderHeld(ProviderFailureHeld),
    StopManagerForCandidate,
    WaitForManagerTransition,
}

enum ChecksSelection {
    MissingCandidate,
    CheckFailed {
        check_id: String,
        status: String,
        run: String,
        observed: CheckObservation,
    },
    RunCheck {
        check_id: String,
        observed: CheckObservation,
    },
    NoSelectedChecks(CheckObservation),
    CheckExecutionUnsettled {
        check_id: String,
        run: String,
        message: String,
    },
    WaitForManagerStop {
        session_id: String,
    },
    DispatchConformanceManager,
    StopManagerForConformance,
    ConformanceMissing,
    DispatchFinalExplorerManager,
    StopManagerForFinalExplorer,
    WaitForFinalExplorerDecision,
    WaitForActivatedExplorer,
    ProviderHeld(ProviderFailureHeld),
    Complete(ManagerCompletionBoundary, CheckObservation),
}

enum HandoffSelection {
    Complete(ManagerCompletionBoundary),
    WaitForManagerStop { session_id: String },
    DispatchManager,
    ProviderHeld(ProviderFailureHeld),
    StopManager,
    WaitForManagerHandoff,
}

struct AttemptDecision {
    legacy: serde_json::Value,
    explanation: DecisionExplanation,
    flow: AttemptDecisionFlow,
    advance: AttemptAdvance,
}

/// Running attempts whose current decision waits on a manager turn, which
/// presupposes a live manager session. Every other selection is excluded.
pub(crate) fn attempts_waiting_on_manager_turn(
    connection: &Connection,
) -> Result<std::collections::HashSet<String>> {
    let mut statement = connection.prepare(
        "SELECT a.id FROM attempts a JOIN tasks t ON t.id=a.task_id
         WHERE a.status='running' AND t.archived_at IS NULL
           AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                     ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
    )?;
    let current = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    let mut waiting = std::collections::HashSet::new();
    for attempt in attempts_from_connection(connection, true)? {
        if !current.contains(&attempt.id) {
            continue;
        }
        if matches!(
            evaluate_attempt(connection, &attempt)?.advance,
            AttemptAdvance::Planning(
                PlanningSelection::WaitForManagerPlan | PlanningSelection::WaitForManagerProposal
            ) | AttemptAdvance::Implementation(ImplementationSelection::WaitForManagerTransition)
                | AttemptAdvance::Handoff(HandoffSelection::WaitForManagerHandoff)
        ) {
            waiting.insert(attempt.id);
        }
    }
    Ok(waiting)
}

#[derive(Clone, Copy)]
pub(crate) enum DecisionRead {
    Full,
    DesktopPoll,
}

impl DecisionRead {
    fn access_blocked(self, db: &Connection, attempt: &str) -> Result<bool> {
        match self {
            Self::Full => Ok(!task_access::can_advance_in(db, attempt)?),
            Self::DesktopPoll => task_access::poll_blocked_in(db, attempt),
        }
    }

    fn readiness(self, db: &Connection, attempt: &str) -> Result<()> {
        match self {
            Self::Full => crate::trip::require_attempt_ready(db, attempt, None),
            Self::DesktopPoll => {
                crate::trip::require_attempt_ready_state(db, attempt, None)?;
                crate::trip::verify_policy_files(db, attempt)
            }
        }
    }
}

pub(crate) fn read_only_decisions(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    read: DecisionRead,
) -> Result<Vec<DecisionExplanation>> {
    let mut decisions = attempts_from_connection(connection, true)?
        .into_iter()
        .map(|attempt| Ok(evaluate_attempt_for(connection, &attempt, read)?.explanation))
        .collect::<Result<Vec<_>>>()?;
    decisions.extend(single_agent_decisions(connection, bundles, read)?);
    decisions.extend(crate::recovery::read_only_restart_decisions(
        connection, bundles,
    )?);
    Ok(decisions)
}

/// The current decision of each Single agent run: the step the coordinator
/// would take next, or the person's decision the run waits on, offered only
/// when its command's own predicate holds.
fn single_agent_decisions(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    read: DecisionRead,
) -> Result<Vec<DecisionExplanation>> {
    let attempts = {
        let mut statement = connection.prepare(
            "SELECT a.id,a.task_id,t.project_id,a.phase,a.status,t.attention,t.version,
                    a.configuration_revision,a.selected_checks_revision,t.title,t.description,
                    t.acceptance_criteria_json,a.plan_hash,a.candidate_hash
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             WHERE t.lifecycle IN ('in_progress','awaiting_review') AND t.archived_at IS NULL
               AND a.status IN ('running','needs_input','needs_recovery','held','materialization_pending','workspace_reserved')
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
             ORDER BY a.created_at",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok(Attempt {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    project_id: row.get(2)?,
                    phase: row.get(3)?,
                    status: row.get(4)?,
                    attention: row.get(5)?,
                    task_version: row.get(6)?,
                    configuration_revision: row.get(7)?,
                    selected_checks_revision: row.get(8)?,
                    title: row.get(9)?,
                    description: row.get(10)?,
                    criteria: serde_json::from_str(&row.get::<_, String>(11)?).unwrap_or_default(),
                    plan_hash: row.get(12)?,
                    candidate_hash: row.get(13)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut decisions = Vec::new();
    for attempt in attempts {
        let controls = crate::workflow::ordinary_control_policy(
            connection,
            &attempt.task_id,
            Some(&attempt.id),
        )?;
        let mut decision = single_agent_decision(connection, bundles, &attempt, &controls, read)?;
        decision.explanation.control_policy.allowed_controls = controls;
        decisions.push(decision.explanation);
    }
    Ok(decisions)
}

fn single_agent_decision(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt: &Attempt,
    controls: &[String],
    read: DecisionRead,
) -> Result<AttemptDecision> {
    let legacy =
        serde_json::json!({"action":"waiting","attempt_id":attempt.id,"workflow":"single_agent"});
    if let Some((recovery_id, operation, effect)) =
        open_coordinator_failure(connection, &attempt.id)?
    {
        return Ok(blocked_attempt_decision(
            attempt,
            "workflow.coordinator_failure_hold",
            DecisionDisposition::Held,
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"recovery_id":recovery_id,"operation":operation,"effect_certainty":effect}),
            Some("An automatic step for this run failed, so AgentPane stopped advancing it. Open the task's recovery item to retry that step or cancel the task.".into()),
            Vec::new(),
            legacy,
            AttemptDecisionFlow::Skip,
            Some(DecisionNextAction {
                operation: "resolve_recovery".into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: DecisionActionBinding {
                    recovery_id: Some(recovery_id),
                    ..attempt_binding(attempt)
                },
                accounting_note: None,
            }),
            vec!["resolve_recovery".into()],
        ));
    }
    let run = crate::workflow::task_workflow_projection(connection, &attempt.task_id, bundles)?
        .and_then(|workflow| workflow.run)
        .filter(|run| run.attempt_id == attempt.id);
    let human_action = run.as_ref().and_then(|run| {
        [
            "resume_run",
            "authorize_check",
            "accept_result",
            "request_rework",
        ]
        .into_iter()
        .find(|action| {
            run.available_actions
                .iter()
                .any(|available| available == action)
        })
    });
    let human_action = human_action.or_else(|| {
        (attempt.attention == "paused" && controls.iter().any(|control| control == "continue"))
            .then_some("continue")
    });
    let stage_reason = run.as_ref().map(|run| run.stage_reason.clone());
    let waiting_on_person = |reason_code: &str, message: Option<String>| {
        blocked_attempt_decision(
            attempt,
            reason_code,
            DecisionDisposition::Held,
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"phase":attempt.phase,"status":attempt.status}),
            message,
            Vec::new(),
            legacy.clone(),
            AttemptDecisionFlow::Skip,
            human_action.map(|operation| DecisionNextAction {
                operation: operation.into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: attempt_binding(attempt),
                accounting_note: None,
            }),
            human_action.into_iter().map(str::to_owned).collect(),
        )
    };
    let waiting = |code: &str, owner: DecisionOwner, message: &str| {
        blocked_attempt_decision(
            attempt,
            code,
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            owner,
            serde_json::json!({"phase":attempt.phase}),
            Some(message.into()),
            Vec::new(),
            legacy.clone(),
            AttemptDecisionFlow::Observe,
            None,
            Vec::new(),
        )
    };
    match attempt.status.as_str() {
        "running" if attempt.attention == "pause_requested" => {
            return Ok(waiting(
                "workflow.task_attention_required",
                DecisionOwner::Service,
                "Waiting for the agent and its checks to stop.",
            ))
        }
        "running" => {}
        "materialization_pending" | "workspace_reserved" => {
            return Ok(waiting(
                "workflow.single_agent.preparing_workspace",
                DecisionOwner::Service,
                if attempt.status == "materialization_pending" {
                    stage_reason
                        .as_deref()
                        .unwrap_or("Waiting to prepare the workspace for requested changes.")
                } else {
                    "AgentPane is preparing the run's worktree."
                },
            ))
        }
        "held" if attempt.attention == "paused" && human_action.is_some() => {
            return Ok(waiting_on_person(
                "workflow.single_agent.needs_person",
                if human_action == Some("continue") && attempt.phase != "agent_execution" {
                    Some("The task is paused. Choose Continue to finish processing the submitted result.".into())
                } else {
                    stage_reason
                },
            ))
        }
        "needs_recovery" | "held" => {
            return Ok(waiting_on_person(
                "workflow.single_agent.recovery",
                stage_reason,
            ))
        }
        _ => {
            return Ok(waiting_on_person(
                "workflow.single_agent.needs_person",
                stage_reason,
            ))
        }
    }
    let ready = |code: &str| ready_attempt_decision(attempt, Vec::new(), code);
    let step = single_agent_step_for(connection, bundles, &attempt.id, read)?;
    if matches!(step, SingleAgentStep::Dispatch | SingleAgentStep::Resume) {
        if let Some(status) = target_admission::single_hold(connection, &attempt.id, &step) {
            let mut held = target_admission::hold(attempt, status);
            held.explanation.control_policy.allowed_controls = controls.to_vec();
            return Ok(held);
        }
        let provider: Option<String> = connection
            .query_row(
                "SELECT r.provider FROM workflow_run_profiles rp
             JOIN agent_profile_revisions r ON r.id=rp.profile_revision_id
             WHERE rp.attempt_id=?1 ORDER BY rp.slot_key='single_agent' DESC LIMIT 1",
                [&attempt.id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(provider) = provider {
            if let Some(reason) =
                crate::store::session_wait(connection, &provider, None, None, None)?
            {
                return Ok(capacity_decision(
                    attempt,
                    Vec::new(),
                    &provider,
                    "single_agent",
                    reason,
                ));
            }
        }
    }
    Ok(match step {
        SingleAgentStep::Dispatch => ready("coordinator.single_agent.start_writer"),
        SingleAgentStep::Resume => ready("coordinator.single_agent.resume_writer"),
        SingleAgentStep::StopWriter(_) => ready("coordinator.single_agent.stop_writer"),
        SingleAgentStep::FreezeResult => ready("coordinator.single_agent.capture_result"),
        SingleAgentStep::RunCheck { .. } => ready("coordinator.single_agent.run_check"),
        SingleAgentStep::ChecksHeld => held_check_decision(attempt, Vec::new()),
        SingleAgentStep::CompleteChecks => ready("coordinator.single_agent.checks_passed"),
        SingleAgentStep::SettleProbe => ready("coordinator.single_agent.settle_probe"),
        SingleAgentStep::Hold { reason } => {
            waiting_on_person("workflow.single_agent.needs_person", Some(reason))
        }
        SingleAgentStep::CheckWait(wait) => {
            waiting_on_person("workflow.single_agent.needs_person", Some(wait.reason()))
        }
        SingleAgentStep::ReportedHold(report) => waiting_on_person(
            "workflow.single_agent.needs_person",
            Some(report.hold_reason().into()),
        ),
        SingleAgentStep::Wait => match attempt.phase.as_str() {
            "agent_execution" => waiting(
                "workflow.single_agent.writing",
                DecisionOwner::Provider,
                "The agent is working in its worktree.",
            ),
            "result_submitted" => waiting(
                "workflow.single_agent.result_stop",
                DecisionOwner::Service,
                "The agent submitted its result; waiting for its processes to stop before capture.",
            ),
            "awaiting_checks" => waiting(
                "workflow.single_agent.check_running",
                DecisionOwner::Service,
                "A selected check is running or waiting for its own recovery.",
            ),
            _ => waiting_on_person("workflow.single_agent.awaiting_decision", stage_reason),
        },
    })
}

fn evaluate_attempt(connection: &Connection, attempt: &Attempt) -> Result<AttemptDecision> {
    evaluate_attempt_for(connection, attempt, DecisionRead::Full)
}

fn evaluate_attempt_for(
    connection: &Connection,
    attempt: &Attempt,
    read: DecisionRead,
) -> Result<AttemptDecision> {
    let mut decision = evaluate_attempt_owner(connection, attempt, read)?;
    target_admission::observe(connection, attempt, &mut decision)?;
    let controls =
        crate::workflow::ordinary_control_policy(connection, &attempt.task_id, Some(&attempt.id))?;
    for control in controls {
        if !decision
            .explanation
            .control_policy
            .allowed_controls
            .contains(&control)
        {
            decision
                .explanation
                .control_policy
                .allowed_controls
                .push(control);
        }
    }
    Ok(decision)
}

fn evaluate_attempt_owner(
    connection: &Connection,
    attempt: &Attempt,
    read: DecisionRead,
) -> Result<AttemptDecision> {
    let mut prerequisites = Vec::new();
    if crate::store::failure_stop_fence(connection, &attempt.id)?.is_some() {
        return Ok(blocked_attempt_decision(
            attempt, "workflow.failure_stop_pause", DecisionDisposition::Held,
            DecisionEvidenceState::Pending, DecisionOwner::Human, serde_json::json!({}),
            Some("This task stays paused after stopping its failed session. Wait for the verified exit and finished pause, then choose Continue or Run next.".into()),
            prerequisites,
            serde_json::json!({"action":"held","for":"failure_stop_pause","attempt_id":attempt.id}),
            AttemptDecisionFlow::Skip, None, Vec::new(),
        ));
    }
    if let Some((recovery_id, operation, effect)) =
        open_coordinator_failure(connection, &attempt.id)?
    {
        let mut decision = blocked_attempt_decision(
            attempt,
            "workflow.coordinator_failure_hold",
            DecisionDisposition::Held,
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"recovery_id":recovery_id,"operation":operation,"effect_certainty":effect}),
            Some("An automatic step for this task failed, so AgentPane stopped advancing it. Open the task's recovery item to retry that step or cancel the task.".into()),
            prerequisites,
            serde_json::json!({
                "action":"held",
                "attempt_id":attempt.id,
                "for":"coordinator_failure",
                "recovery_id":recovery_id,
            }),
            AttemptDecisionFlow::Skip,
            Some(DecisionNextAction {
                operation: "resolve_recovery".into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: DecisionActionBinding {
                    recovery_id: Some(recovery_id.clone()),
                    ..attempt_binding(attempt)
                },
                accounting_note: None,
            }),
            vec!["resolve_recovery".into()],
        );
        decision.explanation.subject.recovery_id = Some(recovery_id);
        return Ok(decision);
    }
    let hold = current_attention_hold(connection, &attempt.id, &attempt.attention)?;
    if (attempt.attention == "none"
        || attempt.attention == "needs_review_budget"
        || (attempt.attention == "needs_input"
            && hold
                .as_ref()
                .is_some_and(|hold| hold.reason == "role_blocked")))
        && crate::review::ordinary_code_review_cap_reached(connection, &attempt.id)?
    {
        return Ok(blocked_attempt_decision(
            attempt, "workflow.review_budget_exhausted", DecisionDisposition::Held,
            DecisionEvidenceState::Pending, DecisionOwner::Human,
            serde_json::json!({"review_kind":"code","remaining":0,"candidate_hash":attempt.candidate_hash}),
            Some("The code review allowance is exhausted. Inspect the saved candidate, add reviews or choose how to finish.".into()),
            prerequisites,
            serde_json::json!({"action":"held","for":"review_budget_exhausted","attempt_id":attempt.id}),
            AttemptDecisionFlow::Skip, None, Vec::new(),
        ));
    }
    if attempt.attention != "none" {
        let owner = if attempt.attention == "queued_capacity" {
            DecisionOwner::Service
        } else {
            DecisionOwner::Human
        };
        return Ok(blocked_attempt_decision(
            attempt,
            "workflow.task_attention_required",
            if attempt.attention == "queued_capacity" {
                DecisionDisposition::RetryDeferred
            } else {
                DecisionDisposition::Held
            },
            DecisionEvidenceState::Pending,
            owner,
            match &hold {
                Some(hold) => {
                    serde_json::json!({"attention":attempt.attention,"hold_reason":hold.reason})
                }
                None => serde_json::json!({"attention":attempt.attention}),
            },
            hold.map(|hold| hold.message).or_else(|| {
                (attempt.attention == "paused").then(||
                    "This task is paused. Choose Continue to start or resume its work. This does not resume pickup for other tasks in the project.".into())
            }),
            prerequisites,
            serde_json::json!({
                "action":"held",
                "attempt_id":attempt.id,
                "for":"task_attention",
                "attention":attempt.attention,
            }),
            AttemptDecisionFlow::Skip,
            None,
            Vec::new(),
        ));
    }
    prerequisites.push(attempt_prerequisite(
        "workflow.task_attention_clear",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Human,
        serde_json::json!({"attention":"none"}),
        None,
    ));
    let restart: Option<(String, String, Option<String>)> = connection
        .query_row(
            "SELECT candidate.session_id,candidate.state,session.role_generation_id
             FROM restart_candidates candidate
             LEFT JOIN sessions session ON session.id=candidate.session_id
             WHERE candidate.attempt_id=?1
               AND candidate.state NOT IN ('resumed','released_fresh_dispatch','cancelled')
             ORDER BY candidate.created_at,candidate.session_id LIMIT 1",
            params![attempt.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((session_id, state, role_generation_id)) = restart {
        let mut decision = blocked_attempt_decision(
            attempt,
            "restart.hold_active",
            DecisionDisposition::Held,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"session_id":session_id,"state":state}),
            None,
            prerequisites,
            serde_json::json!({
                "action":"held",
                "attempt_id":attempt.id,
                "for":"restart_candidate",
                "session_id":session_id,
                "state":state,
            }),
            AttemptDecisionFlow::Skip,
            None,
            Vec::new(),
        );
        decision.explanation.subject.session_id = Some(session_id.clone());
        decision.explanation.subject.role_generation_id = role_generation_id.clone();
        decision.explanation.ownership.binding.session_id = Some(session_id);
        decision.explanation.ownership.binding.role_generation_id = role_generation_id;
        return Ok(decision);
    }
    prerequisites.push(attempt_prerequisite(
        "restart.hold_absent",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"attempt_id":attempt.id}),
        None,
    ));
    let manager_control: Option<(String, String, String, String, Option<String>)> = connection
        .query_row(
            "SELECT id,kind,state,payload_json,role_generation_id FROM controls WHERE attempt_id=?1
               AND kind IN ('manager_stop','manager_change')
               AND state NOT IN ('finished','cancelled','superseded','rejected')
             ORDER BY created_at,id LIMIT 1",
            params![attempt.id],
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
    if let Some((control_id, kind, state, payload, role_generation_id)) = manager_control {
        let payload: serde_json::Value = serde_json::from_str(&payload).unwrap_or_default();
        let mut decision = blocked_attempt_decision(
            attempt,
            "workflow.manager_control_active",
            DecisionDisposition::Held,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"control_id":control_id,"kind":kind,"state":state}),
            None,
            prerequisites,
            serde_json::json!({
                "action":"held",
                "attempt_id":attempt.id,
                "for":"manager_control",
                "control_id":control_id,
                "kind":kind,
                "state":state,
                "next_action":payload.get("next_action").cloned().unwrap_or(serde_json::Value::Null),
            }),
            AttemptDecisionFlow::Skip,
            None,
            Vec::new(),
        );
        decision.explanation.subject.role_generation_id = role_generation_id.clone();
        decision.explanation.ownership.binding.control_id = Some(control_id);
        decision.explanation.ownership.binding.role_generation_id = role_generation_id;
        return Ok(decision);
    }
    prerequisites.push(attempt_prerequisite(
        "workflow.manager_control_absent",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"attempt_id":attempt.id}),
        None,
    ));
    if attempt.status == "materialization_pending" {
        let rework_state: Option<String> = connection
            .query_row(
                "SELECT state FROM rework_intents WHERE new_attempt_id=?1
                 AND state NOT IN ('completed','cancelled')",
                params![attempt.id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(rework_state) = rework_state {
            let wait = crate::scheduler::run_controls::wait_reason(connection, &attempt.task_id)?;
            return Ok(blocked_attempt_decision(
                attempt,
                "workflow.rework_materialization_pending",
                DecisionDisposition::Waiting,
                DecisionEvidenceState::Pending,
                DecisionOwner::Service,
                serde_json::json!({"status":attempt.status,"rework_state":rework_state}),
                wait,
                prerequisites,
                serde_json::json!({"action":"held","attempt_id":attempt.id,"for":"rework_materialization","state":rework_state}),
                AttemptDecisionFlow::Skip,
                None,
                Vec::new(),
            ));
        }
    }
    if matches!(attempt.status.as_str(), "held" | "needs_recovery") {
        let message = if attempt.status == "held" && connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=?1 AND state='paused')",
            [&attempt.id], |row| row.get::<_,bool>(0))? {
            crate::scheduler::run_controls::wait_reason(connection, &attempt.task_id)?
                .map(|reason| format!("Changes are paused. Continue to queue the repair. {reason}"))
        } else {
            None
        };
        return Ok(blocked_attempt_decision(
            attempt,
            if attempt.status == "needs_recovery" {
                "workflow.attempt_needs_recovery"
            } else {
                "workflow.attempt_held"
            },
            DecisionDisposition::Held,
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"status":attempt.status,"phase":attempt.phase}),
            message,
            prerequisites,
            serde_json::json!({"action":"held","attempt_id":attempt.id,"status":attempt.status}),
            AttemptDecisionFlow::Skip,
            None,
            Vec::new(),
        ));
    }
    if crate::delivery::round::unfinished(connection, &attempt.id)? {
        return Ok(phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.local_commit_pending",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"reason":"Check the pending local review commit."}),
            serde_json::json!({"action":"waiting","for":"local_commit","attempt_id":attempt.id}),
        ));
    }
    // An invalid live grant must remain a hold, even when the next step
    // would otherwise present a manual approval.
    let read = if matches!(read, DecisionRead::DesktopPoll)
        && matches!(
            attempt.phase.as_str(),
            "awaiting_plan_approval" | "awaiting_implementation_authorization"
        )
        && task_access::has_grant(connection, &attempt.task_id)?
    {
        DecisionRead::Full
    } else {
        read
    };
    if read.access_blocked(connection, &attempt.id)? {
        return Ok(blocked_attempt_decision(
            attempt, "workflow.task_access_stale", DecisionDisposition::Held,
            DecisionEvidenceState::Stale, DecisionOwner::Human, serde_json::json!({}),
            Some("Full access changed. Review the task and revoke access before continuing with prompts.".into()),
            prerequisites,
            serde_json::json!({"action":"held","for":"task_access","attempt_id":attempt.id}),
            AttemptDecisionFlow::Skip, None, Vec::new(),
        ));
    }
    if let Err(error) = crate::trip::require_project_ready(connection, &attempt.project_id) {
        return Ok(blocked_attempt_decision(
            attempt,
            "workflow.project_readiness_stale",
            DecisionDisposition::Held,
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"project_id":attempt.project_id}),
            Some(format!("{error:#}")),
            prerequisites,
            serde_json::json!({
                "action":"held",
                "attempt_id":attempt.id,
                "for":"project_trip_readiness",
                "reason":format!("{error:#}"),
            }),
            AttemptDecisionFlow::Skip,
            Some(DecisionNextAction {
                operation: "inspect_project".into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: DecisionActionBinding {
                    project_id: Some(attempt.project_id.clone()),
                    ..DecisionActionBinding::default()
                },
                accounting_note: None,
            }),
            vec!["inspect_project".into()],
        ));
    }
    prerequisites.push(attempt_prerequisite(
        "workflow.project_ready",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Human,
        serde_json::json!({"project_id":attempt.project_id}),
        None,
    ));
    if let Err(error) = read.readiness(connection, &attempt.id) {
        let detail = format!("{error:#}");
        return Ok(blocked_attempt_decision(
            attempt,
            "workflow.attempt_readiness_stale",
            DecisionDisposition::Held,
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"attempt_id":attempt.id,"detail":detail}),
            Some(plain_readiness_problem(&detail)),
            prerequisites,
            serde_json::json!({
                "action":"held",
                "attempt_id":attempt.id,
                "for":"project_trip_readiness",
                "reason":format!("{error:#}"),
            }),
            AttemptDecisionFlow::Skip,
            None,
            Vec::new(),
        ));
    }
    prerequisites.push(attempt_prerequisite(
        "workflow.attempt_ready",
        match read {
            DecisionRead::Full => DecisionEvidenceState::Satisfied,
            DecisionRead::DesktopPoll => DecisionEvidenceState::Unknown,
        },
        DecisionOwner::Human,
        serde_json::json!({"attempt_id":attempt.id}),
        None,
    ));
    if eligible_blocked_result(connection, &attempt.id)?.is_some() {
        let mut decision =
            ready_attempt_decision(attempt, prerequisites, "workflow.blocked_result_available");
        decision.advance = AttemptAdvance::ConsumeBlockedResult;
        return Ok(decision);
    }
    if let Some(decision) = evaluate_activated_explorer(connection, attempt, prerequisites.clone())?
    {
        return Ok(decision);
    }
    match attempt.phase.as_str() {
        "awaiting_plan_approval" => {
            if let Some(candidate) = superseding_unapproved_plan(connection, &attempt.id)? {
                let mut decision = ready_attempt_decision(
                    attempt,
                    prerequisites,
                    "workflow.revised_plan_pending_review",
                );
                decision.advance = if candidate.session_status == "running"
                    && candidate.readiness_state != "idle_candidate"
                {
                    AttemptAdvance::Planning(PlanningSelection::QuiesceCompletedManager {
                        session_id: candidate.session_id,
                    })
                } else {
                    AttemptAdvance::SupersedeUnapprovedPlan {
                        result_id: candidate.result_id,
                    }
                };
                return Ok(decision);
            }
            let Some(plan_hash) = attempt.plan_hash.clone() else {
                return Ok(blocked_attempt_decision(
                    attempt,
                    "workflow.plan_snapshot_missing",
                    DecisionDisposition::Held,
                    DecisionEvidenceState::Missing,
                    DecisionOwner::Service,
                    serde_json::json!({"attempt_id":attempt.id}),
                    None,
                    prerequisites,
                    waiting(attempt, "human_plan_approval"),
                    AttemptDecisionFlow::Skip,
                    None,
                    Vec::new(),
                ));
            };
            if task_access::authorized_in(connection, &attempt.id)? {
                let mut decision =
                    ready_attempt_decision(attempt, prerequisites, "workflow.task_plan_approval");
                decision.advance = AttemptAdvance::TaskApproval(TaskApproval::Plan(plan_hash));
                return Ok(decision);
            }
            let mut controls = vec!["approve_plan".into()];
            if crate::trip::plan_revision_extension(
                connection,
                &attempt.project_id,
                &attempt.task_id,
                &attempt.id,
                &plan_hash,
            )?
            .is_some()
            {
                controls.push("request_plan_changes".into());
            }
            Ok(blocked_attempt_decision(
                attempt,
                "workflow.awaiting_human_plan_approval",
                DecisionDisposition::Waiting,
                DecisionEvidenceState::Pending,
                DecisionOwner::Human,
                serde_json::json!({"plan_hash":plan_hash}),
                None,
                prerequisites,
                waiting(attempt, "human_plan_approval"),
                AttemptDecisionFlow::Skip,
                Some(DecisionNextAction {
                    operation: "approve_plan".into(),
                    enabled: true,
                    owner: DecisionOwner::Human,
                    binding: DecisionActionBinding {
                        project_id: Some(attempt.project_id.clone()),
                        task_id: Some(attempt.task_id.clone()),
                        attempt_id: Some(attempt.id.clone()),
                        expected_task_version: Some(attempt.task_version),
                        plan_hash: Some(plan_hash),
                        ..DecisionActionBinding::default()
                    },
                    accounting_note: None,
                }),
                controls,
            ))
        }
        "awaiting_implementation_authorization" => {
            if let Some(hash) = &attempt.plan_hash {
                if task_access::authorized_in(connection, &attempt.id)?
                    && !crate::workflow::progression::waived(
                        connection,
                        &attempt.id,
                        "plan_review",
                        hash,
                    )?
                {
                    let mut decision = ready_attempt_decision(
                        attempt,
                        prerequisites,
                        "workflow.task_implementation_authorization",
                    );
                    decision.advance =
                        AttemptAdvance::TaskApproval(TaskApproval::Implementation(hash.clone()));
                    return Ok(decision);
                }
            }
            Ok(blocked_attempt_decision(
                attempt,
                "workflow.awaiting_human_implementation_authorization",
                DecisionDisposition::Waiting,
                DecisionEvidenceState::Pending,
                DecisionOwner::Human,
                serde_json::json!({"plan_hash":attempt.plan_hash}),
                None,
                prerequisites,
                waiting(attempt, "human_implementation_authorization"),
                AttemptDecisionFlow::Skip,
                Some(DecisionNextAction {
                    operation: "authorize_implementation".into(),
                    enabled: attempt.plan_hash.is_some(),
                    owner: DecisionOwner::Human,
                    binding: attempt_binding(attempt),
                    accounting_note: None,
                }),
                vec!["authorize_implementation".into()],
            ))
        }
        "awaiting_human_review" | "exception_review" => Ok(blocked_attempt_decision(
            attempt,
            "workflow.awaiting_human_review",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"candidate_hash":attempt.candidate_hash}),
            None,
            prerequisites,
            waiting(attempt, "human_accept_or_rework"),
            AttemptDecisionFlow::Skip,
            None,
            vec!["human_review".into()],
        )),
        "plan_review" | "code_review" | "final_review" => {
            evaluate_review(connection, attempt, prerequisites)
        }
        "planning" => evaluate_planning(connection, attempt, prerequisites),
        "implementation" => evaluate_implementation(connection, attempt, prerequisites),
        "checks" => evaluate_checks(connection, attempt, prerequisites),
        "manager_handoff" => evaluate_handoff(connection, attempt, prerequisites),
        other => Ok(blocked_attempt_decision(
            attempt,
            "workflow.phase_unknown",
            DecisionDisposition::Held,
            DecisionEvidenceState::Unknown,
            DecisionOwner::Service,
            serde_json::json!({"phase":other}),
            None,
            prerequisites,
            serde_json::json!({"action":"held","attempt_id":attempt.id,"phase":other}),
            AttemptDecisionFlow::Observe,
            None,
            Vec::new(),
        )),
    }
}

fn superseding_unapproved_plan(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<crate::store::EligibleManagerPlan>> {
    superseding_plan_eligibility(connection, attempt_id, true)
}

fn superseding_plan_eligibility(
    connection: &Connection,
    attempt_id: &str,
    require_running: bool,
) -> Result<Option<crate::store::EligibleManagerPlan>> {
    let Some(candidate) = crate::store::eligible_manager_plan(connection, attempt_id, false)?
    else {
        return Ok(None);
    };
    if !crate::workflow::progression::has_capacity(connection, attempt_id, 1)? {
        return Ok(None);
    }
    let eligible: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a
         JOIN trip_review_balances b ON b.attempt_id=a.id AND b.review_kind='plan'
         JOIN role_results rr ON rr.id=?2
         JOIN trip_structured_plans p ON p.attempt_id=a.id AND p.plan_hash=?3
         WHERE a.id=?1 AND a.phase='awaiting_plan_approval' AND (?4=0 OR a.status='running')
           AND a.plan_approved_at IS NULL AND a.candidate_hash IS NULL
           AND a.accepted_snapshot_id IS NULL
           AND json_extract(rr.metadata_json,'$.supersedes_plan_hash')=a.plan_hash
           AND p.plan_hash!=a.plan_hash
           AND b.extension_allowance>0 AND b.initial_left+b.extension_left>0)",
        params![
            attempt_id,
            candidate.result_id,
            hex::encode(Sha256::digest(candidate.plan.as_bytes())),
            require_running
        ],
        |row| row.get(0),
    )?;
    Ok(eligible.then_some(candidate))
}

fn supersede_unapproved_plan(
    app: &Application,
    attempt: &Attempt,
    result_id: &str,
) -> Result<serde_json::Value> {
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let candidate = superseding_unapproved_plan(&transaction, &attempt.id)?
        .filter(|candidate| candidate.result_id == result_id)
        .ok_or_else(|| anyhow!("The revised plan changed. Refresh the task before continuing."))?;
    if candidate.session_status != "exited" && candidate.readiness_state != "idle_candidate" {
        bail!("The manager is still working. Wait for it to finish before reviewing the revised plan.")
    }
    if transaction.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1
         WHERE id=?2 AND version=?3 AND attention='none'",
        params![
            Utc::now().to_rfc3339(),
            attempt.task_id,
            attempt.task_version
        ],
    )? != 1
    {
        bail!("The task changed. Refresh it before continuing with the revised plan.")
    }
    transaction.execute(
        "UPDATE attempts SET phase='planning',plan_hash=NULL,
         updated_at=?1 WHERE id=?2",
        params![Utc::now().to_rfc3339(), attempt.id],
    )?;
    transaction.execute(
        "UPDATE controls SET state='superseded',updated_at=?1
         WHERE attempt_id=?2 AND kind='transition_proposal' AND state='proposed'",
        params![Utc::now().to_rfc3339(), attempt.id],
    )?;
    transaction.commit()?;
    Ok(
        serde_json::json!({"action":"unapproved_plan_superseded","attempt_id":attempt.id,
        "previous_plan_hash":attempt.plan_hash,"role_result_id":result_id}),
    )
}

fn quiescent_planning_explorer_decision_on(
    connection: &Connection,
    attempt: &Attempt,
) -> Result<Option<String>> {
    let current: Option<(String, String, bool, bool)> = connection.query_row(
        "SELECT d.id,d.stage,d.outcome_json IS NOT NULL,
           EXISTS(SELECT 1 FROM role_generations g WHERE g.id=d.role_generation_id
             AND g.attempt_id=d.attempt_id AND g.role='explorer' AND g.status='exited')
           AND EXISTS(SELECT 1 FROM sessions s WHERE s.role_generation_id=d.role_generation_id)
           AND NOT EXISTS(SELECT 1 FROM sessions s WHERE s.role_generation_id=d.role_generation_id
             AND (s.status!='exited' OR COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)!=1))
         FROM trip_explorer_decisions d WHERE d.attempt_id=?1 AND d.activated=1
           AND d.candidate_hash IS ?2 ORDER BY d.created_at DESC,d.id DESC LIMIT 1",
        params![attempt.id, attempt.candidate_hash],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional()?;
    Ok(current.and_then(|(id, stage, reported, quiescent)| {
        (stage == "planning" && reported && quiescent).then_some(id)
    }))
}

fn planning_explorer_evidence_notice(attempt: &Attempt, decision_id: &str) -> String {
    format!(
        "Planning Explorer report {decision_id} for attempt {} (candidate {}) is available in authenticated role context at current_explorer_evidence. Read the recorded findings and cite the relevant findings and their consequences in a new structured plan_ready report. If evidence_truncated is true, disclose that evidence was omitted, do not claim complete consumption, and request the missing evidence through supported human guidance. Dashboard inspection is for the human; roles must not access the human-control channel. Delivery of this notice is not consumption, approval, implementation authorization, or permission to expand scope.",
        attempt.id, attempt.candidate_hash.as_deref().unwrap_or("none")
    )
}

fn classify_planning(connection: &Connection, attempt: &Attempt) -> Result<PlanningSelection> {
    if attempt.plan_hash.is_none() {
        if crate::store::eligible_manager_plan(connection, &attempt.id, true)?.is_some() {
            return Ok(PlanningSelection::FreezePlan);
        }
        if let Some(candidate) =
            crate::store::eligible_manager_plan(connection, &attempt.id, false)?
        {
            if candidate.session_status == "running"
                && candidate.readiness_state != "idle_candidate"
            {
                return Ok(PlanningSelection::QuiesceCompletedManager {
                    session_id: candidate.session_id,
                });
            }
        }
        return if active_role_on(connection, &attempt.id, "manager")? {
            if let Some(decision_id) = quiescent_planning_explorer_decision_on(connection, attempt)?
            {
                let notice = planning_explorer_evidence_notice(attempt, &decision_id);
                if manager_notice_pending_on(connection, attempt, &notice, true)? {
                    return Ok(PlanningSelection::NotifyManagerOfExplorerEvidence { decision_id });
                }
            }
            Ok(PlanningSelection::WaitForManagerPlan)
        } else {
            unless_provider_held(
                connection,
                attempt,
                RoleKind::Manager,
                PlanningSelection::DispatchManager,
                PlanningSelection::ProviderHeld,
            )
        };
    }
    Ok(
        if eligible_manager_transition(connection, attempt, "plan_review")?.is_some() {
            PlanningSelection::ApplyManagerProposal
        } else {
            PlanningSelection::WaitForManagerProposal
        },
    )
}

fn evaluate_planning(
    connection: &Connection,
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
) -> Result<AttemptDecision> {
    let selection = classify_planning(connection, attempt)?;
    let mut decision = match &selection {
        PlanningSelection::FreezePlan | PlanningSelection::QuiesceCompletedManager { .. } => {
            ready_attempt_decision(
                attempt,
                prerequisites,
                "workflow.manager_plan_result_available",
            )
        }
        PlanningSelection::NotifyManagerOfExplorerEvidence { .. } => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.planning_explorer_evidence_available",
        ),
        PlanningSelection::WaitForManagerPlan => blocked_attempt_decision(
            attempt,
            "workflow.current_manager_plan_pending",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"role":"manager"}),
            None,
            prerequisites,
            waiting(attempt, "current_manager_plan"),
            AttemptDecisionFlow::Observe,
            None,
            vec!["manager_stop".into(), "manager_change".into()],
        ),
        PlanningSelection::DispatchManager => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Manager,
            "workflow.manager_plan_dispatch_available",
        )?,
        PlanningSelection::ProviderHeld(held) => {
            provider_hold_decision(attempt, prerequisites, held)
        }
        PlanningSelection::ApplyManagerProposal => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.coordinator_action_available",
        ),
        PlanningSelection::WaitForManagerProposal => blocked_attempt_decision(
            attempt,
            "workflow.manager_plan_transition_pending",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"plan_hash":attempt.plan_hash}),
            None,
            prerequisites,
            waiting(attempt, "manager_plan_and_transition"),
            AttemptDecisionFlow::Observe,
            None,
            vec!["manager_stop".into(), "manager_change".into()],
        ),
    };
    decision.advance = AttemptAdvance::Planning(selection);
    Ok(decision)
}

fn classify_review(connection: &Connection, attempt: &Attempt) -> Result<ReviewSelection> {
    if attempt.phase != "plan_review" {
        crate::delivery::round::require(connection, &attempt.id)?;
    }
    let (kind, role) = match attempt.phase.as_str() {
        "plan_review" => ("plan", RoleKind::PlanReviewer),
        "code_review" => ("code", RoleKind::CodeReviewer),
        "final_review" => ("final", RoleKind::FinalReviewer),
        phase => bail!("unknown review phase {phase}"),
    };
    let role_name = role.to_string();
    if let Some(session_id) = running_result_session_on(connection, &attempt.id, &role_name)? {
        return Ok(ReviewSelection {
            kind,
            role,
            action: ReviewAction::QuiesceCompleted { session_id },
        });
    }
    if eligible_review_result(connection, attempt, kind, &role_name)?.is_some() {
        return Ok(ReviewSelection {
            kind,
            role,
            action: ReviewAction::ConsumeResult,
        });
    }
    if let Some(receipt) = crate::review::unanswered_ordinary_review(connection, &attempt.id)? {
        return Ok(ReviewSelection {
            kind,
            role,
            action: ReviewAction::ReconcileUnanswered(receipt),
        });
    }
    // Close and charge this delivery before a human can consider a new reviewer.
    if kind == "code" {
        if let Some(request_id) =
            crate::review::unanswered_final_repair_recheck(connection, &attempt.id)?
        {
            return Ok(ReviewSelection {
                kind,
                role,
                action: ReviewAction::CloseUnansweredRecheck { request_id },
            });
        }
    }
    let request: Option<(String, String)> = connection
        .query_row(
            "SELECT id,delivery_state FROM review_requests
             WHERE attempt_id=?1 AND review_kind=?2
               AND delivery_state IN ('reserved','launching','delivered','ambiguous')
             ORDER BY created_at DESC,id DESC LIMIT 1",
            params![attempt.id, kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let action = match request {
        None => ReviewAction::Dispatch,
        Some((_, state)) if state == "reserved" => ReviewAction::Dispatch,
        Some((request_id, state)) => ReviewAction::Wait { request_id, state },
    };
    let action = match action {
        // A final-repair code review keeps its receipt's retained reviewer, so
        // it never waits for a newer profile; reserve_request retains or
        // visibly holds it.
        ReviewAction::Dispatch
            if kind == "code"
                && !matches!(
                    crate::review::final_repair_code_review_binding(
                        connection,
                        None,
                        &attempt.id,
                        None
                    )?,
                    crate::review::RecheckBinding::Ordinary
                ) =>
        {
            ReviewAction::Dispatch
        }
        ReviewAction::Dispatch => {
            match crate::trip::read_only_profile_boundary(connection, &attempt.id, role)? {
                crate::trip::ReadOnlyProfileBoundary::Pending {
                    reason,
                    message,
                    needs_person,
                    settings_revision,
                } => ReviewAction::WaitForProfileChange {
                    boundary: reason,
                    message,
                    needs_person,
                    settings_revision,
                },
                _ => ReviewAction::Dispatch,
            }
        }
        action => action,
    };
    let action = match action {
        ReviewAction::Dispatch => unless_provider_held(
            connection,
            attempt,
            role,
            ReviewAction::Dispatch,
            ReviewAction::ProviderHeld,
        )?,
        action => action,
    };
    Ok(ReviewSelection { kind, role, action })
}

/// The decision shown while a read-only role waits to move to newer settings.
/// When only a person can clear it, the next action opens that role's exact
/// settings revision in the task's Agent settings.
#[allow(clippy::too_many_arguments)]
fn profile_change_decision(
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
    reason: &str,
    role: RoleKind,
    boundary: &str,
    message: &str,
    needs_person: bool,
    settings_revision: i64,
) -> AttemptDecision {
    let next_action = needs_person.then(|| DecisionNextAction {
        operation: "verify_task_profile".into(),
        enabled: true,
        owner: DecisionOwner::Human,
        binding: DecisionActionBinding {
            project_id: Some(attempt.project_id.clone()),
            task_id: Some(attempt.task_id.clone()),
            attempt_id: Some(attempt.id.clone()),
            role: Some(role),
            settings_revision: Some(settings_revision),
            expected_task_version: Some(attempt.task_version),
            ..DecisionActionBinding::default()
        },
        accounting_note: None,
    });
    blocked_attempt_decision(
        attempt,
        reason,
        if needs_person {
            DecisionDisposition::Held
        } else {
            DecisionDisposition::Waiting
        },
        DecisionEvidenceState::Pending,
        if needs_person {
            DecisionOwner::Human
        } else {
            DecisionOwner::Service
        },
        serde_json::json!({"role":role,"needs_person":needs_person,"boundary":boundary,"settings_revision":settings_revision}),
        Some(message.to_owned()),
        prerequisites,
        serde_json::json!({"action":"waiting","for":"role_profile_change","attempt_id":attempt.id,"role":role}),
        AttemptDecisionFlow::Observe,
        next_action,
        Vec::new(),
    )
}

fn evaluate_review(
    connection: &Connection,
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
) -> Result<AttemptDecision> {
    let selection = classify_review(connection, attempt)?;
    let mut decision = match &selection.action {
        ReviewAction::ReconcileUnanswered(receipt) if !receipt.missing_native_history => blocked_attempt_decision(
            attempt, "workflow.review_session_exited", DecisionDisposition::Held,
            DecisionEvidenceState::Pending, DecisionOwner::Human,
            serde_json::json!({"review_request_id":receipt.request_id,"session_id":receipt.session_id}),
            Some("The reviewer stopped without a verdict. Choose Resume the stopped session to continue that same review. Its existing review round stays counted.".into()),
            prerequisites, serde_json::json!({"action":"waiting","for":"review_session_resume","session_id":receipt.session_id}),
            AttemptDecisionFlow::Observe, None, Vec::new(),
        ),
        ReviewAction::ReconcileUnanswered(_) => ready_attempt_decision(
            attempt, prerequisites, "workflow.review_exit_reconciliation_pending",
        ),
        ReviewAction::QuiesceCompleted { .. } | ReviewAction::ConsumeResult => {
            ready_attempt_decision(attempt, prerequisites, "workflow.review_result_available")
        }
        ReviewAction::CloseUnansweredRecheck { .. } => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.final_repair_recheck_unanswered",
        ),
        ReviewAction::Dispatch => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            selection.role,
            "workflow.review_dispatch_available",
        )?,
        ReviewAction::ProviderHeld(held) => provider_hold_decision(attempt, prerequisites, held),
        ReviewAction::WaitForProfileChange {
            boundary,
            message,
            needs_person,
            settings_revision,
        } => profile_change_decision(
            attempt,
            prerequisites,
            "workflow.reviewer_profile_change_pending",
            selection.role,
            boundary,
            message,
            *needs_person,
            *settings_revision,
        ),
        ReviewAction::Wait { request_id, state } => {
            let (reason, evidence_state, disposition) = if state == "ambiguous" {
                (
                    "workflow.review_delivery_ambiguous",
                    DecisionEvidenceState::Uncertain,
                    DecisionDisposition::Held,
                )
            } else if matches!(state.as_str(), "delivered" | "launching") {
                (
                    "workflow.review_result_pending",
                    DecisionEvidenceState::Pending,
                    DecisionDisposition::Waiting,
                )
            } else {
                (
                    "workflow.review_request_held",
                    DecisionEvidenceState::Unknown,
                    DecisionDisposition::Held,
                )
            };
            let mut decision = blocked_attempt_decision(
                attempt,
                reason,
                disposition,
                evidence_state,
                if disposition == DecisionDisposition::Waiting {
                    DecisionOwner::Provider
                } else {
                    DecisionOwner::Service
                },
                serde_json::json!({
                    "review_request_id":request_id,
                    "state":state,
                    "kind":selection.kind,
                }),
                None,
                prerequisites,
                if disposition == DecisionDisposition::Waiting {
                    serde_json::json!({"action":"waiting","for":"review_result","request_id":request_id})
                } else {
                    serde_json::json!({"action":"held","reason":reason,"request_id":request_id})
                },
                AttemptDecisionFlow::Observe,
                None,
                Vec::new(),
            );
            decision.explanation.ownership.binding.review_request_id = Some(request_id.clone());
            decision
        }
    };
    decision.advance = AttemptAdvance::Review(selection);
    Ok(decision)
}

fn evaluate_activated_explorer(
    connection: &Connection,
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
) -> Result<Option<AttemptDecision>> {
    if !matches!(
        attempt.phase.as_str(),
        "planning" | "implementation" | "code_review" | "checks" | "final_review"
    ) {
        return Ok(None);
    }
    let Some(obligation) =
        crate::workflow::progression::explorer_obligation(connection, &attempt.id)?
    else {
        return Ok(None);
    };
    let id = obligation.id;
    let (stage, census, limits): (String, String, String) = connection.query_row(
        "SELECT stage,census_json,limits_json FROM trip_explorer_decisions WHERE id=?1 AND attempt_id=?2",
        params![id, attempt.id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let mut decision = phase_wait_decision(
        attempt,
        prerequisites.clone(),
        "workflow.activated_explorer_evidence",
        DecisionDisposition::Waiting,
        DecisionEvidenceState::Pending,
        DecisionOwner::Service,
        serde_json::json!({"explorer_decision_id":id,"stage":stage}),
        serde_json::json!({"action":"waiting","for":"activated_explorer_evidence","attempt_id":attempt.id,"explorer_decision_id":id}),
    );
    if let Some(blocker) = decision.explanation.primary_blocker.as_mut() {
        blocker.message = Some("The task is waiting for its requested source review. Check the Explorer session in Workspace if it needs attention; implementation will continue after the review returns.".into());
    }
    if let Some(generation) = obligation.generation {
        if obligation.quiesce {
            let session: Option<String> = connection.query_row(
                "SELECT id FROM sessions WHERE role_generation_id=?1 AND status='running' ORDER BY created_at DESC LIMIT 1",
                params![generation], |row| row.get(0),
            ).optional()?;
            if let Some(session_id) = session {
                decision = ready_attempt_decision(
                    attempt,
                    prerequisites,
                    "workflow.completed_explorer_quiescence",
                );
                decision.advance = AttemptAdvance::QuiesceExplorer { session_id };
            }
        }
        return Ok(Some(decision));
    }
    if active_role_on(connection, &attempt.id, "implementer")? {
        if let Some(blocker) = decision.explanation.primary_blocker.as_mut() {
            blocker.message = Some("The requested source review is waiting for the implementer to stop. Let the current work finish, or use Pause now before resuming the task.".into());
        }
        return Ok(Some(decision));
    }
    if let crate::trip::ReadOnlyProfileBoundary::Pending {
        reason,
        message,
        needs_person,
        settings_revision,
    } = crate::trip::read_only_profile_boundary(connection, &attempt.id, RoleKind::Explorer)?
    {
        return Ok(Some(profile_change_decision(
            attempt,
            prerequisites,
            "workflow.explorer_profile_change_pending",
            RoleKind::Explorer,
            reason,
            &message,
            needs_person,
            settings_revision,
        )));
    }
    if let Some(held) = crate::store::provider_failure_hold_on(
        connection,
        &attempt.id,
        RoleKind::Explorer,
        "default",
    )? {
        return Ok(Some(provider_hold_decision(attempt, prerequisites, &held)));
    }
    decision = role_dispatch_decision(
        connection,
        attempt,
        prerequisites,
        RoleKind::Explorer,
        "workflow.explorer_dispatch_available",
    )?;
    decision.advance = AttemptAdvance::DispatchExplorer {
        decision_id: id.clone(),
        prompt: format!(
            "You are already the assigned Explorer. Perform this bounded read-only evidence task directly, without delegation, edits, builds, tests, or workflow invocation. Read your current role context and obey its authority and reporting schema. Decision: {id}. Stage: {stage}. Census: {census}. Limits and question: {limits}. Return evidence_ready with metadata.explorer_decision_id set to {id}. Evidence is not approval or permission to expand scope."
        ),
    };
    Ok(Some(decision))
}

fn classify_implementation(
    connection: &Connection,
    attempt: &Attempt,
) -> Result<ImplementationSelection> {
    if attempt.candidate_hash.is_some() {
        crate::delivery::round::require(connection, &attempt.id)?;
    }
    if eligible_manager_transition(connection, attempt, "code_review")?.is_some()
        && (attempt.candidate_hash.is_some()
            || !crate::workspace::branch::managed(connection, &attempt.id)?)
    {
        return Ok(ImplementationSelection::ApplyManagerProposal);
    }
    if let Some(session_id) = manager_interrupt_pending_on(connection, &attempt.id)? {
        return Ok(ImplementationSelection::WaitForManagerStop { session_id });
    }
    if !active_role_on(connection, &attempt.id, "manager")? {
        return unless_provider_held(
            connection,
            attempt,
            RoleKind::Manager,
            ImplementationSelection::DispatchManager,
            ImplementationSelection::ProviderHeld,
        );
    }
    if attempt.candidate_hash.is_none() {
        let reviewed_lanes = crate::trip::reviewed_parallel_lane_count(connection, &attempt.id)?;
        let lane_state = implementation_lane_state_on(connection, attempt)?;
        let no_configured_lanes = lane_state.is_none();
        if no_configured_lanes {
            if let Some(reviewed_lanes) = reviewed_lanes {
                return Ok(ImplementationSelection::WaitForLaneAdmission { reviewed_lanes });
            }
        }
        if let Some(lane_state) = lane_state {
            let configured = lane_state.configured;
            if let Some(writer) = yielded_lane_writer_state(connection, attempt)? {
                return Ok(ImplementationSelection::HandleYieldedWriter(writer));
            }
            let unyielded = lane_state.unyielded;
            if unyielded != 0 {
                // Only lanes without generation history dispatch here, so no hold names one.
                if let Some(dispatch) = next_implementation_lane_on(connection, attempt)? {
                    return Ok(ImplementationSelection::DispatchLane {
                        dispatch,
                        configured,
                        unyielded,
                    });
                }
                return Ok(ImplementationSelection::WaitForRequiredYields {
                    configured,
                    unyielded,
                });
            }
            if manager_notice_pending_on(connection, attempt, INTEGRATION_READY_NOTICE, true)? {
                return Ok(ImplementationSelection::NotifyIntegrationReady);
            }
            match lane_state.integration {
                None => {
                    return Ok(ImplementationSelection::WaitForIntegrationRequest { configured });
                }
                Some(IntegrationRequest::Uncertain { request_id }) => {
                    return Ok(ImplementationSelection::HoldUncertainIntegrationDispatch {
                        request_id,
                    });
                }
                Some(IntegrationRequest::Dispatchable {
                    request_id,
                    capsule,
                }) if !has_result_on(
                    connection,
                    &attempt.id,
                    "implementer",
                    "candidate_ready",
                )? && !active_role_on(connection, &attempt.id, "implementer")? =>
                {
                    return unless_provider_held(
                        connection,
                        attempt,
                        RoleKind::Implementer,
                        ImplementationSelection::DispatchIntegration {
                            request_id,
                            capsule,
                        },
                        ImplementationSelection::ProviderHeld,
                    );
                }
                Some(IntegrationRequest::Dispatchable { .. } | IntegrationRequest::Dispatched) => {}
            }
        }
        if let Some((_, _, session_id)) =
            crate::store::eligible_implementer_candidate(connection, &attempt.id, false)?
        {
            let status: String = connection.query_row(
                "SELECT status FROM sessions WHERE id=?1",
                params![session_id],
                |row| row.get(0),
            )?;
            return Ok(match status.as_str() {
                "running" => ImplementationSelection::QuiesceCompletedImplementer { session_id },
                "interrupt_requested" => {
                    ImplementationSelection::WaitForImplementerStop { session_id }
                }
                // Freeze still requires a verified exit and rejects unresolved writers.
                _ => ImplementationSelection::FreezeCandidate,
            });
        }
        if no_configured_lanes && !active_role_on(connection, &attempt.id, "implementer")? {
            if let Some(blocker) = crate::repair_handoff::feedback(connection, &attempt.id)?.blocker
            {
                let notice = format!("The current source handoff {} cannot be delivered: {}. Load role context and correct it using repair_handoff_template before the retained writer continues. This is an internal handoff correction, not a request for new plan approval.", blocker["result_id"], blocker["reason"]);
                let notify = manager_notice_pending_on(connection, attempt, &notice, true)?;
                return Ok(ImplementationSelection::RepairHandoffBlocked { notice, notify });
            }
            return unless_provider_held(
                connection,
                attempt,
                RoleKind::Implementer,
                ImplementationSelection::DispatchImplementer,
                ImplementationSelection::ProviderHeld,
            );
        }
    } else if crate::store::eligible_manager_service_stop(connection, &attempt.id, &attempt.phase)?
        .is_some()
    {
        return Ok(ImplementationSelection::StopManagerForCandidate);
    }
    Ok(ImplementationSelection::WaitForManagerTransition)
}

fn evaluate_implementation(
    connection: &Connection,
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
) -> Result<AttemptDecision> {
    let selection = classify_implementation(connection, attempt)?;
    let mut decision = match &selection {
        ImplementationSelection::ApplyManagerProposal => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.manager_transition_available",
        ),
        ImplementationSelection::WaitForManagerStop { session_id } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_service_stop_quiescence",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"session_id":session_id}),
            serde_json::json!({
                "action":"waiting",
                "for":"manager_service_stop_quiescence",
                "attempt_id":attempt.id,
                "session_id":session_id,
            }),
        ),
        ImplementationSelection::DispatchManager => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Manager,
            "workflow.manager_dispatch_available",
        )?,
        ImplementationSelection::WaitForLaneAdmission { reviewed_lanes } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_lane_admission",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"reviewed_lanes":reviewed_lanes,"configured_lanes":0}),
            serde_json::json!({
                "action":"waiting",
                "for":"manager_lane_admission",
                "attempt_id":attempt.id,
                "reviewed_lanes":reviewed_lanes,
                "configured_lanes":0,
            }),
        ),
        ImplementationSelection::HandleYieldedWriter(writer) => match writer {
            YieldedLaneWriterState::Invalid { lane_key } => phase_wait_decision(
                attempt,
                prerequisites,
                "workflow.accepted_lane_yield_receipts",
                DecisionDisposition::Waiting,
                DecisionEvidenceState::Missing,
                DecisionOwner::Provider,
                serde_json::json!({"lane_key":lane_key}),
                serde_json::json!({
                    "action":"waiting",
                    "for":"accepted_lane_yield_receipts",
                    "attempt_id":attempt.id,
                    "lane_key":lane_key,
                }),
            ),
            YieldedLaneWriterState::NotQuiescent {
                generation_status,
                session_status,
                ..
            } if generation_status == "running" && session_status == "running" => {
                ready_attempt_decision(
                    attempt,
                    prerequisites,
                    "workflow.yielded_lane_interrupt_available",
                )
            }
            YieldedLaneWriterState::NotQuiescent {
                lane_key,
                session_id,
                generation_status,
                session_status,
            } => phase_wait_decision(
                attempt,
                prerequisites,
                "workflow.yielded_lane_quiescence",
                DecisionDisposition::Waiting,
                DecisionEvidenceState::Pending,
                DecisionOwner::Service,
                serde_json::json!({
                    "lane_key":lane_key,
                    "session_id":session_id,
                    "generation_status":generation_status,
                    "session_status":session_status,
                }),
                serde_json::json!({
                    "action":"waiting",
                    "for":"yielded_lane_quiescence",
                    "attempt_id":attempt.id,
                    "lane_key":lane_key,
                    "session_id":session_id,
                    "generation_status":generation_status,
                    "session_status":session_status,
                }),
            ),
        },
        ImplementationSelection::DispatchLane { .. } => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Implementer,
            "workflow.implementation_lane_dispatch_available",
        )?,
        ImplementationSelection::WaitForRequiredYields {
            configured,
            unyielded,
        } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.required_lane_yields",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"configured_lanes":configured,"unyielded_lanes":unyielded}),
            serde_json::json!({
                "action":"waiting",
                "for":"required_lane_yields",
                "attempt_id":attempt.id,
                "configured_lanes":configured,
                "unyielded_lanes":unyielded,
            }),
        ),
        ImplementationSelection::RepairHandoffBlocked { notice, notify } => {
            if *notify {
                ready_attempt_decision(
                    attempt,
                    prerequisites,
                    "workflow.repair_handoff_correction_available",
                )
            } else {
                phase_wait_decision(
                    attempt,
                    prerequisites,
                    "workflow.repair_handoff_correction_pending",
                    DecisionDisposition::Waiting,
                    DecisionEvidenceState::Pending,
                    DecisionOwner::Provider,
                    serde_json::json!({"role":"manager","message":notice}),
                    serde_json::json!({"action":"waiting","for":"manager_repair_handoff_correction","attempt_id":attempt.id}),
                )
            }
        }
        ImplementationSelection::NotifyIntegrationReady => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.coordinator_action_available",
        ),
        ImplementationSelection::WaitForIntegrationRequest { configured } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_integration_request",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"configured_lanes":configured}),
            serde_json::json!({
                "action":"waiting",
                "for":"manager_integration_request",
                "attempt_id":attempt.id,
                "configured_lanes":configured,
            }),
        ),
        ImplementationSelection::HoldUncertainIntegrationDispatch { request_id } => {
            blocked_attempt_decision(
                attempt,
                "workflow.integration_dispatch_uncertain",
                DecisionDisposition::Held,
                DecisionEvidenceState::Uncertain,
                DecisionOwner::Human,
                serde_json::json!({"integration_request_id":request_id}),
                Some("The integration launch could not be confirmed. Refresh and check the task's session history. Automatic dispatch is paused.".into()),
                prerequisites,
                waiting(attempt, "integration_dispatch_uncertain"),
                AttemptDecisionFlow::Observe,
                None,
                Vec::new(),
            )
        }
        ImplementationSelection::DispatchIntegration { .. } => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Implementer,
            "workflow.integration_dispatch_available",
        )?,
        ImplementationSelection::WaitForImplementerStop { session_id } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.implementer_stop_quiescence",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"session_id":session_id}),
            serde_json::json!({
                "action":"waiting",
                "for":"implementer_stop_quiescence",
                "attempt_id":attempt.id,
                "session_id":session_id,
            }),
        ),
        ImplementationSelection::QuiesceCompletedImplementer { .. }
        | ImplementationSelection::FreezeCandidate => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.candidate_freeze_available",
        ),
        ImplementationSelection::DispatchImplementer => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Implementer,
            "workflow.implementer_dispatch_available",
        )?,
        ImplementationSelection::ProviderHeld(held) => {
            provider_hold_decision(attempt, prerequisites, held)
        }
        ImplementationSelection::StopManagerForCandidate => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.manager_service_stop_available",
        ),
        ImplementationSelection::WaitForManagerTransition => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.implementation_or_manager_transition",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"candidate_hash":attempt.candidate_hash}),
            waiting(attempt, "implementation_or_manager_transition"),
        ),
    };
    decision.advance = AttemptAdvance::Implementation(selection);
    Ok(decision)
}

#[cfg(test)]
pub(crate) fn selected_check_tick(db: &Connection, id: &str) -> Result<String> {
    let Some(attempt) = attempts_from_connection(db, true)?
        .into_iter()
        .find(|a| a.id == id)
    else {
        return Ok("inactive".into());
    };
    Ok(match classify_checks(db, &attempt)? {
        ChecksSelection::CheckFailed { status, .. } => status,
        ChecksSelection::RunCheck { check_id, .. } => format!("run {check_id}"),
        _ => "waiting".into(),
    })
}

fn classify_checks(connection: &Connection, attempt: &Attempt) -> Result<ChecksSelection> {
    let Some(candidate) = attempt.candidate_hash.as_deref() else {
        return Ok(ChecksSelection::MissingCandidate);
    };
    crate::delivery::round::require(connection, &attempt.id)?;
    let waived =
        crate::workflow::progression::waived(connection, &attempt.id, "checks", candidate)?;
    let observe = || CheckObservation::read(connection, &attempt.id, true);
    if let Some((check_id, status, run)) = blocked_check_on(connection, attempt, candidate)? {
        if status == "active" {
            let name = check_name_on(connection, &check_id)?;
            let mut message = format!("Waiting for {name} to finish.");
            if waived {
                message.push_str(" The waiver does not stop a running check.");
            }
            return Ok(ChecksSelection::CheckExecutionUnsettled {
                check_id,
                run,
                message,
            });
        }
        if status == "uncertain" || !waived {
            return Ok(ChecksSelection::CheckFailed {
                check_id,
                status,
                run,
                observed: observe()?,
            });
        }
    }
    if !waived {
        let (configured, _) = selected_check_completion_on(connection, attempt, candidate)?;
        if let Some(check_id) = next_required_check_on(connection, attempt, candidate)? {
            return Ok(ChecksSelection::RunCheck {
                check_id,
                observed: observe()?,
            });
        }
        if configured == 0 {
            return Ok(ChecksSelection::NoSelectedChecks(observe()?));
        }
    }
    if !manager_conformance_ready_on(connection, attempt)? {
        if let Some(session_id) = manager_interrupt_pending_on(connection, &attempt.id)? {
            return Ok(ChecksSelection::WaitForManagerStop { session_id });
        }
        if !active_role_on(connection, &attempt.id, "manager")? {
            return unless_provider_held(
                connection,
                attempt,
                RoleKind::Manager,
                ChecksSelection::DispatchConformanceManager,
                ChecksSelection::ProviderHeld,
            );
        }
        if crate::store::eligible_manager_service_stop(connection, &attempt.id, &attempt.phase)?
            .is_some()
        {
            return Ok(ChecksSelection::StopManagerForConformance);
        }
        return Ok(ChecksSelection::ConformanceMissing);
    }
    match final_explorer_ready_on(connection, attempt, candidate)? {
        None => {
            if let Some(session_id) = manager_interrupt_pending_on(connection, &attempt.id)? {
                return Ok(ChecksSelection::WaitForManagerStop { session_id });
            }
            if !active_role_on(connection, &attempt.id, "manager")? {
                return unless_provider_held(
                    connection,
                    attempt,
                    RoleKind::Manager,
                    ChecksSelection::DispatchFinalExplorerManager,
                    ChecksSelection::ProviderHeld,
                );
            }
            if crate::store::eligible_manager_service_stop(connection, &attempt.id, &attempt.phase)?
                .is_some()
            {
                return Ok(ChecksSelection::StopManagerForFinalExplorer);
            }
            return Ok(ChecksSelection::WaitForFinalExplorerDecision);
        }
        Some(false) => return Ok(ChecksSelection::WaitForActivatedExplorer),
        Some(true) => {}
    }
    Ok(ChecksSelection::Complete(
        manager_completion_boundary(connection, attempt)?,
        CheckObservation::read(connection, &attempt.id, true)?,
    ))
}

fn held_check_decision(
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
) -> AttemptDecision {
    blocked_attempt_decision(
        attempt,
        "workflow.checks_held",
        DecisionDisposition::Waiting,
        DecisionEvidenceState::Pending,
        DecisionOwner::Human,
        serde_json::json!({"hold_checks":true}),
        Some(ChecksHeld.to_string()),
        prerequisites,
        waiting(attempt, "checks_held"),
        AttemptDecisionFlow::Skip,
        None,
        Vec::new(),
    )
}

fn evaluate_checks(
    connection: &Connection,
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
) -> Result<AttemptDecision> {
    let selection = classify_checks(connection, attempt)?;
    if matches!(selection, ChecksSelection::RunCheck { .. })
        && checks_held(connection, &attempt.id)?
    {
        return Ok(held_check_decision(attempt, prerequisites));
    }
    let candidate = attempt.candidate_hash.as_deref();
    let mut decision = match &selection {
        ChecksSelection::MissingCandidate => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.frozen_candidate_missing",
            DecisionDisposition::Held,
            DecisionEvidenceState::Missing,
            DecisionOwner::Service,
            serde_json::json!({"phase":attempt.phase}),
            serde_json::json!({"action":"held","reason":"frozen_candidate_missing"}),
        ),
        ChecksSelection::CheckFailed {
            check_id, status, ..
        } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.check_failure",
            DecisionDisposition::Held,
            DecisionEvidenceState::Uncertain,
            DecisionOwner::Human,
            serde_json::json!({"check_id":check_id,"status":status}),
            serde_json::json!({
                "action":"held",
                "reason":"check_failure",
                "suite":check_id,
                "status":status,
            }),
        ),
        ChecksSelection::RunCheck { check_id, .. } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.selected_check_authority_unobserved",
            DecisionDisposition::Held,
            DecisionEvidenceState::Unknown,
            DecisionOwner::Service,
            serde_json::json!({"check_id":check_id,"evaluated":false}),
            serde_json::json!({
                "action":"waiting",
                "for":"selected_check_authority",
                "attempt_id":attempt.id,
                "check_id":check_id,
            }),
        ),
        ChecksSelection::NoSelectedChecks(_) => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.no_plan_selected_trip_checks",
            DecisionDisposition::Held,
            DecisionEvidenceState::Missing,
            DecisionOwner::Human,
            serde_json::json!({"selected_checks_revision":attempt.selected_checks_revision}),
            serde_json::json!({"action":"held","reason":"no_plan_selected_trip_checks"}),
        ),
        ChecksSelection::CheckExecutionUnsettled {
            check_id,
            run,
            message,
        } => blocked_attempt_decision(
            attempt,
            "workflow.check_execution_unsettled",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"candidate_hash":candidate,"check_id":check_id,
                "check_run_id":run}),
            Some(message.clone()),
            prerequisites,
            serde_json::json!({"action":"waiting","for":"check_execution",
                "check_id":check_id,"check_run_id":run,"message":message}),
            AttemptDecisionFlow::Observe,
            None,
            Vec::new(),
        ),
        ChecksSelection::WaitForManagerStop { session_id } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_service_stop_quiescence",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"session_id":session_id}),
            serde_json::json!({
                "action":"waiting",
                "for":"manager_service_stop_quiescence",
                "attempt_id":attempt.id,
                "session_id":session_id,
            }),
        ),
        ChecksSelection::DispatchConformanceManager => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Manager,
            "workflow.manager_conformance_dispatch_available",
        )?,
        ChecksSelection::StopManagerForConformance => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.manager_conformance_stop_available",
        ),
        ChecksSelection::ConformanceMissing => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_conformance_or_lane_yield_missing",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"candidate_hash":candidate}),
            serde_json::json!({
                "action":"waiting",
                "for":"manager_conformance",
            }),
        ),
        ChecksSelection::DispatchFinalExplorerManager => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Manager,
            "workflow.final_explorer_decision_dispatch_available",
        )?,
        ChecksSelection::StopManagerForFinalExplorer => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.final_explorer_decision_stop_available",
        ),
        ChecksSelection::WaitForFinalExplorerDecision => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_final_explorer_decision",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"candidate_hash":candidate}),
            serde_json::json!({
                "action":"waiting",
                "for":"manager_final_explorer_decision",
                "attempt_id":attempt.id,
                "candidate_hash":candidate,
            }),
        ),
        ChecksSelection::WaitForActivatedExplorer => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.activated_final_explorer_evidence",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"candidate_hash":candidate}),
            serde_json::json!({
                "action":"waiting",
                "for":"activated_final_explorer_evidence",
                "attempt_id":attempt.id,
                "candidate_hash":candidate,
            }),
        ),
        ChecksSelection::ProviderHeld(held) => provider_hold_decision(attempt, prerequisites, held),
        ChecksSelection::Complete(boundary, _) => manager_boundary_decision(
            attempt,
            prerequisites,
            "completed_checks_and_final_explorer",
            "workflow.completed_checks_transaction_unobserved",
            boundary,
        ),
    };
    decision.advance = AttemptAdvance::Checks(selection);
    Ok(decision)
}

fn classify_handoff(connection: &Connection, attempt: &Attempt) -> Result<HandoffSelection> {
    if exact_handoff_ready_on(connection, attempt)? {
        return Ok(HandoffSelection::Complete(manager_completion_boundary(
            connection, attempt,
        )?));
    }
    if let Some(session_id) = manager_interrupt_pending_on(connection, &attempt.id)? {
        return Ok(HandoffSelection::WaitForManagerStop { session_id });
    }
    if !active_role_on(connection, &attempt.id, "manager")? {
        return unless_provider_held(
            connection,
            attempt,
            RoleKind::Manager,
            HandoffSelection::DispatchManager,
            HandoffSelection::ProviderHeld,
        );
    }
    if crate::store::eligible_manager_service_stop(connection, &attempt.id, &attempt.phase)?
        .is_some()
    {
        return Ok(HandoffSelection::StopManager);
    }
    Ok(HandoffSelection::WaitForManagerHandoff)
}

fn evaluate_handoff(
    connection: &Connection,
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
) -> Result<AttemptDecision> {
    let selection = classify_handoff(connection, attempt)?;
    let mut decision = match &selection {
        HandoffSelection::Complete(boundary) => manager_boundary_decision(
            attempt,
            prerequisites,
            "completed_final_review_handoff",
            "workflow.completed_handoff_transaction_unobserved",
            boundary,
        ),
        HandoffSelection::WaitForManagerStop { session_id } => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_service_stop_quiescence",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"session_id":session_id}),
            serde_json::json!({
                "action":"waiting",
                "for":"manager_service_stop_quiescence",
                "attempt_id":attempt.id,
                "session_id":session_id,
            }),
        ),
        HandoffSelection::DispatchManager => role_dispatch_decision(
            connection,
            attempt,
            prerequisites,
            RoleKind::Manager,
            "workflow.handoff_manager_dispatch_available",
        )?,
        HandoffSelection::ProviderHeld(held) => {
            provider_hold_decision(attempt, prerequisites, held)
        }
        HandoffSelection::StopManager => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.handoff_manager_stop_available",
        ),
        HandoffSelection::WaitForManagerHandoff => phase_wait_decision(
            attempt,
            prerequisites,
            "workflow.manager_handoff",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Provider,
            serde_json::json!({"candidate_hash":attempt.candidate_hash}),
            waiting(attempt, "manager_handoff"),
        ),
    };
    decision.advance = AttemptAdvance::Handoff(selection);
    Ok(decision)
}

fn manager_boundary_decision(
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
    obligation: &str,
    transaction_reason: &str,
    boundary: &ManagerCompletionBoundary,
) -> AttemptDecision {
    match boundary {
        ManagerCompletionBoundary::Ready => phase_wait_decision(
            attempt,
            prerequisites,
            transaction_reason,
            DecisionDisposition::Held,
            DecisionEvidenceState::Unknown,
            DecisionOwner::Service,
            serde_json::json!({"evaluated":false,"candidate_hash":attempt.candidate_hash}),
            serde_json::json!({
                "action":"waiting",
                "for":"owner_transaction_recheck",
                "attempt_id":attempt.id,
                "obligation":obligation,
            }),
        ),
        ManagerCompletionBoundary::RequestStop { .. } => ready_attempt_decision(
            attempt,
            prerequisites,
            "workflow.manager_service_stop_available",
        ),
        ManagerCompletionBoundary::Waiting {
            reason,
            session_id,
            generation_status,
            session_status,
            readiness,
            quiescent,
        } => {
            let mut evidence = serde_json::Map::new();
            evidence.insert(
                "obligation".into(),
                serde_json::Value::String(obligation.into()),
            );
            let mut legacy = serde_json::Map::from_iter([
                ("action".into(), serde_json::Value::String("waiting".into())),
                ("for".into(), serde_json::Value::String((*reason).into())),
                (
                    "attempt_id".into(),
                    serde_json::Value::String(attempt.id.clone()),
                ),
                (
                    "obligation".into(),
                    serde_json::Value::String(obligation.into()),
                ),
            ]);
            for (key, value) in [
                ("session_id", session_id),
                ("manager_generation_status", generation_status),
                ("manager_session_status", session_status),
                ("manager_readiness", readiness),
            ] {
                if let Some(value) = value {
                    evidence.insert(key.into(), serde_json::Value::String(value.clone()));
                    legacy.insert(key.into(), serde_json::Value::String(value.clone()));
                }
            }
            if let Some(value) = quiescent {
                evidence.insert("process_group_quiescent".into(), (*value).into());
                legacy.insert("process_group_quiescent".into(), (*value).into());
            }
            phase_wait_decision(
                attempt,
                prerequisites,
                manager_boundary_reason_code(reason),
                DecisionDisposition::Waiting,
                DecisionEvidenceState::Pending,
                DecisionOwner::Service,
                serde_json::Value::Object(evidence),
                serde_json::Value::Object(legacy),
            )
        }
    }
}

fn manager_boundary_reason_code(reason: &str) -> &'static str {
    match reason {
        "current_manager_completion_boundary" => "workflow.current_manager_completion_boundary",
        "manager_service_stop_quiescence" => "workflow.manager_service_stop_quiescence",
        "manager_quiescence_or_recovery" => "workflow.manager_quiescence_or_recovery",
        "manager_safe_completion_boundary" => "workflow.manager_safe_completion_boundary",
        _ => "workflow.manager_completion_boundary_unknown",
    }
}

#[allow(clippy::too_many_arguments)]
fn phase_wait_decision(
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
    reason_code: &str,
    disposition: DecisionDisposition,
    state: DecisionEvidenceState,
    owner: DecisionOwner,
    evidence: serde_json::Value,
    legacy: serde_json::Value,
) -> AttemptDecision {
    blocked_attempt_decision(
        attempt,
        reason_code,
        disposition,
        state,
        owner,
        evidence,
        None,
        prerequisites,
        legacy,
        AttemptDecisionFlow::Observe,
        None,
        Vec::new(),
    )
}

fn unless_provider_held<T>(
    connection: &Connection,
    attempt: &Attempt,
    role: RoleKind,
    dispatch: T,
    held: impl FnOnce(ProviderFailureHeld) -> T,
) -> Result<T> {
    // Every selection guarded here starts or resumes the role's default lane.
    let hold = crate::store::provider_failure_hold_on(connection, &attempt.id, role, "default")?;
    Ok(hold.map_or(dispatch, held))
}

fn provider_hold_decision(
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
    held: &ProviderFailureHeld,
) -> AttemptDecision {
    let cooldown = held.expires_at.is_some();
    let mut decision = blocked_attempt_decision(
        attempt,
        "workflow.provider_failure_hold",
        DecisionDisposition::Held,
        DecisionEvidenceState::Pending,
        if cooldown {
            DecisionOwner::Service
        } else {
            DecisionOwner::Human
        },
        serde_json::json!({
            "hold_id":held.hold_id,
            "session_id":held.session_id,
            "role":held.role,
            "kind":held.kind,
            "expires_at":held.expires_at,
        }),
        Some(crate::workflow::provider_failure_hold_message(
            held.role, held.kind, cooldown,
        )),
        prerequisites,
        provider_hold_wait(&attempt.id, held),
        AttemptDecisionFlow::Skip,
        Some(DecisionNextAction {
            operation: "release_provider_failure_hold".into(),
            enabled: true,
            owner: DecisionOwner::Human,
            binding: DecisionActionBinding {
                session_id: Some(held.session_id.clone()),
                role: Some(held.role),
                ..attempt_binding(attempt)
            },
            accounting_note: None,
        }),
        vec!["release_provider_failure_hold".into()],
    );
    decision.explanation.subject.session_id = Some(held.session_id.clone());
    decision
}

fn provider_hold_wait(attempt_id: &str, held: &ProviderFailureHeld) -> serde_json::Value {
    serde_json::json!({
        "action":"held",
        "for":"provider_failure_hold",
        "attempt_id":attempt_id,
        "hold_id":held.hold_id,
        "session_id":held.session_id,
        "role":held.role,
    })
}

fn capacity_decision(
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
    provider: &str,
    role: &str,
    reason: String,
) -> AttemptDecision {
    blocked_attempt_decision(
        attempt,
        "workflow.provider_capacity",
        DecisionDisposition::RetryDeferred,
        DecisionEvidenceState::Pending,
        DecisionOwner::Service,
        serde_json::json!({"provider":provider,"role":role}),
        Some(reason),
        prerequisites,
        waiting(attempt, "provider_capacity"),
        AttemptDecisionFlow::Skip,
        None,
        Vec::new(),
    )
}

fn role_dispatch_decision(
    connection: &Connection,
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
    role: RoleKind,
    ready_reason: &str,
) -> Result<AttemptDecision> {
    let Some((provider, wait)) = role_capacity_for_attempt(connection, attempt, role)? else {
        return Ok(blocked_attempt_decision(
            attempt,
            "workflow.role_capacity_unobserved",
            DecisionDisposition::Held,
            DecisionEvidenceState::Unknown,
            DecisionOwner::Service,
            serde_json::json!({"role":role,"evaluated":false}),
            Some(format!(
                "Check the saved {role} profile. Its provider is missing or unsupported."
            )),
            prerequisites,
            waiting(attempt, "provider_capacity"),
            AttemptDecisionFlow::Skip,
            None,
            Vec::new(),
        ));
    };
    if let Some(reason) = wait {
        return Ok(capacity_decision(
            attempt,
            prerequisites,
            &provider,
            &role.to_string(),
            reason,
        ));
    }
    if role == RoleKind::Manager {
        return Ok(blocked_attempt_decision(
            attempt,
            "workflow.manager_dispatch_route_unobserved",
            DecisionDisposition::Held,
            DecisionEvidenceState::Unknown,
            DecisionOwner::Service,
            serde_json::json!({
                "evaluated":false,
                "phase":attempt.phase,
                "role":role,
                "intended_reason_code":ready_reason,
            }),
            None,
            prerequisites,
            waiting(attempt, "manager_resume_or_fresh_dispatch_classification"),
            AttemptDecisionFlow::Observe,
            None,
            Vec::new(),
        ));
    }
    let mut prerequisites = prerequisites;
    prerequisites.push(attempt_prerequisite(
        "workflow.provider_capacity_available",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"provider":provider,"role":role}),
        None,
    ));
    Ok(blocked_attempt_decision(
        attempt,
        "workflow.role_admission_transaction_unobserved",
        DecisionDisposition::Held,
        DecisionEvidenceState::Unknown,
        DecisionOwner::Service,
        serde_json::json!({
            "evaluated":false,
            "phase":attempt.phase,
            "provider":provider,
            "role":role,
            "intended_reason_code":ready_reason,
        }),
        None,
        prerequisites,
        waiting(attempt, "owner_admission_transaction"),
        AttemptDecisionFlow::Observe,
        None,
        Vec::new(),
    ))
}

fn role_capacity_for_attempt(
    connection: &Connection,
    attempt: &Attempt,
    role: RoleKind,
) -> Result<Option<(String, Option<String>)>> {
    let role_name = role.to_string();
    let provider = connection
        .query_row(
            "SELECT p.provider FROM trip_attempt_profiles a JOIN provider_capacity p
             ON p.provider=json_extract(CASE WHEN json_valid(a.profile_json) THEN a.profile_json END,'$.provider')
             WHERE a.attempt_id=?1 AND a.role=?2",
            params![attempt.id, role_name],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(provider) = provider else {
        return Ok(None);
    };
    Ok(Some((
        provider.clone(),
        crate::store::role_wait(connection, &provider, role, &attempt.id, None, None)?,
    )))
}

fn unknown_phase_decision(
    attempt: &Attempt,
    prerequisites: Vec<DecisionPrerequisite>,
    reason_code: &str,
) -> AttemptDecision {
    blocked_attempt_decision(
        attempt,
        reason_code,
        DecisionDisposition::Held,
        DecisionEvidenceState::Unknown,
        DecisionOwner::Service,
        serde_json::json!({"phase":attempt.phase,"evaluated":false}),
        None,
        prerequisites,
        waiting(attempt, "owner_prerequisite_evaluation"),
        AttemptDecisionFlow::Observe,
        None,
        Vec::new(),
    )
}

fn ready_attempt_decision(
    attempt: &Attempt,
    mut prerequisites: Vec<DecisionPrerequisite>,
    reason_code: &str,
) -> AttemptDecision {
    prerequisites.push(attempt_prerequisite(
        reason_code,
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"phase":attempt.phase}),
        None,
    ));
    AttemptDecision {
        legacy: serde_json::json!({
            "action":"waiting",
            "attempt_id":attempt.id,
            "phase":attempt.phase,
            "for":"coordinator_action",
        }),
        explanation: attempt_explanation(
            attempt,
            reason_code,
            DecisionDisposition::Ready,
            None,
            prerequisites,
            DecisionOwnership {
                owner: DecisionOwner::Service,
                state: attempt.status.clone(),
                binding: attempt_binding(attempt),
            },
            None,
            DecisionControlPolicy::default(),
        ),
        flow: AttemptDecisionFlow::Observe,
        advance: AttemptAdvance::None,
    }
}

#[allow(clippy::too_many_arguments)]
fn blocked_attempt_decision(
    attempt: &Attempt,
    reason_code: &str,
    disposition: DecisionDisposition,
    state: DecisionEvidenceState,
    owner: DecisionOwner,
    evidence: serde_json::Value,
    message: Option<String>,
    mut prerequisites: Vec<DecisionPrerequisite>,
    legacy: serde_json::Value,
    flow: AttemptDecisionFlow,
    next_action: Option<DecisionNextAction>,
    allowed_controls: Vec<String>,
) -> AttemptDecision {
    let blocker = attempt_prerequisite(reason_code, state, owner, evidence, message);
    let disabled_reason_code = next_action
        .as_ref()
        .is_none_or(|action| !action.enabled)
        .then(|| reason_code.into());
    prerequisites.push(blocker.clone());
    prerequisites.push(attempt_prerequisite(
        "workflow.remaining_phase_prerequisites",
        DecisionEvidenceState::Unknown,
        DecisionOwner::Service,
        serde_json::json!({"evaluated":false,"short_circuit":reason_code}),
        None,
    ));
    AttemptDecision {
        legacy,
        explanation: attempt_explanation(
            attempt,
            reason_code,
            disposition,
            Some(blocker),
            prerequisites,
            DecisionOwnership {
                owner,
                state: attempt.status.clone(),
                binding: attempt_binding(attempt),
            },
            next_action,
            DecisionControlPolicy {
                allowed_controls,
                disabled_reason_code,
            },
        ),
        flow,
        advance: AttemptAdvance::None,
    }
}

fn attempt_prerequisite(
    code: &str,
    state: DecisionEvidenceState,
    owner: DecisionOwner,
    evidence: serde_json::Value,
    message: Option<String>,
) -> DecisionPrerequisite {
    DecisionPrerequisite {
        code: code.into(),
        state,
        owner,
        evidence,
        message,
    }
}

fn attempt_binding(attempt: &Attempt) -> DecisionActionBinding {
    DecisionActionBinding {
        project_id: Some(attempt.project_id.clone()),
        task_id: Some(attempt.task_id.clone()),
        attempt_id: Some(attempt.id.clone()),
        expected_task_version: Some(attempt.task_version),
        selected_checks_revision: decision_uses_check_revision(&attempt.phase)
            .then_some(attempt.selected_checks_revision),
        plan_hash: attempt.plan_hash.clone(),
        candidate_hash: attempt.candidate_hash.clone(),
        ..DecisionActionBinding::default()
    }
}

fn attempt_explanation(
    attempt: &Attempt,
    reason_code: &str,
    disposition: DecisionDisposition,
    primary_blocker: Option<DecisionPrerequisite>,
    prerequisites: Vec<DecisionPrerequisite>,
    ownership: DecisionOwnership,
    next_action: Option<DecisionNextAction>,
    control_policy: DecisionControlPolicy,
) -> DecisionExplanation {
    DecisionExplanation {
        decision_schema: DECISION_SCHEMA_V1,
        reason_code: reason_code.into(),
        disposition,
        subject: DecisionSubject {
            project_id: Some(attempt.project_id.clone()),
            task_id: Some(attempt.task_id.clone()),
            attempt_id: Some(attempt.id.clone()),
            ..DecisionSubject::default()
        },
        observed_revision: attempt_observed_revision(attempt),
        primary_blocker,
        prerequisites,
        ownership,
        next_action,
        control_policy,
    }
}

fn attempt_observed_revision(attempt: &Attempt) -> DecisionObservedRevision {
    DecisionObservedRevision {
        task_version: Some(attempt.task_version),
        project_version: None,
        attempt_phase: Some(attempt.phase.clone()),
        configuration_revision: Some(attempt.configuration_revision),
        selected_checks_revision: decision_uses_check_revision(&attempt.phase)
            .then_some(attempt.selected_checks_revision),
        plan_hash: attempt.plan_hash.clone(),
        candidate_hash: attempt.candidate_hash.clone(),
    }
}

fn decision_uses_check_revision(phase: &str) -> bool {
    matches!(
        phase,
        "checks" | "final_review" | "manager_handoff" | "awaiting_human_review"
    )
}

fn active_role_on(connection: &Connection, attempt: &str, role: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1 AND role=?2
           AND status IN ('launch_reserved','running','stopping'))",
        params![attempt, role],
        |row| row.get(0),
    )?)
}

fn attach_decision(
    mut value: serde_json::Value,
    decision: &DecisionExplanation,
) -> Result<serde_json::Value> {
    value
        .as_object_mut()
        .ok_or_else(|| anyhow!("coordinator outcome must be an object"))?
        .insert("decision".into(), serde_json::to_value(decision)?);
    Ok(value)
}

fn classify_attempt_for_tick(
    app: &Application,
    attempt_id: &str,
) -> Result<Option<(Attempt, AttemptDecision)>> {
    let classify = || -> Result<Option<(Attempt, AttemptDecision)>> {
        let mut connection = app.store.admission_connection()?;
        let transaction = connection.transaction()?;
        let attempt = active_attempts_from_connection(&transaction)?
            .into_iter()
            .find(|attempt| attempt.id == attempt_id);
        let Some(attempt) = attempt else {
            transaction.commit()?;
            return Ok(None);
        };
        let mut decision = evaluate_attempt(&transaction, &attempt)?;
        if let AttemptAdvance::Checks(ChecksSelection::RunCheck { check_id, observed }) =
            &mut decision.advance
        {
            observed.bind_inputs(&transaction, attempt_id, check_id)?;
        }
        let observed_at = Utc::now().to_rfc3339();
        transaction.commit()?;
        // A provisional check decision is audited only when the guarded
        // transition commits. A superseded read has no effect to record.
        if !matches!(
            decision.advance,
            AttemptAdvance::Checks(
                ChecksSelection::RunCheck { .. }
                    | ChecksSelection::CheckFailed { .. }
                    | ChecksSelection::NoSelectedChecks(_)
            )
        ) && matches!(
            decision.explanation.disposition,
            DecisionDisposition::Waiting
                | DecisionDisposition::Held
                | DecisionDisposition::RetryDeferred
        ) {
            if !record_attempt_observation(
                &mut connection,
                &attempt,
                &decision.explanation,
                &observed_at,
            )? {
                return Ok(None);
            }
        }
        Ok(Some((attempt, decision)))
    };
    classify().map_err(|error| {
        subject_failure(
            error,
            attempt_id,
            SubjectStep::AttemptClassification,
            StepEffect::None,
            serde_json::json!({}),
        )
    })
}

// This records an observation, never dispatch authority. A transcript frame
// on another connection must not hold up the whole queue.
fn record_attempt_observation(
    connection: &mut Connection,
    attempt: &Attempt,
    decision: &DecisionExplanation,
    observed_at: &str,
) -> Result<bool> {
    let write = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !active_attempts_from_connection(&write)?.contains(attempt) {
        return Ok(false);
    }
    audit_coordinator_decision(&write, decision, observed_at)?;
    write.commit()?;
    Ok(true)
}

fn refreshed_attempt_decision(
    app: &Application,
    attempt_id: &str,
) -> Result<Option<DecisionExplanation>> {
    Ok(classify_attempt_for_tick(app, attempt_id)?.map(|(_, decision)| decision.explanation))
}

fn audit_coordinator_decision(
    connection: &Connection,
    decision: &DecisionExplanation,
    now: &str,
) -> Result<()> {
    let task_id = decision
        .subject
        .task_id
        .as_deref()
        .ok_or_else(|| anyhow!("coordinator decision omitted its task identity"))?;
    let canonical = decision.canonical_value();
    let previous: Option<String> = connection
        .query_row(
            "SELECT detail_json FROM audit_events
             WHERE event_code='decision.explanation.changed'
               AND entity_kind='task' AND entity_id=?1
             ORDER BY rowid DESC LIMIT 1",
            params![task_id],
            |row| row.get(0),
        )
        .optional()?;
    if previous
        .as_deref()
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
        .and_then(|value| value.get("canonical").cloned())
        .as_ref()
        == Some(&canonical)
    {
        return Ok(());
    }
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','decision.explanation.changed','task',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            task_id,
            serde_json::json!({"canonical":canonical,"explanation":decision}).to_string(),
            now,
        ],
    )?;
    Ok(())
}

fn legacy_wait_is_visible(value: &serde_json::Value) -> bool {
    matches!(
        value.get("for").and_then(serde_json::Value::as_str),
        Some(
            "manager_lane_admission"
                | "implementation_lane_capacity"
                | "required_lane_yields"
                | "yielded_lane_quiescence"
                | "accepted_lane_yield_receipts"
                | "manager_integration_request"
                | "integration_dispatch_uncertain"
                | "implementer_stop_quiescence"
                | "manager_service_stop_quiescence"
                | "current_manager_completion_boundary"
                | "manager_quiescence_or_recovery"
                | "manager_safe_completion_boundary"
                | "completed_checks_manager_boundary_recheck"
                | "completed_handoff_manager_boundary_recheck"
        )
    )
}

fn is_committed_action(value: &serde_json::Value) -> bool {
    // A hold this step recorded changed workflow state; an observed hold did not.
    value
        .get("hold_recorded")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        || !matches!(
            value.get("action").and_then(|value| value.as_str()),
            Some(
                "waiting"
                    | "held"
                    | "idle"
                    | "guidance_queued"
                    | "draining_control"
                    | "recovery_required_for_cancel"
                    | "control_rejected"
                    | "coordinator_failure_held",
            ) | None
        )
}

fn mark_attempt_served(app: &Application, attempt: &str) -> Result<()> {
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now().to_rfc3339();
    let budget: i64 = transaction.query_row(
        "SELECT step_budget FROM attempts WHERE id=?1",
        params![attempt],
        |row| row.get(0),
    )?;
    transaction.execute(
        "UPDATE attempts SET last_coordinator_at=?1,step_budget=CASE WHEN step_budget>0 THEN step_budget-1 ELSE step_budget END WHERE id=?2",
        params![now, attempt],
    )?;
    // A step that recorded its own hold already stopped the attempt; pausing would replace that hold.
    if budget == 1
        && transaction.execute(
            "UPDATE attempts SET status='held',updated_at=?1 WHERE id=?2 AND status!='needs_input'",
            params![now, attempt],
        )? == 1
    {
        transaction.execute("UPDATE tasks SET attention='paused',version=version+1,updated_at=?1 WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",params![now,attempt])?;
    }
    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','coordinator.action.committed','attempt',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),attempt,serde_json::json!({"single_step_completed":budget==1}).to_string(),now])?;
    transaction.commit()?;
    Ok(())
}

fn advance_task_approval(
    app: &Application,
    attempt: &Attempt,
    approval: TaskApproval,
) -> Result<serde_json::Value> {
    use crate::domain::{HumanCommand, TripHumanAction};
    let operation_id = uuid::Uuid::new_v4().to_string();
    let command = match approval {
        TaskApproval::Plan(plan_hash) => HumanCommand::ApprovePlan {
            operation_id,
            task_id: attempt.task_id.clone(),
            attempt_id: attempt.id.clone(),
            expected_version: attempt.task_version,
            plan_hash,
        },
        TaskApproval::Implementation(plan_hash) => HumanCommand::Trip {
            operation_id,
            action: TripHumanAction::AuthorizeImplementation {
                task_id: attempt.task_id.clone(),
                attempt_id: attempt.id.clone(),
                expected_task_version: attempt.task_version,
                plan_hash,
            },
        },
    };
    // Run the existing exact-plan transitions independently. Revocation can
    // win either race, including between plan approval and permission to edit.
    let result = crate::workflow::execute_authorized(app, &attempt.id, &command)?;
    Ok(serde_json::json!({
        "action":result.state,"attempt_id":attempt.id,"operation_id":result.operation_id,
        "authority":"task_access"
    }))
}

fn advance_planning(
    app: &Application,
    attempt: &Attempt,
    selection: PlanningSelection,
) -> Result<serde_json::Value> {
    match selection {
        PlanningSelection::FreezePlan => {
            let snapshot = app.reviews.freeze(&attempt.id, "plan")?;
            Ok(
                serde_json::json!({"action":"plan_frozen","attempt_id":attempt.id,"snapshot":snapshot}),
            )
        }
        PlanningSelection::QuiesceCompletedManager { session_id } => {
            app.interrupt_completed_role(&session_id)?;
            Ok(serde_json::json!({
                "action":"quiescing_completed_role",
                "role":"manager",
                "session_id":session_id,
                "completion":"current_plan_ready"
            }))
        }
        PlanningSelection::NotifyManagerOfExplorerEvidence { decision_id } => {
            let mut connection = app.store.lock()?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current = active_attempts_from_connection(&transaction)?
                .into_iter()
                .find(|current| current.id == attempt.id);
            let queued = if let Some(current) = current {
                let decision = evaluate_attempt(&transaction, &current)?;
                if matches!(decision.advance, AttemptAdvance::Planning(
                    PlanningSelection::NotifyManagerOfExplorerEvidence { decision_id: ref id }
                ) if id == &decision_id)
                {
                    let notice = planning_explorer_evidence_notice(&current, &decision_id);
                    queue_manager_notice_on(&transaction, &current, &notice, true)?
                } else {
                    false
                }
            } else {
                false
            };
            transaction.commit()?;
            if queued {
                return Ok(
                    serde_json::json!({"action":"manager_explorer_evidence_notified",
                    "attempt_id":attempt.id,"explorer_decision_id":decision_id}),
                );
            }
            Ok(waiting(attempt, "current_manager_plan"))
        }
        PlanningSelection::WaitForManagerPlan => Ok(waiting(attempt, "current_manager_plan")),
        PlanningSelection::DispatchManager => {
            let prompt = crate::workflow_resources::render(
                RoleKind::Manager,
                &serde_json::json!({"task_id":attempt.task_id,"attempt_id":attempt.id,"phase":attempt.phase,"title":attempt.title,"description":attempt.description,"acceptance_criteria":attempt.criteria,"required_outcome":"plan_ready"}),
            )?;
            let (launch, resumed) = dispatch_or_resume_manager(app, &attempt.id, &prompt)?;
            Ok(serde_json::json!({
                "action":if resumed {"manager_resumed"} else {"manager_dispatched"},
                "attempt_id":attempt.id,
                "session_id":launch.session_id
            }))
        }
        PlanningSelection::ProviderHeld(held) => Ok(provider_hold_wait(&attempt.id, &held)),
        PlanningSelection::ApplyManagerProposal => {
            Ok(apply_manager_proposal(app, attempt, "plan_review")?
                .unwrap_or_else(|| waiting(attempt, "manager_plan_and_transition")))
        }
        PlanningSelection::WaitForManagerProposal => {
            Ok(waiting(attempt, "manager_plan_and_transition"))
        }
    }
}

fn advance_implementation(
    app: &Application,
    attempt: &Attempt,
    selection: ImplementationSelection,
) -> Result<serde_json::Value> {
    match selection {
        ImplementationSelection::ApplyManagerProposal => {
            Ok(apply_manager_proposal(app, attempt, "code_review")?
                .unwrap_or_else(|| waiting(attempt, "implementation_or_manager_transition")))
        }
        ImplementationSelection::WaitForManagerStop { session_id } => Ok(serde_json::json!({
            "action":"waiting",
            "for":"manager_service_stop_quiescence",
            "attempt_id":attempt.id,
            "session_id":session_id,
        })),
        ImplementationSelection::DispatchManager => {
            let feedback = latest_rework_feedback(app, &attempt.id)?;
            let approvals = {
                let connection = app.store.lock()?;
                crate::trip::human_approval_context(&connection, &attempt.id)?
            };
            let prompt = crate::workflow_resources::render(
                RoleKind::Manager,
                &serde_json::json!({
                    "task_id":attempt.task_id,
                    "attempt_id":attempt.id,
                    "phase":attempt.phase,
                    "title":attempt.title,
                    "description":attempt.description,
                    "acceptance_criteria":attempt.criteria,
                    "rework_feedback":feedback,
                    "plan_hash":attempt.plan_hash,
                    "human_approval_context":approvals,
                    "coordination_contract":"read current role context and its human_approval_context; do not repeat satisfied approval checkpoints from the historical task description. After the exact candidate is frozen, inspect evidence and propose code_review. Preserve independent holds and scope limits."
                }),
            )?;
            let (launch, resumed) = dispatch_or_resume_manager(app, &attempt.id, &prompt)?;
            Ok(serde_json::json!({
                "action":if resumed {"manager_resumed"} else {"manager_dispatched"},
                "attempt_id":attempt.id,
                "session_id":launch.session_id,
                "context":"fresh_implementation_attempt"
            }))
        }
        ImplementationSelection::WaitForLaneAdmission { reviewed_lanes } => Ok(serde_json::json!({
            "action":"waiting",
            "for":"manager_lane_admission",
            "attempt_id":attempt.id,
            "reviewed_lanes":reviewed_lanes,
            "configured_lanes":0,
        })),
        ImplementationSelection::HandleYieldedWriter(writer) => match writer {
            YieldedLaneWriterState::Invalid { lane_key } => Ok(serde_json::json!({
                "action":"waiting",
                "for":"accepted_lane_yield_receipts",
                "attempt_id":attempt.id,
                "lane_key":lane_key,
            })),
            YieldedLaneWriterState::NotQuiescent {
                lane_key,
                session_id,
                generation_status,
                session_status,
            } if generation_status == "running" && session_status == "running" => {
                app.interrupt_completed_role(&session_id)?;
                Ok(serde_json::json!({
                    "action":"yielded_lane_interrupt",
                    "attempt_id":attempt.id,
                    "lane_key":lane_key,
                    "session_id":session_id,
                }))
            }
            YieldedLaneWriterState::NotQuiescent {
                lane_key,
                session_id,
                generation_status,
                session_status,
            } => Ok(serde_json::json!({
                "action":"waiting",
                "for":"yielded_lane_quiescence",
                "attempt_id":attempt.id,
                "lane_key":lane_key,
                "session_id":session_id,
                "generation_status":generation_status,
                "session_status":session_status,
            })),
        },
        ImplementationSelection::DispatchLane {
            dispatch,
            configured,
            unyielded,
        } => {
            let prompt =
                crate::workflow_resources::render(RoleKind::Implementer, &dispatch.prompt_context)?;
            match app.dispatch_implementation_lane(&attempt.id, &dispatch.lane_key, &prompt) {
                Ok(launch) => Ok(serde_json::json!({
                    "action":"implementation_lane_dispatched",
                    "attempt_id":attempt.id,
                    "lane_key":dispatch.lane_key,
                    "session_id":launch.session_id,
                    "invocation":"initial",
                    "profile_session":dispatch.profile_session,
                })),
                Err(error) if format!("{error:#}").contains("capacity") => {
                    let lane_status = implementation_lane_waiting(app, &attempt.id)?;
                    Ok(serde_json::json!({
                        "action":"waiting",
                        "for":"implementation_lane_capacity",
                        "attempt_id":attempt.id,
                        "configured_lanes":configured,
                        "unyielded_lanes":unyielded,
                        "lane_status":lane_status,
                    }))
                }
                Err(error) => Err(error),
            }
        }
        ImplementationSelection::WaitForRequiredYields {
            configured,
            unyielded,
        } => {
            let lane_status = implementation_lane_waiting(app, &attempt.id)?;
            Ok(serde_json::json!({
                "action":"waiting",
                "for":"required_lane_yields",
                "attempt_id":attempt.id,
                "configured_lanes":configured,
                "unyielded_lanes":unyielded,
                "lane_status":lane_status,
            }))
        }
        ImplementationSelection::RepairHandoffBlocked { notice, notify } => {
            if notify && queue_manager_notice(app, attempt, &notice, true)? {
                Ok(
                    serde_json::json!({"action":"manager_repair_handoff_correction_notified","attempt_id":attempt.id}),
                )
            } else {
                Ok(waiting(attempt, "manager_repair_handoff_correction"))
            }
        }
        ImplementationSelection::NotifyIntegrationReady => {
            if queue_manager_notice(app, attempt, INTEGRATION_READY_NOTICE, true)? {
                Ok(serde_json::json!({
                    "action":"manager_integration_ready_notified",
                    "attempt_id":attempt.id,
                }))
            } else {
                Ok(waiting(attempt, "manager_integration_request"))
            }
        }
        ImplementationSelection::WaitForIntegrationRequest { configured } => {
            Ok(serde_json::json!({
                "action":"waiting",
                "for":"manager_integration_request",
                "attempt_id":attempt.id,
                "configured_lanes":configured,
            }))
        }
        ImplementationSelection::HoldUncertainIntegrationDispatch { .. } => {
            Ok(waiting(attempt, "integration_dispatch_uncertain"))
        }
        ImplementationSelection::DispatchIntegration {
            request_id,
            capsule,
        } => {
            let lane_receipts = {
                let connection = app.store.lock()?;
                let mut statement=connection.prepare("SELECT json_object('lane_key',lane_key,'source_hashes',json(source_hashes_json),'yield_receipt',json(receipt_json)) FROM implementation_lanes WHERE attempt_id=?1 AND required=1 AND state='yielded' ORDER BY lane_key")?;
                let rows = statement
                    .query_map(params![attempt.id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows.into_iter()
                    .map(|value| serde_json::from_str::<serde_json::Value>(&value))
                    .collect::<serde_json::Result<Vec<_>>>()?
            };
            let prompt = crate::workflow_resources::render(
                RoleKind::Implementer,
                &serde_json::json!({
                    "task_id":attempt.task_id,
                    "attempt_id":attempt.id,
                    "phase":attempt.phase,
                    "title":attempt.title,
                    "description":attempt.description,
                    "acceptance_criteria":attempt.criteria,
                    "plan_hash":attempt.plan_hash,
                    "integration_capsule":serde_json::from_str::<serde_json::Value>(&capsule)?,
                    "lane_receipts":lane_receipts,
                    "required_outcome":"candidate_ready",
                    "integration_only":true,
                }),
            )?;
            let launch = match app.dispatch_attempt_role(
                &attempt.id,
                RoleKind::Implementer,
                &prompt,
            ) {
                Ok(launch) => launch,
                Err(error) => {
                    let connection = app.store.lock()?;
                    let unreserved: bool = connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM trip_integration_dispatch
                         WHERE request_id=?1 AND session_id IS NULL)",
                        params![request_id],
                        |row| row.get(0),
                    )?;
                    return Err(subject_failure(
                        error,
                        &attempt.id,
                        SubjectStep::AttemptAdvance,
                        if unreserved {
                            StepEffect::None
                        } else {
                            StepEffect::Possible
                        },
                        serde_json::json!({"phase":attempt.phase,"integration_request_id":request_id}),
                    ));
                }
            };
            crate::trip::reconcile_integration_dispatch(
                &app.store,
                Some((&request_id, &launch.session_id)),
            )?
            .ok_or_else(|| anyhow!("integration launch returned without its exact confirmed start"))
        }
        ImplementationSelection::QuiesceCompletedImplementer { session_id } => {
            // The application seam records the request durably under synthetic
            // dispatch and uses the boot-bound supervisor in production.
            app.interrupt_completed_role(&session_id)?;
            Ok(serde_json::json!({
                "action":"quiescing_completed_role",
                "role":"implementer",
                "session_id":session_id,
            }))
        }
        ImplementationSelection::WaitForImplementerStop { session_id } => Ok(serde_json::json!({
            "action":"waiting",
            "for":"implementer_stop_quiescence",
            "attempt_id":attempt.id,
            "session_id":session_id,
        })),
        ImplementationSelection::FreezeCandidate => {
            let snapshot = match app.reviews.freeze(&attempt.id, "candidate") {
                Ok(value) => value,
                Err(_) if crate::delivery::round::unfinished(&*app.store.lock()?, &attempt.id)? => {
                    return Ok(
                        serde_json::json!({"action":"waiting","for":"local_commit","attempt_id":attempt.id}),
                    )
                }
                Err(error) => return Err(error),
            };
            queue_manager_notice(app, attempt, CANDIDATE_FROZEN_NOTICE, false)?;
            Ok(serde_json::json!({
                "action":"candidate_frozen",
                "attempt_id":attempt.id,
                "snapshot":snapshot,
            }))
        }
        ImplementationSelection::DispatchImplementer => {
            let feedback = latest_rework_feedback(app, &attempt.id)?;
            let prompt = crate::workflow_resources::render(
                RoleKind::Implementer,
                &serde_json::json!({
                    "task_id":attempt.task_id,
                    "attempt_id":attempt.id,
                    "phase":attempt.phase,
                    "title":attempt.title,
                    "description":attempt.description,
                    "acceptance_criteria":attempt.criteria,
                    "rework_feedback":feedback,
                    "required_outcome":"candidate_ready",
                }),
            )?;
            let (launch, resumed) =
                dispatch_or_resume_retained_role(app, &attempt.id, &prompt, RoleKind::Implementer)?;
            Ok(serde_json::json!({
                "action":"implementer_dispatched",
                "attempt_id":attempt.id,
                "session_id":launch.session_id,
                "resumed":resumed,
            }))
        }
        ImplementationSelection::ProviderHeld(held) => Ok(provider_hold_wait(&attempt.id, &held)),
        ImplementationSelection::StopManagerForCandidate => {
            queue_manager_notice(app, attempt, CANDIDATE_FROZEN_NOTICE, false)?;
            Ok(quiesce_manager_for_obligation(
                app,
                attempt,
                "current_frozen_candidate_code_review",
            )?
            .unwrap_or_else(|| waiting(attempt, "implementation_or_manager_transition")))
        }
        ImplementationSelection::WaitForManagerTransition => {
            if attempt.candidate_hash.is_some() {
                queue_manager_notice(app, attempt, CANDIDATE_FROZEN_NOTICE, false)?;
            }
            Ok(waiting(attempt, "implementation_or_manager_transition"))
        }
    }
}
enum YieldedLaneWriterState {
    Invalid {
        lane_key: String,
    },
    NotQuiescent {
        lane_key: String,
        session_id: String,
        generation_status: String,
        session_status: String,
    },
}

fn implementation_lane_state_on(
    connection: &Connection,
    attempt: &Attempt,
) -> Result<Option<ImplementationLaneState>> {
    let configured: i64 = connection.query_row(
        "SELECT COUNT(*) FROM implementation_lanes WHERE attempt_id=?1",
        params![attempt.id],
        |row| row.get(0),
    )?;
    if configured == 0 {
        return Ok(None);
    }
    crate::trip::require_configured_lanes_match_reviewed(connection, &attempt.id)?;
    let unyielded = connection.query_row(
        "SELECT COUNT(*) FROM implementation_lanes
         WHERE attempt_id=?1 AND required=1 AND state!='yielded'",
        params![attempt.id],
        |row| row.get(0),
    )?;
    let integration = connection
        .query_row(
            "SELECT r.id,r.capsule_json,r.state='dispatched',d.request_id IS NOT NULL AND d.session_id IS NULL
             FROM trip_integration_requests r
             LEFT JOIN trip_integration_dispatch d ON d.request_id=r.id
             WHERE r.attempt_id=?1 AND r.state IN ('requested','dispatched')",
            params![attempt.id],
            |row| {
                Ok(if row.get::<_, bool>(2)? {
                    IntegrationRequest::Dispatched
                } else if row.get::<_, bool>(3)? {
                    IntegrationRequest::Dispatchable {
                        request_id: row.get(0)?,
                        capsule: row.get(1)?,
                    }
                } else {
                    IntegrationRequest::Uncertain {
                        request_id: row.get(0)?,
                    }
                })
            },
        )
        .optional()?;
    Ok(Some(ImplementationLaneState {
        configured,
        unyielded,
        integration,
    }))
}

fn yielded_lane_writer_state(
    connection: &Connection,
    attempt: &Attempt,
) -> Result<Option<YieldedLaneWriterState>> {
    let invalid = connection
        .query_row(
            "SELECT l.lane_key FROM implementation_lanes l
             WHERE l.attempt_id=?1 AND l.required=1 AND l.state='yielded' AND
               (l.yielded_at IS NULL OR l.receipt_json='{}' OR json_valid(l.receipt_json)=0
                OR NOT EXISTS(SELECT 1 FROM lane_generations lg
                  JOIN role_generations rg ON rg.id=lg.effective_generation_id
                  JOIN sessions s ON s.role_generation_id=rg.id AND s.lane_id=l.id
                  WHERE lg.lane_id=l.id AND rg.attempt_id=l.attempt_id
                    AND rg.role='implementer' AND rg.lane_id=l.id
                    AND rg.created_at<=l.yielded_at AND s.created_at<=l.yielded_at
                    AND s.id=(SELECT candidate.id FROM sessions candidate
                      WHERE candidate.role_generation_id=rg.id
                      ORDER BY candidate.created_at DESC,candidate.rowid DESC LIMIT 1)))
             ORDER BY l.lane_key LIMIT 1",
            params![attempt.id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(lane_key) = invalid {
        return Ok(Some(YieldedLaneWriterState::Invalid { lane_key }));
    }
    Ok(connection
        .query_row(
            "SELECT l.lane_key,s.id,rg.status,s.status
             FROM implementation_lanes l JOIN lane_generations lg ON lg.lane_id=l.id
             JOIN role_generations rg ON rg.id=lg.effective_generation_id
             JOIN sessions s ON s.role_generation_id=rg.id AND s.lane_id=l.id
             WHERE l.attempt_id=?1 AND l.required=1 AND l.state='yielded'
               AND l.yielded_at IS NOT NULL AND l.receipt_json!='{}'
               AND rg.attempt_id=l.attempt_id AND rg.role='implementer' AND rg.lane_id=l.id
               AND rg.created_at<=l.yielded_at AND s.created_at<=l.yielded_at
               AND s.id=(SELECT candidate.id FROM sessions candidate
                 WHERE candidate.role_generation_id=rg.id
                 ORDER BY candidate.created_at DESC,candidate.rowid DESC LIMIT 1)
               AND NOT(rg.status='exited' AND s.status='exited'
                 AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1)
             ORDER BY l.lane_key LIMIT 1",
            params![attempt.id],
            |row| {
                Ok(YieldedLaneWriterState::NotQuiescent {
                    lane_key: row.get(0)?,
                    session_id: row.get(1)?,
                    generation_status: row.get(2)?,
                    session_status: row.get(3)?,
                })
            },
        )
        .optional()?)
}

fn next_implementation_lane_on(
    connection: &Connection,
    attempt: &Attempt,
) -> Result<Option<LaneDispatch>> {
    let row: Option<(String, String, String, String)> = connection
        .query_row(
            "SELECT l.lane_key,
                    json_object('id',l.id,'lane_key',l.lane_key,
                      'owned_paths',json(l.owned_paths_json),
                      'shared_paths',json(l.shared_paths_json),
                      'protected_paths',json(l.protected_paths_json),
                      'dependencies',json(l.dependencies_json),
                      'source_hashes',json(l.source_hashes_json),
                      'frozen_seams_hash',l.frozen_seams_hash),
                    p.plan_json,json_extract(ap.profile_json,'$.session')
             FROM implementation_lanes l
             JOIN attempts a ON a.id=l.attempt_id
             JOIN trip_structured_plans p ON p.id=a.structured_plan_id
               AND p.plan_hash=a.plan_hash AND p.approved_at IS NOT NULL
               AND p.implementation_authorized_at IS NOT NULL
             JOIN trip_attempt_profiles ap ON ap.attempt_id=a.id AND ap.role='implementer'
             WHERE l.attempt_id=?1 AND l.required=1 AND l.state='admitted'
               AND NOT EXISTS(SELECT 1 FROM role_generations rg WHERE rg.lane_id=l.id)
               AND NOT EXISTS(SELECT 1 FROM json_each(l.dependencies_json) dependency
                 JOIN implementation_lanes prerequisite
                   ON prerequisite.attempt_id=l.attempt_id
                  AND prerequisite.lane_key=dependency.value
                 WHERE prerequisite.state!='yielded')
             ORDER BY l.lane_key LIMIT 1",
            params![attempt.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((lane_key, lane, structured_plan, profile_session)) = row else {
        return Ok(None);
    };
    if profile_session != "retained" {
        bail!("implementation lane profile violates the retained-session workflow contract")
    }
    Ok(Some(LaneDispatch {
        lane_key,
        profile_session,
        prompt_context: serde_json::json!({
            "task_id":attempt.task_id,
            "attempt_id":attempt.id,
            "phase":attempt.phase,
            "title":attempt.title,
            "description":attempt.description,
            "acceptance_criteria":attempt.criteria,
            "plan_hash":attempt.plan_hash,
            "approved_structured_plan":serde_json::from_str::<serde_json::Value>(&structured_plan)?,
            "implementation_lane":serde_json::from_str::<serde_json::Value>(&lane)?,
            "required_outcome":"yield_lane",
            "dispatch_contract":{
                "invocation":"initial",
                "profile_session":"retained",
                "automatic_retry":false,
                "manager_integration_required":true
            }
        }),
    }))
}

fn implementation_lane_waiting(app: &Application, attempt_id: &str) -> Result<serde_json::Value> {
    let connection = app.store.lock()?;
    let profile_session: String = connection.query_row(
        "SELECT json_extract(profile_json,'$.session') FROM trip_attempt_profiles
         WHERE attempt_id=?1 AND role='implementer'",
        params![attempt_id],
        |row| row.get(0),
    )?;
    let mut statement = connection.prepare(
        "SELECT l.lane_key,l.state,
                NOT EXISTS(SELECT 1 FROM json_each(l.dependencies_json) dependency
                  JOIN implementation_lanes prerequisite
                    ON prerequisite.attempt_id=l.attempt_id
                   AND prerequisite.lane_key=dependency.value
                  WHERE prerequisite.state!='yielded'),
                (SELECT rg.status FROM role_generations rg WHERE rg.lane_id=l.id
                  ORDER BY rg.generation DESC LIMIT 1),
                (SELECT s.status FROM sessions s JOIN role_generations rg
                  ON rg.id=s.role_generation_id WHERE rg.lane_id=l.id
                  ORDER BY rg.generation DESC,s.created_at DESC LIMIT 1),
                (SELECT s.launch_state FROM sessions s JOIN role_generations rg
                  ON rg.id=s.role_generation_id WHERE rg.lane_id=l.id
                  ORDER BY rg.generation DESC,s.created_at DESC LIMIT 1),
                (SELECT rc.state FROM restart_candidates rc JOIN sessions s ON s.id=rc.session_id
                  JOIN role_generations rg ON rg.id=s.role_generation_id WHERE rg.lane_id=l.id
                  ORDER BY rc.created_at DESC LIMIT 1)
         FROM implementation_lanes l
         WHERE l.attempt_id=?1 AND l.required=1 AND l.state!='yielded'
         ORDER BY l.lane_key",
    )?;
    let rows = statement
        .query_map(params![attempt_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut initial_dispatch_eligible = Vec::new();
    let mut dependency_waiting = Vec::new();
    let mut active = Vec::new();
    let mut failed_waiting = Vec::new();
    let mut retained_restart_eligible = Vec::new();
    for (lane, state, dependencies_yielded, generation, session, launch, restart) in rows {
        if generation.is_none() {
            if dependencies_yielded && state == "admitted" {
                initial_dispatch_eligible.push(lane);
            } else {
                dependency_waiting.push(lane);
            }
            continue;
        }
        let detail = serde_json::json!({
            "lane_key":lane,
            "lane_state":state,
            "generation_status":generation,
            "session_status":session,
            "launch_state":launch,
            "restart_state":restart,
            "automatic_retry":false,
            "recovery":"explicit public recovery or exact retained resume required"
        });
        if detail["generation_status"] == "running"
            || detail["generation_status"] == "launch_reserved"
            || detail["generation_status"] == "stopping"
        {
            active.push(detail);
        } else {
            if matches!(
                detail["restart_state"].as_str(),
                Some("parked" | "queued_capacity")
            ) {
                retained_restart_eligible.push(detail["lane_key"].clone());
            }
            failed_waiting.push(detail);
        }
    }
    Ok(serde_json::json!({
        "profile_session":profile_session,
        "initial_dispatch_eligible":initial_dispatch_eligible,
        "dependency_waiting":dependency_waiting,
        "active":active,
        "failed_lanes_waiting":failed_waiting,
        "retained_restart_eligible":retained_restart_eligible,
        "retained_resume_policy":"parked or queued_capacity rows are eligible for the existing restart control; every other resume is revalidated by the existing public exact-resume path; the coordinator does not retry or replace a started lane"
    }))
}

fn advance_review(
    app: &Application,
    attempt: &Attempt,
    selection: ReviewSelection,
) -> Result<serde_json::Value> {
    let role = selection.role.to_string();
    match selection.action {
        ReviewAction::ReconcileUnanswered(receipt) => app.reconcile_unanswered_review(&receipt),
        ReviewAction::QuiesceCompleted { session_id } => {
            app.supervisor.interrupt(&session_id)?;
            Ok(serde_json::json!({
                "action":"quiescing_completed_role",
                "role":role,
                "session_id":session_id,
            }))
        }
        ReviewAction::ConsumeResult => {
            if let Some(value) = consume_review_result(app, attempt, selection.kind)? {
                Ok(value)
            } else {
                advance_review_request(app, attempt, selection.kind, selection.role)
            }
        }
        ReviewAction::WaitForProfileChange { .. } => Ok(serde_json::json!({
            "action":"waiting",
            "for":"role_profile_change",
            "attempt_id":attempt.id,
            "role":role,
        })),
        ReviewAction::ProviderHeld(held) => Ok(provider_hold_wait(&attempt.id, &held)),
        ReviewAction::CloseUnansweredRecheck { request_id } => {
            let now = Utc::now().to_rfc3339();
            let mut connection = app.store.lock()?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let closed = crate::review::close_unanswered_final_repair_recheck(
                &transaction,
                &attempt.id,
                &now,
            )?;
            transaction.commit()?;
            Ok(match closed {
                Some(request_id) => serde_json::json!({
                    "action":"final_repair_recheck_closed",
                    "attempt_id":attempt.id,
                    "request_id":request_id,
                    "phase":"needs_input",
                }),
                None => serde_json::json!({
                    "action":"waiting",
                    "for":"review_result",
                    "request_id":request_id,
                }),
            })
        }
        ReviewAction::Dispatch => {
            advance_review_request(app, attempt, selection.kind, selection.role)
        }
        ReviewAction::Wait { request_id, state } => Ok(if state == "ambiguous" {
            serde_json::json!({"action":"held","reason":"review_delivery_ambiguous","request_id":request_id})
        } else {
            serde_json::json!({"action":"waiting","for":"review_result","request_id":request_id})
        }),
    }
}

fn advance_review_request(
    app: &Application,
    attempt: &Attempt,
    kind: &str,
    role: RoleKind,
) -> Result<serde_json::Value> {
    let prompt = crate::workflow_resources::render(
        role,
        &serde_json::json!({
            "task_id":attempt.task_id,
            "attempt_id":attempt.id,
            "phase":attempt.phase,
            "review_kind":kind,
            "plan_hash":attempt.plan_hash,
            "candidate_hash":attempt.candidate_hash,
            "title":attempt.title,
            "description":attempt.description,
            "acceptance_criteria":attempt.criteria,
        }),
    )?;
    let handoff = serde_json::json!({
        "task_id":attempt.task_id,
        "attempt_id":attempt.id,
        "phase":attempt.phase,
        "plan_hash":attempt.plan_hash,
        "candidate_hash":attempt.candidate_hash,
    });
    let saved = {
        let db = app.store.lock()?;
        crate::review::replacement::pending(&db, &attempt.id, kind)?
    };
    let (prompt, handoff) = saved.map_or((prompt, handoff), |r| (r.prompt, r.handoff));
    let request = match app
        .reviews
        .reserve_request(&attempt.id, kind, &prompt, handoff)
    {
        Ok(request) => request,
        // The reviewer settings changed after this tick classified the
        // attempt; the next evaluation shows the wait.
        Err(error) if format!("{error:#}").contains("profile change pending") => {
            return Ok(serde_json::json!({
                "action":"waiting",
                "for":"role_profile_change",
                "attempt_id":attempt.id,
                "role":role,
            }))
        }
        Err(error)
            if error.to_string().contains("review budget exhausted")
                || error.to_string().contains("task review limit is exhausted") =>
        {
            return Ok(
                serde_json::json!({"action":"held","for":"review_budget_exhausted",
                "attempt_id":attempt.id,"review_kind":kind}),
            )
        }
        Err(error) => {
            if let Some(held) = error.downcast_ref::<crate::review::ReleasedRecheck>() {
                return Ok(serde_json::json!({"action":"final_repair_recheck_held",
                    "request_id":held.request_id,"detail":error.to_string()}));
            }
            return Err(error);
        }
    };
    match request.state.as_str() {
        "reserved" | "nondelivered" => {
            let launch = match app.dispatch_reserved_review(&request) {
                Ok(launch) => launch,
                Err(error) => {
                    let held: bool = app.store.lock()?.query_row(
                        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks f JOIN tasks t ON t.id=f.task_id
                         WHERE f.review_request_id=?1 AND f.state='reserved' AND t.attention='needs_input')",
                        [&request.request_id], |row| row.get(0),
                    )?;
                    if held {
                        return Ok(serde_json::json!({"action":"final_repair_recheck_held",
                            "request_id":request.request_id,"detail":error.to_string()}));
                    }
                    return Err(error);
                }
            };
            Ok(serde_json::json!({
                "action":"review_dispatched",
                "kind":kind,
                "request_id":request.request_id,
                "session_id":launch.session_id,
            }))
        }
        "delivered" | "launching" => Ok(serde_json::json!({
            "action":"waiting",
            "for":"review_result",
            "request_id":request.request_id,
        })),
        "ambiguous" => Ok(serde_json::json!({
            "action":"held",
            "reason":"review_delivery_ambiguous",
            "request_id":request.request_id,
        })),
        state => Ok(serde_json::json!({
            "action":"held",
            "reason":format!("review_request_{state}"),
            "request_id":request.request_id,
        })),
    }
}
fn consume_review_result(
    app: &Application,
    attempt: &Attempt,
    kind: &str,
) -> Result<Option<serde_json::Value>> {
    let expected_role = match kind {
        "plan" => "plan_reviewer",
        "code" => "code_reviewer",
        "final" => "final_verifier",
        _ => bail!("unknown review kind"),
    };
    let mut connection = app.store.admission_connection()?;
    let read = connection.transaction()?;
    let Some(observed) = eligible_review_result(&read, attempt, kind, expected_role)? else {
        return Ok(None);
    };
    let access = if kind == "plan" && observed.2 == "needs_rework" {
        Some(task_access::InspectedGrant::read(&read, &attempt.id, true)?)
    } else {
        None
    };
    read.commit()?;

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if eligible_review_result(&transaction, attempt, kind, expected_role)?.as_ref()
        != Some(&observed)
    {
        return Ok(None);
    }
    let (request_id, result_id, verdict, summary, metadata) = observed;
    let now = Utc::now().to_rfc3339();
    if !["approved", "request_changes", "needs_rework"].contains(&verdict.as_str()) {
        bail!("review returned an unsupported verdict")
    }
    // A code result delivered in the final repair round counts only as the
    // receipt's dedicated recheck; any other result stays unconsumed.
    if kind == "code" {
        if let crate::review::RecheckBinding::Held(reason) =
            crate::review::final_repair_code_review_binding(
                &transaction,
                Some(&app.store.compatibility_bundles),
                &attempt.id,
                Some((request_id.as_str(), true)),
            )?
        {
            crate::review::hold_final_repair_recheck(&transaction, &attempt.id, &reason, &now)?;
            transaction.commit()?;
            // A committed hold, not a wait: the task attention changed.
            return Ok(Some(serde_json::json!({
                "action":"final_repair_recheck_held",
                "reason":"final_repair_recheck_invalid",
                "attempt_id":attempt.id,
                "request_id":request_id,
                "detail":reason,
            })));
        }
    }
    let plan_revision_grant = match access {
        Some(grant) => grant.current(&transaction)?,
        None => None,
    };
    let repair_held = crate::workflow::progression::prepare_correction(
        &transaction,
        &app.store.compatibility_bundles,
        &attempt.id,
        kind,
        &verdict,
        &request_id,
        &result_id,
        &now,
    )?;
    let recheck = kind == "code"
        && crate::review::settle_final_repair_recheck(&transaction, &request_id, &verdict, &now)?;
    transaction.execute("UPDATE review_requests SET delivery_state='finished',verdict=?1,feedback=?2,updated_at=?3 WHERE id=?4 AND delivery_state='delivered'",params![verdict,summary,now,request_id])?;
    let clearing = verdict != "approved";
    // A nonapproving final-repair recheck ends incomplete; it never reopens
    // implementation for another repair or ordinary review.
    let phase = if repair_held || (recheck && clearing) {
        "needs_input"
    } else {
        crate::workflow::review_transition_phase(kind, &verdict)?
    };
    transaction.execute(
        "UPDATE attempts SET phase=?1,
         plan_hash=CASE WHEN ?2 AND ?3='plan' THEN NULL ELSE plan_hash END,
         plan_approved_at=CASE WHEN ?2 AND ?3='plan' THEN NULL ELSE plan_approved_at END,
         candidate_hash=CASE WHEN ?2 THEN NULL ELSE candidate_hash END,
         accepted_snapshot_id=CASE WHEN ?2 THEN NULL ELSE accepted_snapshot_id END,
         updated_at=?4 WHERE id=?5",
        params![phase, clearing, kind, now, attempt.id],
    )?;
    // As with a manual verdict: proposals bound to the cleared plan or
    // candidate and the old phase can never be applied again.
    if clearing {
        crate::store::cancel_queued_candidate_notice(&transaction, &attempt.id, &now)?;
        transaction.execute(
            "UPDATE controls SET state='superseded',updated_at=?1
             WHERE attempt_id=?2 AND kind='transition_proposal' AND state='proposed'",
            params![now, attempt.id],
        )?;
    }
    transaction.execute(
        "UPDATE role_results SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL",
        params![now, result_id],
    )?;
    if kind == "plan" && verdict != "approved" && !repair_held {
        crate::store::record_plan_rejection(
            &transaction,
            &attempt.id,
            &request_id,
            attempt
                .plan_hash
                .as_deref()
                .ok_or_else(|| anyhow!("plan rejection lost its frozen plan hash"))?,
            &verdict,
            &summary,
            &now,
        )?;
    }
    if kind == "plan" && verdict == "approved" {
        transaction.execute(
            "UPDATE trip_structured_plans SET review_request_id=?1,reviewed_at=?2
             WHERE attempt_id=?3 AND plan_hash=?4 AND reviewed_at IS NULL",
            params![request_id, now, attempt.id, attempt.plan_hash],
        )?;
    }
    transaction.execute(
        "UPDATE tasks SET version=version+1,
         attention=CASE
           WHEN ?1 AND attention NOT IN ('paused','pause_requested','needs_recovery')
             THEN 'needs_input'
           ELSE attention
         END,
         updated_at=?2 WHERE id=?3",
        params![
            (verdict == "needs_rework" && plan_revision_grant.is_none())
                || repair_held
                || (recheck && clearing),
            now,
            attempt.task_id
        ],
    )?;
    if verdict == "needs_rework" && plan_revision_grant.is_none() {
        let reviewer = expected_role
            .parse::<RoleKind>()
            .map_or("The reviewer", RoleKind::label);
        record_attention_hold(
            &transaction,
            &attempt.id,
            "needs_input",
            &AttentionHold {
                code: "review_needs_rework",
                message: format!("{reviewer} found problems that need a different approach. Read the feedback in the task's Activity tab, then choose Continue to let the manager rework it, or cancel the task."),
            },
            &now,
        )?;
    }
    let op = uuid::Uuid::new_v4().to_string();
    let mut detail = serde_json::json!({"kind":kind,"verdict":verdict,"repair_held":repair_held,"metadata":serde_json::from_str::<serde_json::Value>(&metadata)?});
    if let Some(grant) = plan_revision_grant {
        detail["plan_revision_grant_id"] = grant.into();
    }
    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','review.result.applied','review_request',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),op,request_id,detail.to_string(),now])?;
    transaction.commit()?;
    Ok(Some(
        serde_json::json!({"action":"review_applied","kind":kind,"verdict":verdict,"request_id":request_id,"phase":phase}),
    ))
}

fn eligible_review_result(
    connection: &Connection,
    attempt: &Attempt,
    kind: &str,
    expected_role: &str,
) -> Result<Option<(String, String, String, String, String)>> {
    Ok(connection
        .query_row(
            "SELECT r.id,rr.id,rr.outcome,rr.summary,rr.metadata_json FROM review_requests r
             JOIN role_results rr ON rr.role_generation_id=r.role_generation_id AND rr.session_id=r.session_id
             JOIN role_generations rg ON rg.id=rr.role_generation_id JOIN sessions s ON s.id=rr.session_id
             WHERE r.attempt_id=?1 AND r.review_kind=?2 AND r.delivery_state='delivered' AND rg.role=?3
               AND s.status='exited'
               AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
               AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
               AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
             ORDER BY rr.created_at LIMIT 1",
            params![attempt.id, kind, expected_role],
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
        .optional()?)
}

fn blocked_check_on(
    connection: &Connection,
    attempt: &Attempt,
    candidate: &str,
) -> Result<Option<(String, String, String)>> {
    crate::checks::trip_blocker(connection, &attempt.id, candidate, None)
}

fn next_required_check_on(
    connection: &Connection,
    attempt: &Attempt,
    candidate: &str,
) -> Result<Option<String>> {
    crate::checks::next_trip_check(connection, &attempt.id, candidate)
}

fn selected_check_completion_on(
    connection: &Connection,
    attempt: &Attempt,
    candidate: &str,
) -> Result<(i64, bool)> {
    Ok(connection.query_row(
        "SELECT (SELECT COUNT(*) FROM trip_selected_checks selected
                   JOIN attempts current ON current.id=selected.attempt_id
                   WHERE selected.attempt_id=?1
                     AND selected.revision=current.selected_checks_revision
                     AND selected.required=1),
                EXISTS(SELECT 1 FROM check_runs
                  WHERE attempt_id=?1 AND candidate_hash=?2
                    AND status IN ('launch_reserved','running','recovery_required'))",
        params![attempt.id, candidate],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

fn manager_conformance_ready_on(connection: &Connection, attempt: &Attempt) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts current JOIN trip_conformance_receipts receipt
           ON receipt.attempt_id=current.id AND receipt.revision=current.manager_conformance_revision
           AND receipt.candidate_hash=current.candidate_hash WHERE current.id=?1)
         AND NOT EXISTS(SELECT 1 FROM implementation_lanes
           WHERE attempt_id=?1 AND required=1 AND state!='yielded')
         AND NOT EXISTS(SELECT 1 FROM role_generations
           WHERE attempt_id=?1 AND role='implementer'
             AND status IN ('launch_reserved','running','stopping'))",
        params![attempt.id],
        |row| row.get(0),
    )?)
}

fn final_explorer_ready_on(
    connection: &Connection,
    attempt: &Attempt,
    candidate: &str,
) -> Result<Option<bool>> {
    let decision: Option<String> = connection.query_row(
        "SELECT id FROM trip_explorer_decisions WHERE attempt_id=?1 AND stage='final' AND candidate_hash=?2
         ORDER BY created_at DESC LIMIT 1", params![attempt.id,candidate], |r|r.get(0),
    ).optional()?;
    if let Some(id) = decision {
        if crate::workflow::progression::waived(connection, &attempt.id, "exploration", &id)? {
            return Ok(Some(true));
        }
    }
    Ok(connection
        .query_row(
            "SELECT activated=0 OR outcome_json IS NOT NULL FROM trip_explorer_decisions
             WHERE attempt_id=?1 AND stage='final' AND candidate_hash=?2
             ORDER BY created_at DESC LIMIT 1",
            params![attempt.id, candidate],
            |row| row.get(0),
        )
        .optional()?)
}

#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_CHECK_HOLD: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

fn publish_check_hold(
    app: &Application,
    attempt: &Attempt,
    expected: &CheckObservation,
    check: Option<&str>,
    run: Option<&str>,
    hold: AttentionHold<'_>,
) -> Result<bool> {
    let candidate = attempt
        .candidate_hash
        .as_deref()
        .context("Missing check candidate")?;
    let mut reader = app.store.admission_connection()?;
    let read = reader.transaction()?;
    let observed = CheckObservation::read(&read, &attempt.id, true)?;
    if !observed.same_obligation(expected)
        || (run.is_none() && !expected.current(&read, &attempt.id)?)
        || !observed.current(&read, &attempt.id)?
    {
        return Ok(false);
    }
    let inspection = if hold.code == "check_files_unavailable" {
        None
    } else {
        Some(observed.inspect(&read, &attempt.id)?)
    };
    if hold.code == "check_needs_approval"
        && crate::checks::selected_authorized_on(
            &read,
            &attempt.id,
            check.context("Missing check selection")?,
        )?
    {
        return Ok(false);
    }
    read.commit()?;
    #[cfg(test)]
    if let Some(change) = BEFORE_CHECK_HOLD.take() {
        change();
    }
    if inspection.is_none()
        && !observed.files_unavailable(
            &app.store,
            &attempt.id,
            check.context("Missing selected check")?,
        )?
    {
        return Ok(false);
    }
    let mut connection = app.store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !observed.current(&tx, &attempt.id)?
        || inspection.is_some_and(|files| files.verify().is_err())
    {
        return Ok(false);
    }
    let blocked = blocked_check_on(&tx, attempt, candidate)?;
    let same = match (check, run) {
        (Some(check), Some(run)) => blocked.is_some_and(|(id, status, actual)| {
            id == check
                && actual == run
                && match hold.code {
                    "check_not_started" => status == "not_started",
                    "check_interrupted" => status == "interrupted",
                    "check_evidence_incomplete" => status == "incomplete",
                    "check_failed" => status == "finished",
                    _ => status == "uncertain",
                }
        }),
        (Some(check), None) => {
            blocked.is_none()
                && next_required_check_on(&tx, attempt, candidate)?.as_deref() == Some(check)
                && !selected_check_completion_on(&tx, attempt, candidate)?.1
        }
        (None, None) => {
            blocked.is_none()
                && selected_check_completion_on(&tx, attempt, candidate)? == (0, false)
        }
        _ => false,
    };
    if !same {
        return Ok(false);
    }
    commit_check_hold(tx, attempt, candidate, check, run, hold, None)
}

fn publish_check_safety_hold(
    app: &Application,
    attempt: &Attempt,
    observed: &CheckObservation,
    check: &str,
    run: &str,
    hold: AttentionHold<'_>,
) -> Result<bool> {
    let candidate = attempt
        .candidate_hash
        .as_deref()
        .context("Missing check candidate")?;
    let mut connection = app.store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !observed.current_for_progress(&tx, &attempt.id)?
        || !crate::workflow::progression::waived(&tx, &attempt.id, "checks", candidate)?
        || !blocked_check_on(&tx, attempt, candidate)?
            .is_some_and(|(id, state, actual)| id == check && state == "uncertain" && actual == run)
    {
        return Ok(false);
    }
    commit_check_hold(tx, attempt, candidate, Some(check), Some(run), hold, None)
}

fn commit_check_hold(
    tx: rusqlite::Transaction<'_>,
    attempt: &Attempt,
    candidate: &str,
    check: Option<&str>,
    run: Option<&str>,
    hold: AttentionHold<'_>,
    previous_approval: Option<&str>,
) -> Result<bool> {
    let (status, attention) = if let Some(event) = previous_approval {
        if !current_attention_hold(&tx, &attempt.id, "needs_input")?
            .is_some_and(|h| h.event_id == event && h.reason == "check_needs_approval")
        {
            return Ok(false);
        }
        ("needs_input", "needs_input")
    } else {
        ("running", "none")
    };
    let now = Utc::now().to_rfc3339();
    if tx.execute(
        "UPDATE attempts SET status='needs_input',updated_at=?1 WHERE id=?2 AND task_id=?3
          AND phase='checks' AND candidate_hash=?4 AND status=?5 AND selected_checks_revision=?6",
        params![
            now,
            attempt.id,
            attempt.task_id,
            candidate,
            status,
            attempt.selected_checks_revision
        ],
    )? != 1
    {
        return Ok(false);
    }
    if tx.execute(
        "UPDATE tasks SET attention='needs_input',version=version+1,updated_at=?1
          WHERE id=?2 AND version=?3 AND attention=?4",
        params![now, attempt.task_id, attempt.task_version, attention],
    )? != 1
    {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.attention.changed','attempt',?3,?4,?5)",
        params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),attempt.id,
            serde_json::json!({"attention":"needs_input","reason":hold.code,"message":hold.message,
                "check_id":check,"check_run_id":run,"candidate":candidate,
                "revision":attempt.selected_checks_revision}).to_string(),now],
    )?;
    tx.commit()?;
    Ok(true)
}

pub(crate) fn settle_selected_check_result(
    app: &Application,
    task_id: &str,
    attempt_id: &str,
    check_id: &str,
    result: serde_json::Value,
    observed: Option<&CheckObservation>,
) -> Result<serde_json::Value> {
    if result["evidence"]["task_access_stop_reason"].is_null()
        && result["recovery_required"] != true
        && result["passed"] != true
    {
        let run = result["check_id"]
            .as_str()
            .context("Missing completed check run")?;
        let attempt = active_attempts(app)?
            .into_iter()
            .find(|a| a.id == attempt_id && a.task_id == task_id);
        if let Some(attempt) = attempt {
            publish_check_hold(app, &attempt, observed.context("Missing selected check")?,
                Some(check_id), Some(run), AttentionHold {
                    code: "check_failed",
                    message: format!("The check {} did not pass. Open Checks to review the result before requesting changes.",
                        check_display_name(app, check_id)?),
                })?;
        }
    }
    Ok(serde_json::json!({"action":"check_finished","check_id":check_id,"result":result}))
}

fn check_failure_hold(name: &str, status: &str) -> AttentionHold<'static> {
    let (code, message) = match status {
        "interrupted" => ("check_interrupted", format!("{name} stopped without a passing result. Recovery confirmed it stopped. Review Checks before deciding whether to waive checks for this revision.")),
        "incomplete" => ("check_evidence_incomplete", format!("{name} exited successfully but its input evidence is missing. Review the saved run in Checks.")),
        "not_started" => ("check_not_started", format!("{name} never started. Choose Retry to recheck permissions and try again.")),
        "uncertain" => ("check_uncertain", format!("AgentPane cannot confirm that {name} stopped safely. Review recovery in Diagnostics.")),
        _ => ("check_failed", format!("The check {name} did not pass. Open Checks to review the result before requesting changes.")),
    };
    AttentionHold { code, message }
}

fn advance_checks(
    app: &Application,
    attempt: &Attempt,
    selection: ChecksSelection,
) -> Result<serde_json::Value> {
    match selection {
        ChecksSelection::MissingCandidate => bail!("checks require a frozen candidate"),
        ChecksSelection::CheckFailed {
            check_id,
            status,
            run,
            observed,
        } => {
            let name = check_display_name(app, &check_id)?;
            let hold = check_failure_hold(&name, &status);
            if status == "uncertain" && observed.waived {
                if !publish_check_safety_hold(app, attempt, &observed, &check_id, &run, hold)? {
                    return Ok(waiting(attempt, "check_recovery"));
                }
            } else if !publish_check_hold(
                app,
                attempt,
                &observed,
                Some(&check_id),
                Some(&run),
                hold,
            )? {
                return Ok(waiting(attempt, "check_changed"));
            }
            Ok(serde_json::json!({
                "action":"held","hold_recorded":true,"reason":"check_failure",
                "suite":check_id,"status":status,
            }))
        }
        ChecksSelection::RunCheck { check_id, observed } => {
            if observed.unavailable_message().is_none()
                && !app.checks.selected_authorized(&attempt.id, &check_id)?
            {
                let hold = AttentionHold {
                    code: "check_needs_approval",
                    message: approval_wait_message(&check_display_name(app, &check_id)?),
                };
                if !publish_check_hold(app, attempt, &observed, Some(&check_id), None, hold)? {
                    return Err(CheckChanged.into());
                }
                return Ok(serde_json::json!({
                    "action":"held","hold_recorded":true,
                    "reason":"selected_check_requires_service_permission","check_id":check_id,
                }));
            }
            let result = match app.checks.run_observed(&attempt.id, &check_id, &observed) {
                Ok(value) => value,
                Err(error)
                    if error.is::<CheckFilesUnavailable>()
                        && !error.is::<crate::checks::CheckLaunchError>() =>
                {
                    let hold = AttentionHold {
                        code: "check_files_unavailable",
                        message: file_wait_message(&observed, &error),
                    };
                    if !publish_check_hold(app, attempt, &observed, Some(&check_id), None, hold)? {
                        return Err(CheckChanged.into());
                    }
                    return Ok(serde_json::json!({
                        "action":"held","hold_recorded":true,"attempt_id":attempt.id,
                        "reason":"check_files_unavailable","check_id":check_id
                    }));
                }
                Err(error) => {
                    let Some(launch) = error.downcast_ref::<crate::checks::CheckLaunchError>()
                    else {
                        return Err(error);
                    };
                    let blocked = {
                        let db = app.store.lock()?;
                        blocked_check_on(
                            &db,
                            attempt,
                            attempt.candidate_hash.as_deref().unwrap_or_default(),
                        )?
                    };
                    if let Some((id, status, run)) = blocked {
                        if id == check_id && run == launch.0 {
                            return advance_checks(
                                app,
                                attempt,
                                ChecksSelection::CheckFailed {
                                    check_id,
                                    status,
                                    run,
                                    observed,
                                },
                            );
                        }
                    }
                    // A new selection can retire the obligation while the old
                    // reservation is being refused. It cannot inherit that hold.
                    let db = app.store.lock()?;
                    if db.query_row(
                        &format!(
                            "SELECT EXISTS(SELECT 1 FROM check_runs c
                            WHERE c.id=?1 AND c.attempt_id=?2 AND c.check_id=?3
                              AND c.status IN ('precondition_failed','launch_failed') AND ({}))",
                            crate::recovery::CHECK_UNSPAWNED
                        ),
                        params![launch.0, attempt.id, check_id],
                        |r| r.get::<_, bool>(0),
                    )? {
                        return Err(CheckChanged.into());
                    }
                    return Err(error);
                }
            };
            settle_selected_check_result(
                app,
                &attempt.task_id,
                &attempt.id,
                &check_id,
                result,
                Some(&observed),
            )
        }
        ChecksSelection::NoSelectedChecks(observed) => {
            if !publish_check_hold(app, attempt, &observed, None, None, AttentionHold {
                code: "no_checks_selected",
                message: "The approved plan selected no verification checks, so the result cannot be verified. Request rework with the checks that apply, or cancel the task.".into(),
            })? {
                return Err(CheckChanged.into());
            }
            Ok(serde_json::json!({
                "action":"held","hold_recorded":true,"reason":"no_plan_selected_trip_checks",
            }))
        }
        ChecksSelection::CheckExecutionUnsettled {
            check_id,
            run,
            message,
        } => Ok(serde_json::json!({
            "action":"waiting","for":"check_execution","attempt_id":attempt.id,
            "check_id":check_id,"check_run_id":run,"message":message,
        })),
        ChecksSelection::WaitForManagerStop { session_id } => Ok(serde_json::json!({
            "action":"waiting",
            "for":"manager_service_stop_quiescence",
            "attempt_id":attempt.id,
            "session_id":session_id,
        })),
        ChecksSelection::DispatchConformanceManager => {
            let prompt = crate::workflow_resources::render(
                RoleKind::Manager,
                &serde_json::json!({
                    "task_id":attempt.task_id,
                    "attempt_id":attempt.id,
                    "phase":attempt.phase,
                    "candidate_hash":attempt.candidate_hash,
                    "coordination_contract":"load current role context and submit exact current manager conformance; preserve all human holds and do not fabricate check or lane evidence"
                }),
            )?;
            let (launch, resumed) = dispatch_or_resume_manager(app, &attempt.id, &prompt)?;
            Ok(serde_json::json!({
                "action":if resumed {"manager_resumed"} else {"manager_dispatched"},
                "attempt_id":attempt.id,
                "session_id":launch.session_id,
                "context":"checks_conformance",
            }))
        }
        ChecksSelection::StopManagerForConformance | ChecksSelection::ConformanceMissing => {
            queue_manager_notice(app, attempt, CONFORMANCE_NOTICE, false)?;
            if let Some(value) =
                quiesce_manager_for_obligation(app, attempt, "current_checks_conformance")?
            {
                return Ok(value);
            }
            Ok(serde_json::json!({
                "action":"waiting",
                "for":"manager_conformance",
                "attempt_id":attempt.id,
                "candidate_hash":attempt.candidate_hash,
            }))
        }

        ChecksSelection::DispatchFinalExplorerManager => {
            let prompt = crate::workflow_resources::render(
                RoleKind::Manager,
                &serde_json::json!({
                    "task_id":attempt.task_id,
                    "attempt_id":attempt.id,
                    "phase":attempt.phase,
                    "candidate_hash":attempt.candidate_hash,
                    "coordination_contract":"load current role context and record the exact current final Explorer activation decision; preserve explicit Explorer and human authorization gates"
                }),
            )?;
            let (launch, resumed) = dispatch_or_resume_manager(app, &attempt.id, &prompt)?;
            Ok(serde_json::json!({
                "action":if resumed {"manager_resumed"} else {"manager_dispatched"},
                "attempt_id":attempt.id,
                "session_id":launch.session_id,
                "context":"checks_final_explorer_decision",
            }))
        }
        ChecksSelection::StopManagerForFinalExplorer
        | ChecksSelection::WaitForFinalExplorerDecision => {
            queue_manager_notice(app, attempt, FINAL_EXPLORER_NOTICE, false)?;
            if let Some(value) =
                quiesce_manager_for_obligation(app, attempt, "current_final_explorer_decision")?
            {
                return Ok(value);
            }
            Ok(serde_json::json!({
                "action":"waiting",
                "for":"manager_final_explorer_decision",
                "attempt_id":attempt.id,
                "candidate_hash":attempt.candidate_hash,
            }))
        }
        ChecksSelection::WaitForActivatedExplorer => Ok(serde_json::json!({
            "action":"waiting",
            "for":"activated_final_explorer_evidence",
            "attempt_id":attempt.id,
            "candidate_hash":attempt.candidate_hash,
        })),
        ChecksSelection::ProviderHeld(held) => Ok(provider_hold_wait(&attempt.id, &held)),
        ChecksSelection::Complete(boundary, observed) => {
            if let Some(wait) = advance_manager_boundary(
                app,
                attempt,
                "completed_checks_and_final_explorer",
                &boundary,
            )? {
                return Ok(wait);
            }
            let candidate = attempt
                .candidate_hash
                .as_deref()
                .ok_or_else(|| anyhow!("checks require a frozen candidate"))?;
            if !consume_completed_checks(app, attempt, candidate, &observed)? {
                return Ok(serde_json::json!({
                    "action":"waiting",
                    "for":"completed_checks_manager_boundary_recheck",
                    "attempt_id":attempt.id,
                    "candidate_hash":candidate,
                }));
            }
            Ok(serde_json::json!({
                "action":"checks_approved",
                "attempt_id":attempt.id,
                "phase":"final_review",
            }))
        }
    }
}
// The service consumes the bound report once the Manager reaches a safe
// boundary. A second request after that report would violate the role contract.
const MANAGER_HANDOFF: &str = "Inspect the approved final review, exact candidate and check results. Submit handoff_ready once as your last action and end the turn. The service moves the task to user review. Do not propose a transition.";

fn final_handoff_notice(connection: &Connection, attempt: &Attempt) -> Result<String> {
    let final_review: String = connection.query_row(
        "SELECT json_object('final_review_request_id',id,'candidate_hash',candidate_hash,'reviewer_generation_id',role_generation_id,'verdict',verdict,'delivery_state',delivery_state)
         FROM review_requests
         WHERE attempt_id=?1 AND review_kind='final' AND candidate_hash=?2
           AND verdict='approved' AND delivery_state='finished'
         ORDER BY updated_at DESC LIMIT 1",
        params![attempt.id, attempt.candidate_hash],
        |row| row.get(0),
    )?;
    Ok(format!(
        "Final review approved. Read context and use this exact approved tuple: {final_review}. {MANAGER_HANDOFF}"
    ))
}

fn advance_handoff(
    app: &Application,
    attempt: &Attempt,
    selection: HandoffSelection,
) -> Result<serde_json::Value> {
    match selection {
        HandoffSelection::Complete(boundary) => {
            if let Some(wait) =
                advance_manager_boundary(app, attempt, "completed_final_review_handoff", &boundary)?
            {
                return Ok(wait);
            }
            let snapshot = app.reviews.freeze(&attempt.id, "accepted")?;
            let snapshot_id = snapshot["snapshot_id"]
                .as_str()
                .ok_or_else(|| anyhow!("accepted snapshot result omitted its identity"))?;
            if !consume_completed_handoff(app, attempt, snapshot_id)? {
                return Ok(serde_json::json!({
                    "action":"waiting",
                    "for":"completed_handoff_manager_boundary_recheck",
                    "attempt_id":attempt.id,
                    "candidate_hash":attempt.candidate_hash,
                    "orphaned_snapshot_id":snapshot_id,
                    "snapshot_reusable":true,
                }));
            }
            Ok(serde_json::json!({
                "action":"human_review_ready",
                "attempt_id":attempt.id,
                "snapshot":snapshot,
            }))
        }
        HandoffSelection::WaitForManagerStop { session_id } => Ok(serde_json::json!({
            "action":"waiting",
            "for":"manager_service_stop_quiescence",
            "attempt_id":attempt.id,
            "session_id":session_id,
        })),
        HandoffSelection::DispatchManager => {
            let prompt = crate::workflow_resources::render(
                RoleKind::Manager,
                &serde_json::json!({
                    "task_id":attempt.task_id,
                    "attempt_id":attempt.id,
                    "phase":attempt.phase,
                    "candidate_hash":attempt.candidate_hash,
                    "coordination_contract":MANAGER_HANDOFF
                }),
            )?;
            let (launch, resumed) = dispatch_or_resume_manager(app, &attempt.id, &prompt)?;
            Ok(serde_json::json!({
                "action":if resumed {"manager_resumed"} else {"manager_dispatched"},
                "attempt_id":attempt.id,
                "session_id":launch.session_id,
                "context":"final_handoff",
            }))
        }
        HandoffSelection::ProviderHeld(held) => Ok(provider_hold_wait(&attempt.id, &held)),
        HandoffSelection::StopManager | HandoffSelection::WaitForManagerHandoff => {
            let notice = {
                let connection = app.store.lock()?;
                final_handoff_notice(&connection, attempt)?
            };
            queue_manager_notice(app, attempt, &notice, false)?;
            if let Some(value) =
                quiesce_manager_for_obligation(app, attempt, "current_final_review_handoff")?
            {
                return Ok(value);
            }
            Ok(waiting(attempt, "manager_handoff"))
        }
    }
}
fn apply_manager_proposal(
    app: &Application,
    attempt: &Attempt,
    target: &str,
) -> Result<Option<serde_json::Value>> {
    let now = Utc::now().to_rfc3339();
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let proposal = eligible_manager_transition(&transaction, attempt, target)?;
    let Some((id, payload)) = proposal else {
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_str(&payload)?;
    if value
        .get("evidence")
        .and_then(|v| v.as_array())
        .is_none_or(Vec::is_empty)
    {
        bail!("manager transition proposal has no structured evidence")
    }
    transaction.execute(
        "UPDATE attempts SET phase=?1,updated_at=?2 WHERE id=?3 AND phase=?4",
        params![target, now, attempt.id, attempt.phase],
    )?;
    transaction.execute(
        "UPDATE controls SET state='finished',updated_at=?1 WHERE id=?2 AND state='proposed'",
        params![now, id],
    )?;
    transaction.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2",
        params![now, attempt.task_id],
    )?;
    transaction.commit()?;
    Ok(Some(
        serde_json::json!({"action":"manager_transition_applied","proposal_id":id,"phase":target}),
    ))
}

fn eligible_manager_transition(
    connection: &Connection,
    attempt: &Attempt,
    target: &str,
) -> Result<Option<(String, String)>> {
    current_manager_transition(connection, attempt, target, true)
}

fn current_manager_transition(
    connection: &Connection,
    attempt: &Attempt,
    target: &str,
    require_safe_boundary: bool,
) -> Result<Option<(String, String)>> {
    Ok(connection
        .query_row(
            "SELECT c.id,c.payload_json FROM controls c JOIN role_generations rg ON rg.id=c.role_generation_id
             JOIN sessions s ON s.role_generation_id=rg.id JOIN attempts a ON a.id=c.attempt_id
             JOIN tasks t ON t.id=a.task_id JOIN role_settings rs ON rs.effective_generation_id=rg.id AND rs.role='manager'
             WHERE c.attempt_id=?1 AND c.kind='transition_proposal' AND c.state='proposed'
               AND rg.role='manager' AND json_extract(c.payload_json,'$.phase')=?2
               AND json_extract(c.payload_json,'$.source_phase')=a.phase
               AND COALESCE(json_extract(c.payload_json,'$.plan_hash'),'')=COALESCE(a.plan_hash,'')
               AND COALESCE(json_extract(c.payload_json,'$.candidate_hash'),'')=COALESCE(a.candidate_hash,'')
               AND json_extract(c.payload_json,'$.role_generation_id')=rg.id
               AND c.expected_version=t.version
               AND json_extract(c.payload_json,'$.expected_task_version')=t.version
               AND (NOT ?3 OR (rg.status='exited' AND s.status='exited'
                      AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1)
                    OR (rg.status='running' AND s.status='running'
                      AND s.readiness_state='idle_candidate'))
             ORDER BY c.created_at LIMIT 1",
            params![attempt.id, target, require_safe_boundary],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

fn reserve_one_report_reminder(
    app: &Application,
    deferred_attempts: &HashSet<String>,
) -> Result<Option<serde_json::Value>> {
    let queued = {
        let connection = app.store.lock()?;
        let mut statement = connection.prepare(
            "SELECT g.id,g.attempt_id FROM guidance_messages g JOIN audit_events audit
               ON json_extract(audit.detail_json,'$.guidance_id')=g.id
             WHERE g.state='queued' AND audit.event_code='role.report_reminder.reserved'
               AND audit.actor_kind='service' ORDER BY g.created_at,g.rowid",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (guidance, attempt) in queued {
        if deferred_attempts.contains(&attempt) {
            continue;
        }
        let cancelled = app
            .store
            .cancel_stale_report_reminder(&guidance)
            .map_err(|error| {
                subject_failure(
                    error,
                    &attempt,
                    SubjectStep::GuidanceDelivery,
                    StepEffect::None,
                    serde_json::json!({"guidance_id":guidance,"report_reminder":true}),
                )
            })?;
        if let Some(cancelled) = cancelled {
            return Ok(Some(cancelled));
        }
    }
    let sessions = {
        let connection = app.store.lock()?;
        let mut statement = connection.prepare(
            "SELECT s.id,a.id FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id
             WHERE s.status='running' AND s.readiness_state='idle_candidate'
               AND g.role IN ('manager','explorer','implementer','plan_reviewer','code_reviewer')
               AND s.setup_permit_id IS NULL AND a.setup_operation_id IS NULL
               AND json_type(p.settings_json,'$.role_report_reminders')='true'
             ORDER BY COALESCE(a.last_coordinator_at,''),a.created_at,s.created_at,s.id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (session, attempt) in sessions {
        if deferred_attempts.contains(&attempt) {
            continue;
        }
        let outcome = (|| -> Result<Option<serde_json::Value>> {
            let binding = {
                let reader = app.store.independent_reader()?;
                let connection = reader.lock()?;
                crate::workflow::report_reminder_binding(&connection, &session, None)?
            };
            let Some(binding) = binding else {
                return Ok(None);
            };
            if !app.supervisor.native_idle_ready(&session)? {
                return Ok(None);
            }
            app.store.reserve_report_reminder(&binding)
        })()
        .map_err(|error| {
            subject_failure(
                error,
                &attempt,
                SubjectStep::GuidanceDelivery,
                StepEffect::None,
                serde_json::json!({"session_id":session,"report_reminder":true}),
            )
        })?;
        if outcome.is_some() {
            return Ok(outcome);
        }
    }
    Ok(None)
}

fn retry_one_guidance(
    app: &Application,
    deferred_attempts: &HashSet<String>,
) -> Result<Option<serde_json::Value>> {
    Ok(app
        .roles
        .retry_ready_guidance_excluding(deferred_attempts)?
        .into_iter()
        .find(|value| {
            value["state"] != "queued" && value["action"] != "guidance_delivery_already_claimed"
        }))
}

const CHECK_FILES_WAIT: &str = "The check has not started. Restore the reviewed files and check the input size limits, or request changes.";

fn approval_wait_message(name: &str) -> String {
    format!("The check {name} needs your approval before it can run. Review its permission in Approvals or in the task's Checks tab.")
}

fn file_wait_message(observed: &CheckObservation, error: &anyhow::Error) -> String {
    error
        .downcast_ref::<crate::checks::MissingCheckExecutable>()
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            observed
                .unavailable_message()
                .unwrap_or(CHECK_FILES_WAIT)
                .to_owned()
        })
}

fn release_one_check_obligation_hold(
    store: &crate::store::Store,
) -> Result<Option<serde_json::Value>> {
    if crate::database::hold_active(store)? {
        return Ok(None);
    }
    let mut reader = store.admission_connection()?;
    let attempts = attempts_from_connection(&reader, false)?;
    for attempt in attempts {
        if attempt.phase != "checks"
            || attempt.status != "needs_input"
            || attempt.attention != "needs_input"
        {
            continue;
        }
        let Some(candidate) = attempt.candidate_hash.as_deref() else {
            continue;
        };
        let read = reader.transaction()?;
        let last_hold = |db: &Connection| -> Result<Option<(String, String)>> {
            Ok(db.query_row(
                "SELECT e.id,e.detail_json FROM audit_events e JOIN attempts a ON a.id=e.entity_id
                 WHERE a.id=?1 AND a.status='needs_input' AND e.created_at>=a.updated_at
                   AND json_extract(e.detail_json,'$.attention')='needs_input'
                   AND e.rowid=(SELECT max(rowid) FROM audit_events WHERE entity_kind='attempt'
                       AND entity_id=?1 AND event_code='attempt.attention.changed')",
                [&attempt.id], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?)
        };
        let Some(event) = last_hold(&read)? else {
            continue;
        };
        let detail: serde_json::Value = serde_json::from_str(&event.1)?;
        // A manual rerun can change which check is next. Reconcile its
        // outcome before asking whether the original permission was granted.
        if detail["reason"] == "check_needs_approval"
            && detail["candidate"] == candidate
            && detail["revision"] == attempt.selected_checks_revision
            && detail["check_run_id"].is_null()
        {
            if let Some(blocker) = blocked_check_on(&read, &attempt, candidate)? {
                let (check, status, run) = &blocker;
                if status == "active"
                    || !detail["check_id"]
                        .as_str()
                        .is_some_and(|peer| peer != check.as_str())
                    || checks_held(&read, &attempt.id)?
                    || !crate::checks::rerun_for_approval(&read, &attempt.id, &event.0, run)?
                {
                    continue;
                }
                let observed = CheckObservation::read(&read, &attempt.id, true)?;
                if observed.waived && status != "uncertain" {
                    continue;
                }
                let hold = check_failure_hold(&check_name_on(&read, check)?, status);
                read.commit()?;
                let mut connection = store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if last_hold(&tx)?.as_ref() != Some(&event)
                    || !observed.current_for_progress(&tx, &attempt.id)?
                    || blocked_check_on(&tx, &attempt, candidate)?.as_ref() != Some(&blocker)
                    || !crate::checks::rerun_for_approval(&tx, &attempt.id, &event.0, run)?
                {
                    continue;
                }
                if !commit_check_hold(
                    tx,
                    &attempt,
                    candidate,
                    Some(check),
                    Some(run),
                    hold,
                    Some(&event.0),
                )? {
                    continue;
                }
                return Ok(Some(
                    serde_json::json!({"action":"held","hold_recorded":true,
                    "attempt_id":attempt.id,"reason":"check_failure","suite":check,"status":status}),
                ));
            }
        }
        let restored_pass = |db: &Connection| -> Result<bool> {
            let (Some(check), Some(run)) =
                (detail["check_id"].as_str(), detail["check_run_id"].as_str())
            else {
                return Ok(false);
            };
            Ok(detail["candidate"] == candidate
                && detail["revision"] == attempt.selected_checks_revision
                && crate::checks::restored_trip_pass(db, &attempt.id, candidate, check, run)?
                && blocked_check_on(db, &attempt, candidate)?.is_none())
        };
        let (check_id, release_reason) = match detail["reason"].as_str() {
            Some("check_evidence_incomplete") if restored_pass(&read)? => {
                (None, "check_inputs_restored")
            }
            Some("check_uncertain")
                if detail["candidate"] == candidate
                    && detail["revision"] == attempt.selected_checks_revision
                    && crate::checks::settled_check(
                        &read,
                        &attempt.id,
                        candidate,
                        detail["check_run_id"].as_str().unwrap_or_default(),
                    )? =>
            {
                (None, "check_settled")
            }
            Some("check_needs_approval" | "check_files_unavailable") => {
                let Some(check_id) = next_required_check_on(&read, &attempt, candidate)? else {
                    continue;
                };
                if detail["check_id"].as_str().is_some_and(|id| id != check_id)
                    || detail["candidate"]
                        .as_str()
                        .is_some_and(|hash| hash != candidate)
                    || detail["revision"]
                        .as_i64()
                        .is_some_and(|rev| rev != attempt.selected_checks_revision)
                {
                    continue;
                }
                (Some(check_id), "selected_check_authorized")
            }
            Some("manager_confirmation_missing") => {
                if !manager_conformance_ready_on(&read, &attempt)?
                    || next_required_check_on(&read, &attempt, candidate)?.is_some()
                    || selected_check_completion_on(&read, &attempt, candidate)?.0 == 0
                {
                    continue;
                }
                (None, "manager_conformance_recorded")
            }
            _ => continue,
        };
        let observed = CheckObservation::read(&read, &attempt.id, true)?;
        let safety = release_reason == "check_settled";
        if (!safety && observed.waived)
            || !observed.current_for_progress(&read, &attempt.id)?
            || !crate::workflow::unsettled_effects(&read, &attempt.id)?.is_empty()
        {
            continue;
        }
        let mut covered_file_wait = false;
        if let Some(check) = check_id.as_deref() {
            let file_wait = detail["reason"] == "check_files_unavailable";
            if (file_wait && checks_held(&read, &attempt.id)?)
                || (!file_wait
                    && !crate::checks::selected_authorized_on(&read, &attempt.id, check)?)
            {
                continue;
            }
            // Restoration can expose a missing or denied permission. Replace
            // only the reason, leaving the attempt held until both are ready.
            let change = match observed.inspect_inputs(&read, store, &attempt.id, check) {
                Ok(files) if file_wait => {
                    covered_file_wait = detail["check_id"] == check
                        && detail["candidate"] == candidate
                        && detail["revision"] == attempt.selected_checks_revision
                        && detail["check_run_id"].is_null()
                        && observed.file_wait_covered(&read, &attempt.id, check)?;
                    if covered_file_wait
                        || crate::checks::selected_authorized_on(&read, &attempt.id, check)?
                    {
                        None
                    } else {
                        Some((
                            "check_needs_approval",
                            approval_wait_message(&check_name_on(&read, check)?),
                            Some(files),
                        ))
                    }
                }
                Ok(_) => None,
                Err(error) if shared_infrastructure_failure(&error) => return Err(error),
                Err(error) if error.is::<CheckChanged>() || file_wait => continue,
                Err(error) => Some((
                    "check_files_unavailable",
                    file_wait_message(&observed, &error),
                    None,
                )),
            };
            if let Some((reason, message, files)) = change {
                read.commit()?;
                let mut connection = store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if last_hold(&tx)?.as_ref() != Some(&event)
                    || !observed.current(&tx, &attempt.id)?
                    || !crate::workflow::unsettled_effects(&tx, &attempt.id)?.is_empty()
                    || blocked_check_on(&tx, &attempt, candidate)?.is_some()
                    || next_required_check_on(&tx, &attempt, candidate)? != check_id
                    || files.is_some_and(|inspection| inspection.verify().is_err())
                {
                    continue;
                }
                let now = Utc::now().to_rfc3339();
                let mut updated = detail;
                updated["reason"] = reason.into();
                updated["message"] = message.into();
                tx.execute(
                    "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                     VALUES(?1,?2,'service','attempt.attention.changed','attempt',?3,?4,?5)",
                    params![uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(),
                        attempt.id, updated.to_string(), now],
                )?;
                tx.execute(
                    "UPDATE attempts SET updated_at=?1 WHERE id=?2",
                    params![now, attempt.id],
                )?;
                tx.execute(
                    "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2",
                    params![now, attempt.task_id],
                )?;
                tx.commit()?;
                return Ok(Some(
                    serde_json::json!({"action":"held","hold_recorded":true,
                    "reason":reason,"attempt_id":attempt.id,"check_id":check}),
                ));
            }
        }
        let inspection = match observed.inspect_decision(
            &read,
            &attempt.id,
            check_id.as_deref(),
            covered_file_wait,
        ) {
            Ok(inspection) => inspection,
            Err(error) if shared_infrastructure_failure(&error) => return Err(error),
            Err(_) => continue,
        };
        read.commit()?;
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if last_hold(&tx)?.as_ref() != Some(&event)
            || !crate::workflow::unsettled_effects(&tx, &attempt.id)?.is_empty()
            || crate::trip::require_attempt_ready_state(&tx, &attempt.id, None).is_err()
            || inspection.verify().is_err()
        {
            continue;
        }
        if release_reason == "check_inputs_restored" {
            if !observed.current(&tx, &attempt.id)? || !restored_pass(&tx)? {
                continue;
            }
        } else if safety {
            if !observed.current_for_progress(&tx, &attempt.id)?
                || !crate::checks::settled_check(
                    &tx,
                    &attempt.id,
                    candidate,
                    detail["check_run_id"].as_str().unwrap_or_default(),
                )?
            {
                continue;
            }
        } else if !observed.current(&tx, &attempt.id)?
            || blocked_check_on(&tx, &attempt, candidate)?.is_some()
            || next_required_check_on(&tx, &attempt, candidate)? != check_id
            || (check_id.is_none() && !manager_conformance_ready_on(&tx, &attempt)?)
        {
            continue;
        }
        let now = Utc::now().to_rfc3339();
        if tx.execute(
            "UPDATE tasks SET attention='none',version=version+1,updated_at=?1
             WHERE id=?2 AND version=?3 AND attention='needs_input'",
            params![now, attempt.task_id, attempt.task_version],
        )? != 1
            || tx.execute(
                "UPDATE attempts SET status='running' WHERE id=?1 AND status='needs_input'
              AND phase='checks' AND candidate_hash=?2 AND selected_checks_revision=?3",
                params![attempt.id, candidate, attempt.selected_checks_revision],
            )? != 1
        {
            continue;
        }
        record_hold_release(&tx, &attempt.id, release_reason, None, &now)?;
        tx.commit()?;
        return Ok(Some(
            serde_json::json!({"action":"check_approval_hold_released","attempt_id":attempt.id,"check_id":check_id,"reason":release_reason}),
        ));
    }
    release_restored_single_check(store, &mut reader)
}

// An unspent approval hides the Mac permission button. Resume only the
// original file wait when the saved inputs and authority are usable again.
fn release_restored_single_check(
    store: &crate::store::Store,
    reader: &mut Connection,
) -> Result<Option<serde_json::Value>> {
    let waits = {
        let mut statement = reader.prepare(
            "SELECT a.id,e.id,json_extract(e.detail_json,'$.check_id'),json_extract(e.detail_json,'$.input_binding')
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN audit_events e ON e.entity_id=a.id
             WHERE a.phase='awaiting_checks' AND a.status='needs_input' AND t.attention='needs_input'
               AND e.created_at>=a.updated_at AND e.rowid=(SELECT max(last.rowid) FROM audit_events last
                 WHERE last.entity_kind='attempt' AND last.entity_id=a.id AND last.event_code='single_agent.attempt.held')
               AND json_type(e.detail_json,'$.input_binding')='text'
               AND json_type(e.detail_json,'$.check_id')='text'",
        )?;
        let rows = statement
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (attempt, event, check, binding) in waits {
        let read = reader.transaction()?;
        let prepare = || -> Result<_> {
            let observed = CheckObservation::read(&read, &attempt, false)?;
            if !observed.current(&read, &attempt)?
                || checks_held(&read, &attempt)?
                || !crate::checks::single_agent_check_clear(&read, &attempt, None)?
                || observed.single_input_binding(&read, &attempt, &check)? != binding
            {
                return Ok(None);
            }
            let files = observed.inspect_inputs(&read, store, &attempt, &check)?;
            Ok(Some((observed, files)))
        };
        let (observed, files) = match prepare() {
            Ok(Some(ready)) => ready,
            Err(error) if shared_infrastructure_failure(&error) => return Err(error),
            _ => continue,
        };
        read.commit()?;
        let mut db = store.lock()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !observed.current(&tx, &attempt)?
            || files.verify().is_err()
            || !crate::checks::single_agent_check_clear(&tx, &attempt, None)?
        {
            continue;
        }
        let now = Utc::now().to_rfc3339();
        if tx.execute(
            "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2 AND status='needs_input'
               AND phase='awaiting_checks' AND EXISTS(SELECT 1 FROM audit_events e
                 WHERE e.id=?3 AND e.created_at>=attempts.updated_at AND e.rowid=(
                   SELECT max(rowid) FROM audit_events WHERE entity_id=?2 AND entity_kind='attempt'
                     AND event_code='single_agent.attempt.held'))",
            params![now, attempt, event],
        )? != 1 || tx.execute(
            "UPDATE tasks SET version=version+1,attention='none',updated_at=?1
             WHERE id=(SELECT task_id FROM attempts WHERE id=?2) AND attention='needs_input'",
            params![now, attempt],
        )? != 1 {
            continue;
        }
        tx.execute(
            "UPDATE workflow_result_bindings SET state_reason=NULL,updated_at=?1
             WHERE attempt_id=?2 AND state='awaiting_checks'",
            params![now, attempt],
        )?;
        record_hold_release(&tx, &attempt, "check_files_restored", None, &now)?;
        tx.commit()?;
        return Ok(Some(
            serde_json::json!({"action":"check_approval_hold_released",
            "attempt_id":attempt,"check_id":check,"reason":"check_files_restored"}),
        ));
    }
    Ok(None)
}

/// Step-budget accounting for a committed action. When it cannot be recorded
/// a single-step budget could be overrun, so the attempt is held instead.
fn mark_attempt_served_for(
    app: &Application,
    attempt: &str,
    action: &serde_json::Value,
) -> Result<()> {
    mark_attempt_served(app, attempt).map_err(|error| {
        subject_failure(
            error,
            attempt,
            SubjectStep::ActionAccounting,
            StepEffect::Possible,
            serde_json::json!({"action":action.get("action")}),
        )
    })
}

fn served_control(app: &Application, value: serde_json::Value) -> Result<serde_json::Value> {
    if value.get("action").and_then(|action| action.as_str()) != Some("one_step_enabled")
        && is_committed_action(&value)
    {
        if let Some(attempt) = value.get("attempt_id").and_then(|value| value.as_str()) {
            mark_attempt_served_for(app, attempt, &value)?;
        }
    }
    Ok(value)
}

/// With process inventory unknown only a human control that needs no process
/// action may run; everything else stays pending behind the global deferral.
fn process_independent_control(
    app: &Application,
    cause: anyhow::Error,
) -> Result<serde_json::Value> {
    if let Some(value) = process_one_control(app, false, &mut ControlWaits::default())? {
        return served_control(app, value);
    }
    Err(cause.context("no agent was started, stopped or sent input"))
}

/// Retires blocked or question reports that the same agent has already moved
/// past. Only the newest report of a role generation describes where that
/// agent is; an older unread `needs_input` would otherwise be consumed after a
/// later Retry and hold the task again for a question already answered.
/// Each retired report is marked consumed once and audited as
/// `role_result.superseded`; the newer report is left for the phase logic.
pub fn supersede_stale_blocked_results(
    store: &crate::store::Store,
) -> Result<Option<serde_json::Value>> {
    supersede_stale_blocked_results_excluding(store, &HashSet::new())
}

fn supersede_stale_blocked_results_excluding(
    store: &crate::store::Store,
    deferred_attempts: &HashSet<String>,
) -> Result<Option<serde_json::Value>> {
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let retirement_failure = |error: anyhow::Error, attempt_id: &str, causal| {
        subject_failure(
            error,
            attempt_id,
            SubjectStep::StaleReportRetirement,
            StepEffect::None,
            causal,
        )
    };
    let mut stale = Vec::new();
    for blocker in superseded_blockers(&transaction, None, deferred_attempts)? {
        if !coordinator_hold_open(&transaction, &blocker.attempt_id)? {
            stale.push((
                blocker.result_id,
                blocker.attempt_id,
                blocker.superseded_by,
                "blocker",
            ));
        }
    }
    // A replayed or repeated plan or candidate report: the phase consumes only
    // the newest eligible one, so older unread copies of that outcome from the
    // same generation are retired with a record instead of lingering. Nothing
    // is retired unless the newest copy is the one the phase would consume.
    {
        let deferred_json = serde_json::to_string(deferred_attempts)?;
        let mut statement = transaction.prepare(&format!(
            "SELECT DISTINCT rg.attempt_id,rg.id,rg.role,rr.outcome
             FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id
             WHERE rr.outcome IN ('plan_ready','candidate_ready') AND rr.consumed_at IS NULL
               AND EXISTS(SELECT 1 FROM role_results newer
                 WHERE newer.role_generation_id=rr.role_generation_id
                   AND newer.outcome=rr.outcome AND newer.rowid>rr.rowid
                   AND newer.consumed_at IS NULL)
               AND rg.attempt_id NOT IN (SELECT value FROM json_each(?1))
               AND {}
             LIMIT 50",
            coordinator_hold_absent("rg.attempt_id")
        ))?;
        let groups = statement
            .query_map(params![deferred_json], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for (attempt_id, generation, role, outcome) in groups {
            let duplicates = (|| -> Result<Option<(String, Vec<String>)>> {
                let Some((eligible, eligible_rowid)) =
                    eligible_progress_result(&transaction, &attempt_id, &generation, &role)?
                else {
                    return Ok(None);
                };
                let mut older = transaction.prepare(
                    "SELECT id FROM role_results WHERE role_generation_id=?1 AND outcome=?2
                       AND consumed_at IS NULL AND rowid<?3 ORDER BY rowid",
                )?;
                let ids = older
                    .query_map(params![generation, outcome, eligible_rowid], |row| {
                        row.get::<_, String>(0)
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Some((eligible, ids)))
            })()
            .map_err(|error| {
                retirement_failure(
                    error,
                    &attempt_id,
                    serde_json::json!({"role_generation_id":generation}),
                )
            })?;
            if let Some((eligible, ids)) = duplicates {
                stale.extend(
                    ids.into_iter()
                        .map(|id| (id, attempt_id.clone(), eligible.clone(), "duplicate")),
                );
            }
        }
    }
    if stale.is_empty() {
        return Ok(None);
    }
    let now = Utc::now().to_rfc3339();
    let mut retired = Vec::new();
    for (result_id, attempt_id, newer_id, kind) in stale {
        let changed = (|| -> Result<bool> {
            let changed = transaction.execute(
                "UPDATE role_results SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL",
                params![now, result_id],
            )?;
            if changed == 1 {
                transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','role_result.superseded','role_result',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),result_id,serde_json::json!({"attempt_id":attempt_id,"superseded_by":newer_id,"kind":kind}).to_string(),now])?;
            }
            Ok(changed == 1)
        })()
        .map_err(|error| {
            retirement_failure(error, &attempt_id, serde_json::json!({"role_result_id":result_id}))
        })?;
        if changed {
            retired.push(result_id);
        }
    }
    transaction.commit()?;
    Ok(Some(
        serde_json::json!({"action":"stale_reports_superseded","result_ids":retired}),
    ))
}

/// Releases one role-reported hold that the same agent has since answered
/// with a newer, usable report — for example a manager that asked a question,
/// received the reply as guidance, and then reported `plan_ready`. Without this
/// the coordinator skips the held attempt forever, so the newer report would
/// never be consumed.
///
/// The release is exact-once: it is guarded on the task version and the hold
/// event that caused it, and it records `attempt.attention.superseded`. Once
/// attention is clear, later ticks find nothing to do. The newer result stays
/// unconsumed so the ordinary phase logic consumes it exactly once. Anything
/// that still needs a person — a pending permission, keyboard control, an
/// unconfirmed guidance delivery, a recovery, a pending control, or another
/// unread blocked report — keeps the hold.
pub fn reconcile_superseded_role_hold(
    store: &crate::store::Store,
) -> Result<Option<serde_json::Value>> {
    reconcile_superseded_role_hold_excluding(store, &HashSet::new())
}

fn reconcile_superseded_role_hold_excluding(
    store: &crate::store::Store,
    deferred_attempts: &HashSet<String>,
) -> Result<Option<serde_json::Value>> {
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type HeldRow = (String, String, i64, String, String, i64, String, String);
    let held: Vec<HeldRow> = {
        let deferred_json = serde_json::to_string(deferred_attempts)?;
        let mut statement = transaction.prepare(
            "SELECT a.id,t.id,t.version,hold.id,held.id,held.rowid,rg.id,rg.role
             FROM attempts a
             JOIN tasks t ON t.id=a.task_id
             JOIN audit_events hold ON hold.id=(
               SELECT latest.id FROM audit_events latest
               WHERE latest.event_code='attempt.attention.changed' AND latest.entity_kind='attempt'
                 AND latest.entity_id=a.id
               ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
             JOIN role_results held ON held.id=json_extract(hold.detail_json,'$.result_id')
               AND held.role_generation_id=json_extract(hold.detail_json,'$.role_generation_id')
             JOIN role_generations rg ON rg.id=held.role_generation_id AND rg.attempt_id=a.id
             WHERE a.id NOT IN (SELECT value FROM json_each(?1))
               AND t.attention='needs_input' AND a.status='needs_input'
               AND t.lifecycle='in_progress' AND t.archived_at IS NULL
               AND hold.created_at>=a.updated_at
               AND json_extract(hold.detail_json,'$.attention')='needs_input'
               AND json_extract(hold.detail_json,'$.reason') IN ('role_needs_input','role_blocked')
               AND NOT EXISTS(SELECT 1 FROM sessions s
                 JOIN role_generations session_generation ON session_generation.id=s.role_generation_id
                 JOIN permission_requests permission ON permission.session_id=s.id
                 WHERE session_generation.attempt_id=a.id AND permission.consumed_at IS NULL
                   AND permission.delivery_state NOT IN ('expired','not_delivered')
                   AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                     WHERE native.permission_request_id=permission.id))
               AND NOT EXISTS(SELECT 1 FROM sessions s
                 JOIN role_generations session_generation ON session_generation.id=s.role_generation_id
                 JOIN input_leases lease ON lease.session_id=s.id
                 WHERE session_generation.attempt_id=a.id AND lease.revoked_at IS NULL
                   AND julianday(lease.expires_at)>julianday('now'))
               AND NOT EXISTS(SELECT 1 FROM guidance_messages guidance
                 JOIN role_generations guidance_generation ON guidance_generation.id=guidance.role_generation_id
                 WHERE guidance_generation.attempt_id=a.id
                   AND guidance.state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown'))
               AND NOT EXISTS(SELECT 1 FROM controls control
                 WHERE control.attempt_id=a.id
                   AND control.state NOT IN ('finished','cancelled','superseded','rejected','failed'))
               AND NOT EXISTS(SELECT 1 FROM restart_candidates restart
                 WHERE restart.attempt_id=a.id
                   AND restart.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
               AND NOT EXISTS(SELECT 1 FROM recovery_records recovery
                 WHERE recovery.attempt_id=a.id AND recovery.state='attention_required')
             ORDER BY hold.created_at,a.id LIMIT 20",
        )?;
        let rows = statement
            .query_map(params![deferred_json], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (attempt, task, version, hold_event, held_result, held_rowid, generation, role) in held {
        let released = (|| -> Result<Option<serde_json::Value>> {
            // Only the report the current phase would consume from the agent that
            // asked releases its hold; any other later report leaves it in place.
            let Some((newer_result, _)) =
                eligible_progress_result(&transaction, &attempt, &generation, &role)?
                    .filter(|(_, rowid)| *rowid > held_rowid)
            else {
                return Ok(None);
            };
            // Any unread blocker the agents have not moved past still needs you.
            let superseded = superseded_blockers(&transaction, Some(&attempt), deferred_attempts)?
                .into_iter()
                .map(|blocker| blocker.result_id)
                .collect::<std::collections::HashSet<_>>();
            let unread: Vec<String> = {
                let mut statement = transaction.prepare(
                    "SELECT rr.id FROM role_results rr
                     JOIN role_generations rg ON rg.id=rr.role_generation_id
                     WHERE rg.attempt_id=?1 AND rr.consumed_at IS NULL
                       AND rr.outcome IN ('blocked','needs_input')
                       AND NOT EXISTS(SELECT 1 FROM role_result_supersessions superseded
                                      WHERE superseded.role_result_id=rr.id)",
                )?;
                let rows = statement
                    .query_map(params![attempt], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            };
            if unread.iter().any(|id| !superseded.contains(id)) {
                return Ok(None);
            }
            let outcome: String = transaction.query_row(
                "SELECT outcome FROM role_results WHERE id=?1",
                params![newer_result],
                |row| row.get(0),
            )?;
            let now = Utc::now().to_rfc3339();
            let changed = transaction.execute(
                "UPDATE tasks SET attention='none',version=version+1,updated_at=?1
                 WHERE id=?2 AND version=?3 AND attention='needs_input'",
                params![now, task, version],
            )?;
            if changed != 1 {
                bail!("task changed while releasing a superseded hold")
            }
            // The attempt's change time stays put: it anchors which reports are
            // current, and the newer report must remain consumable.
            transaction.execute(
                "UPDATE attempts SET status='running' WHERE id=?1 AND status='needs_input'",
                params![attempt],
            )?;
            record_hold_release(
                &transaction,
                &attempt,
                "superseded_by_newer_report",
                None,
                &now,
            )?;
            transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','attempt.attention.superseded','attempt',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),attempt,serde_json::json!({"attention":"none","hold_event_id":hold_event,"held_result_id":held_result,"newer_result_id":newer_result,"newer_outcome":outcome,"task_version":version+1}).to_string(),now])?;
            Ok(Some(
                serde_json::json!({"action":"hold_superseded","attempt_id":attempt,"task_id":task,"result_id":newer_result,"outcome":outcome}),
            ))
        })()
        .map_err(|error| {
            subject_failure(
                error,
                &attempt,
                SubjectStep::SupersededHoldRelease,
                StepEffect::None,
                serde_json::json!({"hold_event_id":hold_event}),
            )
        })?;
        if let Some(value) = released {
            transaction.commit()?;
            return Ok(Some(value));
        }
    }
    Ok(None)
}

/// What the fixed Single agent sequence does next for one running attempt.
enum SingleAgentStep {
    Dispatch,
    Resume,
    StopWriter(crate::store::SingleAgentStopReceipt),
    FreezeResult,
    RunCheck {
        check_id: String,
        observed: CheckObservation,
    },
    CheckWait(CheckWait),
    ChecksHeld,
    CompleteChecks,
    SettleProbe,
    Hold {
        reason: String,
    },
    ReportedHold(WriterReport),
    Wait,
}

#[derive(PartialEq)]
enum CheckWaitCause {
    IdentityMismatch,
    Missing,
    Denied,
    Failed,
    Refused,
}

#[derive(PartialEq)]
struct CheckWait {
    result_id: String,
    snapshot_id: String,
    check_id: String,
    check_key: String,
    observed: CheckObservation,
    run_id: Option<String>,
    cause: CheckWaitCause,
}

impl CheckWait {
    fn reason(&self) -> String {
        let key = &self.check_key;
        match self.cause {
            CheckWaitCause::IdentityMismatch => format!("The selected check {key} no longer matches this run's configuration or candidate. Request changes."),
            CheckWaitCause::Missing => format!("The check {key} needs your authorization before it runs against this result."),
            CheckWaitCause::Denied => format!("You denied the check {key}, so this result cannot be accepted. Authorize it or request changes."),
            CheckWaitCause::Failed => format!("The check {key} did not pass against this result. Read its output, then authorize a rerun or request changes."),
            CheckWaitCause::Refused => format!("The check {key} never started. Review the files and command in Checks. Choose Allow one check to try again or request changes."),
        }
    }
}

/// The run's one writer session: status, recorded process-group quiescence.
type WriterSession = (String, String, bool);

/// The stopped writer's unread `blocked` or `needs_input` report, which the
/// run hold records as its source.
struct WriterReport {
    result_id: String,
    role_generation_id: String,
    outcome: String,
}

impl WriterReport {
    fn hold_reason(&self) -> &'static str {
        if self.outcome == "needs_input" {
            "The agent asked a question and stopped. Read its question in the task, then choose Resume agent and give your answer as the message."
        } else {
            "The agent stopped because something is blocking it. Read its report in the task, resolve the problem it describes, then choose Resume agent; you can add a message saying what changed."
        }
    }
}

fn single_agent_step(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt_id: &str,
) -> Result<SingleAgentStep> {
    single_agent_step_for(connection, bundles, attempt_id, DecisionRead::Full)
}

fn single_agent_step_for(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt_id: &str,
    read: DecisionRead,
) -> Result<SingleAgentStep> {
    if crate::delivery::round::unfinished(connection, attempt_id)? {
        return Ok(SingleAgentStep::Wait);
    }
    if read.access_blocked(connection, attempt_id)? {
        // The pause control owns this attempt until the grant is resolved.
        return Ok(SingleAgentStep::Wait);
    }
    let task: String = connection.query_row(
        "SELECT task_id FROM attempts WHERE id=?1",
        [attempt_id],
        |row| row.get(0),
    )?;
    if let Some(reason) = crate::workflow::task_execution_retirement_problem(connection, &task)? {
        return Ok(SingleAgentStep::Hold { reason });
    }
    let phase: String = connection.query_row(
        "SELECT phase FROM attempts WHERE id=?1",
        params![attempt_id],
        |row| row.get(0),
    )?;
    match phase.as_str() {
        "agent_execution" => agent_execution_step(connection, bundles, attempt_id),
        "result_submitted" => {
            // Only the session and transcript epoch that reported the result
            // are stopped or captured; a later retained turn never is.
            let reporter: Option<WriterSession> = connection
                .query_row(
                    "SELECT s.id,s.status,COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1
                     FROM workflow_result_bindings r JOIN sessions s ON s.id=r.session_id
                       AND s.role_generation_id=r.role_generation_id AND s.transcript_epoch=r.transcript_epoch
                     WHERE r.attempt_id=?1 AND r.state='pending_quiescence'",
                    params![attempt_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            Ok(match reporter {
                Some((_, status, _)) if status == "running" => {
                    match crate::store::eligible_single_agent_stop(connection, attempt_id)? {
                        Some(receipt) => SingleAgentStep::StopWriter(receipt),
                        None => SingleAgentStep::Wait,
                    }
                }
                Some((_, status, true)) if status == "exited" => SingleAgentStep::FreezeResult,
                Some(_) => SingleAgentStep::Wait,
                None => SingleAgentStep::Hold {
                    reason: "The submitted result no longer matches the session that reported it; open its recovery details.".into(),
                },
            })
        }
        "awaiting_checks" => match selected_checks_step(connection, attempt_id)? {
            SingleAgentStep::RunCheck { .. } if checks_held(connection, attempt_id)? => {
                Ok(SingleAgentStep::ChecksHeld)
            }
            step => Ok(step),
        },
        "awaiting_review" | "review_running" => Ok(SingleAgentStep::Hold {
            reason: "Independent Single agent review has been retired. This run remains available in history.".into(),
        }),
        "awaiting_human" => {
            let probe: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts a
                   JOIN workflow_run_profiles rp ON rp.attempt_id=a.id
                   JOIN profile_admissions pa ON pa.id=rp.admission_id
                   WHERE a.id=?1 AND pa.state='pending' AND pa.probe_task_id=a.task_id)",
                params![attempt_id],
                |row| row.get(0),
            )?;
            Ok(if probe {
                SingleAgentStep::SettleProbe
            } else {
                SingleAgentStep::Wait
            })
        }
        _ => Ok(SingleAgentStep::Wait),
    }
}

fn agent_execution_step(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt_id: &str,
) -> Result<SingleAgentStep> {
    let writer: Option<WriterSession> = connection
        .query_row(
            "SELECT s.id,s.status,COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1
             FROM execution_bindings eb JOIN sessions s ON s.role_generation_id=eb.role_generation_id
             WHERE eb.attempt_id=?1 AND eb.actor IN ('single_agent','single_agent_reviewer')",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((session_id, status, quiescent)) = writer else {
        return Ok(SingleAgentStep::Dispatch);
    };
    let reported: Option<WriterReport> = connection
        .query_row(
            "SELECT rr.id,rr.role_generation_id,rr.outcome FROM role_results rr
             WHERE rr.session_id=?1 AND rr.outcome IN ('blocked','needs_input') AND rr.consumed_at IS NULL
             ORDER BY rr.created_at DESC,rr.rowid DESC LIMIT 1",
            params![session_id],
            |row| {
                Ok(WriterReport {
                    result_id: row.get(0)?,
                    role_generation_id: row.get(1)?,
                    outcome: row.get(2)?,
                })
            },
        )
        .optional()?;
    let stopped = status == "launch_failed" || (status == "exited" && quiescent);
    Ok(match reported {
        Some(_) if status == "running" => {
            match crate::store::eligible_single_agent_stop(connection, attempt_id)? {
                Some(receipt) => SingleAgentStep::StopWriter(receipt),
                None => SingleAgentStep::Wait,
            }
        }
        Some(report) if stopped => SingleAgentStep::ReportedHold(report),
        None if stopped
            && task_access::restart_allowed_in(connection, attempt_id, true)? != Some(false)
            && crate::workflow::single_agent_resume_target(
                connection,
                bundles,
                attempt_id,
                Some(crate::workflow::SingleAgentResumeMode::Automatic),
            )?
            .is_ok() =>
        {
            SingleAgentStep::Resume
        }
        None if stopped => SingleAgentStep::Hold {
            reason: crate::workflow::single_agent_stopped_reason(connection, bundles, attempt_id)?,
        },
        _ => SingleAgentStep::Wait,
    })
}

/// The next selected check to run, or why the run needs a person. Checks run
/// one at a time in key order; a running or unresolved check waits for its
/// own owner.
fn selected_checks_step(connection: &Connection, attempt_id: &str) -> Result<SingleAgentStep> {
    use crate::checks::SingleAgentCheckAuthorization;
    let selected = {
        let mut statement = connection.prepare(
            "SELECT s.check_id,c.check_key,r.id,r.snapshot_id FROM workflow_result_bindings r
             JOIN workflow_check_selections s ON s.attempt_id=r.attempt_id AND s.revision=r.selected_check_revision
             JOIN execution_verification_checks c ON c.id=s.check_id
             WHERE r.attempt_id=?1 AND r.state='awaiting_checks' ORDER BY c.check_key",
        )?;
        let rows = statement
            .query_map(params![attempt_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (check_id, check_key, result_id, snapshot_id) in selected {
        let Some(identity) =
            crate::checks::single_agent_check_identity(connection, attempt_id, &check_id)?
        else {
            return Ok(SingleAgentStep::CheckWait(CheckWait {
                observed: CheckObservation::read(connection, attempt_id, false)?,
                result_id,
                snapshot_id,
                check_id,
                check_key,
                run_id: None,
                cause: CheckWaitCause::IdentityMismatch,
            }));
        };
        let latest =
            crate::checks::single_agent_check_run(connection, attempt_id, &check_id, &identity)?;
        if latest
            .as_ref()
            .is_some_and(|run| run.pending() || run.uncertain() || run.status == "unavailable")
        {
            return Ok(SingleAgentStep::Wait);
        }
        if let Some(pass) = latest.as_ref().filter(|run| run.passed == Some(true)) {
            if !crate::workflow::check_authorization_used(
                connection,
                &pass.id,
                &identity.command_hash,
                &identity.scope_hash,
            )? {
                return Ok(SingleAgentStep::Wait);
            }
            continue;
        }
        if !crate::checks::single_agent_check_clear(connection, attempt_id, None)? {
            return Ok(SingleAgentStep::Wait);
        }
        let authorization = crate::checks::single_agent_check_authorization(
            connection, attempt_id, &check_id, &identity,
        )?;
        let observed = CheckObservation::read(connection, attempt_id, false)?;
        let cause = match authorization {
            SingleAgentCheckAuthorization::Authorized(_) => {
                return Ok(SingleAgentStep::RunCheck { check_id, observed });
            }
            SingleAgentCheckAuthorization::TaskAccess(_) if latest.is_none() => {
                return Ok(SingleAgentStep::RunCheck { check_id, observed });
            }
            SingleAgentCheckAuthorization::Denied => CheckWaitCause::Denied,
            _ if latest
                .as_ref()
                .is_some_and(|run| run.status == "not_started") =>
            {
                CheckWaitCause::Refused
            }
            _ if latest.is_some() => CheckWaitCause::Failed,
            _ => CheckWaitCause::Missing,
        };
        return Ok(SingleAgentStep::CheckWait(CheckWait {
            result_id,
            snapshot_id,
            check_id,
            check_key,
            observed,
            run_id: latest.map(|run| run.id),
            cause,
        }));
    }
    Ok(SingleAgentStep::CompleteChecks)
}

/// Advances at most one running Single agent attempt through its fixed
/// sequence: launch the writer, stop it after its result, capture the
/// candidate, then wait for a person. Anything else needing a person holds
/// the attempt once instead of retrying it every tick.
fn advance_one_single_agent_attempt(app: &Application) -> Result<Option<serde_json::Value>> {
    let attempts = {
        let connection = app.store.lock()?;
        let mut statement = connection.prepare(&format!(
            "SELECT a.id FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             WHERE a.status='running' AND t.lifecycle IN ('in_progress','awaiting_review')
               AND t.archived_at IS NULL AND t.attention='none' AND {}
             ORDER BY COALESCE(a.last_coordinator_at,''),a.created_at",
            coordinator_hold_absent("a.id")
        ))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for attempt_id in attempts {
        let step = {
            let reader = app.store.independent_reader()?;
            let mut connection = reader.lock()?;
            let read = connection.transaction()?;
            let mut step = single_agent_step(&read, &app.store.compatibility_bundles, &attempt_id)
                .map_err(|error| {
                    subject_failure(
                        error,
                        &attempt_id,
                        SubjectStep::AttemptClassification,
                        StepEffect::None,
                        serde_json::json!({"workflow":"single_agent"}),
                    )
                })?;
            if target_admission::single_hold(&read, &attempt_id, &step).is_some() {
                continue;
            }
            if let SingleAgentStep::RunCheck { check_id, observed } = &mut step {
                observed
                    .bind_inputs(&read, &attempt_id, check_id)
                    .map_err(|error| {
                        subject_failure(
                            error,
                            &attempt_id,
                            SubjectStep::AttemptClassification,
                            StepEffect::None,
                            serde_json::json!({"workflow":"single_agent","check_id":check_id}),
                        )
                    })?;
            }
            step
        };
        let failure = |error: anyhow::Error, effect: StepEffect| {
            subject_failure(
                error,
                &attempt_id,
                SubjectStep::AttemptAdvance,
                effect,
                serde_json::json!({"workflow":"single_agent"}),
            )
        };
        match step {
            SingleAgentStep::Wait | SingleAgentStep::ChecksHeld => continue,
            SingleAgentStep::Dispatch => match app.dispatch_single_agent(&attempt_id) {
                Ok(value) => return Ok(Some(value)),
                Err(error) if gate::held(&error) => continue,
                Err(error) if error.is::<crate::store::RoleLaunchCapacityError>() => continue,
                Err(error) => {
                    // An uncertain launch is already held by its recorded
                    // session; only a proven refusal holds the attempt here.
                    let launched: bool = {
                        let connection = app.store.lock()?;
                        connection.query_row(
                            "SELECT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1)",
                            params![attempt_id],
                            |row| row.get(0),
                        )?
                    };
                    if launched {
                        return Err(failure(error, StepEffect::Possible));
                    }
                    let hold = if error.is::<crate::store::ProbeRefused>() {
                        SingleAgentHold::ProbeRefused
                    } else {
                        SingleAgentHold::FailedStep
                    };
                    return hold_single_agent_attempt(
                        app,
                        &attempt_id,
                        &format!("The agent could not start: {error:#}"),
                        hold,
                    )
                    .map_err(|error| failure(error, StepEffect::None));
                }
            },
            SingleAgentStep::Resume => match app.resume_single_agent(&attempt_id, None) {
                Ok(value) => return Ok(Some(value)),
                Err(error) if gate::held(&error) => continue,
                Err(error) if error.is::<crate::store::RoleLaunchCapacityError>() => continue,
                Err(error) => return Err(failure(error, StepEffect::Possible)),
            },
            SingleAgentStep::StopWriter(receipt) => {
                let stopped = app
                    .interrupt_single_agent_report(&receipt)
                    .map_err(|error| failure(error, StepEffect::Possible))?;
                if stopped {
                    return Ok(Some(serde_json::json!({
                        "action":"single_agent_writer_stop","attempt_id":attempt_id,
                        "session_id":receipt.session_id,"transcript_epoch":receipt.transcript_epoch,
                        "role_result_id":receipt.role_result_id
                    })));
                }
            }
            SingleAgentStep::FreezeResult => {
                let captured = match app.reviews.freeze_single_agent_result(&attempt_id) {
                    Ok(value) => value,
                    Err(error) => {
                        if app
                            .store
                            .lock()
                            .and_then(|db| crate::delivery::round::unfinished(&db, &attempt_id))
                            .unwrap_or(false)
                        {
                            return Ok(Some(
                                serde_json::json!({"action":"waiting","for":"local_commit","attempt_id":attempt_id}),
                            ));
                        }
                        return Err(failure(error, StepEffect::None));
                    }
                };
                return Ok(Some(serde_json::json!({
                    "action":"single_agent_result_captured","attempt_id":attempt_id,"capture":captured
                })));
            }
            SingleAgentStep::RunCheck { check_id, observed } => {
                let result = match app.checks.run_observed(&attempt_id, &check_id, &observed) {
                    Ok(result) => result,
                    Err(error)
                        if error.is::<CheckFilesUnavailable>()
                            && !error.is::<crate::checks::CheckLaunchError>() =>
                    {
                        let held = hold_single_agent_attempt(
                            app,
                            &attempt_id,
                            &file_wait_message(&observed, &error),
                            SingleAgentHold::CheckFiles(&observed, &check_id),
                        )
                        .map_err(|error| failure(error, StepEffect::None))?;
                        if held.is_some() {
                            return Ok(held);
                        }
                        continue;
                    }
                    Err(error) => {
                        if let Some(launch) =
                            error.downcast_ref::<crate::checks::CheckLaunchError>()
                        {
                            return hold_single_agent_attempt(
                                app,
                                &attempt_id,
                                "The command never started. Review the files and command in Checks. Choose Allow one check to try again or request changes.",
                                SingleAgentHold::CheckRefused(&observed, &check_id, &launch.0),
                            ).map_err(|error| failure(error, StepEffect::Possible));
                        }
                        if error.is::<ChecksHeld>() || error.is::<CheckChanged>() {
                            continue;
                        }
                        return Err(failure(error, StepEffect::Possible));
                    }
                };
                return Ok(Some(serde_json::json!({
                    "action":"single_agent_check_finished","attempt_id":attempt_id,
                    "check_id":check_id,"result":result
                })));
            }
            SingleAgentStep::SettleProbe => {
                match crate::workflow::settle_single_agent_probe(&app.store, &attempt_id) {
                    Ok(true) => {
                        return Ok(Some(serde_json::json!({
                            "action":"single_agent_probe_settled","attempt_id":attempt_id
                        })))
                    }
                    Ok(false) => {}
                    Err(error) => {
                        return hold_single_agent_attempt(
                            app,
                            &attempt_id,
                            &format!("The probe did not prove the profile: {error:#}"),
                            SingleAgentHold::FailedStep,
                        )
                        .map_err(|error| failure(error, StepEffect::None));
                    }
                }
            }
            SingleAgentStep::CompleteChecks => {
                let completed =
                    crate::workflow::complete_single_agent_checks(&app.store, &attempt_id)
                        .map_err(|error| failure(error, StepEffect::None))?;
                if completed {
                    return Ok(Some(serde_json::json!({
                        "action":"single_agent_checks_passed","attempt_id":attempt_id
                    })));
                }
            }
            SingleAgentStep::CheckWait(wait) => {
                let effect = if wait.cause == CheckWaitCause::Refused {
                    StepEffect::Possible
                } else {
                    StepEffect::None
                };
                return hold_single_agent_attempt(
                    app,
                    &attempt_id,
                    &wait.reason(),
                    SingleAgentHold::CheckWait(&wait),
                )
                .map_err(|error| failure(error, effect));
            }
            SingleAgentStep::Hold { reason } => {
                return hold_single_agent_attempt(
                    app,
                    &attempt_id,
                    &reason,
                    SingleAgentHold::Waiting,
                )
                .map_err(|error| failure(error, StepEffect::None));
            }
            SingleAgentStep::ReportedHold(report) => {
                return hold_single_agent_attempt(
                    app,
                    &attempt_id,
                    report.hold_reason(),
                    SingleAgentHold::Reported(&report),
                )
                .map_err(|error| failure(error, StepEffect::None));
            }
        }
    }
    Ok(None)
}

enum SingleAgentHold<'a> {
    Waiting,
    CheckWait(&'a CheckWait),
    CheckRefused(&'a CheckObservation, &'a str, &'a str),
    CheckFiles(&'a CheckObservation, &'a str),
    FailedStep,
    ProbeRefused,
    Reported(&'a WriterReport),
}

fn hold_single_agent_attempt(
    app: &Application,
    attempt_id: &str,
    reason: &str,
    source: SingleAgentHold<'_>,
) -> Result<Option<serde_json::Value>> {
    let mut detail = serde_json::json!({ "reason": reason });
    if let SingleAgentHold::Reported(report) = source {
        detail["result_id"] = serde_json::json!(report.result_id);
        detail["role_generation_id"] = serde_json::json!(report.role_generation_id);
        detail["outcome"] = serde_json::json!(report.outcome);
    }
    let prepared = if matches!(
        source,
        SingleAgentHold::CheckWait(_) | SingleAgentHold::CheckRefused(..)
    ) {
        let mut reader = app.store.admission_connection()?;
        let db = reader.transaction()?;
        if let SingleAgentHold::CheckRefused(_, check, id) = source {
            if crate::workflow::end::blocks_attempt(&db, attempt_id)? {
                return Ok(None);
            }
            let proven = db.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM check_runs c WHERE c.id=?1 AND c.attempt_id=?2
                 AND c.check_id=?3 AND ({}) AND ({}))",
                    crate::checks::TERMINAL_REFUSAL,
                    crate::recovery::CHECK_UNSPAWNED
                ),
                params![id, attempt_id, check],
                |r| r.get::<_, bool>(0),
            )?;
            if !proven {
                // A conflicting reservation may already have been atomically
                // transferred to recovery by the owner. Do not hold it twice.
                if db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1
                       AND state='attention_required' AND json_extract(detail_json,'$.check_id')=?2)",
                    params![attempt_id, id], |r| r.get::<_, bool>(0),
                )? {
                    return Ok(None);
                }
                bail!("The check may have started. Review recovery before trying again.")
            }
        }
        if !crate::checks::single_agent_check_clear(&db, attempt_id, None)? {
            return Ok(None);
        }
        let SingleAgentStep::CheckWait(current) =
            single_agent_step(&db, &app.store.compatibility_bundles, attempt_id)?
        else {
            return Ok(None);
        };
        let unchanged = match source {
            SingleAgentHold::CheckWait(expected) => expected == &current,
            SingleAgentHold::CheckRefused(observed, check, id) => {
                current.cause == CheckWaitCause::Refused
                    && current.check_id == check
                    && current.run_id.as_deref() == Some(id)
                    && current.observed.same_obligation(observed)
            }
            _ => false,
        };
        if !unchanged {
            return Ok(None);
        }
        detail["result_binding_id"] = current.result_id.into();
        detail["snapshot_id"] = current.snapshot_id.into();
        detail["check_id"] = current.check_id.into();
        if current.cause == CheckWaitCause::Refused {
            detail["check_run_id"] = current.run_id.into();
        }
        let inspection = current.observed.inspect(&db, attempt_id)?;
        Some((current.observed, inspection))
    } else {
        None
    };
    #[cfg(test)]
    if prepared.is_some() || matches!(source, SingleAgentHold::CheckFiles(..)) {
        if let Some(change) = BEFORE_CHECK_HOLD.take() {
            change();
        }
    }
    if let SingleAgentHold::CheckFiles(observed, check) = source {
        if !observed.files_unavailable(&app.store, attempt_id, check)? {
            return Ok(None);
        }
        detail["check_id"] = check.into();
    }
    let now = Utc::now().to_rfc3339();
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some((observed, inspection)) = prepared {
        if !observed.current(&transaction, attempt_id)?
            || !crate::checks::single_agent_check_clear(&transaction, attempt_id, None)?
            || inspection.verify().is_err()
        {
            return Ok(None);
        }
    }
    if let SingleAgentHold::CheckFiles(observed, check) = source {
        if !observed.current(&transaction, attempt_id)?
            || !crate::checks::single_agent_check_clear(&transaction, attempt_id, None)?
        {
            return Ok(None);
        }
        detail["input_binding"] = observed
            .single_input_binding(&transaction, attempt_id, check)?
            .into();
    }
    let changed = transaction.execute(
        "UPDATE attempts SET status='needs_input',updated_at=?1 WHERE id=?2 AND status='running'",
        params![now, attempt_id],
    )?;
    if changed != 1 {
        return Ok(None);
    }
    if matches!(source, SingleAgentHold::ProbeRefused) {
        detail["probe_refused"] = true.into();
    }
    if matches!(
        source,
        SingleAgentHold::FailedStep | SingleAgentHold::ProbeRefused
    ) {
        transaction.execute(
            "UPDATE automatic_task_starts SET outcome='failure' WHERE attempt_id=?1 AND outcome IS NULL",
            [attempt_id],
        )?;
    }
    transaction.execute(
        "UPDATE tasks SET attention='needs_input',version=version+1,updated_at=?1
         WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",
        params![now, attempt_id],
    )?;
    transaction.execute(
        "UPDATE workflow_result_bindings SET state_reason=?1,updated_at=?2
         WHERE attempt_id=?3 AND state IN ('pending_quiescence','awaiting_checks','awaiting_human')",
        params![reason, now, attempt_id],
    )?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','single_agent.attempt.held','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt_id,
            detail.to_string(),
            now
        ],
    )?;
    transaction.commit()?;
    Ok(Some(serde_json::json!({
        "action":"held","hold_recorded":true,"attempt_id":attempt_id,"reason":reason
    })))
}

fn retry_one_rework(
    app: &Application,
    deferred_attempts: &HashSet<String>,
) -> Result<Option<serde_json::Value>> {
    let candidates = {
        let connection = app.store.lock()?;
        let mut statement = connection.prepare(&format!(
            "SELECT new_attempt_id,(SELECT p.repository_identity FROM attempts a
                JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                WHERE a.id=i.new_attempt_id) FROM rework_intents i
             WHERE state IN ('reserved','materializing') AND {}
               AND NOT EXISTS(SELECT 1 FROM parked_claims p JOIN task_place_waits w ON w.task_id=p.task_id
                 WHERE p.attempt_id=i.parent_attempt_id AND w.reason IS NOT NULL)
             ORDER BY i.created_at,i.id",
            coordinator_hold_absent("new_attempt_id")
        ))?;
        let candidates = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        candidates.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut eligible = Vec::new();
    for (candidate, repository) in candidates {
        if !deferred_attempts.contains(&candidate) && !app.store.cleanup.removing(&repository)? {
            eligible.push((candidate, repository));
        }
    }
    let id = {
        // One attempt per tick. Rotate the whole repository, including on a
        // late pre-add lock miss. Scheduling order is not a durable state change.
        use std::collections::VecDeque;
        let mut turns = app
            .rework_turns
            .lock()
            .map_err(|_| anyhow::anyhow!("Cannot select the next rework attempt."))?;
        let current: HashSet<_> = eligible.iter().cloned().collect();
        turns.retain(|pair| current.contains(pair));
        let queued: HashSet<_> = turns.iter().cloned().collect();
        turns.extend(eligible.into_iter().filter(|pair| !queued.contains(pair)));
        let Some((id, repository)) = turns.pop_front() else {
            return Ok(None);
        };
        let (mut others, same): (VecDeque<_>, VecDeque<_>) =
            turns.drain(..).partition(|(_, repo)| repo != &repository);
        others.extend(same);
        others.push_back((id.clone(), repository));
        *turns = others;
        id
    };
    let rework_failure = |error: anyhow::Error, effect: StepEffect| {
        subject_failure(
            error,
            &id,
            SubjectStep::ReworkMaterialization,
            effect,
            serde_json::json!({}),
        )
    };
    (|| -> Result<()> {
        let connection = app.store.lock()?;
        if crate::workflow::attempt_family(&connection, &id)?
            == crate::domain::WorkflowFamily::SingleAgent
        {
            return Ok(());
        }
        let project: String = connection.query_row(
            "SELECT t.project_id FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1",
            params![id],
            |row| row.get(0),
        )?;
        crate::trip::require_project_ready(&connection, &project)
    })()
    .map_err(|error| rework_failure(error, StepEffect::None))?;
    let error = match app.prepare_rework_from(&id, ReworkSource::Coordinator) {
        Ok(ReworkPreparation::Materialized) => {
            return Ok(Some(
                serde_json::json!({"action":"rework_materialized","attempt_id":id}),
            ))
        }
        Ok(ReworkPreparation::Deferred) => return Ok(None),
        Ok(ReworkPreparation::Held(action)) => return Ok(Some(action)),
        Err(error) => error,
    };
    // A failure the rework lifecycle recorded already holds the child for its own
    // retry or cancel decision; a second hold would block that exact retry. Only
    // the complete tuple the exact recovery command accepts counts as recorded.
    let recorded = app.store.lock().and_then(|connection| {
        Ok(connection
            .query_row(
                "SELECT ri.id FROM rework_intents ri
                 JOIN attempts a ON a.id=ri.new_attempt_id JOIN tasks t ON t.id=a.task_id
                 WHERE ri.new_attempt_id=?1 AND ri.state='recovery_required'
                   AND a.status='needs_recovery' AND t.attention='needs_recovery'
                   AND t.lifecycle='in_progress'",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()?)
    });
    match recorded {
        Ok(Some(recovery_id)) => Ok(Some(serde_json::json!({
            "action":"rework_recovery_required",
            "attempt_id":id,
            "recovery_id":recovery_id,
            "reason":format!("{error:#}"),
        }))),
        Ok(None) => Err(rework_failure(error, StepEffect::Possible)),
        Err(lookup_error) => Err(rework_failure(
            error.context(format!(
                "the rework recovery state could not be read: {lookup_error:#}"
            )),
            StepEffect::Possible,
        )),
    }
}

#[derive(Default)]
struct ControlWaits {
    first_wait: Option<serde_json::Value>,
    deferred_attempts: HashSet<String>,
}

impl ControlWaits {
    fn record(&mut self, attempt_id: &str, outcome: serde_json::Value) {
        self.deferred_attempts.insert(attempt_id.to_owned());
        self.first_wait.get_or_insert(outcome);
    }

    fn is_deferred(&self, attempt_id: &str) -> bool {
        self.deferred_attempts.contains(attempt_id)
    }
}

fn candidate_progress(
    attempt_id: &str,
    outcome: Option<serde_json::Value>,
    waits: &mut ControlWaits,
) -> Option<serde_json::Value> {
    let outcome = outcome?;
    if matches!(
        outcome["action"].as_str(),
        Some(
            "waiting"
                | "held"
                | "draining_control"
                | "manager_stop_waiting_for_quiescence"
                | "manager_change_waiting_safe_boundary"
                | "switch_waiting_for_quiescence"
        )
    ) {
        waits.record(attempt_id, outcome);
        None
    } else {
        Some(outcome)
    }
}

struct ControlObservation {
    id: String,
    attempt: String,
    kind: String,
    state: String,
    updated_at: String,
    payload_type: String,
    payload_bytes: Vec<u8>,
}

struct ControlFailureTarget {
    task_id: String,
    payload: Option<serde_json::Map<String, serde_json::Value>>,
}

impl ControlObservation {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            attempt: row.get(1)?,
            kind: row.get(2)?,
            state: row.get(3)?,
            updated_at: row.get(4)?,
            payload_type: row.get(5)?,
            payload_bytes: row.get(6)?,
        })
    }

    fn payload_text(&self) -> Option<&str> {
        if self.payload_type == "text" {
            std::str::from_utf8(&self.payload_bytes).ok()
        } else {
            None
        }
    }

    fn current_for_failure(
        &self,
        transaction: &Transaction<'_>,
    ) -> Result<Option<ControlFailureTarget>> {
        Ok(transaction
            .query_row(
                "SELECT a.task_id,c.payload_json
                 FROM controls c JOIN attempts a ON a.id=c.attempt_id
                 WHERE c.id=?1 AND c.attempt_id=?2 AND c.kind=?3 AND c.state=?4
                   AND c.updated_at=?5 AND typeof(c.payload_json)=?6
                   AND CAST(c.payload_json AS BLOB)=?7",
                params![
                    self.id,
                    self.attempt,
                    self.kind,
                    self.state,
                    self.updated_at,
                    self.payload_type,
                    self.payload_bytes,
                ],
                |row| {
                    Ok(ControlFailureTarget {
                        task_id: row.get(0)?,
                        payload: crate::store::read_json_object(row.get_ref(1)?),
                    })
                },
            )
            .optional()?)
    }
}

fn control_failure_payload(
    payload: Option<serde_json::Map<String, serde_json::Value>>,
    reason: &str,
    next_action: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let mut payload = payload
        .unwrap_or_else(|| serde_json::Map::from_iter([("malformed_payload".into(), true.into())]));
    payload.insert("failure".into(), reason.into());
    payload.insert("next_action".into(), next_action.into());
    payload
}

fn fail_manager_control(
    app: &Application,
    control: &ControlObservation,
    reason: &str,
    next_action: &str,
) -> Result<bool> {
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(target) = control.current_for_failure(&transaction)? else {
        return Ok(false);
    };
    let payload = serde_json::to_string(&control_failure_payload(
        target.payload,
        reason,
        next_action,
    ))?;
    let changed = transaction.execute(
        "UPDATE controls SET state='failed',payload_json=?1,updated_at=?2 WHERE id=?3",
        params![payload, Utc::now().to_rfc3339(), control.id],
    )?;
    transaction.commit()?;
    Ok(changed == 1)
}

enum ManagerChangeBoundary {
    Quiescent,
    NativeIdle(crate::roles::ManagerSafeIdleBoundary),
}

/// A stopped Manager can lose its resume proof when a new profile is verified.
/// Only the requested replacement may release this hold. Recheck under the
/// switch transaction so another reason for stopping cannot be cleared.
pub(crate) fn blocked_manager_change(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt: &str,
    generation: &str,
    operation: &str,
) -> Result<Option<String>> {
    if crate::workflow::progression::explorer_obligation(connection, attempt)?.is_some() {
        return Ok(None);
    }
    let row: Option<(String, String)> = connection.query_row(
        &format!("SELECT change.id,s.id FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN controls change ON change.attempt_id=a.id AND change.kind='manager_change'
         JOIN role_generations rg ON rg.attempt_id=a.id AND rg.role='manager'
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role='manager'
           AND rs.effective_generation_id=rg.id
         JOIN sessions s ON s.role_generation_id=rg.id
         WHERE a.id=?1 AND a.status='needs_input' AND a.phase='planning' AND a.plan_hash IS NULL
           AND t.lifecycle='in_progress' AND t.attention='blocked' AND t.archived_at IS NULL
           AND rg.id=?2 AND rg.status='exited'
           AND change.state IN ('waiting_safe_boundary','switch_requested')
           AND json_extract(change.payload_json,'$.switch_operation_id')=?3
           AND json_extract(change.payload_json,'$.old_generation_id')=rg.id
           AND NOT EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id AND r.state='attention_required')
           AND NOT EXISTS(SELECT 1 FROM claims cl WHERE cl.attempt_id=a.id AND cl.state='unknown')
           AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id AND c.id!=change.id
             AND c.state NOT IN ('finished','cancelled','superseded','rejected')
             AND NOT ({settled_failed}))
           AND NOT EXISTS(SELECT 1 FROM sessions other WHERE other.role_generation_id=rg.id
             AND (other.status!='exited' OR COALESCE(json_extract(other.exit_json,'$.process_group_quiescent'),0)!=1))
           AND s.id=(SELECT latest.id FROM sessions latest WHERE latest.role_generation_id=rg.id
                     ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
           AND s.capability_key IS NOT NULL AND s.capability_identity_json IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM restart_candidates rc WHERE rc.session_id=s.id
             AND rc.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
         ",
            settled_failed = crate::workflow::SETTLED_FAILED_MAIN_VERIFICATION_SQL),
        params![attempt, generation, operation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let Some((control, session)) = row else {
        return Ok(None);
    };
    if !current_attention_hold(connection, attempt, "blocked")?.is_some_and(|hold| {
        matches!(
            hold.reason.as_str(),
            "manager_resume_unavailable" | "agent_profile_unverified"
        ) && hold.source.is_none()
    }) || crate::store::session_capability_is_current_in(connection, &session, Some(bundles))?
    {
        return Ok(None);
    }
    Ok(Some(control))
}

fn manager_change_boundary(
    app: &Application,
    control_id: &str,
    attempt: &str,
    old_generation: &str,
    operation: &str,
) -> Result<Option<ManagerChangeBoundary>> {
    let unblocked: bool = {
        let connection = app.store.lock()?;
        connection.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
             WHERE a.id=?1 AND a.status='running' AND t.attention='none'
               AND t.archived_at IS NULL
               AND NOT EXISTS(SELECT 1 FROM controls c
                 WHERE c.attempt_id=a.id AND c.id!=?2
                   AND c.state NOT IN ('finished','cancelled','superseded','rejected')
                   AND NOT ({settled_failed})))",
                settled_failed = crate::workflow::SETTLED_FAILED_MAIN_VERIFICATION_SQL
            ),
            params![attempt, control_id],
            |row| row.get(0),
        )?
    };
    if !unblocked {
        let connection = app.store.lock()?;
        return Ok(blocked_manager_change(
            &connection,
            &app.store.compatibility_bundles,
            attempt,
            old_generation,
            operation,
        )?
        .map(|_| ManagerChangeBoundary::Quiescent));
    }
    let quiescent: bool = {
        let connection = app.store.lock()?;
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE role_generation_id=?1)
               AND NOT EXISTS(SELECT 1 FROM sessions WHERE role_generation_id=?1
                 AND (status!='exited' OR COALESCE(json_extract(exit_json,'$.process_group_quiescent'),0)!=1))",
            params![old_generation],
            |row| row.get(0),
        )?
    };
    if quiescent {
        return Ok(Some(ManagerChangeBoundary::Quiescent));
    }
    let boundary: Option<(String, i64)> = {
        let connection = app.store.lock()?;
        connection
            .query_row(
                &format!("SELECT s.id,stop.rowid FROM sessions s
                 JOIN role_generations rg ON rg.id=s.role_generation_id
                 JOIN role_credentials credential ON credential.role_generation_id=rg.id
                   AND credential.revoked_at IS NULL
                 JOIN hook_events stop ON stop.session_id=s.id
                   AND stop.role_generation_id=rg.id AND stop.event_name='Stop'
                   AND stop.native_session_id=s.native_session_id
                   AND stop.rowid=(SELECT MAX(latest.rowid) FROM hook_events latest
                     WHERE latest.session_id=s.id)
                 WHERE s.role_generation_id=?1 AND rg.attempt_id=?2 AND rg.role='manager'
                   AND rg.status='running' AND s.status='running'
                   AND s.readiness_state='idle_candidate'
                   AND s.native_session_id IS NOT NULL AND s.native_session_id!=''
                   AND s.id=(SELECT latest.id FROM sessions latest
                     WHERE latest.role_generation_id=rg.id
                     ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
                   AND NOT EXISTS(SELECT 1 FROM permission_requests permission
                     WHERE permission.session_id=s.id AND permission.consumed_at IS NULL
                       AND permission.delivery_state NOT IN ('expired','not_delivered')
                       AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
                         WHERE native.permission_request_id=permission.id))
                   AND NOT EXISTS(SELECT 1 FROM input_leases lease
                     WHERE lease.session_id=s.id AND lease.revoked_at IS NULL
                       AND julianday(lease.expires_at)>julianday('now'))
                   AND NOT EXISTS(SELECT 1 FROM guidance_messages guidance
                     WHERE guidance.role_generation_id=rg.id
                       AND guidance.state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown'))
                   AND NOT EXISTS(SELECT 1 FROM controls c
                     WHERE c.attempt_id=?2 AND c.id!=?3
                       AND c.state NOT IN ('finished','cancelled','superseded','rejected')
                       AND NOT ({settled_failed}))
                   AND NOT EXISTS(SELECT 1 FROM restart_candidates restart
                     WHERE restart.attempt_id=?2
                       AND restart.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
                   AND NOT EXISTS(SELECT 1 FROM recovery_records recovery
                     WHERE recovery.attempt_id=?2 AND recovery.state='attention_required')
                   AND NOT EXISTS(SELECT 1 FROM freeze_intents freeze
                     WHERE freeze.attempt_id=?2
                       AND freeze.state IN ('reserved','capturing','recovery_required'))
                   AND NOT EXISTS(SELECT 1 FROM check_runs check_run
                     WHERE check_run.attempt_id=?2
                       AND check_run.status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
                 ORDER BY s.created_at DESC,s.rowid DESC LIMIT 1",
                    settled_failed = crate::workflow::SETTLED_FAILED_MAIN_VERIFICATION_SQL),
                params![old_generation, attempt, control_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
    };
    let Some((session, stop_event_rowid)) = boundary else {
        return Ok(None);
    };
    // idle_candidate is assigned only by the correlated native SessionStart,
    // submit, Stop, hook/registry, and permission contract. The supervisor adds
    // the independent captured-process and descendant inventory check.
    if !matches!(app.manager_control_native_idle_ready(&session), Ok(true)) {
        return Ok(None);
    }
    Ok(Some(ManagerChangeBoundary::NativeIdle(
        crate::roles::ManagerSafeIdleBoundary {
            control_id: control_id.into(),
            session_id: session,
            stop_event_rowid,
        },
    )))
}

fn manager_change_interrupt_session(
    app: &Application,
    old_generation: &str,
) -> Result<Option<String>> {
    let connection = app.store.lock()?;
    connection
        .query_row(
            "SELECT id FROM sessions WHERE role_generation_id=?1
               AND status IN ('running','recovery_required')
             ORDER BY created_at DESC,rowid DESC LIMIT 1",
            params![old_generation],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
}

fn control_payload_text(value: rusqlite::types::ValueRef<'_>) -> Option<&str> {
    match value {
        rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok(),
        _ => None,
    }
}

fn process_one_manager_control(
    app: &Application,
    waits: &mut ControlWaits,
) -> Result<Option<serde_json::Value>> {
    let controls = {
        let connection = app.store.lock()?;
        let emergency_stop_all: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM controls WHERE kind IN ('pause_now','cancel')
               AND state IN ('requested','draining'))",
            [],
            |row| row.get(0),
        )?;
        if emergency_stop_all {
            return Ok(None);
        }
        let mut statement = connection.prepare(
            "SELECT c.id,c.attempt_id,c.kind,c.state,c.updated_at,
                    typeof(c.payload_json),CAST(c.payload_json AS BLOB),
                    CASE WHEN c.kind='manager_stop' AND typeof(c.payload_json)='text'
                               AND json_valid(c.payload_json)
                         THEN COALESCE(json_type(c.payload_json)='object'
                               AND json_type(c.payload_json,'$.manager_session_id')='text'
                               AND json_type(c.payload_json,'$.quiescent')='true',0)
                         ELSE 0 END
             FROM controls c JOIN attempts a ON a.id=c.attempt_id
             WHERE a.status NOT IN ('cancelled','done','failed')
               AND ((c.kind='manager_stop' AND c.state='held')
                OR (c.kind='manager_change' AND c.state IN ('waiting_safe_boundary','switch_requested')))
               AND NOT EXISTS(SELECT 1 FROM recovery_records failure
                 WHERE failure.attempt_id=c.attempt_id AND failure.state='attention_required'
                   AND json_extract(failure.detail_json,'$.kind')='coordinator_failure'
                   AND json_extract(failure.detail_json,'$.operation')='manager_control'
                   AND json_extract(failure.detail_json,'$.causal_identity.control_id')=c.id)
             ORDER BY c.created_at,c.rowid",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((ControlObservation::from_row(row)?, row.get::<_, bool>(7)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (control, quiescent) in controls {
        let outcome = run_manager_control(app, &control, quiescent).map_err(|error| {
            subject_failure(
                error,
                &control.attempt,
                SubjectStep::ManagerControl,
                StepEffect::Possible,
                serde_json::json!({"control_id":control.id,"kind":control.kind}),
            )
        })?;
        if let Some(progress) = candidate_progress(&control.attempt, outcome, waits) {
            return Ok(Some(progress));
        }
    }
    Ok(None)
}

fn run_manager_control(
    app: &Application,
    control: &ControlObservation,
    quiescent: bool,
) -> Result<Option<serde_json::Value>> {
    let id = control.id.as_str();
    let attempt = control.attempt.as_str();
    let kind = control.kind.as_str();
    let payload_json = control.payload_text();
    let payload = payload_json
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .filter(serde_json::Value::is_object);
    let Some(payload) = payload else {
        let changed = fail_manager_control(
            app,
            control,
            "invalid durable manager control payload: expected a UTF-8 JSON object",
            "Submit a fresh manager control with the current task version.",
        )?;
        return Ok(changed.then(|| {
            serde_json::json!({"action":"manager_control_failed","control_id":id,"attempt_id":attempt})
        }));
    };
    if quiescent {
        return Ok(None);
    }
    if kind == "manager_stop" {
        let Some(session) = payload
            .get("manager_session_id")
            .and_then(serde_json::Value::as_str)
        else {
            let changed = fail_manager_control(
                app,
                control,
                "manager stop is missing its captured manager session",
                "Submit Stop manager again with the current task version.",
            )?;
            return Ok(changed.then(|| {
                serde_json::json!({"action":"manager_stop_failed","control_id":id,"attempt_id":attempt})
            }));
        };
        let quiescent: bool = {
            let connection = app.store.lock()?;
            connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND status='exited'
                   AND COALESCE(json_extract(exit_json,'$.process_group_quiescent'),0)=1)",
                params![session],
                |row| row.get(0),
            )?
        };
        if quiescent {
            let connection = app.store.lock()?;
            let changed = connection.execute(
                "UPDATE controls SET payload_json=json_set(payload_json,'$.quiescent',json('true'),
                         '$.native_resume_forbidden',true,
                         '$.resume_fence_generation_id',(SELECT role_generation_id FROM sessions WHERE id=?1),
                         '$.next_action',?2),updated_at=?3
                 WHERE id=?4 AND kind='manager_stop' AND state='held' AND payload_json IS ?5",
                params![session, "Manager is verified stopped. Continue manager releases only this manager hold; Change manager may now replace it.", Utc::now().to_rfc3339(), id, payload_json],
            )?;
            return Ok((changed == 1).then(|| {
                serde_json::json!({"action":"manager_stop_quiescent","control_id":id,"attempt_id":attempt,"quiescent":true})
            }));
        }
        if payload
            .get("signal_state")
            .and_then(serde_json::Value::as_str)
            == Some("pending")
        {
            if let Err(error) = app.interrupt_completed_role(session) {
                let changed = fail_manager_control(
                    app,
                    control,
                    &format!("manager-only interrupt request failed: {error:#}"),
                    "Resolve the manager process ownership failure, then submit a fresh Stop manager control.",
                )?;
                return Ok(changed.then(|| {
                    serde_json::json!({"action":"manager_stop_failed","control_id":id,"attempt_id":attempt})
                }));
            }
            let connection = app.store.lock()?;
            connection.execute(
                "UPDATE controls SET payload_json=json_set(payload_json,'$.signal_state','requested','$.next_action',?1),updated_at=?2
                 WHERE id=?3 AND kind='manager_stop' AND state='held'",
                params!["Wait for the captured manager process group to report a verified exit.", Utc::now().to_rfc3339(), id],
            )?;
            return Ok(Some(
                serde_json::json!({"action":"manager_stop_interrupt_requested","control_id":id,"attempt_id":attempt}),
            ));
        }
        return Ok(Some(
            serde_json::json!({"action":"manager_stop_waiting_for_quiescence","control_id":id,"attempt_id":attempt}),
        ));
    }

    let parsed = (
        payload
            .get("old_generation_id")
            .and_then(serde_json::Value::as_str),
        payload
            .get("settings_revision")
            .and_then(serde_json::Value::as_i64),
        payload
            .get("switch_operation_id")
            .and_then(serde_json::Value::as_str),
        payload
            .get("expected_task_version")
            .and_then(serde_json::Value::as_i64),
    );
    let (Some(old_generation), Some(settings_revision), Some(operation_id), Some(expected_version)) =
        parsed
    else {
        let changed = fail_manager_control(
            app,
            control,
            "manager change is missing a captured generation, revision, operation, or version",
            "Submit Change manager again with the current task version.",
        )?;
        return Ok(changed.then(|| {
            serde_json::json!({"action":"manager_change_failed","control_id":id,"attempt_id":attempt})
        }));
    };
    let safe_boundary =
        payload.get("mode").and_then(serde_json::Value::as_str) == Some("safe_boundary");
    let boundary = if safe_boundary {
        let Some(boundary) =
            manager_change_boundary(app, id, attempt, old_generation, operation_id)?
        else {
            return Ok(Some(
                serde_json::json!({"action":"manager_change_waiting_safe_boundary","control_id":id,"attempt_id":attempt,"old_generation_id":old_generation}),
            ));
        };
        Some(boundary)
    } else {
        None
    };
    let safe_idle = match boundary.as_ref() {
        Some(ManagerChangeBoundary::NativeIdle(boundary)) => Some(boundary),
        Some(ManagerChangeBoundary::Quiescent) | None => None,
    };
    let interrupt_session = match safe_idle {
        Some(boundary) => Some(boundary.session_id.clone()),
        None if matches!(boundary.as_ref(), Some(ManagerChangeBoundary::Quiescent)) => None,
        None => manager_change_interrupt_session(app, old_generation)?,
    };
    let switch = app.roles.request_manager_change(
        operation_id,
        attempt,
        old_generation,
        settings_revision,
        expected_version,
        safe_idle,
    );
    let switch = match switch {
        Ok(switch) => switch,
        Err(error) => {
            let changed = fail_manager_control(
                app,
                control,
                &format!("manager replacement was not eligible: {error:#}"),
                "Prepare and activate exact capability proof for the requested manager revision, then submit a fresh Change manager control.",
            )?;
            return Ok(changed.then(|| {
                serde_json::json!({"action":"manager_change_failed","control_id":id,"attempt_id":attempt,"current_manager_retained":true})
            }));
        }
    };
    if let Some(session) = interrupt_session {
        if let Err(error) = app.interrupt_completed_role(&session) {
            let reason = format!("manager-only replacement stop request failed: {error:#}");
            app.store
                .fail_manager_switch_after_signal_failure(&switch, id, &reason)?;
            return Ok(Some(
                serde_json::json!({"action":"manager_change_failed","control_id":id,"attempt_id":attempt,"switch_intent_id":switch,"recovery_required":true,"current_manager_retained":false}),
            ));
        }
    }
    let connection = app.store.lock()?;
    let changed = connection.execute(
        "UPDATE controls SET state='switching',
                payload_json=json_set(payload_json,'$.switch_intent_id',?1,'$.next_action',?2),updated_at=?3
         WHERE id=?4 AND kind='manager_change' AND state IN ('waiting_safe_boundary','switch_requested')",
        params![
            switch,
            "Old authority is revoked. Wait for verified quiescence, then the captured replacement may launch.",
            Utc::now().to_rfc3339(),
            id
        ],
    )?;
    if changed != 1 {
        bail!("manager change control was superseded while its exact replacement was created")
    }
    Ok(Some(
        serde_json::json!({"action":"manager_change_authority_revoked","control_id":id,"attempt_id":attempt,"switch_intent_id":switch}),
    ))
}

fn advance_one_switch(
    app: &Application,
    waits: &mut ControlWaits,
) -> Result<Option<serde_json::Value>> {
    let intents = {
        let connection = app.store.lock()?;
        let mut statement = connection.prepare(&format!("SELECT si.id,si.state,
            CASE WHEN si.state='ready_for_dispatch' THEN si.handoff_json END,si.role,si.attempt_id
            FROM switch_intents si JOIN attempts a ON a.id=si.attempt_id JOIN tasks t ON t.id=a.task_id
            WHERE (si.state='stopping_old' OR (si.state='ready_for_dispatch' AND a.status='running' AND t.attention='none'
              AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=si.attempt_id AND {pending_pause})))
              AND (si.role!='manager' OR NOT EXISTS(
                SELECT 1 FROM controls c WHERE c.attempt_id=si.attempt_id
                  AND c.kind IN ('manager_stop','manager_change')
                  AND c.state NOT IN ('finished','cancelled','superseded','rejected')
                  AND (c.kind!='manager_change' OR c.state!='switching'
                    OR (CASE WHEN {control_object} THEN json_extract(c.payload_json,'$.switch_intent_id') END) IS NOT si.id)
              ))
              AND {}
              AND (si.state!='ready_for_dispatch' OR NOT {})
            ORDER BY si.created_at,si.rowid", coordinator_hold_absent("si.attempt_id"),
            crate::store::provider_failure_hold_restricts("si.attempt_id", "si.role",
                "(SELECT lane_id FROM role_generations WHERE id=si.old_generation_id)"),
            pending_pause = crate::store::PENDING_PAUSE_OR_CANCEL_SQL,
            control_object = crate::store::CONTROL_PAYLOAD_OBJECT_SQL,
        ))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    control_payload_text(row.get_ref(2)?).map(str::to_owned),
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (id, state, handoff, role, attempt) in intents {
        let outcome = advance_switch_intent(app, &id, &state, handoff.as_deref(), &role, &attempt)
            .map_err(|error| {
                subject_failure(
                    error,
                    &attempt,
                    SubjectStep::RoleSwitch,
                    StepEffect::Possible,
                    serde_json::json!({"switch_intent_id":id,"state":state,"role":role}),
                )
            })?;
        if let Some(progress) = candidate_progress(&attempt, outcome, waits) {
            return Ok(Some(progress));
        }
    }
    Ok(None)
}

fn advance_switch_intent(
    app: &Application,
    id: &str,
    state: &str,
    handoff: Option<&str>,
    role: &str,
    attempt: &str,
) -> Result<Option<serde_json::Value>> {
    if state == "stopping_old" {
        let value = match app.roles.finish_switch(id) {
            Ok(value) => value,
            Err(error)
                if format!("{error:#}").contains("active or process ownership is unknown")
                    || format!("{error:#}").contains("verified quiescent process-group exit") =>
            {
                return Ok(Some(
                    serde_json::json!({"action":"switch_waiting_for_quiescence","intent_id":id,"attempt_id":attempt}),
                ))
            }
            // An unreadable process table proves nothing about this switch.
            Err(error) if shared_infrastructure_failure(&error) => return Err(error),
            Err(error) => {
                return disposition_switch_failure(
                    app,
                    id,
                    attempt,
                    role,
                    "stopping_old",
                    &format!("replacement quiescence failed: {error:#}"),
                );
            }
        };
        return Ok(Some(
            serde_json::json!({"action":"switch_old_quiescent","result":value}),
        ));
    }
    let prompt = match (|| -> Result<String> {
        let role = role
            .parse::<RoleKind>()
            .map_err(|error: String| anyhow!(error))?;
        let handoff = handoff.ok_or_else(|| anyhow!("switch handoff is not UTF-8 text"))?;
        let handoff = serde_json::from_str::<serde_json::Value>(handoff)?;
        crate::workflow_resources::render(
            role,
            &serde_json::json!({"attempt_id":attempt,"switch_intent_id":id,"structured_handoff":handoff}),
        )
    })() {
        Ok(prompt) => prompt,
        Err(error) => {
            return disposition_switch_failure(
                app,
                id,
                attempt,
                role,
                "ready_for_dispatch",
                &format!("replacement preparation failed: {error:#}"),
            );
        }
    };
    let launch = match app.dispatch_switch(id, &prompt) {
        Ok(launch) => launch,
        Err(error) if gate::held(&error) => return Ok(None),
        Err(error)
            if error
                .downcast_ref::<crate::store::SwitchDispatchPaused>()
                .is_some() =>
        {
            return Ok(None);
        }
        Err(error) if shared_infrastructure_failure(&error) => return Err(error),
        Err(error) if ProviderFailureHeld::in_error(&error).is_some() => {
            return Ok(Some(serde_json::json!({
                "action":"held","for":"provider_failure_hold","intent_id":id,"attempt_id":attempt,
            })));
        }
        Err(error) => {
            return disposition_switch_failure(
                app,
                id,
                attempt,
                role,
                "ready_for_dispatch",
                &format!("replacement dispatch failed: {error:#}"),
            );
        }
    };
    Ok(Some(
        serde_json::json!({"action":"switch_dispatched","intent_id":id,"session_id":launch.session_id}),
    ))
}

fn unresolved_workspace_for_claim(
    transaction: &rusqlite::Transaction<'_>,
    attempt_id: &str,
) -> Result<Option<String>> {
    let mut statement = transaction.prepare(
        "SELECT w.id FROM workspaces w JOIN claims c ON c.attempt_id=w.attempt_id
         WHERE w.attempt_id=?1 AND c.state IN ('unknown','stopping')
           AND w.state IN ('reserved','unknown','recovery_required')
         ORDER BY w.created_at",
    )?;
    let workspaces = statement
        .query_map(params![attempt_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((workspaces.len() == 1)
        .then(|| workspaces.into_iter().next())
        .flatten())
}

fn disposition_selected_control_failure(
    app: &Application,
    control: &ControlObservation,
    error: &anyhow::Error,
) -> Result<Option<serde_json::Value>> {
    let reason = format!("{error:#}");
    let control_id = control.id.as_str();
    let attempt_id = control.attempt.as_str();
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(ControlFailureTarget { task_id, payload }) =
        control.current_for_failure(&transaction)?
    else {
        return Ok(None);
    };
    let uncertain = ["ownership", "process", "quiescen", "uncertain", "worktree"]
        .iter()
        .any(|needle| reason.to_ascii_lowercase().contains(needle));
    let workspace_id = uncertain
        .then(|| unresolved_workspace_for_claim(&transaction, attempt_id))
        .transpose()?
        .flatten();
    let now = Utc::now().to_rfc3339();
    let recovery_required = workspace_id.is_some();
    let next_action = if recovery_required {
        "Use the exact workspace reservation recovery action; generic control recovery cannot dispose repository ownership."
    } else {
        "Submit a corrected, newly authorized control."
    };
    let payload = serde_json::to_string(&control_failure_payload(payload, &reason, next_action))?;
    let changed = transaction.execute(
        "UPDATE controls SET state=?1,payload_json=?2,updated_at=?3
         WHERE id=?4 AND attempt_id=?5 AND state IN ('requested','draining')",
        params![
            if recovery_required {
                "recovery_required"
            } else {
                "rejected"
            },
            payload,
            now,
            control_id,
            attempt_id,
        ],
    )?;
    if changed != 1 {
        return Ok(None);
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','control.dispositioned_after_failure','control',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), control_id,
            serde_json::json!({
                "attempt_id":attempt_id,
                "reason":reason,
                "recovery_required":recovery_required,
                "workspace_id":workspace_id,
            }).to_string(), now
        ],
    )?;
    if !recovery_required {
        restore_paused_attention_after_refusal(&transaction, &task_id, attempt_id, &now)?;
    }
    transaction.commit()?;
    drop(connection);
    if let Some(workspace_id) = workspace_id {
        crate::scheduler::record_workspace_reservation_recovery(
            &app.store,
            attempt_id,
            &workspace_id,
            "selected control encountered uncertain repository ownership",
            serde_json::json!({
                "stage":"control_disposition",
                "control_id":control_id,
                "reason":reason,
            }),
        )?;
    }
    Ok(Some(serde_json::json!({
        "action":if recovery_required {"control_workspace_recovery_required"} else {"control_rejected"},
        "control_id":control_id,"attempt_id":attempt_id,"reason":reason,
    })))
}

fn disposition_switch_failure(
    app: &Application,
    intent_id: &str,
    attempt_id: &str,
    role: &str,
    stage: &str,
    reason: &str,
) -> Result<Option<serde_json::Value>> {
    let now = Utc::now().to_rfc3339();
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if stage == "ready_for_dispatch" {
        match crate::store::require_switch_dispatch_unpaused(&transaction, attempt_id) {
            Ok(()) => {}
            Err(error) if error.is::<crate::store::SwitchDispatchPaused>() => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let changed = transaction.execute(
        "UPDATE switch_intents SET state='rejected',updated_at=?1
         WHERE id=?2 AND state=?3",
        params![now, intent_id, stage],
    )?;
    if changed != 1 {
        transaction.commit()?;
        return Ok(None);
    }
    transaction.execute(
        &format!("UPDATE controls SET state='rejected',
                payload_json=json_set(payload_json,'$.failure',?1,'$.switch_recovery_state','rejected','$.next_action',?2),updated_at=?3
         WHERE attempt_id=?4 AND kind='manager_change' AND state='switching'
           AND CASE WHEN {control_object} THEN json_extract(payload_json,'$.switch_intent_id') END=?5",
            control_object = crate::store::CONTROL_PAYLOAD_OBJECT_SQL),
        params![reason, "Review this rejected switch and submit a corrected, versioned replacement.", now, attempt_id, intent_id],
    )?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','switch.dispositioned_after_failure','switch_intent',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            intent_id,
            serde_json::json!({
                "attempt_id":attempt_id,
                "role":role,
                "stage":stage,
                "reason":reason,
                "recovery_required":false,
            }).to_string(),
            now
        ],
    )?;
    transaction.commit()?;
    Ok(Some(serde_json::json!({
        "action":"switch_rejected","intent_id":intent_id,"attempt_id":attempt_id,
        "role":role,"reason":reason,
    })))
}

fn process_one_control(
    app: &Application,
    inventory_observed: bool,
    waits: &mut ControlWaits,
) -> Result<Option<serde_json::Value>> {
    let controls = {
        let connection = app.store.lock()?;
        let mut statement = connection.prepare(
            "SELECT c.id,c.attempt_id,c.kind,c.state,c.updated_at,
                    typeof(c.payload_json),CAST(c.payload_json AS BLOB),a.task_id
             FROM controls c JOIN attempts a ON a.id=c.attempt_id
             WHERE c.state IN ('requested','draining') AND c.kind!='transition_proposal'
             ORDER BY c.created_at,c.rowid",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((ControlObservation::from_row(row)?, row.get::<_, String>(7)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (control, task) in controls {
        let result = control
            .payload_text()
            .ok_or_else(|| anyhow!("control payload is not UTF-8 text"))
            .and_then(|payload| run_control(app, inventory_observed, &control, payload, &task));
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) if shared_infrastructure_failure(&error) => return Err(error),
            Err(error) => disposition_selected_control_failure(app, &control, &error)?,
        };
        if let Some(progress) = candidate_progress(&control.attempt, outcome, waits) {
            return Ok(Some(progress));
        }
    }
    Ok(None)
}

fn run_control(
    app: &Application,
    inventory_observed: bool,
    control: &ControlObservation,
    payload: &str,
    task: &str,
) -> Result<Option<serde_json::Value>> {
    let id = control.id.as_str();
    let attempt = control.attempt.as_str();
    let kind = control.kind.as_str();
    let rework_before_lock = unfinished_rework(app, attempt)?;
    let _rework_guard = rework_before_lock
        .as_ref()
        .map(|_| app.rework_control_guard())
        .transpose()?;
    let rework = unfinished_rework(app, attempt)?;
    let mut controlled_attempts = vec![attempt];
    if let Some((parent, _)) = &rework {
        controlled_attempts.push(parent.as_str());
    }
    let active = active_sessions(app, &controlled_attempts, kind != "cancel")?;
    if kind == "pause_after_role"
        && serde_json::from_str::<serde_json::Value>(payload)?
            .get("failure_stop_operation_id")
            .is_some()
    {
        let connection = app.store.lock()?;
        if !crate::store::failure_stop_target_quiescent(&connection, id)? {
            return Ok(Some(serde_json::json!({
                "action":"draining_control","control_id":id,"attempt_id":attempt,
                "for":"failed_session_quiescence","active":active,
            })));
        }
    }
    match kind {
        "continue" => process_continue_control(app, control, task, || {}),
        "run_next" => {
            finish_control(app, id, task, attempt, "none", "running", Some(1), None)?;
            Ok(Some(
                serde_json::json!({"action":"one_step_enabled","control_id":id,"attempt_id":attempt}),
            ))
        }
        "retry" => {
            let mut connection = app.store.lock()?;
            let tx =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let saved: String = tx.query_row(
                "SELECT payload_json FROM controls WHERE id=?1 AND kind='retry'
                 AND attempt_id=?2 AND state IN ('requested','draining') AND payload_json=?3",
                params![id, attempt, payload],
                |row| row.get(0),
            )?;
            let saved: serde_json::Value = serde_json::from_str(&saved)?;
            crate::checks::apply_retry(&tx, attempt, saved["prelaunch_run"].as_str())?;
            finish_control_in_transaction(
                &tx,
                id,
                task,
                attempt,
                "none",
                "running",
                None,
                None,
                &Utc::now().to_rfc3339(),
            )?;
            tx.commit()?;
            Ok(Some(
                serde_json::json!({"action":"retry_enabled","control_id":id,"attempt_id":attempt}),
            ))
        }
        "pause_after_role" if active.iter().any(|(_, role)| role != "manager") => Ok(Some(
            serde_json::json!({"action":"draining_control","control_id":id,"attempt_id":attempt,"active":active}),
        )),
        "pause_after_role" => {
            finish_control(app, id, task, attempt, "paused", "held", None, None)?;
            Ok(Some(
                serde_json::json!({"action":"paused","control_id":id,"attempt_id":attempt}),
            ))
        }
        "pause_now" | "cancel" => {
            if !active.is_empty() {
                if !inventory_observed {
                    return Ok(Some(serde_json::json!({
                        "action":"waiting","for":"process_inventory","control_id":id,
                        "attempt_id":attempt,"active":active
                    })));
                }
                let mut signalled = false;
                for (session, _) in &active {
                    signalled |= app.supervisor.interrupt_once(session)?
                        == crate::supervisor::InterruptOutcome::Requested;
                }
                let changed = app.store.lock()?.execute(
                    "UPDATE controls SET state='draining',updated_at=?1
                     WHERE id=?2 AND attempt_id=?3 AND state='requested'",
                    params![Utc::now().to_rfc3339(), id, attempt],
                )?;
                if !signalled && changed == 0 {
                    return Ok(Some(serde_json::json!({
                        "action":"draining_control","control_id":id,"attempt_id":attempt,"active":active,
                    })));
                }
                return Ok(Some(
                    serde_json::json!({"action":"interrupting_for_control","control_id":id,"attempt_id":attempt,"active":active}),
                ));
            }
            // Granted checks have a separate process owner. Its monitor sees
            // the pending control and stops the command before we report idle.
            let running_check: Option<String> = app
                .store
                .lock()?
                .query_row(
                    "SELECT id FROM check_runs WHERE attempt_id=?1
                   AND status IN ('launch_reserved','running')
                   AND json_type(evidence_json,'$.task_access_grant_id')='text' LIMIT 1",
                    [attempt],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(check_id) = running_check {
                return Ok(Some(serde_json::json!({
                    "action":"draining_control","control_id":id,"attempt_id":attempt,
                    "for":"check_stop","check_id":check_id,
                })));
            }
            if kind == "cancel" && rework.is_none() {
                let connection = app.store.lock()?;
                let (process_recovery, workspace_recovery): (bool, bool) = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1
                       AND state='attention_required'
                       AND (session_id IS NOT NULL OR json_extract(detail_json,'$.check_id') IS NOT NULL)),
                            EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1
                       AND state='attention_required'
                       AND json_extract(detail_json,'$.kind')='workspace_reservation')",
                    params![attempt],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if process_recovery || workspace_recovery {
                    connection.execute(
                        "UPDATE controls SET state='recovery_required',
                                payload_json=json_set(payload_json,'$.next_action',?1),updated_at=?2
                         WHERE id=?3 AND state IN ('requested','draining')",
                        params![
                            if workspace_recovery {
                                "Use cancel_workspace_reservation; generic cancel never disposes uncertain worktree ownership."
                            } else {
                                "Resolve exact process recovery before retrying or cancelling this control."
                            },
                            Utc::now().to_rfc3339(),
                            id
                        ],
                    )?;
                    return Ok(Some(serde_json::json!({
                        "action":"recovery_required_for_cancel",
                        "control_id":id,
                        "attempt_id":attempt,
                        "public_resolution":if workspace_recovery {"cancel_workspace_reservation"} else {"resolve_recovery_cancel"}
                    })));
                }
                let unresolved_workspace: Option<String> = connection.query_row(
                    "SELECT CASE WHEN COUNT(*)=1 THEN MIN(w.id) END
                         FROM workspaces w JOIN claims c ON c.attempt_id=w.attempt_id
                         WHERE w.attempt_id=?1 AND c.state IN ('unknown','stopping')
                           AND w.state IN ('reserved','unknown','recovery_required')",
                    params![attempt],
                    |row| row.get(0),
                )?;
                if let Some(workspace_id) = unresolved_workspace {
                    connection.execute(
                        "UPDATE controls SET state='recovery_required',
                                payload_json=json_set(payload_json,'$.next_action',?1),updated_at=?2
                         WHERE id=?3 AND state IN ('requested','draining')",
                        params![
                            "Use cancel_workspace_reservation; generic cancel never disposes uncertain worktree ownership.",
                            Utc::now().to_rfc3339(),
                            id
                        ],
                    )?;
                    drop(connection);
                    crate::scheduler::record_workspace_reservation_recovery(
                        &app.store,
                        attempt,
                        &workspace_id,
                        "cancellation found uncertain repository ownership before any cancellation side effect",
                        serde_json::json!({
                            "stage":"cancel_control",
                            "control_id":id,
                            "reason":"claim ownership is unknown or stopping",
                        }),
                    )?;
                    return Ok(Some(serde_json::json!({
                        "action":"control_workspace_recovery_required",
                        "control_id":id,
                        "attempt_id":attempt,
                        "workspace_id":workspace_id,
                        "public_resolution":"cancel_workspace_reservation",
                    })));
                }
            }
            let cancel_ownership = if kind == "cancel" {
                rework
                    .as_ref()
                    .map(|(parent, _)| {
                        let connection = app.store.lock()?;
                        rework_cancel_ownership(&connection, attempt, parent)
                    })
                    .transpose()?
            } else {
                None
            };
            if cancel_ownership.as_ref().is_some_and(|ownership| {
                !ownership.ordinary_claim_only
                    && (ownership.recovery_records == 0
                        || ownership.process_recovery_records == 0
                        || ownership.uncovered_uncertain_claims != 0
                        || ownership.unrecorded_process_ownership != 0)
            }) {
                bail!("rework cancellation found uncertain ownership without an exact unresolved recovery record")
            }
            let parent_claim_quiescent = cancel_ownership
                .as_ref()
                .map(|ownership| ownership.ordinary_claim_only);
            if kind == "cancel" {
                finish_control(
                    app,
                    id,
                    task,
                    attempt,
                    "none",
                    "cancelled",
                    None,
                    cancel_ownership.as_ref(),
                )?;
            } else {
                finish_control(app, id, task, attempt, "paused", "held", None, None)?
            }
            Ok(Some(serde_json::json!({
                "action":kind,
                "control_id":id,
                "attempt_id":attempt,
                "quiescent":parent_claim_quiescent.unwrap_or(true),
                "repository_claim_retained":parent_claim_quiescent == Some(false)
            })))
        }
        "checkpoint_switch" => {
            let connection = app.store.lock()?;
            connection.execute("UPDATE controls SET state='rejected',payload_json=?1,updated_at=?2 WHERE id=?3",params![serde_json::json!({"request":serde_json::from_str::<serde_json::Value>(payload)?,"reason":"use typed role_switch_request with immutable fence"}).to_string(),Utc::now().to_rfc3339(),id])?;
            Ok(Some(
                serde_json::json!({"action":"control_rejected","control_id":id,"attempt_id":attempt,"reason":"typed_switch_required"}),
            ))
        }
        _ => bail!("unknown control kind {kind}"),
    }
}

fn unfinished_rework(app: &Application, attempt: &str) -> Result<Option<(String, String)>> {
    let connection = app.store.lock()?;
    Ok(connection
        .query_row(
            "SELECT parent_attempt_id,state FROM rework_intents
             WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
            params![attempt],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

#[derive(Debug)]
struct ReworkCancelOwnership {
    complete_snapshot: Vec<String>,
    expected_parent_running_claims: i64,
    other_active_claims: i64,
    active_sessions: i64,
    active_checks: i64,
    recovery_records: i64,
    process_recovery_records: i64,
    uncovered_uncertain_claims: i64,
    unrecorded_process_ownership: i64,
    ordinary_claim_only: bool,
}

impl ReworkCancelOwnership {
    fn same_snapshot(&self, other: &Self) -> bool {
        self.complete_snapshot == other.complete_snapshot
            && self.expected_parent_running_claims == other.expected_parent_running_claims
            && self.other_active_claims == other.other_active_claims
            && self.active_sessions == other.active_sessions
            && self.active_checks == other.active_checks
            && self.recovery_records == other.recovery_records
            && self.process_recovery_records == other.process_recovery_records
            && self.uncovered_uncertain_claims == other.uncovered_uncertain_claims
            && self.unrecorded_process_ownership == other.unrecorded_process_ownership
            && self.ordinary_claim_only == other.ordinary_claim_only
    }
}

fn rework_cancel_ownership(
    connection: &rusqlite::Connection,
    child: &str,
    parent: &str,
) -> Result<ReworkCancelOwnership> {
    let mut statement = connection.prepare(
        "SELECT ownership_key FROM (
           SELECT 'claim:' || c.id || ':' || c.attempt_id || ':' || c.state AS ownership_key
             FROM claims c WHERE c.attempt_id IN (?1,?2)
               AND c.state IN ('reserved','launching','running','unknown','stopping')
           UNION ALL
           SELECT 'session:' || s.id || ':' || rg.attempt_id || ':' || s.status || ':' ||
                  COALESCE(s.process_identity_json,'') || ':' || COALESCE(s.recovery_root_pid,'') || ':' ||
                  COALESCE(s.recovery_process_group_id,'') || ':' || COALESCE(s.recovery_anchor_json,'') || ':' ||
                  COALESCE(s.launch_boot_identity,'')
             FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id IN (?1,?2)
               AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
           UNION ALL
           SELECT 'session-process:' || sp.session_id || ':' || sp.pid || ':' ||
                  sp.native_start_marker || ':' || sp.process_group_id || ':' || COALESCE(sp.parent_pid,'')
             FROM session_processes sp JOIN sessions s ON s.id=sp.session_id
             JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id IN (?1,?2)
               AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
           UNION ALL
           SELECT 'check:' || cr.id || ':' || cr.attempt_id || ':' || cr.status || ':' ||
                  COALESCE(cr.recovery_root_pid,'') || ':' || COALESCE(cr.recovery_process_group_id,'') || ':' ||
                  COALESCE(cr.recovery_anchor_json,'') || ':' || COALESCE(cr.launch_boot_identity,'')
             FROM check_runs cr WHERE cr.attempt_id IN (?1,?2)
               AND cr.status IN ('launch_reserved','running','recovery_required','launch_ambiguous')
           UNION ALL
           SELECT 'check-process:' || cp.check_id || ':' || cp.pid || ':' ||
                  cp.native_start_marker || ':' || cp.process_group_id || ':' || COALESCE(cp.parent_pid,'')
             FROM check_processes cp JOIN check_runs cr ON cr.id=cp.check_id
             WHERE cr.attempt_id IN (?1,?2)
               AND cr.status IN ('launch_reserved','running','recovery_required','launch_ambiguous')
           UNION ALL
           SELECT 'recovery:' || r.id || ':' || r.attempt_id || ':' ||
                  COALESCE(r.session_id,'') || ':' || COALESCE(r.process_identity_json,'') || ':' || r.detail_json
             FROM recovery_records r WHERE r.attempt_id IN (?1,?2)
               AND r.state='attention_required') ORDER BY ownership_key",
    )?;
    let complete_snapshot = statement
        .query_map(params![child, parent], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (
        expected_parent_running_claims,
        other_active_claims,
        active_sessions,
        active_checks,
        recovery_records,
        process_recovery_records,
        uncovered_uncertain_claims,
        unrecorded_process_ownership,
    ): (i64, i64, i64, i64, i64, i64, i64, i64) = connection.query_row(
        "SELECT
           (SELECT COUNT(*) FROM claims WHERE attempt_id=?2 AND state='running'),
           (SELECT COUNT(*) FROM claims WHERE attempt_id IN (?1,?2)
             AND state IN ('reserved','launching','running','unknown','stopping')
             AND NOT (attempt_id=?2 AND state='running')),
           (SELECT COUNT(*) FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id IN (?1,?2)
               AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')),
           (SELECT COUNT(*) FROM check_runs WHERE attempt_id IN (?1,?2)
             AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous')),
           (SELECT COUNT(*) FROM recovery_records WHERE attempt_id IN (?1,?2)
             AND state='attention_required'),
           (SELECT COUNT(*) FROM recovery_records WHERE attempt_id IN (?1,?2)
             AND state='attention_required'
             AND (session_id IS NOT NULL OR json_extract(detail_json,'$.check_id') IS NOT NULL)),
           (SELECT COUNT(*) FROM claims c WHERE c.attempt_id IN (?1,?2)
             AND c.state IN ('reserved','launching','running','unknown','stopping')
             AND NOT (c.attempt_id=?2 AND c.state='running')
             AND NOT EXISTS(SELECT 1 FROM recovery_records r
               WHERE r.attempt_id=c.attempt_id AND r.state='attention_required'
                 AND (r.session_id IS NOT NULL OR json_extract(r.detail_json,'$.check_id') IS NOT NULL))),
           (SELECT COUNT(*) FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id IN (?1,?2)
               AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
               AND (s.status!='recovery_required' OR NOT EXISTS(
                 SELECT 1 FROM recovery_records r WHERE r.session_id=s.id AND r.attempt_id=rg.attempt_id
                   AND r.state='attention_required')))
           + (SELECT COUNT(*) FROM check_runs cr WHERE cr.attempt_id IN (?1,?2)
               AND cr.status IN ('launch_reserved','running','recovery_required','launch_ambiguous')
               AND (cr.status!='recovery_required' OR NOT EXISTS(
                 SELECT 1 FROM recovery_records r WHERE r.session_id IS NULL
                   AND r.attempt_id=cr.attempt_id AND r.state='attention_required'
                   AND json_extract(r.detail_json,'$.check_id')=cr.id)))",
        params![child, parent],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
            ))
        },
    )?;
    let ordinary_claim_only = expected_parent_running_claims == 1
        && other_active_claims == 0
        && active_sessions == 0
        && active_checks == 0
        && recovery_records == 0;
    Ok(ReworkCancelOwnership {
        complete_snapshot,
        expected_parent_running_claims,
        other_active_claims,
        active_sessions,
        active_checks,
        recovery_records,
        process_recovery_records,
        uncovered_uncertain_claims,
        unrecorded_process_ownership,
        ordinary_claim_only,
    })
}

fn active_sessions(
    app: &Application,
    attempts: &[&str],
    include_recovery: bool,
) -> Result<Vec<(String, String)>> {
    let connection = app.store.lock()?;
    let parent = attempts.get(1).copied();
    let mut statement=connection.prepare("SELECT s.id,rg.role FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id WHERE (rg.attempt_id=?1 OR rg.attempt_id=?2) AND (s.status IN ('launch_reserved','running','interrupt_requested') OR (?3 AND s.status='recovery_required'))")?;
    let rows = statement
        .query_map(params![attempts[0], parent, include_recovery], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn manager_interrupt_pending_on(connection: &Connection, attempt: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT s.id FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN attempts a ON a.id=rg.attempt_id JOIN role_settings rs ON rs.task_id=a.task_id
               AND rs.role='manager' AND rs.effective_generation_id=rg.id
             WHERE rg.attempt_id=?1 AND rg.role='manager' AND rg.status='running'
               AND s.status='interrupt_requested'
             ORDER BY rg.generation DESC,s.created_at DESC LIMIT 1",
            params![attempt],
            |row| row.get(0),
        )
        .optional()?)
}

enum ManagerCompletionBoundary {
    Ready,
    RequestStop {
        session_id: String,
        generation_status: String,
        session_status: String,
        readiness: String,
        quiescent: bool,
    },
    Waiting {
        reason: &'static str,
        session_id: Option<String>,
        generation_status: Option<String>,
        session_status: Option<String>,
        readiness: Option<String>,
        quiescent: Option<bool>,
    },
}

fn manager_completion_boundary(
    connection: &Connection,
    attempt: &Attempt,
) -> Result<ManagerCompletionBoundary> {
    // Earlier settings revisions retain their historical generation after a
    // switch. Only the newest effective Manager can finish checks or handoff.
    let current: Option<(String, String, String, String, bool, bool)> = connection
        .query_row(
            "SELECT s.id,rg.status,s.status,s.readiness_state,
                    COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1,
                    s.provider='claude' AND a.phase='manager_handoff'
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN role_settings rs ON rs.task_id=t.id AND rs.role='manager'
             JOIN role_generations rg ON rg.id=rs.effective_generation_id
               AND rg.attempt_id=a.id AND rg.role='manager'
             JOIN sessions s ON s.role_generation_id=rg.id
             WHERE a.id=?1 AND a.phase=?2 AND a.status='running'
               AND t.attention='none' AND t.archived_at IS NULL
               AND rg.status!='replaced'
               AND s.id=(SELECT latest.id FROM sessions latest
                 WHERE latest.role_generation_id=rg.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
             ORDER BY rg.generation DESC LIMIT 1",
            params![attempt.id, attempt.phase],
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
        )
        .optional()?;
    let Some((session_id, generation_status, session_status, readiness, quiescent, close_idle)) =
        current
    else {
        return Ok(ManagerCompletionBoundary::Waiting {
            reason: "current_manager_completion_boundary",
            session_id: None,
            generation_status: None,
            session_status: None,
            readiness: None,
            quiescent: None,
        });
    };
    if generation_status == "running"
        && session_status == "running"
        && readiness == "idle_candidate"
        && !close_idle
    {
        let credential_current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_credentials credential
               ON credential.role_generation_id=s.role_generation_id
               WHERE s.id=?1 AND credential.revoked_at IS NULL)",
            params![session_id],
            |row| row.get(0),
        )?;
        if credential_current {
            return Ok(ManagerCompletionBoundary::Ready);
        }
    }
    if generation_status == "exited" && session_status == "exited" && quiescent {
        return Ok(ManagerCompletionBoundary::Ready);
    }
    if session_status == "interrupt_requested" {
        return Ok(ManagerCompletionBoundary::Waiting {
            reason: "manager_service_stop_quiescence",
            session_id: Some(session_id),
            generation_status: None,
            session_status: None,
            readiness: None,
            quiescent: None,
        });
    }
    if generation_status == "running"
        && session_status == "running"
        && (readiness == "busy_unresolved_hook_work"
            || (close_idle && readiness == "idle_candidate"))
        && crate::store::eligible_manager_service_stop(connection, &attempt.id, &attempt.phase)?
            .is_some()
    {
        return Ok(ManagerCompletionBoundary::RequestStop {
            session_id,
            generation_status,
            session_status,
            readiness,
            quiescent,
        });
    }
    Ok(ManagerCompletionBoundary::Waiting {
        reason: if session_status == "exited" && !quiescent {
            "manager_quiescence_or_recovery"
        } else {
            "manager_safe_completion_boundary"
        },
        session_id: Some(session_id),
        generation_status: Some(generation_status),
        session_status: Some(session_status),
        readiness: Some(readiness),
        quiescent: Some(quiescent),
    })
}

fn advance_manager_boundary(
    app: &Application,
    attempt: &Attempt,
    obligation: &str,
    boundary: &ManagerCompletionBoundary,
) -> Result<Option<serde_json::Value>> {
    match boundary {
        ManagerCompletionBoundary::Ready => Ok(None),
        ManagerCompletionBoundary::RequestStop {
            session_id,
            generation_status,
            session_status,
            readiness,
            quiescent,
        } => match quiesce_manager_for_obligation(app, attempt, obligation)? {
            Some(value) => Ok(Some(value)),
            None => Ok(Some(serde_json::json!({
                "action":"waiting",
                "for":"manager_safe_completion_boundary",
                "attempt_id":attempt.id,
                "session_id":session_id,
                "obligation":obligation,
                "manager_generation_status":generation_status,
                "manager_session_status":session_status,
                "manager_readiness":readiness,
                "process_group_quiescent":quiescent,
            }))),
        },
        ManagerCompletionBoundary::Waiting {
            reason,
            session_id,
            generation_status,
            session_status,
            readiness,
            quiescent,
        } => {
            let mut value = serde_json::json!({
                "action":"waiting",
                "for":reason,
                "attempt_id":attempt.id,
                "obligation":obligation,
            });
            let object = value
                .as_object_mut()
                .ok_or_else(|| anyhow!("manager boundary outcome must be an object"))?;
            for (key, value) in [
                ("session_id", session_id.as_ref()),
                ("manager_generation_status", generation_status.as_ref()),
                ("manager_session_status", session_status.as_ref()),
                ("manager_readiness", readiness.as_ref()),
            ] {
                if let Some(value) = value {
                    object.insert(key.into(), serde_json::Value::String(value.clone()));
                }
            }
            if let Some(quiescent) = quiescent {
                object.insert("process_group_quiescent".into(), (*quiescent).into());
            }
            Ok(Some(value))
        }
    }
}
fn consume_completed_checks(
    app: &Application,
    attempt: &Attempt,
    candidate: &str,
    observed: &CheckObservation,
) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let waived =
        crate::workflow::progression::waived(&transaction, &attempt.id, "checks", candidate)?;
    if !observed.current_for_progress(&transaction, &attempt.id)?
        || !manager_conformance_ready_on(&transaction, attempt)?
        || final_explorer_ready_on(&transaction, attempt, candidate)? != Some(true)
        || !matches!(
            manager_completion_boundary(&transaction, attempt)?,
            ManagerCompletionBoundary::Ready
        )
        || !crate::workflow::unsettled_effects(&transaction, &attempt.id)?.is_empty()
        || blocked_check_on(&transaction, attempt, candidate)?.is_some_and(|(_, state, _)| {
            !waived || matches!(state.as_str(), "uncertain" | "active")
        })
        || (!waived
            && (selected_check_completion_on(&transaction, attempt, candidate)?.0 == 0
                || next_required_check_on(&transaction, attempt, candidate)?.is_some()))
    {
        return Ok(false);
    }
    let (eligible, final_repair_round): (bool, i64) = transaction.query_row(
        "SELECT
           a.phase='checks' AND a.status='running' AND a.candidate_hash=?2
           AND t.attention='none' AND t.archived_at IS NULL,
           a.final_repair_round
         FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1",
        params![attempt.id, candidate],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !eligible {
        return Ok(false);
    }
    if final_repair_round > 0 {
        // The repair round reaches its second final verification only through
        // the receipt's approved recheck of this exact candidate; an ordinary
        // approval without one never opens the extra final allowance.
        let approved_recheck: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks f
               JOIN attempts a ON a.id=f.attempt_id
               JOIN review_requests r ON r.id=f.review_request_id
               WHERE f.attempt_id=?1 AND f.state='approved' AND f.verdict='approved'
                 AND f.candidate_hash=a.candidate_hash
                 AND r.attempt_id=a.id AND r.review_kind='code' AND r.candidate_hash=a.candidate_hash
                 AND r.delivery_state='finished' AND r.verdict='approved')",
            params![attempt.id],
            |row| row.get(0),
        )?;
        if !approved_recheck {
            let reason = "the final repair round has no approved dedicated recheck of the repaired candidate, so no second final review is allowed";
            crate::review::hold_final_repair_recheck(&transaction, &attempt.id, reason, &now)?;
            transaction.commit()?;
            bail!("final-repair recheck held: {reason}")
        }
        let retained_repair_evidence: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
               WHERE r.attempt_id=?1 AND r.review_kind='code' AND r.candidate_hash=a.candidate_hash
                 AND r.verdict='approved' AND r.delivery_state='finished')
             AND EXISTS(SELECT 1 FROM attempts a JOIN trip_conformance_receipts c ON c.attempt_id=a.id
               AND c.revision=a.manager_conformance_revision AND c.candidate_hash=a.candidate_hash
               WHERE a.id=?1)",
            params![attempt.id],
            |row| row.get(0),
        )?;
        if !retained_repair_evidence {
            bail!("second final verifier requires retained code approval and refreshed manager conformance for the repaired candidate")
        }
    }
    if !final_review::advance(
        &transaction,
        &attempt.id,
        &attempt.task_id,
        candidate,
        final_repair_round,
        &now,
    )? {
        return Ok(false);
    }
    transaction.commit()?;
    Ok(true)
}

fn consume_completed_handoff(
    app: &Application,
    attempt: &Attempt,
    snapshot_id: &str,
) -> Result<bool> {
    let Some(candidate) = attempt.candidate_hash.as_deref() else {
        return Ok(false);
    };
    let now = Utc::now().to_rfc3339();
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (eligible, result_id): (bool, Option<String>) = transaction.query_row(
        "SELECT eligible AND result_id IS NOT NULL,result_id FROM (
         SELECT a.phase='manager_handoff' AND a.status='running' AND a.candidate_hash=?2
           AND a.accepted_snapshot_id=?3 AND snapshot.kind='accepted'
           AND snapshot.complete=1 AND snapshot.manifest_hash=a.candidate_hash
           AND t.attention='none' AND t.archived_at IS NULL
           AND EXISTS(SELECT 1 FROM trip_conformance_receipts conformance
             WHERE conformance.attempt_id=a.id
               AND conformance.revision=a.manager_conformance_revision
               AND conformance.candidate_hash=a.candidate_hash)
           AND NOT EXISTS(SELECT 1 FROM implementation_lanes lane
             WHERE lane.attempt_id=a.id AND lane.required=1 AND lane.state!='yielded')
           AND NOT EXISTS(SELECT 1 FROM role_generations writer
             WHERE writer.attempt_id=a.id AND writer.role='implementer'
               AND writer.status IN ('launch_reserved','running','stopping'))
           AND EXISTS(SELECT 1 FROM role_settings current
             JOIN role_generations manager ON manager.id=current.effective_generation_id
             JOIN sessions session ON session.role_generation_id=manager.id
             WHERE current.task_id=t.id AND current.role='manager' AND manager.attempt_id=a.id
               AND manager.role='manager'
               AND session.id=(SELECT latest.id FROM sessions latest
                 WHERE latest.role_generation_id=manager.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
               AND ((manager.status='running' AND session.status='running' AND session.provider!='claude'
                       AND session.readiness_state='idle_candidate'
                       AND EXISTS(SELECT 1 FROM role_credentials credential
                         WHERE credential.role_generation_id=manager.id
                           AND credential.revoked_at IS NULL))
                 OR (manager.status='exited' AND session.status='exited'
                       AND COALESCE(json_extract(session.exit_json,'$.process_group_quiescent'),0)=1))) AS eligible,
           (SELECT result.id FROM role_results result
             JOIN role_generations manager ON manager.id=result.role_generation_id
             JOIN role_settings rs ON rs.effective_generation_id=manager.id AND rs.role='manager'
             JOIN review_requests review
               ON review.id=json_extract(result.metadata_json,'$.final_review_request_id')
             WHERE manager.attempt_id=a.id AND manager.role='manager'
               AND result.outcome='handoff_ready' AND result.consumed_at IS NULL
               AND json_extract(result.metadata_json,'$.candidate_hash')=a.candidate_hash
               AND review.attempt_id=a.id AND review.review_kind='final'
               AND review.candidate_hash=a.candidate_hash AND review.verdict='approved'
               AND review.delivery_state='finished'
             ORDER BY result.created_at DESC,result.rowid DESC LIMIT 1) AS result_id
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN snapshots snapshot ON snapshot.id=a.accepted_snapshot_id
         WHERE a.id=?1)",
        params![attempt.id, candidate, snapshot_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let Some(result_id) = result_id.filter(|_| eligible) else {
        transaction.execute(
            "UPDATE attempts SET accepted_snapshot_id=NULL,updated_at=?1
             WHERE id=?2 AND phase='manager_handoff' AND accepted_snapshot_id=?3",
            params![now, attempt.id, snapshot_id],
        )?;
        transaction.execute(
            "UPDATE freeze_intents SET state='abandoned',
               error='completed handoff authority changed after accepted snapshot capture',updated_at=?1
             WHERE attempt_id=?2 AND kind='accepted' AND result_snapshot_id=?3 AND state='complete'",
            params![now, attempt.id, snapshot_id],
        )?;
        transaction.commit()?;
        return Ok(false);
    };
    if transaction.execute(
        "UPDATE attempts SET phase='awaiting_human_review',updated_at=?1
         WHERE id=?2 AND phase='manager_handoff' AND candidate_hash=?3
           AND accepted_snapshot_id=?4",
        params![now, attempt.id, candidate, snapshot_id],
    )? != 1
    {
        return Ok(false);
    }
    if transaction.execute(
        "UPDATE tasks SET lifecycle='awaiting_review',attention='needs_human_review',
           version=version+1,updated_at=?1
         WHERE id=?2 AND attention='none' AND archived_at IS NULL",
        params![now, attempt.task_id],
    )? != 1
    {
        return Ok(false);
    }
    if transaction.execute(
        "UPDATE role_results SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL",
        params![now, result_id],
    )? != 1
    {
        return Ok(false);
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.phase.changed','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt.id,
            serde_json::json!({"phase":"awaiting_human_review","role_result_id":result_id}).to_string(),
            now
        ],
    )?;
    crate::scheduler::run_controls::settle_places(&transaction)?;
    transaction.commit()?;
    Ok(true)
}

fn quiesce_manager_for_obligation(
    app: &Application,
    attempt: &Attempt,
    obligation: &str,
) -> Result<Option<serde_json::Value>> {
    let receipt = {
        let connection = app.store.lock()?;
        crate::store::eligible_manager_service_stop(&connection, &attempt.id, &attempt.phase)?
    };
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if (receipt.idle_handoff || obligation == "target_review")
        && !app.manager_control_native_idle_ready(&receipt.session_id)?
    {
        return Ok(None);
    }
    let outcome = app.request_manager_service_stop(&attempt.id, &attempt.phase, &receipt)?;
    if outcome == crate::supervisor::InterruptOutcome::Stale {
        return Ok(None);
    }
    Ok(Some(serde_json::json!({
        "action":if outcome == crate::supervisor::InterruptOutcome::Requested {
            "manager_service_stop_requested"
        } else {
            "manager_service_stop_already_requested"
        },
        "attempt_id":attempt.id,
        "session_id":receipt.session_id,
        "role_generation_id":receipt.generation_id,
        "transcript_epoch":receipt.transcript_epoch,
        "stop_event_rowid":receipt.stop_rowid,
        "obligation":obligation,
        "state":"interrupt_requested",
        "signal_attempted":outcome == crate::supervisor::InterruptOutcome::Requested,
        "completion_inferred":false,
        "automatic_escalation":false
    })))
}

const MANAGER_RESUME_UNAVAILABLE: &str = "current manager native resume capability or quiescence is unavailable; explicit replacement is required";

fn dispatch_or_resume_manager(
    app: &Application,
    attempt: &str,
    prompt: &str,
) -> Result<(crate::domain::ValidationLaunchResult, bool)> {
    dispatch_or_resume_retained_role(app, attempt, prompt, RoleKind::Manager)
}
fn dispatch_or_resume_retained_role(
    app: &Application,
    attempt: &str,
    prompt: &str,
    role: RoleKind,
) -> Result<(crate::domain::ValidationLaunchResult, bool)> {
    let (resumable, current_role) = {
        let connection = app.store.lock()?;
        let resumable = connection.query_row(
            "SELECT s.id FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN attempts a ON a.id=rg.attempt_id JOIN role_settings rs ON rs.task_id=a.task_id
               AND rs.role=?2 AND rs.effective_generation_id=rg.id
             WHERE rg.attempt_id=?1 AND rg.role=?2 AND rg.status='exited'
               AND s.status='exited' AND s.native_session_id IS NOT NULL AND s.native_session_id!=''
               AND s.capability_identity_json IS NOT NULL
               AND (EXISTS(SELECT 1 FROM trip_attempt_profiles ap
                     WHERE ap.attempt_id=a.id AND ap.role=rg.role AND ap.settings_revision=rg.config_revision
                       AND ap.capability_key=s.capability_key AND ap.first_use_id=s.first_use_id)
                 OR EXISTS(SELECT 1 FROM capabilities current_capability
                 WHERE current_capability.provider=s.provider
                   AND current_capability.executable_version=s.executable_version
                   AND current_capability.role=rg.role
                   AND current_capability.mode=CASE WHEN json_type(s.launch_config_json,'$.security_policy.checkout_scope')='object'
                       THEN 'main_checkout' ELSE 'interactive_pty' END
                   AND current_capability.config_hash=s.capability_key
                   AND current_capability.status='supported'
                   AND current_capability.proof_json!='{}'))
               AND json_extract(s.exit_json,'$.process_group_quiescent')=1
               AND NOT EXISTS(SELECT 1 FROM restart_candidates rc WHERE rc.session_id=s.id
                 AND rc.state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
             ORDER BY rg.generation DESC,s.created_at DESC LIMIT 1",
            params![attempt, role.to_string()],
            |row| row.get::<_, String>(0),
        ).optional()?;
        let current_role = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM role_generations rg JOIN attempts a ON a.id=rg.attempt_id
             JOIN role_settings rs ON rs.task_id=a.task_id AND rs.role=?2
               AND rs.effective_generation_id=rg.id
             WHERE rg.attempt_id=?1 AND rg.role=?2)",
            params![attempt, role.to_string()],
            |row| row.get(0),
        )?;
        let resumable = match resumable {
            Some(session)
                if crate::store::session_capability_is_current_in(
                    &connection,
                    &session,
                    Some(&app.store.compatibility_bundles),
                )? =>
            {
                Some(session)
            }
            _ => None,
        };
        (resumable, current_role)
    };
    if let Some(session) = resumable {
        return Ok((app.resume_role_session(&session, "")?, true));
    }
    if current_role {
        if role == RoleKind::Manager {
            bail!(MANAGER_RESUME_UNAVAILABLE)
        }
        bail!("current {role} cannot resume its recorded native session; verify its exact identity and quiescence or choose an explicit replacement")
    }
    Ok((app.dispatch_attempt_role(attempt, role, prompt)?, false))
}
fn has_result_on(
    connection: &Connection,
    attempt: &str,
    role: &str,
    outcome: &str,
) -> Result<bool> {
    if role == "implementer" && outcome == "candidate_ready" {
        return Ok(
            crate::store::eligible_implementer_candidate(connection, attempt, false)?.is_some(),
        );
    }
    if role == "manager" && outcome == "plan_ready" {
        return Ok(crate::store::eligible_manager_plan(connection, attempt, true)?.is_some());
    }
    Ok(connection.query_row("SELECT EXISTS(SELECT 1 FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id JOIN attempts a ON a.id=rg.attempt_id JOIN role_settings rs ON rs.effective_generation_id=rg.id AND rs.role=rg.role WHERE rg.attempt_id=?1 AND rg.role=?2 AND rr.outcome=?3 AND rr.consumed_at IS NULL AND rr.created_at>=a.updated_at)",params![attempt,role,outcome],|row|row.get(0))?)
}
fn running_result_session_on(
    connection: &Connection,
    attempt: &str,
    role: &str,
) -> Result<Option<String>> {
    Ok(connection.query_row("SELECT s.id FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id JOIN sessions s ON s.id=rr.session_id JOIN attempts a ON a.id=rg.attempt_id JOIN role_settings rs ON rs.effective_generation_id=rg.id AND rs.role=rg.role WHERE rg.attempt_id=?1 AND rg.role=?2 AND s.status='running' AND rr.consumed_at IS NULL AND rr.created_at>=a.updated_at ORDER BY rr.created_at DESC LIMIT 1",params![attempt,role],|row|row.get(0)).optional()?)
}
fn exact_handoff_ready_on(connection: &Connection, attempt: &Attempt) -> Result<bool> {
    let Some(candidate) = attempt.candidate_hash.as_deref() else {
        return Ok(false);
    };
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id
           JOIN role_settings rs ON rs.effective_generation_id=rg.id AND rs.role='manager'
           JOIN review_requests r ON r.id=json_extract(rr.metadata_json,'$.final_review_request_id')
           WHERE rg.attempt_id=?1 AND rg.role='manager' AND rr.outcome='handoff_ready' AND rr.consumed_at IS NULL
             AND json_extract(rr.metadata_json,'$.candidate_hash')=?2 AND r.attempt_id=?1 AND r.review_kind='final'
             AND r.candidate_hash=?2 AND r.verdict='approved' AND r.delivery_state='finished')
         AND EXISTS(SELECT 1 FROM attempts a JOIN trip_conformance_receipts c
           ON c.attempt_id=a.id AND c.revision=a.manager_conformance_revision AND c.candidate_hash=a.candidate_hash
           WHERE a.id=?1 AND a.candidate_hash=?2)
         AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=?1 AND required=1 AND state!='yielded')
         AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1 AND role='implementer'
           AND status IN ('launch_reserved','running','stopping'))",
        params![attempt.id,candidate],|row|row.get(0)
    )?)
}
fn latest_rework_feedback(app: &Application, attempt: &str) -> Result<Option<String>> {
    let connection = app.store.lock()?;
    Ok(connection
        .query_row(
            "SELECT feedback FROM rework_intents WHERE new_attempt_id=?1",
            params![attempt],
            |row| row.get(0),
        )
        .optional()?)
}

fn current_plan_revision_notice(
    connection: &Connection,
    attempt: &Attempt,
) -> Result<Option<String>> {
    if let Some(request) = crate::trip::pending_plan_revision(connection, &attempt.id)? {
        return Ok(Some(
            crate::trip::plan_revision_notice(&request).to_string(),
        ));
    }
    // Only the latest plan review can request another revision.
    Ok(connection
        .query_row(
            "SELECT id,candidate_hash,verdict,feedback FROM review_requests
             WHERE id=?1 AND delivery_state='finished' AND verdict IN ('request_changes','needs_rework')",
            params![gate::latest_relevant(connection, &attempt.id, Some("plan"))?],
            |row| {
                Ok(crate::store::plan_rejection_notice(
                    &row.get::<_, String>(0)?,
                    &row.get::<_, String>(1)?,
                    &row.get::<_, String>(2)?,
                    &row.get::<_, String>(3)?,
                )
                .to_string())
            },
        )
        .optional()?)
}

// A wake-up is only a hint. A delayed notice must still describe the current
// obligation when the idle bridge claims it, even after a retained resume.
pub(crate) fn current_manager_notice(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<String>> {
    let Some(attempt) = active_attempts_from_connection(connection)?
        .into_iter()
        .find(|a| a.id == attempt_id && a.status == "running" && a.attention == "none")
    else {
        return Ok(None);
    };
    let body = match evaluate_attempt_owner(connection, &attempt, DecisionRead::Full)?.advance {
        AttemptAdvance::Planning(PlanningSelection::WaitForManagerPlan) => {
            if let Some(revision) = current_plan_revision_notice(connection, &attempt)? {
                let pending: bool = connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM guidance_messages g
                     JOIN role_generations rg ON rg.id=g.role_generation_id AND rg.status='running'
                     WHERE g.attempt_id=?1 AND g.body=?2 AND g.state='queued'
                       AND g.reason IN ('engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold'))",
                    params![attempt.id, revision],
                    |row| row.get(0),
                )?;
                if pending {
                    return Ok(Some(revision));
                }
            }
            quiescent_planning_explorer_decision_on(connection, &attempt)?
                .map(|id| planning_explorer_evidence_notice(&attempt, &id))
        }
        AttemptAdvance::Implementation(ImplementationSelection::WaitForIntegrationRequest {
            ..
        }) => Some(INTEGRATION_READY_NOTICE.into()),
        AttemptAdvance::Implementation(ImplementationSelection::RepairHandoffBlocked {
            notice,
            ..
        }) => Some(notice),
        AttemptAdvance::Implementation(ImplementationSelection::WaitForManagerTransition)
            if attempt.candidate_hash.is_some()
                && current_manager_transition(connection, &attempt, "code_review", false)?
                    .is_none() =>
        {
            Some(CANDIDATE_FROZEN_NOTICE.into())
        }
        AttemptAdvance::Checks(ChecksSelection::ConformanceMissing) => {
            Some(CONFORMANCE_NOTICE.into())
        }
        AttemptAdvance::Checks(ChecksSelection::WaitForFinalExplorerDecision) => {
            Some(FINAL_EXPLORER_NOTICE.into())
        }
        AttemptAdvance::Handoff(HandoffSelection::WaitForManagerHandoff) => {
            Some(final_handoff_notice(connection, &attempt)?)
        }
        _ => None,
    };
    body.map(|text| manager_notice_text(connection, attempt_id, &text, true))
        .transpose()
}

// A repair can keep the same Manager generation. Give each new candidate
// and review round a distinct obligation, including before lane integration.
// Read the current candidate here because freeze can update it in this tick.
fn manager_notice_text(
    connection: &Connection,
    attempt_id: &str,
    body: &str,
    interactive: bool,
) -> Result<String> {
    if !interactive
        || !matches!(
            body,
            CANDIDATE_FROZEN_NOTICE
                | INTEGRATION_READY_NOTICE
                | CONFORMANCE_NOTICE
                | FINAL_EXPLORER_NOTICE
        )
    {
        return Ok(body.to_owned());
    }
    let (candidate, repair): (Option<String>, Option<String>) = connection.query_row(
        "SELECT a.candidate_hash,(SELECT r.id FROM review_requests r
           WHERE r.attempt_id=a.id AND r.review_kind IN ('code','final')
             AND r.delivery_state='finished' AND r.verdict IN ('request_changes','needs_rework')
           ORDER BY r.rowid DESC LIMIT 1)
         FROM attempts a WHERE a.id=?1",
        [attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut text = body.to_owned();
    if let Some(hash) = candidate {
        text.push_str(&format!(" Current candidate {hash}."));
    }
    if let Some(id) = repair {
        text.push_str(&format!(" Repair after review {id}."));
    }
    Ok(text)
}

fn manager_notice_target(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<(String, bool)>> {
    let current: Option<(String, Option<String>)> = connection.query_row(
        "SELECT rg.id,(SELECT s.id FROM sessions s WHERE s.role_generation_id=rg.id AND s.status='running'
                         ORDER BY s.created_at DESC,s.rowid DESC LIMIT 1)
         FROM role_generations rg JOIN attempts a ON a.id=rg.attempt_id
         JOIN role_settings rs ON rs.task_id=a.task_id AND rs.role='manager' AND rs.effective_generation_id=rg.id
         WHERE rg.attempt_id=?1 AND rg.role='manager' AND rg.status='running' ORDER BY rg.generation DESC LIMIT 1",
        [attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let Some((generation, session)) = current else {
        return Ok(None);
    };
    let interactive = match session {
        Some(id) => crate::store::interactive_codex_manager(connection, &id)?,
        None => false,
    };
    Ok(Some((generation, interactive)))
}

fn manager_notice_pending_on(
    connection: &Connection,
    attempt: &Attempt,
    body: &str,
    one_shot: bool,
) -> Result<bool> {
    let Some((generation, interactive)) = manager_notice_target(connection, &attempt.id)? else {
        return Ok(false);
    };
    let body = manager_notice_text(connection, &attempt.id, body, interactive)?;
    Ok(connection.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM guidance_messages guidance
               WHERE guidance.attempt_id=?1 AND guidance.role_generation_id=?4
                 AND guidance.body=?2
                 AND COALESCE(guidance.reason,'') NOT IN ('awaiting_supported_idle_boundary','human_guidance_edited','human_guidance_cancelled')
                 AND (?3 OR guidance.state IN
                   ('queued','delivery_reserved','written_awaiting_submit','submitted')))",
        params![attempt.id, body, one_shot, generation],
        |row| row.get(0),
    )?)
}

fn queue_manager_notice(
    app: &Application,
    attempt: &Attempt,
    body: &str,
    one_shot: bool,
) -> Result<bool> {
    let connection = app.store.lock()?;
    queue_manager_notice_on(&connection, attempt, body, one_shot)
}

fn queue_manager_notice_on(
    connection: &Connection,
    attempt: &Attempt,
    body: &str,
    one_shot: bool,
) -> Result<bool> {
    // The proposal is submitted during the native turn. Re-prompting here can
    // consume its next idle boundary before the coordinator applies it.
    if body == CANDIDATE_FROZEN_NOTICE
        && current_manager_transition(connection, attempt, "code_review", false)?.is_some()
    {
        return Ok(false);
    }
    if let Some((generation, interactive)) = manager_notice_target(connection, &attempt.id)? {
        // Acknowledging a notice without finishing the requested action must
        // not start another paid turn on this interactive Manager invocation.
        let body = manager_notice_text(connection, &attempt.id, body, interactive)?;
        let changed = connection.execute(
            "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
             SELECT ?1,?2,?3,?4,'queued','engine_manager_notice',?6
             WHERE NOT EXISTS(
               SELECT 1 FROM guidance_messages g
               WHERE g.attempt_id=?2 AND g.role_generation_id=?3 AND g.body=?4
                 AND COALESCE(g.reason,'') NOT IN ('awaiting_supported_idle_boundary','human_guidance_edited','human_guidance_cancelled')
                 AND (?5 OR g.state IN ('queued','delivery_reserved','written_awaiting_submit','submitted')
                   OR (g.state IN ('acknowledged','delivery_unknown') AND EXISTS(
                     SELECT 1 FROM sessions s WHERE s.id=g.delivery_session_id
                       AND s.role_generation_id=g.role_generation_id
                       AND s.transcript_epoch=g.delivery_transcript_epoch
                       AND s.status='running' AND (?7 OR s.readiness_state='busy')))))",
            params![
                uuid::Uuid::new_v4().to_string(),
                attempt.id,
                generation,
                body,
                one_shot,
                Utc::now().to_rfc3339(),
                interactive
            ],
        )?;
        return Ok(changed == 1);
    }
    Ok(false)
}
/// Plain explanation of an attempt readiness failure; the exact error stays in
/// the decision evidence.
fn plain_readiness_problem(detail: &str) -> String {
    const POLICY_DRIFT: &str = "worktree policy file changed after verified materialization: ";
    match detail.split(POLICY_DRIFT).nth(1) {
        Some(path) => {
            let path = path.split_whitespace().next().unwrap_or(path);
            format!("{path} in this task's workspace changed after the workspace was prepared. AgentPane paused because this file also supplies instructions for the agents. If the approved plan includes this documentation change, preserve it and reauthorize its exact reviewed content at a stopped boundary using the guidance recovery procedure in Operations. Otherwise restore the reviewed copy in the task workspace. An approved documentation edit must not be discarded just to continue.")
        }
        None => detail.to_owned(),
    }
}

/// Why the coordinator held an attempt for the user. The code is stable for
/// tests and routing; the message is the plain explanation shown in the task.
struct AttentionHold<'a> {
    code: &'a str,
    message: String,
}

fn set_attention(
    app: &Application,
    task: &str,
    attempt: &str,
    attention: &str,
    hold: AttentionHold<'_>,
) -> Result<()> {
    let mut connection = app.store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now().to_rfc3339();
    transaction.execute(
        "UPDATE tasks SET attention=?1,version=version+1,updated_at=?2 WHERE id=?3",
        params![attention, now, task],
    )?;
    transaction.execute(
        "UPDATE attempts SET status='needs_input',updated_at=?1 WHERE id=?2",
        params![now, attempt],
    )?;
    record_attention_hold(&transaction, attempt, attention, &hold, &now)?;
    transaction.commit()?;
    Ok(())
}

/// The check's configured command, quoted for a user-facing explanation.
fn check_display_name(app: &Application, check_id: &str) -> Result<String> {
    let connection = app.store.lock()?;
    check_name_on(&connection, check_id)
}

fn check_name_on(connection: &Connection, check_id: &str) -> Result<String> {
    let named: Option<String> = connection
        .query_row(
            "SELECT COALESCE(NULLIF(original_text,''),check_key) FROM trip_verification_checks WHERE id=?1",
            params![check_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(named.map_or_else(
        || "selected for this task".to_owned(),
        |name| format!("“{name}”"),
    ))
}

fn record_attention_hold(
    transaction: &rusqlite::Transaction<'_>,
    attempt: &str,
    attention: &str,
    hold: &AttentionHold<'_>,
    now: &str,
) -> Result<()> {
    record_attention_hold_with_source(transaction, attempt, attention, hold, None, now)
}

/// `source` names the role result and generation behind a role-reported hold,
/// which is what lets a newer report from that same agent supersede it.
fn record_attention_hold_with_source(
    transaction: &rusqlite::Transaction<'_>,
    attempt: &str,
    attention: &str,
    hold: &AttentionHold<'_>,
    source: Option<(&str, &str)>,
    now: &str,
) -> Result<()> {
    let mut detail =
        serde_json::json!({"attention":attention,"reason":hold.code,"message":hold.message});
    if let Some((result_id, generation_id)) = source {
        detail["result_id"] = serde_json::json!(result_id);
        detail["role_generation_id"] = serde_json::json!(generation_id);
    }
    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','attempt.attention.changed','attempt',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),attempt,detail.to_string(),now])?;
    Ok(())
}

/// Records that the attempt's hold ended, so an older recorded reason can never
/// be shown for a later, unrelated wait.
pub(crate) fn record_hold_release(
    transaction: &rusqlite::Transaction<'_>,
    attempt: &str,
    reason: &str,
    control_id: Option<&str>,
    now: &str,
) -> Result<()> {
    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','attempt.attention.changed','attempt',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),attempt,serde_json::json!({"attention":"none","reason":reason,"control_id":control_id}).to_string(),now])?;
    Ok(())
}

pub(crate) struct RecordedHold {
    pub(crate) event_id: String,
    pub(crate) reason: String,
    message: String,
    /// The role result and generation a role-reported hold names.
    source: Option<(String, String)>,
}

/// The hold recorded with this attempt's current attention, if any. Only the
/// newest hold counts, and only while it still names the current attention
/// and no later attempt change has superseded it; otherwise the generic
/// explanation stands rather than a stale reason.
pub(crate) fn current_attention_hold(
    connection: &Connection,
    attempt_id: &str,
    attention: &str,
) -> Result<Option<RecordedHold>> {
    type LatestHold = (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let latest: Option<LatestHold> = connection
        .query_row(
            "SELECT e.id,json_extract(e.detail_json,'$.attention'),json_extract(e.detail_json,'$.reason'),
                    json_extract(e.detail_json,'$.message'),json_extract(e.detail_json,'$.result_id'),
                    json_extract(e.detail_json,'$.role_generation_id')
             FROM audit_events e JOIN attempts a ON a.id=e.entity_id
             WHERE e.event_code='attempt.attention.changed' AND e.entity_kind='attempt'
               AND e.entity_id=?1 AND e.created_at>=a.updated_at
               AND e.rowid=(SELECT max(last.rowid) FROM audit_events last
                   WHERE last.entity_id=e.entity_id AND last.entity_kind='attempt'
                     AND last.event_code='attempt.attention.changed')",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .optional()?;
    Ok(latest.and_then(
        |(event_id, recorded, reason, message, result_id, generation_id)| {
            if recorded.as_deref() != Some(attention) {
                return None;
            }
            Some(RecordedHold {
                event_id,
                reason: reason?,
                message: message?,
                source: result_id.zip(generation_id),
            })
        },
    ))
}

/// The agent report behind the current input hold of an attempt, as recorded
/// when the hold was raised.
pub(crate) struct CurrentInputHold {
    pub(crate) kind: CurrentInputKind,
    pub(crate) role: Option<String>,
    pub(crate) result_id: Option<String>,
    pub(crate) role_generation_id: Option<String>,
    /// `Ok` only while the named report is still this hold's exact source.
    pub(crate) source: std::result::Result<(), CurrentInputUnavailableReason>,
}

/// The report-raised input hold of this attempt, if it is held for input now.
/// TRIP holds come from the newest current attention hold and Single agent
/// holds from the newest current run hold, under the same rule: the hold must
/// postdate the attempt's last change. A hold with any other cause has no
/// report source, and no other report is ever chosen in its place.
pub(crate) fn current_input_hold(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<CurrentInputHold>> {
    let held: Option<(bool, bool)> = connection
        .query_row(
            "SELECT t.attention='needs_input' AND a.status='needs_input',
                    EXISTS(SELECT 1 FROM workflow_run_bindings b
                           WHERE b.attempt_id=a.id AND b.family='single_agent')
             FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((true, single_agent)) = held else {
        return Ok(None);
    };
    let recorded = if single_agent {
        current_single_agent_report_hold(connection, attempt_id)?
    } else {
        current_attention_hold(connection, attempt_id, "needs_input")?.and_then(|hold| {
            let kind = match hold.reason.as_str() {
                "role_needs_input" => CurrentInputKind::Question,
                "role_blocked" => CurrentInputKind::Blocked,
                _ => return None,
            };
            Some((kind, hold.source))
        })
    };
    let Some((kind, source)) = recorded else {
        return Ok(None);
    };
    let Some((result_id, generation_id)) = source else {
        return Ok(Some(CurrentInputHold {
            kind,
            role: None,
            result_id: None,
            role_generation_id: None,
            source: Err(CurrentInputUnavailableReason::NotRecorded),
        }));
    };
    let role: Option<String> = connection
        .query_row(
            "SELECT role FROM role_generations WHERE id=?1 AND attempt_id=?2",
            params![generation_id, attempt_id],
            |row| row.get(0),
        )
        .optional()?;
    let source = verify_input_source(connection, attempt_id, kind, &result_id, &generation_id)?;
    Ok(Some(CurrentInputHold {
        kind,
        role,
        result_id: Some(result_id),
        role_generation_id: Some(generation_id),
        source,
    }))
}

/// A Single agent run hold that a writer report raised. Holds recorded before
/// run holds named their report, and holds with another cause, have no source.
fn current_single_agent_report_hold(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<(CurrentInputKind, Option<(String, String)>)>> {
    let latest = crate::workflow::current_single_agent_hold(connection, attempt_id)?;
    let reported_kind = |outcome: &str| match outcome {
        "needs_input" => Some(CurrentInputKind::Question),
        "blocked" => Some(CurrentInputKind::Blocked),
        _ => None,
    };
    Ok(latest.and_then(|hold| {
        if let Some(outcome) = hold.outcome {
            return Some((
                reported_kind(&outcome)?,
                hold.result_id.zip(hold.role_generation_id),
            ));
        }
        // Baseline report holds had a reason but no source.
        let reported = hold
            .reason
            .as_deref()?
            .strip_prefix("The agent reported ")?;
        let (outcome, _) = reported.split_once(": ")?;
        Some((reported_kind(outcome)?, None))
    }))
}

fn verify_input_source(
    connection: &Connection,
    attempt_id: &str,
    kind: CurrentInputKind,
    result_id: &str,
    generation_id: &str,
) -> Result<std::result::Result<(), CurrentInputUnavailableReason>> {
    type SourceRow = (String, String, String, String, i64, bool, bool);
    let report: Option<SourceRow> = connection
        .query_row(
            "SELECT rr.role_generation_id,rg.attempt_id,rg.role,rr.outcome,rr.rowid,
                    EXISTS(SELECT 1 FROM role_result_supersessions superseded
                           WHERE superseded.role_result_id=rr.id),
                    rg.status IN ('replaced','revoked')
                      OR EXISTS(SELECT 1 FROM role_generations newer
                                WHERE newer.attempt_id=rg.attempt_id AND newer.role=rg.role
                                  AND newer.lane_id=rg.lane_id AND newer.generation>rg.generation)
             FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id
             WHERE rr.id=?1",
            params![result_id],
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
        )
        .optional()?;
    let Some((reported_by, reported_in, role, outcome, rowid, superseded, replaced)) = report
    else {
        return Ok(Err(CurrentInputUnavailableReason::Missing));
    };
    let expected_outcome = match kind {
        CurrentInputKind::Question => "needs_input",
        CurrentInputKind::Blocked => "blocked",
    };
    if reported_by != generation_id || reported_in != attempt_id || outcome != expected_outcome {
        return Ok(Err(CurrentInputUnavailableReason::Mismatched));
    }
    // The same answer check that releases a hold: a newer report from this
    // generation that its phase would consume. Another hold condition may keep
    // the task waiting, but the question itself has been answered.
    let answered = eligible_progress_result(connection, attempt_id, generation_id, &role)?
        .is_some_and(|(_, progress_rowid)| progress_rowid > rowid);
    Ok(if superseded || answered {
        Err(CurrentInputUnavailableReason::Superseded)
    } else if replaced {
        Err(CurrentInputUnavailableReason::GenerationReplaced)
    } else {
        Ok(())
    })
}

fn finish_control(
    app: &Application,
    id: &str,
    task: &str,
    attempt: &str,
    attention: &str,
    status: &str,
    step_budget: Option<i64>,
    cancel_ownership: Option<&ReworkCancelOwnership>,
) -> Result<()> {
    let mut connection = app.store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now().to_rfc3339();
    finish_control_in_transaction(
        &tx,
        id,
        task,
        attempt,
        attention,
        status,
        step_budget,
        cancel_ownership,
        &now,
    )?;
    tx.commit()?;
    Ok(())
}

enum ContinueRefusal {
    Ownership(serde_json::Value),
    Stale(&'static str),
}

fn disposition_continue_ownership_in(
    tx: &Transaction<'_>,
    id: &str,
    task: &str,
    attempt: &str,
    reason: &str,
    coordinator_failure: Option<&str>,
) -> Result<serde_json::Value> {
    let workspace_id = unresolved_workspace_for_claim(tx, attempt)?;
    let recovery_required = workspace_id.is_some();
    let now = Utc::now().to_rfc3339();
    let changed = tx.execute(
        "UPDATE controls SET state=?1,
                payload_json=CASE WHEN ?8 IS NULL
                  THEN json_set(payload_json,'$.failure',?2,'$.next_action',?3)
                  ELSE json_set(payload_json,'$.failure',?2,'$.next_action',?3,'$.recovery_id',?8)
                END,updated_at=?4
         WHERE id=?5 AND attempt_id=?6 AND kind='continue' AND state IN ('requested','draining')
           AND EXISTS(SELECT 1 FROM attempts WHERE id=?6 AND task_id=?7)",
        params![
            if recovery_required { "recovery_required" } else { "rejected" },
            reason,
            if recovery_required {
                "Use the exact workspace reservation recovery action; generic control recovery cannot dispose repository ownership."
            } else if coordinator_failure.is_some() {
                "Open the failed step's recovery item and choose Retry step or Cancel task; Continue cannot release it."
            } else {
                "Submit a corrected, newly authorized control."
            },
            now, id, attempt, task, coordinator_failure,
        ],
    )?;
    if changed != 1 {
        bail!("selected Continue control changed before ownership disposition")
    }
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','control.dispositioned_after_failure','control',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), id,
            serde_json::json!({
                "attempt_id":attempt,
                "reason":reason,
                "recovery_required":recovery_required,
                "workspace_id":workspace_id,
            }).to_string(), now,
        ],
    )?;
    if let Some(workspace_id) = &workspace_id {
        crate::scheduler::record_workspace_reservation_recovery_in(
            tx,
            attempt,
            Some(task),
            workspace_id,
            "selected control encountered uncertain repository ownership",
            serde_json::json!({
                "stage":"control_disposition",
                "control_id":id,
                "reason":reason,
            }),
        )?;
    }
    restore_paused_attention_after_refusal(tx, task, attempt, &now)?;
    let mut outcome = serde_json::json!({
        "action":if recovery_required {"control_workspace_recovery_required"} else {"control_rejected"},
        "control_id":id,"attempt_id":attempt,"reason":reason,
    });
    if let Some(recovery_id) = coordinator_failure {
        outcome["recovery_id"] = serde_json::json!(recovery_id);
        outcome["public_resolution"] = serde_json::json!("resolve_recovery");
    }
    Ok(outcome)
}

fn restore_paused_attention_after_refusal(
    tx: &Transaction<'_>,
    task: &str,
    attempt: &str,
    now: &str,
) -> Result<()> {
    // Submitting the refused request cleared the attention of an attempt that is still held.
    tx.execute(
        "UPDATE tasks SET attention='paused',version=version+1,updated_at=?1
         WHERE id=?2 AND attention='none'
           AND EXISTS(SELECT 1 FROM attempts WHERE id=?3 AND task_id=?2 AND status='held'
             AND id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=?2
                     ORDER BY latest.created_at DESC LIMIT 1))",
        params![now, task, attempt],
    )?;
    Ok(())
}

#[test]
fn continue_ownership_disposes_only_captured_control_and_workspace() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(
        "CREATE TABLE projects(id TEXT PRIMARY KEY, repository_path TEXT);
         CREATE TABLE tasks(id TEXT PRIMARY KEY, project_id TEXT, attention TEXT, version INTEGER, updated_at TEXT);
         CREATE TABLE task_ends(task_id TEXT PRIMARY KEY);
         CREATE TABLE attempts(id TEXT PRIMARY KEY, task_id TEXT, status TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE controls(id TEXT PRIMARY KEY, attempt_id TEXT, kind TEXT, state TEXT, expected_version INTEGER, payload_json TEXT, updated_at TEXT);
         CREATE TABLE claims(id TEXT PRIMARY KEY, attempt_id TEXT, state TEXT, updated_at TEXT);
         CREATE TABLE workspaces(id TEXT PRIMARY KEY, attempt_id TEXT, repository_identity TEXT, path TEXT, base_revision TEXT, state TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE recovery_records(id TEXT PRIMARY KEY, attempt_id TEXT, state TEXT, detail_json TEXT, created_at TEXT, updated_at TEXT);
         CREATE TABLE audit_events(id TEXT, operation_id TEXT, actor_kind TEXT, event_code TEXT, entity_kind TEXT, entity_id TEXT, detail_json TEXT, created_at TEXT);
         INSERT INTO projects VALUES('project','/fixture/repository');
         INSERT INTO tasks VALUES('selected-task','project','none',4,'before');
         INSERT INTO tasks VALUES('other-task','project','paused',8,'before');
         INSERT INTO attempts VALUES('selected-attempt','selected-task','held','before','before');
         INSERT INTO attempts VALUES('other-attempt','other-task','held','before','before');
         INSERT INTO controls VALUES('other-control','other-attempt','continue','requested',7,'{}','before');
         INSERT INTO controls VALUES('selected-control','selected-attempt','continue','requested',3,'{}','before');
         INSERT INTO claims VALUES('selected-claim','selected-attempt','unknown','before');
         INSERT INTO claims VALUES('other-claim','other-attempt','unknown','before');
         INSERT INTO workspaces VALUES('selected-workspace','selected-attempt','selected-repo','/fixture/selected','base','reserved','before','before');
         INSERT INTO workspaces VALUES('other-workspace','other-attempt','other-repo','/fixture/other','base','reserved','before','before');",
    ).unwrap();
    const OTHER_TUPLE: &str = "SELECT json_array(
        c.id,c.attempt_id,c.kind,c.state,c.expected_version,c.payload_json,c.updated_at,
        a.id,a.task_id,a.status,a.updated_at,
        t.id,t.project_id,t.attention,t.version,t.updated_at,
        cl.id,cl.attempt_id,cl.state,cl.updated_at,
        w.id,w.attempt_id,w.repository_identity,w.path,w.base_revision,w.state,w.created_at,w.updated_at)
        FROM controls c JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
        JOIN claims cl ON cl.attempt_id=a.id JOIN workspaces w ON w.attempt_id=a.id
        WHERE c.id='other-control'";
    let other_before: String = connection
        .query_row(OTHER_TUPLE, [], |row| row.get(0))
        .unwrap();
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let outcome = disposition_continue_ownership_in(
        &tx,
        "selected-control",
        "selected-task",
        "selected-attempt",
        "ownership uncertain",
        None,
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(outcome["action"], "control_workspace_recovery_required");
    assert_eq!(outcome["control_id"], "selected-control");
    assert_eq!(outcome["attempt_id"], "selected-attempt");
    let selected: (String, String, String, String, String) = connection
        .query_row(
            "SELECT c.state,a.status,t.attention,cl.state,w.state
         FROM controls c JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN claims cl ON cl.attempt_id=a.id JOIN workspaces w ON w.attempt_id=a.id
         WHERE c.id='selected-control'",
            [],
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
        .unwrap();
    assert_eq!(
        selected,
        (
            "recovery_required".into(),
            "needs_recovery".into(),
            "needs_recovery".into(),
            "unknown".into(),
            "recovery_required".into()
        )
    );
    let other_after: String = connection
        .query_row(OTHER_TUPLE, [], |row| row.get(0))
        .unwrap();
    assert_eq!(other_after, other_before);
    let other_recovery: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM recovery_records WHERE attempt_id='other-attempt'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(other_recovery, 0);
    let selected_recovery: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM recovery_records WHERE attempt_id='selected-attempt'
         AND json_extract(detail_json,'$.workspace_id')='selected-workspace'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(selected_recovery, 1);
}

#[cfg(test)]
pub(crate) fn running_attempt_store(
    name: &str,
) -> (std::path::PathBuf, std::path::PathBuf, crate::store::Store) {
    let root = std::env::temp_dir().join(format!("agentpane-{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let database = root.join("state.sqlite3");
    let store = crate::store::Store::open(&database).unwrap();
    store
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
               VALUES('t','p','Task','Task','[]','in_progress','none','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','t','context','planning','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )
        .unwrap();
    (root, database, store)
}

#[test]
fn coordinator_deduplicates_the_last_inserted_explanation() -> Result<()> {
    let (root, _, store) = running_attempt_store("explanation-order");
    let db = store.lock()?;
    let attempt = active_attempts_from_connection(&db)?.remove(0);
    let mut decision = held_check_decision(&attempt, Vec::new()).explanation;
    audit_coordinator_decision(&db, &decision, "2099")?;
    decision.primary_blocker.as_mut().unwrap().evidence["cause_hash"] = "updated".into();
    audit_coordinator_decision(&db, &decision, "2000")?;
    audit_coordinator_decision(&db, &decision, "2000")?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM audit_events WHERE entity_kind='task' AND entity_id='t'
           AND event_code='decision.explanation.changed'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        2
    );
    drop(db);
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn single_agent_report_hold_never_falls_back_to_a_future_dated_question() -> Result<()> {
    let (root, _, store) = running_attempt_store("report-hold-order");
    let db = store.lock()?;
    db.execute_batch(
        "UPDATE attempts SET status='needs_input',updated_at='2026';
         UPDATE tasks SET attention='needs_input';
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('old','old','service','single_agent.attempt.held','attempt','a',
            json_object('outcome','needs_input','result_id','old','role_generation_id','g1'),'2099'),
               ('new','new','service','single_agent.attempt.held','attempt','a',
            json_object('outcome','blocked','result_id','new','role_generation_id','g2'),'2026');",
    )?;
    assert_eq!(
        current_single_agent_report_hold(&db, "a")?,
        Some((CurrentInputKind::Blocked, Some(("new".into(), "g2".into()))))
    );
    db.execute("UPDATE attempts SET updated_at='2027'", [])?;
    assert!(current_single_agent_report_hold(&db, "a")?.is_none());
    drop(db);
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn single_agent_check_wait_rechecks_the_decision_before_publication() -> Result<()> {
    let root = std::env::temp_dir().join(format!("check-wait-{}", uuid::Uuid::new_v4()));
    let paths = crate::config::InstancePaths::resolve(Some(root.clone()))?;
    paths.create()?;
    let store = crate::store::Store::open(&paths.database)?;
    crate::store::interruption_tests::seed_single_agent_turn(&store);
    store.lock()?.execute_batch(
        "UPDATE attempts SET phase='awaiting_checks',candidate_hash='candidate';
         UPDATE sessions SET status='exited';
         UPDATE role_generations SET status='exited';
         INSERT INTO workflow_definitions(id,family,version,content_hash,definition_text,evaluator_id,
            evaluator_revision,result_schema_revision,check_requirement,provenance,created_at)
           VALUES('definition','single_agent','test','hash','{}','single_agent',1,1,'selected','fixture','now');
         UPDATE workflow_run_bindings SET definition_id='definition',definition_hash='hash',
            definition_state='available',execution_config_revision_id='config',execution_config_hash='config-hash';
         INSERT INTO execution_verification_checks(id,execution_config_revision_id,check_key,command_kind,
            shell_command,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
           VALUES('check','config','marker','exact_shell','grep DONE result.txt','.',30,'[]','[]','{}','Check marker');
         INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
           VALUES('a',1,'check','human','now'),('a',2,'check','human','now');
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
           VALUES('w','a','single-agent-stop','/fixture','base','base','{}','ready','now','now');
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,workspace_id)
           VALUES('snapshot','a','candidate','base','candidate','{}',1,'now','w');
         INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
           VALUES('result','writer','s','g','result_ready','Ready','[]','{}','now');
         INSERT INTO workflow_result_bindings(id,attempt_id,role_result_id,role_generation_id,session_id,transcript_epoch,
            snapshot_id,candidate_hash,criteria_hash,evidence_hash,profile_binding_hash,selected_check_revision,state,created_at,updated_at)
           VALUES('binding','a','result','g','s','first-turn','snapshot','candidate','criteria','evidence','profile',1,'awaiting_checks','now','now');",
    )?;
    let app = Application::new(paths, store.clone(), std::env::current_exe()?)?;
    let select = || -> Result<CheckWait> {
        let db = store.lock()?;
        let SingleAgentStep::CheckWait(wait) =
            single_agent_step(&db, &store.compatibility_bundles, "a")?
        else {
            bail!("expected a pending check decision");
        };
        Ok(wait)
    };
    let decide_check = |operation: &str, check: &str, decision: &str| -> Result<_> {
        let command = {
            let db = store.lock()?;
            let identity = crate::checks::single_agent_check_identity(&db, "a", check)?.unwrap();
            let run = crate::checks::single_agent_check_run(&db, "a", check, &identity)?;
            let scope = crate::checks::single_agent_decision_scope(
                &db,
                "a",
                check,
                &identity,
                run.as_ref(),
            )?;
            serde_json::from_value(serde_json::json!({
                "kind":"authorize_check","operation_id":operation,"task_id":"t","attempt_id":"a",
                "check_id":check,"exact_command_hash":identity.command_hash,"scope_hash":scope,
                "decision":decision,"lifetime":"once"
            }))?
        };
        crate::workflow::execute_workflow_command(&store, &command)
    };
    let decide = |operation: &str, decision: &str| decide_check(operation, "check", decision);
    let publish = |wait: &CheckWait| {
        hold_single_agent_attempt(&app, "a", &wait.reason(), SingleAgentHold::CheckWait(wait))
    };
    let observed = || -> Result<String> {
        Ok(store.lock()?.query_row(
            "SELECT json_array(t.version,t.attention,t.updated_at,a.status,a.updated_at,r.state_reason,r.updated_at,
                (SELECT count(*) FROM audit_events),(SELECT revision FROM state_revision))
             FROM tasks t JOIN attempts a ON a.task_id=t.id JOIN workflow_result_bindings r ON r.attempt_id=a.id
             WHERE t.id='t'", [], |row| row.get(0),
        )?)
    };
    let stale = |wait: &CheckWait| -> Result<()> {
        let before = observed()?;
        assert!(publish(wait)?.is_none());
        assert_eq!(observed()?, before);
        assert!(crate::workflow::current_single_agent_hold(&*store.lock()?, "a")?.is_none());
        Ok(())
    };
    store.lock()?.execute(
        "UPDATE workspaces SET path=?1",
        [root.canonicalize()?.to_str().unwrap()],
    )?;
    store.lock()?.execute(
        "UPDATE workflow_run_bindings SET definition_state='unavailable'",
        [],
    )?;
    let mismatch = select()?;
    assert!(mismatch.cause == CheckWaitCause::IdentityMismatch);
    let writer = store.admission_connection()?;
    let before_hold = observed()?;
    BEFORE_CHECK_HOLD.set(Some(Box::new(move || {
        writer
            .execute(
                "UPDATE workflow_run_bindings SET definition_state='available'",
                [],
            )
            .unwrap();
    })));
    assert!(publish(&mismatch)?.is_none());
    assert!(BEFORE_CHECK_HOLD.take().is_none());
    let before: Vec<serde_json::Value> = serde_json::from_str(&before_hold)?;
    let after: Vec<serde_json::Value> = serde_json::from_str(&observed()?)?;
    // Only the competing restore may advance the dashboard revision.
    assert_eq!(&before[..8], &after[..8]);
    stale(&mismatch)?;
    store.lock()?.execute(
        "UPDATE workflow_run_bindings SET definition_state='unavailable'",
        [],
    )?;
    store.lock()?.execute(
        "UPDATE workflow_result_bindings SET selected_check_revision=2",
        [],
    )?;
    stale(&mismatch)?;
    store.lock()?.execute_batch(
        "UPDATE workflow_result_bindings SET selected_check_revision=1;
         INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
         VALUES('mismatch-pause','a','pause_now','requested',1,'{}','now','now');",
    )?;
    stale(&mismatch)?;
    store.lock()?.execute(
        "UPDATE controls SET state='cancelled' WHERE id='mismatch-pause'",
        [],
    )?;
    assert!(publish(&mismatch)?.is_some());
    assert!(publish(&mismatch)?.is_none());
    assert!(crate::workflow::current_single_agent_hold(&*store.lock()?, "a")?.is_some());
    store.lock()?.execute(
        "UPDATE workflow_run_bindings SET definition_state='available'",
        [],
    )?;
    assert_eq!(
        decide("restored", "authorized")?.detail["hold_released"],
        true
    );
    let race_denial = |window: &'static str| -> Result<()> {
        let change = {
            let writer = store.clone();
            Box::new(move || {
                let command = {
                    let db = writer.lock().unwrap();
                    let identity = crate::checks::single_agent_check_identity(&db, "a", "check")
                        .unwrap()
                        .unwrap();
                    let latest =
                        crate::checks::single_agent_check_run(&db, "a", "check", &identity)
                            .unwrap();
                    let scope = crate::checks::single_agent_decision_scope(
                        &db,
                        "a",
                        "check",
                        &identity,
                        latest.as_ref(),
                    )
                    .unwrap();
                    serde_json::from_value(serde_json::json!({
                        "kind":"authorize_check","operation_id":window,"task_id":"t","attempt_id":"a",
                        "check_id":"check","exact_command_hash":identity.command_hash,"scope_hash":scope,
                        "decision":"denied","lifetime":"once"
                    })).unwrap()
                };
                crate::workflow::execute_workflow_command(&writer, &command).unwrap();
            })
        };
        let before = |db: &Connection| -> Result<String> {
            Ok(db.query_row(
                "SELECT json_array(t.version,t.attention,t.updated_at,a.status,a.updated_at,a.step_budget,a.last_coordinator_at,
                 (SELECT count(*) FROM check_runs),(SELECT count(*) FROM recovery_records),
                 (SELECT count(*) FROM audit_events WHERE event_code='single_agent.attempt.held'),
                 (SELECT count(*) FROM workflow_check_authorizations WHERE consumed_at IS NOT NULL),
                 (SELECT count(*) FROM automatic_task_starts WHERE outcome='failure'))
                 FROM tasks t JOIN attempts a ON a.task_id=t.id WHERE a.id='a'",
                [], |r| r.get(0),
            )?)
        };
        let initial = before(&*store.lock()?)?;
        if window == "reload" {
            crate::checks::BEFORE_CHECK_RELOAD.set(Some(change));
        } else {
            crate::checks::BEFORE_CHECK_RESERVE.set(Some(change));
        }
        let result = tick(&app)?;
        assert_eq!(result["action"], "idle", "{result}");
        assert!(crate::checks::BEFORE_CHECK_RELOAD.take().is_none());
        assert!(crate::checks::BEFORE_CHECK_RESERVE.take().is_none());
        assert_eq!(initial, before(&*store.lock()?)?);
        let denied = select()?;
        assert!(denied.cause == CheckWaitCause::Denied);
        assert!(publish(&denied)?.is_some());
        assert!(publish(&denied)?.is_none());
        Ok(())
    };
    race_denial("reload")?;
    decide("between-races", "authorized")?;
    race_denial("reserve")?;
    decide("after-races", "authorized")?;
    store.lock()?.execute(
        "UPDATE workflow_result_bindings SET selected_check_revision=2",
        [],
    )?;
    let missing = select()?;
    store.lock()?.execute(
        "UPDATE workflow_result_bindings SET selected_check_revision=1",
        [],
    )?;
    stale(&missing)?;
    store.lock()?.execute(
        "UPDATE workflow_result_bindings SET selected_check_revision=2",
        [],
    )?;
    store
        .lock()?
        .execute("UPDATE attempts SET candidate_hash='replacement'", [])?;
    stale(&missing)?;
    store
        .lock()?
        .execute("UPDATE attempts SET candidate_hash='candidate'", [])?;
    for kind in ["pause_now", "cancel"] {
        store.lock()?.execute(
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES(?1,'a',?1,'requested',1,'{}','now','now')", [kind],
        )?;
        stale(&missing)?;
        store
            .lock()?
            .execute("UPDATE controls SET state='cancelled' WHERE id=?1", [kind])?;
    }
    store.lock()?.execute_batch(
        "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
         VALUES('recovery','a','attention_required','{}','now','now');",
    )?;
    stale(&missing)?;
    store.lock()?.execute_batch(
        "UPDATE recovery_records SET state='resolved';
         UPDATE workflow_result_bindings SET selected_check_revision=1;",
    )?;
    stale(&missing)?;
    store.lock()?.execute(
        "UPDATE workflow_result_bindings SET selected_check_revision=2",
        [],
    )?;
    let reselected = select()?;
    decide("deny", "denied")?;
    stale(&reselected)?;
    let denied = select()?;
    decide("approve", "authorized")?;
    stale(&denied)?;
    stale(&reselected)?;
    assert!(matches!(
        selected_checks_step(&*store.lock()?, "a")?,
        SingleAgentStep::RunCheck { .. }
    ));

    store.lock()?.execute_batch(
        "INSERT INTO check_runs(id,attempt_id,candidate_hash,check_id,selected_check_revision,executable,
            arguments_json,cwd,status,launch_state,exit_code,created_at,finished_at)
         VALUES('exit','a','candidate','check',2,'grep','[]','.','finished','finished',1,'now','now');",
    )?;
    let failed = select()?;
    decide("rerun", "authorized")?;
    stale(&failed)?;
    race_denial("failed-rerun")?;
    decide("allow-failed-again", "authorized")?;
    store.lock()?.execute_batch(
        "INSERT INTO check_runs(id,attempt_id,candidate_hash,check_id,selected_check_revision,executable,
            arguments_json,cwd,status,launch_state,evidence_json,created_at,finished_at)
         VALUES('refusal','a','candidate','check',2,'grep','[]','.','launch_failed','proven_nondelivery',
            json_object('delivery','proven_nondelivery'),'2099','2099');",
    )?;
    let refused = select()?;
    decide("allow-once", "authorized")?;
    stale(&refused)?;
    assert!(hold_single_agent_attempt(
        &app,
        "a",
        "stale",
        SingleAgentHold::CheckRefused(&refused.observed, "check", "refusal")
    )?
    .is_none());
    decide("revoke", "denied")?;
    stale(&refused)?;
    let current = select()?;
    assert!(current.cause == CheckWaitCause::Denied);
    assert!(publish(&current)?.is_some());
    assert!(publish(&current)?.is_none());
    store.lock()?.execute_batch(
        "INSERT INTO execution_verification_checks(id,execution_config_revision_id,check_key,command_kind,
            shell_command,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
           VALUES('other','config','other','exact_shell','grep DONE other.txt','.',30,'[]','[]','{}','Other');
         INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
           VALUES('a',2,'other','human','now');",
    )?;
    assert_eq!(
        decide_check("another", "other", "authorized")?.detail["hold_released"],
        false
    );
    assert_eq!(
        decide("after-hold", "authorized")?.detail["hold_released"],
        true
    );
    assert!(matches!(
        selected_checks_step(&*store.lock()?, "a")?,
        SingleAgentStep::RunCheck { .. }
    ));
    drop(app);
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn coordinator_records_a_concurrent_observation_only_for_the_same_attempt_revision() -> Result<()> {
    let (root, _, store) = running_attempt_store("coordinator-observation");
    let mut connection = store.admission_connection()?;
    for (change, expected) in [
        ("UPDATE tasks SET updated_at='unrelated' WHERE id='t'", true),
        ("UPDATE tasks SET version=version+1 WHERE id='t'", false),
    ] {
        let read = connection.transaction()?;
        let attempt = active_attempts_from_connection(&read)?.pop().unwrap();
        let decision =
            ready_attempt_decision(&attempt, Vec::new(), "workflow.explorer_dispatch_available");
        store.lock()?.execute(change, [])?;
        read.commit()?;
        assert_eq!(
            record_attempt_observation(&mut connection, &attempt, &decision.explanation, "now")?,
            expected
        );
    }
    let count: i64 = connection.query_row(
        "SELECT count(*) FROM audit_events WHERE event_code='decision.explanation.changed' AND entity_id='t'",
        [], |row| row.get(0))?;
    assert_eq!(count, 1);
    drop(connection);
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn desktop_poll_keeps_stale_bindings_without_live_git_inspection() -> Result<()> {
    use crate::checks::{DURING_BRANCH, DURING_GRANT};

    let (root, _, store) = running_attempt_store("desktop-poll");
    store.lock()?.execute_batch(
        "INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review,reserved_base)
           VALUES('t','main','base','{}',1,'base');
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
             policy_json,state,created_at,updated_at)
           VALUES('w','a','identity','missing','base','base','{}','ready','now','now');
         INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,
             scope_hash,state,created_at)
           VALUES('grant','t',1,'a','a','missing','stale','active','now');",
    )?;
    let poll = || crate::workflow::desktop_attention(&store, "instance");
    DURING_GRANT.set(Some(Box::new(|| {})));
    let snapshot = poll();
    assert!(DURING_GRANT.take().is_some());
    assert!(snapshot?.0.decisions.iter().any(|decision| {
        decision.reason_code == "workflow.task_access_stale"
            && decision.disposition == DecisionDisposition::Held
    }));

    store.lock()?.execute_batch(
        "DELETE FROM task_access_grants;
         INSERT INTO task_branch_owners(attempt_id,task_id,workspace_id,branch,head,generation,state)
           VALUES('a','t','w','branch','base','generation','owned');",
    )?;
    DURING_BRANCH.set(Some(Box::new(|| {})));
    let changed = poll().unwrap_err();
    assert!(DURING_BRANCH.take().is_some());
    assert!(changed
        .to_string()
        .contains("Task branch ownership changed"));

    DURING_BRANCH.set(Some(Box::new(|| {})));
    let db = store.lock()?;
    let attempt = active_attempts_from_connection(&db)?.remove(0);
    assert!(evaluate_attempt(&db, &attempt).is_err());
    assert!(DURING_BRANCH.take().is_none());
    drop(db);
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn task_access_pauses_once_when_the_bound_workspace_is_missing() {
    let (root, _, store) = running_attempt_store("stale-task-access");
    assert!(pause_one_stale_task(&store).unwrap().is_none());
    store.lock().unwrap().execute(
        "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,scope_hash,state,created_at)
         VALUES('grant','t',1,'a','a','missing','scope','active','now')",
        [],
    ).unwrap();
    let pause = pause_one_stale_task(&store).unwrap().unwrap();
    assert_eq!(pause["attempt_id"], "a");
    assert!(pause_one_stale_task(&store).unwrap().is_none());
    let controls: i64 = store.lock().unwrap().query_row(
        "SELECT COUNT(*) FROM controls c JOIN audit_events e ON e.operation_id=c.requested_operation_id
         JOIN tasks t ON t.id='t' AND t.attention='pause_requested'
         WHERE c.attempt_id='a' AND c.kind='pause_now' AND c.state='requested'
           AND e.event_code='task_access.scope_changed' AND json_extract(e.detail_json,'$.grant_id')='grant'",
        [],|row|row.get(0),
    ).unwrap();
    assert_eq!(controls, 1);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn acknowledged_manager_notice_waits_for_idle_before_retrying() {
    let (root, _, store) = running_attempt_store("manager-notice");
    {
        let connection = store.lock().unwrap();
        connection.execute_batch(
            "UPDATE attempts SET phase='checks' WHERE id='a';
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
               status,authority_generation,created_at,updated_at)
               VALUES('g','a','manager','agy',1,1,'running','g','now','now');
             INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
               VALUES('manager','t','manager',1,'{}','g','now');
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
               executable_version,transcript_epoch,readiness_state,created_at,updated_at)
               VALUES('s','g','agy','running','{}','1.6.0','epoch','busy','now','now');",
        ).unwrap();
        let attempt = active_attempts_from_connection(&connection)
            .unwrap()
            .remove(0);
        let queue = |body| queue_manager_notice_on(&connection, &attempt, body, false).unwrap();
        assert!(queue(CONFORMANCE_NOTICE));
        connection
            .execute(
                "UPDATE guidance_messages SET state='acknowledged',acknowledged_at='now',
                   delivery_session_id='s',delivery_transcript_epoch='epoch' WHERE attempt_id='a'",
                [],
            )
            .unwrap();
        assert!(!queue(CONFORMANCE_NOTICE));
        assert!(queue(FINAL_EXPLORER_NOTICE));
        connection
            .execute(
                "UPDATE sessions SET readiness_state='idle_candidate' WHERE id='s'",
                [],
            )
            .unwrap();
        assert!(queue(CONFORMANCE_NOTICE));
        assert!(!queue(CONFORMANCE_NOTICE));
        // The interactive bridge must not re-prompt after an acknowledged
        // update on this invocation, even when the Manager returns to idle.
        use crate::providers::codex::{
            structured_writer::{MANAGER_TERMINAL, MODEL, TRIP_TRANSPORT},
            CATALOG_BRIDGE_VERSION,
        };
        let launch = serde_json::json!({
            "provider":"codex", "role":"manager", "model":MODEL, "effort":"high",
            "argv":[crate::providers::CODEX_TRIP_BRIDGE], "executable_version":CATALOG_BRIDGE_VERSION,
            "security_policy":{"transport":TRIP_TRANSPORT, "manager_terminal":MANAGER_TERMINAL,
                "denied_read_floor":{"additional_denied_roots":[]}}
        });
        connection.execute(
            "UPDATE sessions SET provider='codex',executable_version=?1,launch_config_json=?2 WHERE id='s'",
            params![CATALOG_BRIDGE_VERSION, launch.to_string()],
        ).unwrap();
        connection
            .execute(
                "UPDATE guidance_messages SET state='acknowledged',acknowledged_at='now',
               delivery_session_id='s',delivery_transcript_epoch='epoch' WHERE attempt_id='a'",
                [],
            )
            .unwrap();
        assert!(!queue(CONFORMANCE_NOTICE));
        assert!(!queue(FINAL_EXPLORER_NOTICE));
        connection
            .execute(
                "UPDATE attempts SET candidate_hash='revised' WHERE id='a'",
                [],
            )
            .unwrap();
        assert!(queue(CONFORMANCE_NOTICE));
        assert!(!queue(CONFORMANCE_NOTICE));
        assert!(queue(FINAL_EXPLORER_NOTICE));
    }
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn manager_completion_uses_the_replacement_session() {
    let (root, _, store) = running_attempt_store("manager-replacement");
    {
        let connection = store.lock().unwrap();
        connection.execute_batch(
            r#"UPDATE attempts SET phase='checks' WHERE id='a';
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
               status,authority_generation,created_at,updated_at) VALUES
               ('old','a','manager','claude',1,1,'replaced','old','now','now'),
               ('new','a','manager','claude',2,2,'running','new','now','now');
             INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at) VALUES
               ('first','t','manager',1,'{}','old','now'),('second','t','manager',2,'{}','new','now');
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
               executable_version,transcript_epoch,exit_json,created_at,updated_at) VALUES
               ('prior','old','claude','exited','{}','fixture','one','{"process_group_quiescent":true}','now','now'),
               ('current','new','claude','running','{}','fixture','two',NULL,'now','now');"#,
        ).unwrap();
        let mut attempt = active_attempts_from_connection(&connection)
            .unwrap()
            .remove(0);
        for phase in ["checks", "manager_handoff"] {
            attempt.phase = phase.into();
            connection
                .execute("UPDATE attempts SET phase=?1", [phase])
                .unwrap();
            assert!(
                matches!(manager_completion_boundary(&connection, &attempt).unwrap(),
                ManagerCompletionBoundary::Waiting { session_id: Some(id), .. } if id == "current")
            );
        }
        connection.execute_batch(
            "UPDATE role_generations SET status='exited' WHERE id='new';
             UPDATE sessions SET status='exited',exit_json='{\"process_group_quiescent\":true}' WHERE id='current';",
        ).unwrap();
        assert!(matches!(
            manager_completion_boundary(&connection, &attempt).unwrap(),
            ManagerCompletionBoundary::Ready
        ));
    }
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn planning_explorer_notice_revalidates_selected_obligation_before_enqueue() {
    use crate::domain::{Provider, RoleContext, RoleResultReport};

    for invalidation in ["unchanged", "plan_ready", "newer_decision"] {
        let (root, _, store) = running_attempt_store(&format!("planning-notice-{invalidation}"));
        let paths = crate::config::InstancePaths::resolve(Some(root.clone())).unwrap();
        paths.create().unwrap();
        let app = Application::new(paths, store.clone(), std::env::current_exe().unwrap()).unwrap();
        let config = serde_json::json!({"testing":{"coverage":"minimal"}});
        {
            let connection = store.lock().unwrap();
            connection
                .execute(
                    "INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,
                   adapters_json,preflight_json,verification_json,source_hash,overlay_hash,
                   configuration_hash,created_at,activated_at)
                 VALUES('config','p',1,'activated',?1,'{}','[]','{}',?2,?3,?4,
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                    params![
                        config.to_string(),
                        crate::trip::source_hash(),
                        crate::trip::overlay_hash(),
                        crate::store::json_hash(&config).unwrap()
                    ],
                )
                .unwrap();
            connection.execute(
                "INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
                   active_config_revision_id,workflow_id,package_version,upstream_source_hash,
                   overlay_hash,updated_at)
                 VALUES('p','ready','synthetic unit fixture','compatible','config',?1,?2,?3,?4,
                   '2026-01-01T00:00:00Z')",
                params![
                    crate::trip::WORKFLOW_ID,
                    crate::trip::PACKAGE_VERSION,
                    crate::trip::source_hash(),
                    crate::trip::overlay_hash()
                ],
            ).unwrap();
            connection.execute(
                "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0
                 WHERE id='a'",
                params![crate::trip::WORKFLOW_ID, crate::workflow_resources::workflow_hash()],
            ).unwrap();
            connection.execute_batch(
                "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
                   status,authority_generation,created_at,updated_at) VALUES
                   ('manager','a','manager','codex',1,1,'running','authority','now','now'),
                   ('explorer','a','explorer','codex',1,1,'exited','authority','now','now');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
                   executable_version,transcript_epoch,exit_json,created_at,updated_at) VALUES
                   ('manager-session','manager','codex','running','{}','fixture','epoch',NULL,'now','now'),
                   ('explorer-session','explorer','codex','exited','{}','fixture','explorer-epoch',
                    '{\"process_group_quiescent\":true}','now','now');
                 INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
                   VALUES('manager-settings','t','manager',1,'{}','manager','now');
                 INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                   VALUES('manager-credential','manager','manager-hash','[\"report_result\"]','now');
                 INSERT INTO trip_explorer_decisions(id,attempt_id,stage,census_json,trigger,activated,
                   limits_json,candidate_hash,role_generation_id,outcome_json,created_at)
                   VALUES('decision','a','planning','{}','multi_module',1,
                     '{\"max_words\":100,\"question\":\"Inspect the existing entrypoint\"}',NULL,
                     'explorer','{\"outcome\":\"evidence_ready\",\"summary\":\"Preserve the entrypoint\",\"evidence\":[]}',
                     '2026-01-01T00:00:00Z');",
            ).unwrap();
        }
        let (attempt, selection) = {
            let connection = store.lock().unwrap();
            let attempt = active_attempts_from_connection(&connection)
                .unwrap()
                .remove(0);
            let decision = evaluate_attempt(&connection, &attempt).unwrap();
            let AttemptAdvance::Planning(selection) = decision.advance else {
                panic!("expected an eligible planning obligation")
            };
            assert!(matches!(
                &selection,
                PlanningSelection::NotifyManagerOfExplorerEvidence { decision_id }
                    if decision_id == "decision"
            ));
            (attempt, selection)
        };
        match invalidation {
            "plan_ready" => {
                let manager = RoleContext {
                    project_id: "p".into(),
                    task_id: "t".into(),
                    attempt_id: "a".into(),
                    role_generation_id: "manager".into(),
                    session_id: "manager-session".into(),
                    credential_id: "manager-credential".into(),
                    transcript_epoch: "epoch".into(),
                    role: RoleKind::Manager,
                    provider: Provider::Codex,
                    configuration_revision: 1,
                    lane_id: "default".into(),
                    permissions: vec!["report_result".into()],
                };
                let report = RoleResultReport {
                    operation_id: "plan-after-notice-selection".into(),
                    outcome: "plan_ready".into(),
                    summary: "The plan preserves the existing entrypoint".into(),
                    evidence: vec![],
                    metadata: serde_json::json!({
                        "plan":"Preserve the entrypoint and its authorization boundary",
                        "structured_plan":{
                            "outcomes_scope":{"fixture":"planning handoff"},"classification":"bounded",
                            "ownership":{"paths":["src/coordinator.rs"]},"acceptance_criteria":[],
                            "test_policy":{"coverage":"minimal"},"verification_matrix":[],
                            "documentation":{"change":"none"},"restrictions":["fixture only"],
                            "explorer_disposition":{"decision_id":"decision","activated":true},
                            "unresolved_decisions":[],"config_revision_id":"config",
                            "conformance":{"workflow_id":crate::trip::WORKFLOW_ID,
                                "upstream_source_hash":crate::trip::source_hash(),
                                "overlay_hash":crate::trip::overlay_hash()}
                        }
                    }),
                };
                assert_eq!(
                    store.save_role_result(&manager, &report).unwrap()["accepted"],
                    true
                );
                let connection = store.lock().unwrap();
                assert!(crate::store::eligible_manager_plan(&connection, "a", false)
                    .unwrap()
                    .is_some());
            }
            "newer_decision" => {
                store.lock().unwrap().execute(
                    "INSERT INTO trip_explorer_decisions(id,attempt_id,stage,census_json,trigger,
                       activated,limits_json,candidate_hash,role_generation_id,outcome_json,created_at)
                     SELECT 'newer-decision',attempt_id,stage,census_json,trigger,activated,limits_json,
                       candidate_hash,role_generation_id,outcome_json,'2026-01-01T00:00:01Z'
                     FROM trip_explorer_decisions WHERE id='decision'",
                    [],
                ).unwrap();
            }
            "unchanged" => {}
            _ => unreachable!(),
        }
        let outcome = advance_planning(&app, &attempt, selection).unwrap();
        let connection = store.lock().unwrap();
        let notice_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM guidance_messages WHERE attempt_id='a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        if invalidation == "unchanged" {
            assert_eq!(outcome["action"], "manager_explorer_evidence_notified");
            assert_eq!(notice_count, 1);
            let (generation, body): (String, String) = connection
                .query_row(
                    "SELECT role_generation_id,body FROM guidance_messages WHERE attempt_id='a'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(generation, "manager");
            assert!(body.contains("report decision for attempt a (candidate none)"));
            assert_eq!(
                current_manager_notice(&connection, "a").unwrap(),
                Some(body)
            );
            connection
                .execute("UPDATE tasks SET attention='paused' WHERE id='t'", [])
                .unwrap();
            assert!(current_manager_notice(&connection, "a").unwrap().is_none());
        } else {
            assert_eq!(outcome["action"], "waiting", "{invalidation}: {outcome}");
            assert_eq!(notice_count, 0, "{invalidation}");
        }
        if invalidation == "plan_ready" {
            assert!(crate::store::eligible_manager_plan(&connection, "a", false)
                .unwrap()
                .is_some());
        }
        drop(connection);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn service_replacement_preserves_an_effect_free_coordinator_hold() -> Result<()> {
    let (root, _, store) = running_attempt_store("closed-step");
    let record =
        |effect, cause: &str| -> Result<String> {
            let error = subject_failure(
                anyhow!("{cause}"),
                "a",
                SubjectStep::AttemptAdvance,
                effect,
                serde_json::json!({"phase":"awaiting_implementation_authorization",
                               "advance":"task_implementation_authorization"}),
            );
            Ok(record_coordinator_failure(
                &store,
                error.downcast_ref::<TickSubject>().unwrap(),
                cause,
            )?
            .0)
        };
    let hold = record(StepEffect::None, "reviewer check changed")?;
    crate::recovery::verify_installed_root_quiescent(&store)?;
    assert!(crate::recovery::verify_attempt_quiescent(&store, "a").is_err());
    let state: String = store.lock()?.query_row(
        "SELECT state FROM recovery_records WHERE id=?1",
        [&hold],
        |r| r.get(0),
    )?;
    assert_eq!(state, "attention_required");
    store.lock()?.execute("UPDATE recovery_records SET detail_json=json_remove(detail_json,'$.effect_certainty') WHERE id=?1",[&hold])?;
    assert!(crate::recovery::verify_installed_root_quiescent(&store).is_err());
    store.lock()?.execute("UPDATE recovery_records SET detail_json=json_set(detail_json,'$.effect_certainty','none') WHERE id=?1",[&hold])?;
    record(StepEffect::Possible, "unconfirmed launch")?;
    assert!(crate::recovery::verify_installed_root_quiescent(&store).is_err());
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn coordinator_failure_holds_deduplicate_exact_causes_across_reopen() {
    let (root, database, store) = running_attempt_store("coordinator-failure-dedup");
    let failure = |cause: &str| {
        subject_failure(
            anyhow!("{cause}"),
            "a",
            SubjectStep::AttemptAdvance,
            StepEffect::Possible,
            serde_json::json!({"phase":"planning","advance":"planning"}),
        )
    };
    let record = |store: &crate::store::Store, error: &anyhow::Error| {
        let subject = error.downcast_ref::<TickSubject>().unwrap();
        record_coordinator_failure(store, subject, &format!("{error:#}")).unwrap()
    };
    let first = failure("manager launch failed");
    let (held, created) = record(&store, &first);
    assert!(created);
    assert_eq!(
        record(&store, &failure("manager launch failed")),
        (held.clone(), false)
    );
    let reopened = crate::store::Store::open(&database).unwrap();
    assert_eq!(record(&reopened, &first), (held.clone(), false));
    let (changed, created) = record(&reopened, &failure("manager launch failed differently"));
    assert!(created);
    assert_ne!(changed, held);
    let connection = reopened.lock().unwrap();
    let (session, kind, operation, effect, count): (Option<String>, String, String, String, i64) =
        connection
            .query_row(
                "SELECT session_id,json_extract(detail_json,'$.kind'),
                        json_extract(detail_json,'$.operation'),
                        json_extract(detail_json,'$.effect_certainty'),
                        (SELECT COUNT(*) FROM recovery_records WHERE attempt_id='a')
                 FROM recovery_records WHERE id=?1",
                params![held],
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
            .unwrap();
    assert_eq!(
        (
            session,
            kind.as_str(),
            operation.as_str(),
            effect.as_str(),
            count
        ),
        (
            None,
            "coordinator_failure",
            "attempt_advance",
            "possible",
            2
        )
    );
    assert!(coordinator_hold_open(&connection, "a").unwrap());
    drop(connection);

    let sqlite = |code| {
        anyhow::Error::from(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            Some("fixture".into()),
        ))
        .context("advance one step")
    };
    assert!(shared_infrastructure_failure(&sqlite(
        rusqlite::ffi::SQLITE_BUSY
    )));
    assert!(shared_infrastructure_failure(&sqlite(
        rusqlite::ffi::SQLITE_FULL
    )));
    assert!(!shared_infrastructure_failure(&sqlite(
        rusqlite::ffi::SQLITE_CONSTRAINT
    )));
    assert!(!shared_infrastructure_failure(&first));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn automatic_release_settles_only_the_exact_hold_whose_subject_ended() {
    let (root, _, store) = running_attempt_store("coordinator-failure-release");
    store
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
               VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
               VALUES('s','g','codex','running','{}','fixture','epoch','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )
        .unwrap();
    let hold = |step: SubjectStep, effect: StepEffect, causal: serde_json::Value| {
        let error = subject_failure(anyhow!("fixture failure"), "a", step, effect, causal);
        let subject = error.downcast_ref::<TickSubject>().unwrap();
        record_coordinator_failure(&store, subject, &format!("{error:#}"))
            .unwrap()
            .0
    };
    let advance = hold(
        SubjectStep::AttemptAdvance,
        StepEffect::None,
        serde_json::json!({"phase":"planning","advance":"planning"}),
    );
    let classification = hold(
        SubjectStep::AttemptClassification,
        StepEffect::None,
        serde_json::json!({}),
    );
    let retired = hold(
        SubjectStep::RetiredRoleInterrupt,
        StepEffect::Possible,
        serde_json::json!({"session_id":"s","role":"manager"}),
    );
    assert!(release_one_settled_hold(&store).unwrap().is_none());

    // The exact subject's recorded exit releases its own hold only; the other
    // holds stay open, keep the attempt held and are never released here.
    store
        .lock()
        .unwrap()
        .execute("UPDATE sessions SET status='exited' WHERE id='s'", [])
        .unwrap();
    let released = release_one_settled_hold(&store).unwrap().unwrap();
    assert_eq!(released["recovery_id"], retired.as_str());
    assert_eq!(released["outcome"], "session_exited");
    assert!(release_one_settled_hold(&store).unwrap().is_none());
    let connection = store.lock().unwrap();
    let state = |id: &str| {
        connection
            .query_row(
                "SELECT state FROM recovery_records WHERE id=?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_eq!(
        (state(&retired), state(&advance), state(&classification)),
        (
            "resolved_retry".to_owned(),
            "attention_required".to_owned(),
            "attention_required".to_owned()
        )
    );
    assert!(coordinator_hold_open(&connection, "a").unwrap());
    drop(connection);
    let _ = std::fs::remove_dir_all(root);
}

fn process_continue_control(
    app: &Application,
    control: &ControlObservation,
    task: &str,
    before_restart_refusal: impl FnOnce(),
) -> Result<Option<serde_json::Value>> {
    let id = control.id.as_str();
    let attempt = control.attempt.as_str();
    match finish_continue_with_restart_hold(app, control, task) {
        Ok(Some(ContinueRefusal::Ownership(disposition))) => Ok(Some(disposition)),
        Ok(Some(ContinueRefusal::Stale(reason))) => Ok(Some(serde_json::json!({
            "action":"continue_rejected","control_id":id,"attempt_id":attempt,"reason":reason,
        }))),
        Ok(None) => Ok(Some(serde_json::json!({
            "action":"continued","control_id":id,"attempt_id":attempt,
        }))),
        Err(error) => {
            let reason = format!("{error:#}");
            if !reason.starts_with("restart hold release") {
                return Err(error);
            }
            before_restart_refusal();
            let mut connection = app.store.lock()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(target) = control.current_for_failure(&tx)? else {
                return Ok(None);
            };
            let mut payload = control_failure_payload(
                target.payload,
                &reason,
                "Resolve the restart hold before requesting Continue again.",
            );
            payload.insert("reason".into(), reason.as_str().into());
            payload.insert("restart_hold_retained".into(), true.into());
            let now = Utc::now().to_rfc3339();
            let changed = tx.execute(
                "UPDATE controls SET state='rejected',payload_json=?1,updated_at=?2 WHERE id=?3",
                params![serde_json::to_string(&payload)?, now, id],
            )?;
            if changed != 1 {
                return Ok(None);
            }
            tx.execute(
                "UPDATE attempts SET status='restart_parked',updated_at=?1 WHERE id=?2",
                params![now, attempt],
            )?;
            tx.execute(
                "UPDATE tasks SET attention='restart_parked',updated_at=?1 WHERE id=?2",
                params![now, target.task_id],
            )?;
            tx.commit()?;
            Ok(Some(serde_json::json!({
                "action":"continue_rejected","control_id":id,"attempt_id":attempt,
                "reason":reason,"restart_hold_retained":true,
            })))
        }
    }
}

#[doc(hidden)]
pub fn synthetic_continue_restart_refusal_for_tests(
    app: &Application,
    control_id: &str,
    before_restart_refusal: impl FnOnce(),
) -> Result<Option<serde_json::Value>> {
    if !app.store.compatibility_bundles.is_synthetic() {
        bail!("synthetic Continue interleaving is unavailable in production");
    }
    let (control, task) = {
        let connection = app.store.lock()?;
        connection.query_row(
            "SELECT c.id,c.attempt_id,c.kind,c.state,c.updated_at,
                    typeof(c.payload_json),CAST(c.payload_json AS BLOB),a.task_id
             FROM controls c JOIN attempts a ON a.id=c.attempt_id
             WHERE c.id=?1 AND c.kind='continue' AND c.state IN ('requested','draining')",
            [control_id],
            |row| Ok((ControlObservation::from_row(row)?, row.get::<_, String>(7)?)),
        )?
    };
    process_continue_control(app, &control, &task, before_restart_refusal)
}

fn finish_continue_with_restart_hold(
    app: &Application,
    control: &ControlObservation,
    task: &str,
) -> Result<Option<ContinueRefusal>> {
    let id = control.id.as_str();
    let attempt = control.attempt.as_str();
    let mut connection = app.store.admission_connection()?;
    let read = connection.transaction()?;
    let access = task_access::InspectedGrant::read(&read, attempt, false)?;
    read.commit()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now().to_rfc3339();
    let (expected_version, lifecycle, attention, status, phase, archived, materialization):
        (i64, String, String, String, String, bool, Option<String>) = tx.query_row(
        "SELECT c.expected_version,t.lifecycle,t.attention,a.status,a.phase,t.archived_at IS NOT NULL,
                json_extract(c.payload_json,'$.rework_materialization')
         FROM controls c JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE c.id=?1 AND c.attempt_id=?2 AND a.task_id=?3 AND c.kind='continue'
           AND c.state IN ('requested','draining') AND c.payload_json=?4 AND c.updated_at=?5",
        params![id, attempt, task, control.payload_text(), control.updated_at],
        |row| {
            Ok((
                row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?,
                row.get(4)?, row.get(5)?, row.get(6)?,
            ))
        },
    )?;
    let version: i64 = tx.query_row(
        "SELECT version FROM tasks WHERE id=?1",
        params![task],
        |row| row.get(0),
    )?;
    let latest_attempt: bool = tx.query_row(
        "SELECT id=(SELECT id FROM attempts WHERE task_id=?2 ORDER BY created_at DESC LIMIT 1)
         FROM attempts WHERE id=?1",
        params![attempt, task],
        |row| row.get(0),
    )?;
    let rework: Option<(String, bool)> = tx
        .query_row(
            "SELECT state,COALESCE(json_extract(result_json,'$.cancellation_pending'),0)
         FROM rework_intents WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
            params![attempt],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let manager_control_active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
         AND kind IN ('manager_stop','manager_change')
         AND state NOT IN ('finished','cancelled','superseded','rejected'))",
        params![attempt],
        |row| row.get(0),
    )?;
    let original_attention = if attention == "none" && status == "held" {
        "paused"
    } else {
        &attention
    };
    let ordinary = crate::workflow::ordinary_control_allowed(
        &lifecycle,
        original_attention,
        Some(&status),
        Some(&phase),
        rework
            .as_ref()
            .map(|(state, pending)| (state.as_str(), *pending)),
        manager_control_active,
        "continue",
    );
    let parked = crate::workflow::restart_hold_continue_allowed(
        &tx,
        task,
        attempt,
        &lifecycle,
        &attention,
        &status,
        &phase,
        rework
            .as_ref()
            .map(|(state, pending)| (state.as_str(), *pending)),
        manager_control_active,
    )?;
    let reserved_route: Option<(String, String, String, String, i64, String)> = tx
        .query_row(
            "SELECT json_extract(route.detail_json,'$.rejection_event_id'),route.entity_id,
                    json_extract(route.detail_json,'$.role_generation_id'),
                    json_extract(route.detail_json,'$.transcript_epoch'),
                    json_extract(route.detail_json,'$.resume_count'),route.operation_id
             FROM audit_events route JOIN controls control ON control.requested_operation_id=route.operation_id
             WHERE control.id=?1 AND route.event_code='session.resume.fresh_route.reserved'",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .optional()?;
    let reserved_fresh_route =
        if let Some((rejection, session, generation, epoch, count, operation)) = reserved_route {
            crate::workflow::fresh_route_authorized(
                &tx,
                &app.store.compatibility_bundles,
                &rejection,
                &session,
                &generation,
                &epoch,
                count,
                attempt,
                task,
                Some(&operation),
            )?
        } else {
            false
        };
    let claim_unknown: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1 AND state='unknown')",
        params![attempt],
        |row| row.get(0),
    )?;
    if claim_unknown {
        let disposition = disposition_continue_ownership_in(
            &tx,
            id,
            task,
            attempt,
            "control cannot normalize task or attempt while repository claim ownership is unknown",
            None,
        )?;
        tx.commit()?;
        return Ok(Some(ContinueRefusal::Ownership(disposition)));
    }
    let unresolved_recovery: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')",
        params![attempt],
        |row| row.get(0),
    )?;
    if unresolved_recovery {
        let coordinator_failure = open_coordinator_failure(&tx, attempt)?;
        let disposition = disposition_continue_ownership_in(
            &tx,
            id,
            task,
            attempt,
            "continue cannot normalize task or attempt while unresolved recovery evidence remains",
            coordinator_failure
                .as_ref()
                .map(|(recovery_id, _, _)| recovery_id.as_str()),
        )?;
        tx.commit()?;
        return Ok(Some(ContinueRefusal::Ownership(disposition)));
    }
    let restart = access.manual_restart_allowed(&tx)?;
    let eligible = version == expected_version + 1
        && !archived
        && latest_attempt
        && match (&rework, &materialization) {
            (None, None) => true,
            (Some(_), Some(pin)) if matches!(attention.as_str(), "none" | "restart_parked") => {
                crate::workflow::target_admission::materialization_pin(&tx, task, attempt)?.as_ref()
                    == Some(pin)
            }
            _ => false,
        }
        && restart != Some(false)
        && !crate::workflow::pending_continue(&tx, attempt, Some(id))?
        && crate::store::failure_stop_fence(&tx, attempt)? != Some(false)
        && (!matches!(phase.as_str(), "awaiting_review" | "review_running")
            || crate::workflow::single_agent_review_continue_allowed(&tx, attempt, Some(id))?)
        && (ordinary
            || parked
            || (materialization.is_some()
                && crate::workflow::paused_agent_rework(
                    Some(&status),
                    Some(&phase),
                    rework
                        .as_ref()
                        .map(|(state, pending)| (state.as_str(), *pending)),
                    manager_control_active,
                ))
            || (rework.is_none()
                && !manager_control_active
                && restart == Some(true)
                && crate::workflow::task_pause_control_matches(&tx, attempt, "continue")?)
            || (reserved_fresh_route
                && rework.is_none()
                && !manager_control_active
                && attention == "none"
                && status == "needs_input"
                && lifecycle == "in_progress"));
    if !eligible {
        let reason = "Continue control is stale or no longer eligible for this attempt";
        tx.execute(
            "UPDATE controls SET state='rejected',payload_json=json_set(payload_json,'$.reason',?1),updated_at=?2 WHERE id=?3",
            params![reason, now, id],
        )?;
        restore_paused_attention_after_refusal(&tx, task, attempt, &now)?;
        tx.commit()?;
        return Ok(Some(ContinueRefusal::Stale(reason)));
    }
    require_continue_ownership(&tx, attempt)?;
    if rework.is_none() {
        crate::store::Store::release_restart_hold_for_fresh_dispatch_in(
            &tx,
            attempt,
            "human_continue",
            &now,
        )?;
        require_continue_ownership(&tx, attempt)?;
    }
    finish_control_in_transaction(&tx, id, task, attempt, "none", "running", None, None, &now)?;
    tx.commit()?;
    Ok(None)
}

fn require_continue_ownership(
    transaction: &rusqlite::Transaction<'_>,
    attempt: &str,
) -> Result<()> {
    let claim_unknown: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1 AND state='unknown')",
        params![attempt],
        |row| row.get(0),
    )?;
    if claim_unknown {
        bail!(
            "control cannot normalize task or attempt while repository claim ownership is unknown"
        )
    }
    let unresolved_recovery: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')",
        params![attempt],
        |row| row.get(0),
    )?;
    if unresolved_recovery {
        bail!(
            "continue cannot normalize task or attempt while unresolved recovery evidence remains"
        )
    }
    Ok(())
}

fn finish_control_in_transaction(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    task: &str,
    attempt: &str,
    attention: &str,
    status: &str,
    step_budget: Option<i64>,
    cancel_ownership: Option<&ReworkCancelOwnership>,
    now: &str,
) -> Result<()> {
    let (kind, expected_version): (String, i64) = tx.query_row(
        "SELECT kind,expected_version FROM controls WHERE id=?1 AND attempt_id=?2",
        params![id, attempt],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let failure_fence = crate::store::failure_stop_fence(tx, attempt)?;
    if matches!(kind.as_str(), "continue" | "run_next") && failure_fence.is_some() {
        crate::store::require_failure_stop_continuation_ready(tx, attempt)?;
        let current: Option<(String, String, String)> = tx.query_row(
            "SELECT t.lifecycle,t.attention,a.phase FROM tasks t JOIN attempts a ON a.task_id=t.id
             WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND t.archived_at IS NULL
               AND t.lifecycle IN ('in_progress','validation') AND a.status='held'
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)",
            params![task, attempt, expected_version + 1], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        let Some((lifecycle, task_attention, phase)) = current else {
            bail!("The continuation changed before the failed-session pause could be released.")
        };
        let rework: Option<(String, bool)> = tx.query_row(
            "SELECT state,COALESCE(json_extract(result_json,'$.cancellation_pending'),0)
             FROM rework_intents WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
            params![attempt], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let manager_control_active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
             AND kind IN ('manager_stop','manager_change')
             AND state NOT IN ('finished','cancelled','superseded','rejected'))",
            params![attempt],
            |row| row.get(0),
        )?;
        let original_attention = if task_attention == "none" {
            "paused"
        } else {
            &task_attention
        };
        if !crate::workflow::ordinary_control_allowed(
            &lifecycle,
            original_attention,
            Some("held"),
            Some(&phase),
            rework
                .as_ref()
                .map(|(state, pending)| (state.as_str(), *pending)),
            manager_control_active,
            &kind,
        ) {
            bail!("The continuation is no longer eligible to release the failed-session pause.")
        }
        require_continue_ownership(tx, attempt)?;
    }
    if kind == "pause_after_role" {
        let failure_origin: bool = tx.query_row(
            "SELECT json_type(payload_json,'$.failure_stop_operation_id')='text' FROM controls WHERE id=?1",
            params![id], |row| Ok(row.get::<_, Option<bool>>(0)?.unwrap_or(false)),
        )?;
        if failure_origin && !crate::store::failure_stop_target_quiescent(tx, id)? {
            bail!("The captured failed process has not been verified stopped.")
        }
    }
    let rework: Option<(String, String)> = tx
        .query_row(
            "SELECT parent_attempt_id,state FROM rework_intents
             WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
            params![attempt],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let (Some((parent, _)), Some(expected)) = (&rework, cancel_ownership) {
        let current = rework_cancel_ownership(&tx, attempt, parent)?;
        if !current.same_snapshot(expected) {
            bail!("rework cancellation ownership changed before its atomic application")
        }
    }
    if status == "running" {
        let claim_unknown: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1 AND state='unknown')",
            params![attempt],
            |row| row.get(0),
        )?;
        if claim_unknown {
            bail!("control cannot normalize task or attempt while repository claim ownership is unknown")
        }
    }
    let changed = tx.execute("UPDATE controls SET state='finished',updated_at=?1 WHERE id=?2 AND state IN ('requested','draining')",params![now,id])?;
    if changed != 1 {
        bail!("control changed before its atomic application")
    }
    if matches!(kind.as_str(), "continue" | "run_next") && failure_fence.is_some() {
        tx.execute(
            "UPDATE controls SET payload_json=json_set(payload_json,'$.failure_stop_released_by',?1),updated_at=?2
             WHERE attempt_id=?3 AND kind='pause_after_role'
               AND json_type(payload_json,'$.failure_stop_operation_id')='text'
               AND json_type(payload_json,'$.failure_stop_released_by') IS NULL",
            params![id, now, attempt],
        )?;
    }
    let parent_claim_quiescent = cancel_ownership.map(|ownership| ownership.ordinary_claim_only);
    if let Some((parent, rework_state)) = rework {
        match status {
            "cancelled" => {
                let cancellation_pending = parent_claim_quiescent != Some(true);
                tx.execute(
                    "UPDATE rework_intents SET state=?1,result_json=?2,updated_at=?3
                     WHERE new_attempt_id=?4 AND state NOT IN ('completed','cancelled')",
                    params![
                        if cancellation_pending {
                            "recovery_required"
                        } else {
                            "cancelled"
                        },
                        serde_json::json!({
                            "cancelled_by_control":id,
                            "cancellation_pending":cancellation_pending,
                            "parent_claim_quiescent":parent_claim_quiescent == Some(true),
                            "parent_claim_retained":parent_claim_quiescent != Some(true)
                        })
                        .to_string(),
                        now,
                        attempt
                    ],
                )?;
                tx.execute(
                    "UPDATE workspaces SET state='cancelled',updated_at=?1 WHERE attempt_id IN (?2,?3) AND state!='cancelled'",
                    params![now, attempt, parent],
                )?;
                tx.execute(
                    "UPDATE controls SET state='cancelled',updated_at=?1 WHERE attempt_id=?2 AND id!=?3 AND state IN ('requested','draining','proposed')",
                    params![now, attempt, id],
                )?;
                if cancellation_pending {
                    tx.execute(
                        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id IN (?2,?3)",
                        params![now, attempt, parent],
                    )?;
                    tx.execute(
                        "UPDATE tasks SET attention='needs_recovery',version=version+1,updated_at=?1 WHERE id=?2",
                        params![now, task],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE attempts SET status='cancelled',updated_at=?1 WHERE id IN (?2,?3)",
                        params![now, attempt, parent],
                    )?;
                    tx.execute(
                        "UPDATE claims SET state='cancelled',updated_at=?1 WHERE attempt_id IN (?2,?3)",
                        params![now, attempt, parent],
                    )?;
                    tx.execute(
                        "UPDATE tasks SET attention='none',lifecycle='cancelled',version=version+1,updated_at=?1 WHERE id=?2",
                        params![now, task],
                    )?;
                    dispose_coordinator_failures(tx, &[attempt, parent.as_str()], id, now)?;
                }
            }
            "held" => {
                if rework_state == "recovery_required" {
                    tx.execute(
                        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
                        params![now, attempt],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE rework_intents SET state='paused',updated_at=?1 WHERE new_attempt_id=?2 AND state NOT IN ('completed','cancelled','recovery_required')",
                        params![now, attempt],
                    )?;
                    tx.execute(
                        "UPDATE attempts SET status='held',updated_at=?1 WHERE id=?2",
                        params![now, attempt],
                    )?;
                }
                tx.execute(
                    "UPDATE tasks SET attention='paused',version=version+1,updated_at=?1 WHERE id=?2",
                    params![now, task],
                )?;
            }
            "running" if rework_state == "paused" => {
                tx.execute(
                    "UPDATE rework_intents SET state='reserved',updated_at=?1 WHERE new_attempt_id=?2 AND state='paused'",
                    params![now, attempt],
                )?;
                tx.execute(
                    "UPDATE attempts SET status='materialization_pending',step_budget=COALESCE(?1,step_budget),updated_at=?2 WHERE id=?3",
                    params![step_budget, now, attempt],
                )?;
                tx.execute(
                    "UPDATE tasks SET attention='none',version=version+1,updated_at=?1 WHERE id=?2",
                    params![now, task],
                )?;
            }
            "running" if rework_state == "recovery_required" => {
                tx.execute(
                    "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
                    params![now, attempt],
                )?;
                tx.execute(
                    "UPDATE tasks SET attention='needs_recovery',version=version+1,updated_at=?1 WHERE id=?2",
                    params![now, task],
                )?;
            }
            _ => {
                tx.execute(
                    "UPDATE tasks SET attention=?1,version=version+1,updated_at=?2 WHERE id=?3",
                    params![attention, now, task],
                )?;
                tx.execute(
                    "UPDATE attempts SET status=?1,step_budget=COALESCE(?2,step_budget),updated_at=?3 WHERE id=?4",
                    params![status, step_budget, now, attempt],
                )?;
            }
        }
        let (applied_attention, applied_status, applied_rework_state): (String, String, String) =
            tx.query_row(
                "SELECT t.attention,a.status,ri.state FROM tasks t
                 JOIN attempts a ON a.task_id=t.id JOIN rework_intents ri ON ri.new_attempt_id=a.id
                 WHERE t.id=?1 AND a.id=?2",
                params![task, attempt],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
        tx.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','control.applied','control',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),id,serde_json::json!({"attention":applied_attention,"attempt_status":applied_status,"rework_state":applied_rework_state,"unfinished_rework":true,"parent_claim_quiescent":parent_claim_quiescent}).to_string(),now])?;
        return Ok(());
    }
    // Control enqueue already clears task attention. Preserve report currency when
    // releasing the attempt's input hold, as well as when pausing or resuming it.
    let (released_hold, paused_or_resumed): (bool, bool) = tx.query_row(
        "SELECT a.status='needs_input' AND t.attention IN ('needs_input','none') AND ?3='running' AND ?4='none',
                (?3='held' AND ?4='paused') OR (a.status='held' AND ?3='running' AND ?4='none')
         FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1 AND t.id=?2",
        params![attempt, task, status, attention],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if status == "held" && attention == "paused" {
        // An undelivered independent review is still service work. Keep its
        // normal Continue control available while preserving the exact candidate.
        tx.execute(
            "UPDATE tasks SET lifecycle='in_progress' WHERE id=?1 AND lifecycle='awaiting_review'
               AND EXISTS(SELECT 1 FROM attempts a
                 JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.state='awaiting_review'
                 JOIN workflow_run_profiles rp ON rp.attempt_id=a.id AND rp.slot_key='single_agent_reviewer'
                 WHERE a.id=?2 AND a.task_id=tasks.id AND a.phase='awaiting_review'
                   AND NOT EXISTS(SELECT 1 FROM single_agent_review_deliveries d WHERE d.attempt_id=a.id
                     AND d.state NOT IN ('reserved','materializing','ready')))",
            params![task, attempt],
        )?;
    }
    tx.execute(
        "UPDATE tasks SET attention=?1,lifecycle=CASE WHEN ?2='cancelled' THEN 'cancelled' ELSE lifecycle END,version=version+1,updated_at=?3 WHERE id=?4",
        params![attention, status, now, task],
    )?;
    tx.execute(
        "UPDATE attempts SET status=?1,step_budget=COALESCE(?2,step_budget),
                updated_at=CASE WHEN ?5 THEN updated_at ELSE ?3 END WHERE id=?4",
        params![
            status,
            step_budget,
            now,
            attempt,
            released_hold || paused_or_resumed
        ],
    )?;
    if released_hold {
        record_hold_release(tx, attempt, "released_by_control", Some(id), now)?;
    }
    if status == "cancelled" {
        tx.execute(
            "UPDATE claims SET state='cancelled',updated_at=?1 WHERE attempt_id=?2 AND state NOT IN ('unknown','stopping')",
            params![now, attempt],
        )?;
        // A cancelled Single agent run keeps its result as history, but the
        // result no longer awaits a decision and its writer cannot report.
        tx.execute(
            "UPDATE workflow_result_bindings SET state='superseded',state_reason='The run was cancelled',updated_at=?1
             WHERE attempt_id=?2 AND state IN ('pending_quiescence','awaiting_checks','awaiting_human')",
            params![now, attempt],
        )?;
        tx.execute(
            "UPDATE role_credentials SET revoked_at=?1 WHERE revoked_at IS NULL
               AND role_generation_id IN (SELECT role_generation_id FROM execution_bindings WHERE attempt_id=?2)",
            params![now, attempt],
        )?;
        dispose_coordinator_failures(tx, &[attempt], id, now)?;
    }
    tx.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at) VALUES(?1,?2,'service','control.applied','control',?3,?4,?5)",params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),id,serde_json::json!({"attention":attention,"attempt_status":status}).to_string(),now])?;
    Ok(())
}

fn consume_blocked_result(app: &Application, attempt: &str) -> Result<Option<serde_json::Value>> {
    let mut connection = app.store.lock()?;
    let mut transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = eligible_blocked_result(&transaction, attempt)?;
    if let Some((result_id, outcome, summary)) = row {
        let now = Utc::now().to_rfc3339();
        let handoff: Option<String> = transaction.query_row(
            "SELECT r.metadata_json FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN sessions s ON s.id=r.session_id AND s.validation_cell IS NULL
             WHERE r.id=?1 AND g.role='manager' AND r.outcome='needs_input'
               AND a.phase='implementation' AND t.lifecycle!='validation'
               AND json_type(r.metadata_json,'$.implementation_capsule') IS NOT NULL",
            params![result_id], |row| row.get(0),
        ).optional()?;
        if let Some(metadata) = handoff {
            let metadata = serde_json::from_str(&metadata)?;
            let validation = crate::repair_handoff::validate(&transaction, attempt, &metadata);
            transaction.execute(
                "UPDATE role_results SET consumed_at=?1 WHERE id=?2",
                params![now, result_id],
            )?;
            transaction.execute(
                "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES(?1,?2,'service','repair_handoff.consumed','role_result',?3,?4,?5)",
                params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),result_id,
                    serde_json::json!({"attempt_id":attempt,"valid":validation.is_ok(),
                        "problem":validation.err().map(|error|format!("{error:#}")),"human_hold_created":false}).to_string(),now],
            )?;
            transaction.commit()?;
            return Ok(Some(
                serde_json::json!({"action":"manager_repair_handoff_consumed",
                "attempt_id":attempt,"result_id":result_id,"human_hold_created":false}),
            ));
        }
        transaction.execute(
            "UPDATE attempts SET status='needs_input',updated_at=?1 WHERE id=?2",
            params![now, attempt],
        )?;
        transaction.execute("UPDATE tasks SET attention='needs_input',version=version+1,updated_at=?1 WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",params![now,attempt])?;
        let (generation_id, role): (String, String) = transaction.query_row(
            "SELECT rg.id,rg.role FROM role_results rr JOIN role_generations rg ON rg.id=rr.role_generation_id WHERE rr.id=?1",
            params![result_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let who = role.parse::<RoleKind>().map_or("An agent", RoleKind::label);
        record_attention_hold_with_source(
            &transaction,
            attempt,
            "needs_input",
            &AttentionHold {
                code: if outcome == "needs_input" {
                    "role_needs_input"
                } else {
                    "role_blocked"
                },
                message: if outcome == "needs_input" {
                    format!("{who} asked a question and is waiting for your answer. Read the question in the task, then send your reply to the manager. Replying does not approve anything or restart the work by itself; if the task is still waiting once the question is settled, choose Retry.")
                } else {
                    format!("{who} stopped because something is blocking it. Read its report in the task, resolve the problem it describes, then choose Retry to let the work continue.")
                },
            },
            Some((&result_id, &generation_id)),
            &now,
        )?;
        transaction.execute(
            "UPDATE controls SET state='superseded',updated_at=?1
             WHERE attempt_id=?2 AND kind='transition_proposal' AND state='proposed'",
            params![now, attempt],
        )?;
        transaction.execute(
            "UPDATE role_results SET consumed_at=?1 WHERE id=?2",
            params![now, result_id],
        )?;
        // Only recoverable auxiliary failures are isolated; transaction loss remains a workflow failure.
        let count_error = {
            let mut savepoint = transaction.savepoint_with_name("attention_episode")?;
            savepoint.set_drop_behavior(rusqlite::DropBehavior::Ignore);
            match crate::store::count_blocking_episode(&savepoint, &result_id, &now) {
                Ok(()) => {
                    savepoint
                        .commit()
                        .context("release attention episode savepoint")?;
                    None
                }
                Err(error) => {
                    if savepoint.is_autocommit() {
                        return Err(error
                            .context("attention episode failure lost the workflow transaction"));
                    }
                    savepoint
                        .rollback()
                        .with_context(|| format!("roll back attention episode after {error:#}"))?;
                    savepoint.commit().with_context(|| {
                        format!("release rolled back attention episode after {error:#}")
                    })?;
                    Some(error)
                }
            }
        };
        transaction.commit()?;
        if let Some(error) = count_error {
            tracing::warn!(error = %error, result_id = %result_id, "attention episode count deferred after effective hold commit");
            let _ = app.diagnostics.record(
                "warn",
                "attention.episode_count",
                "attention_observation",
                "deferred",
                None,
                serde_json::json!({"result_id":result_id,"cause":format!("{error:#}")}),
            );
        }
        return Ok(Some(
            serde_json::json!({"action":"held","hold_recorded":true,"reason":outcome,"summary":summary}),
        ));
    }
    transaction.commit()?;
    Ok(None)
}

fn eligible_blocked_result(
    connection: &Connection,
    attempt: &str,
) -> Result<Option<(String, String, String)>> {
    let superseded = superseded_blockers(connection, Some(attempt), &HashSet::new())?
        .into_iter()
        .map(|blocker| blocker.result_id)
        .collect::<std::collections::HashSet<_>>();
    let mut statement = connection.prepare(
        "SELECT rr.id,rr.outcome,rr.summary FROM role_results rr
         JOIN role_generations rg ON rg.id=rr.role_generation_id
         WHERE rg.attempt_id=?1 AND rr.outcome IN ('blocked','needs_input')
           AND rr.consumed_at IS NULL
           AND NOT EXISTS(SELECT 1 FROM role_result_supersessions superseded
                          WHERE superseded.role_result_id=rr.id)
         ORDER BY rr.created_at DESC,rr.rowid DESC",
    )?;
    let rows = statement
        .query_map(params![attempt], |row| {
            Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.into_iter().find(|(id, _, _)| !superseded.contains(id)))
}

// Reconciliation ignores only the running-state gate; phase transitions still
// require it, and progress must belong to this exact current generation.
fn eligible_progress_result(
    connection: &Connection,
    attempt_id: &str,
    generation_id: &str,
    role: &str,
) -> Result<Option<(String, i64)>> {
    let phase: Option<String> = connection
        .query_row(
            "SELECT phase FROM attempts WHERE id=?1",
            params![attempt_id],
            |row| row.get(0),
        )
        .optional()?;
    let result_id = match (role, phase.as_deref()) {
        ("manager", Some("planning")) => {
            crate::store::eligible_manager_plan(connection, attempt_id, false)?
                .filter(|plan| plan.generation_id == generation_id)
                .map(|plan| plan.result_id)
        }
        ("manager", Some("awaiting_plan_approval")) => {
            superseding_plan_eligibility(connection, attempt_id, false)?
                .filter(|plan| plan.generation_id == generation_id)
                .map(|plan| plan.result_id)
        }
        ("implementer", Some("implementation")) => {
            crate::store::eligible_implementer_candidate(connection, attempt_id, false)?
                .filter(|(_, generation, _)| generation == generation_id)
                .map(|(result, _, _)| result)
        }
        _ => None,
    };
    let Some(result_id) = result_id else {
        return Ok(None);
    };
    let rowid: i64 = connection.query_row(
        "SELECT rowid FROM role_results WHERE id=?1",
        params![result_id],
        |row| row.get(0),
    )?;
    Ok(Some((result_id, rowid)))
}

/// Unconsumed reports that already count as workflow evidence: for each
/// current manager or implementer authority of the attempt, the report its
/// phase would consume next. A report the phase would not consume (wrong
/// phase, replaced authority, rejected or stale) is not evidence until the
/// workflow accepts it. Returns `(created_at, outcome)` pairs.
pub(crate) fn current_progress_reports(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Vec<(String, String)>> {
    let mut statement = connection.prepare(
        "SELECT rg.id,rg.role FROM role_generations rg
         JOIN attempts a ON a.id=rg.attempt_id
         JOIN role_settings rs ON rs.task_id=a.task_id AND rs.role=rg.role
           AND rs.effective_generation_id=rg.id
         WHERE rg.attempt_id=?1 AND rg.role IN ('manager','implementer')",
    )?;
    let authorities = statement
        .query_map(params![attempt_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut reports = Vec::new();
    for (generation, role) in authorities {
        if let Some((result_id, _)) =
            eligible_progress_result(connection, attempt_id, &generation, &role)?
        {
            if let Some(report) = connection
                .query_row(
                    "SELECT created_at,outcome FROM role_results WHERE id=?1 AND consumed_at IS NULL",
                    params![result_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?
            {
                reports.push(report);
            }
        }
    }
    Ok(reports)
}

struct SupersededBlocker {
    result_id: String,
    attempt_id: String,
    superseded_by: String,
}

/// Unread blocked or question reports that their own agent has provably moved
/// past: a newer unread blocker from the same current generation replaces it,
/// or that generation has since made the report its phase will consume next.
/// A later report that is stale, wrong for the phase or from replaced authority
/// never supersedes anything.
fn superseded_blockers(
    connection: &Connection,
    attempt: Option<&str>,
    deferred_attempts: &HashSet<String>,
) -> Result<Vec<SupersededBlocker>> {
    let deferred_json = serde_json::to_string(deferred_attempts)?;
    let mut statement = connection.prepare(
        "SELECT rr.id,rr.rowid,rg.attempt_id,rg.id,rg.role,
                (SELECT newer.id FROM role_results newer
                 WHERE newer.role_generation_id=rr.role_generation_id AND newer.rowid>rr.rowid
                   AND newer.consumed_at IS NULL AND newer.outcome IN ('blocked','needs_input')
                 ORDER BY newer.rowid DESC LIMIT 1)
         FROM role_results rr
         JOIN role_generations rg ON rg.id=rr.role_generation_id
         JOIN attempts a ON a.id=rg.attempt_id
         JOIN role_settings rs ON rs.task_id=a.task_id AND rs.role=rg.role
           AND rs.effective_generation_id=rg.id
         WHERE rr.outcome IN ('blocked','needs_input') AND rr.consumed_at IS NULL
           AND (?1 IS NULL OR rg.attempt_id=?1)
           AND rg.attempt_id NOT IN (SELECT value FROM json_each(?2))
           AND a.status NOT IN ('cancelled','failed','completed')
         ORDER BY rr.rowid LIMIT 200",
    )?;
    let rows = statement
        .query_map(params![attempt, deferred_json], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut superseded = Vec::new();
    for (result_id, rowid, attempt_id, generation, role, newer_blocker) in rows {
        let by = match newer_blocker {
            Some(newer) => Some(newer),
            None => eligible_progress_result(connection, &attempt_id, &generation, &role)?
                .filter(|(_, progress_rowid)| *progress_rowid > rowid)
                .map(|(progress, _)| progress),
        };
        if let Some(superseded_by) = by {
            superseded.push(SupersededBlocker {
                result_id,
                attempt_id,
                superseded_by,
            });
        }
    }
    Ok(superseded)
}
fn waiting(attempt: &Attempt, for_what: &str) -> serde_json::Value {
    serde_json::json!({"action":"waiting","attempt_id":attempt.id,"phase":attempt.phase,"for":for_what})
}
