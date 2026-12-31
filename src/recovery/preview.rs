use super::{
    capture_process_snapshot, load_restart_session_facts, observe_processes,
    recorded_session_processes, restart_session_facts, RestartGate, RestartSessionFacts,
    SessionProcessObservation,
};
use crate::domain::{
    DecisionActionBinding, DecisionControlPolicy, DecisionDisposition, DecisionEvidenceState,
    DecisionExplanation, DecisionNextAction, DecisionObservedRevision, DecisionOwner,
    DecisionOwnership, DecisionPrerequisite, DecisionSubject, RestartPreview,
    RestartPreviewClassification, RestartPreviewSession, RestartPreviewSnapshot,
    DECISION_SCHEMA_V1,
};
use crate::store::Store;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, TransactionBehavior};

pub(crate) fn restart_preview(
    store: &Store,
    dispatch_enabled: bool,
    draining: bool,
) -> Result<RestartPreview> {
    let (mut facts, restore_hold) = {
        let reader = store.independent_reader()?;
        let mut connection = reader.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Deferred)?;
        let restore_hold = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records
             WHERE id='database-restore-hold' AND state='attention_required')",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        let mut facts = restart_session_facts(&transaction, &store.compatibility_bundles, None)?;
        let mut recorded = recorded_session_processes(&transaction, None)?;
        for item in &mut facts {
            item.processes.recorded_processes =
                recorded.remove(&item.session_id).unwrap_or_default();
            item.processes
                .load_invocation(&transaction, &item.session_id)?;
            item.trip_readiness_error =
                crate::trip::require_attempt_ready(&transaction, &item.attempt_id, None)
                    .err()
                    .map(|error| format!("{error:#}"));
        }
        transaction.commit()?;
        (facts, restore_hold)
    };
    for item in &mut facts {
        item.processes.observe_reader(store, &item.session_id)?;
    }
    let process_snapshot = capture_process_snapshot();
    let captured_at = Utc::now().to_rfc3339();
    let sessions = facts
        .drain(..)
        .map(|facts| {
            let observation =
                observe_processes(&facts.session_id, &facts.processes, &process_snapshot);
            preview_session(facts, observation, restore_hold, dispatch_enabled, draining)
        })
        .collect();
    Ok(RestartPreview {
        decision_schema: DECISION_SCHEMA_V1,
        snapshot: RestartPreviewSnapshot {
            captured_at,
            process_inventory: if process_snapshot.inventory.is_ok() {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Uncertain
            },
            boot_identity: if process_snapshot.boot_identity.is_ok() {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Uncertain
            },
            dispatch_enabled,
            draining,
            revalidation_required: true,
            notice: "Database and operating-system evidence are read-only snapshots, not one atomic cross-system observation; every action revalidates current authority. Fresh-only is descriptive and does not authorize dispatch or provider-session consumption."
                .to_owned(),
        },
        sessions,
    })
}

pub(crate) fn read_only_restart_decisions(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<Vec<DecisionExplanation>> {
    let now = Utc::now();
    load_restart_session_facts(connection, bundles, None, true)?
        .into_iter()
        .map(|mut facts| {
            facts.trip_readiness_error =
                crate::trip::require_attempt_ready(connection, &facts.attempt_id, None)
                    .err()
                    .map(|error| format!("{error:#}"));
            let continue_allowed = crate::workflow::ordinary_control_policy(
                connection,
                bundles,
                &facts.task_id,
                Some(&facts.attempt_id),
            )?
            .iter()
            .any(|control| control == "continue");
            let valid_bound = facts
                .candidate_result
                .as_ref()
                .and_then(|result| result.get("startup_admission_reconciliation"))
                .and_then(|incident| incident["recovery_id"].as_str())
                .is_some_and(|recovery_id| {
                    crate::workflow::validate_recovery_identity(
                        connection,
                        recovery_id,
                        &facts.task_id,
                        &facts.attempt_id,
                        Some(&facts.session_id),
                    )
                    .is_ok()
                });
            // A replacement team check retains the validation task for history.
            // Its stopped predecessor has no ordinary task request to retry.
            let superseded_setup = facts.candidate_state.as_deref() == Some("skipped")
                && matches!(facts.validation_cell.as_deref(), Some("trip_setup_probe" | "trip_setup_discovery"))
                && connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM attempts a
                     JOIN trip_setup_operations old ON old.id=a.setup_operation_id AND old.validation_task_id=a.task_id
                     JOIN trip_project_state p ON p.project_id=old.project_id
                     WHERE a.id=?1 AND a.task_id=?2 AND old.state='superseded'
                       AND p.setup_operation_id<>old.id)",
                    params![facts.attempt_id, facts.task_id],
                    |r| r.get::<_, bool>(0),
                )?;
            recorded_restart_decision(facts, now, continue_allowed, valid_bound, superseded_setup)
        })
        .collect()
}

fn recorded_restart_decision(
    facts: RestartSessionFacts,
    now: chrono::DateTime<Utc>,
    continue_allowed: bool,
    valid_bound: bool,
    superseded_setup: bool,
) -> Result<DecisionExplanation> {
    let state = facts.candidate_state.as_deref().unwrap_or("missing");
    let result = facts.candidate_result.as_ref();
    let metadata = result.map(|result| &result.restart);
    let native_resume_forbidden = result
        .and_then(|result| result.get("native_resume_forbidden"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let due = metadata
        .and_then(|metadata| metadata.next_due_at.as_deref())
        .map(chrono::DateTime::parse_from_rfc3339)
        .transpose()
        .map_err(|_| anyhow::anyhow!("restart candidate next_due_at is malformed"))?;
    let replacement_failures = metadata.map(|metadata| metadata.replacement_failures);
    let incident = result.and_then(|result| result.get("startup_admission_reconciliation"));
    let recovery_id = incident.and_then(|value| value["recovery_id"].as_str());
    let bound_recovery = valid_bound && facts.unresolved_recovery;
    let capacity_deferrals = metadata.map(|metadata| metadata.capacity_deferrals);
    let admission_gate = facts.admission_gate(false);
    // A pending Continue preserves the fresh route but disables another request.
    let fresh_dispatch_valid = facts.session_status == "exited"
        && facts.task_access_gate(false).is_none()
        && facts.process_group_quiescent
        && !facts.unresolved_recovery
        && facts.attempt_status == "restart_parked"
        && facts.attention == "restart_parked";
    let (reason_code, disposition, evidence_state, owner, message, operation, enabled) = if facts
        .candidate_metadata_error
        .is_some()
    {
        (
            RestartGate::MetadataMalformed.reason_code(),
            DecisionDisposition::Held,
            DecisionEvidenceState::Uncertain,
            DecisionOwner::Service,
            facts
                .candidate_metadata_error
                .as_deref()
                .unwrap_or(RestartGate::MetadataMalformed.message()),
            "refresh_and_reconcile",
            false,
        )
    } else if matches!(state, "resumed" | "released_fresh_dispatch" | "cancelled")
        || (state == "skipped"
            && (facts.terminal() || superseded_setup)
            && facts.session_status == "exited"
            && facts.process_group_quiescent
            && !facts.unresolved_recovery)
    {
        (
            "restart.complete",
            DecisionDisposition::Terminal,
            DecisionEvidenceState::Satisfied,
            DecisionOwner::Service,
            facts
                .candidate_reason
                .as_deref()
                .unwrap_or("restart membership reached a terminal disposition"),
            "none",
            false,
        )
    } else if facts.attempt_status == "needs_recovery"
        && facts.attention == "needs_recovery"
        && !facts.unresolved_recovery
    {
        (
                "restart.ownership_reconciliation_required",
                DecisionDisposition::Held,
                DecisionEvidenceState::Uncertain,
                DecisionOwner::Service,
                "the attempt requires recovery, but this session has no bound recovery record; reconcile ownership before Continue. Ordinary task controls may still offer Cancel",
                "refresh_and_reconcile",
                false,
            )
    } else if bound_recovery {
        (
            "restart.recovery_required",
            DecisionDisposition::Held,
            DecisionEvidenceState::Uncertain,
            DecisionOwner::Human,
            "interrupted exact-resume delivery requires resolution of its bound recovery record",
            "resolve_recovery",
            true,
        )
    } else if replacement_failures.is_some_and(|count| count >= 3) {
        (
            RestartGate::ReplacementLimitReached.reason_code(),
            DecisionDisposition::Held,
            DecisionEvidenceState::Stale,
            DecisionOwner::Service,
            RestartGate::ReplacementLimitReached.message(),
            if fresh_dispatch_valid {
                "continue"
            } else {
                "resolve_recovery"
            },
            fresh_dispatch_valid && continue_allowed,
        )
    } else if incident.is_some_and(|value| {
        value["delivery"] == "proven_nondelivery_or_preflight" && value["authority"] == "stale"
    }) {
        (
            "restart.admission_authority_stale",
            DecisionDisposition::Held,
            DecisionEvidenceState::Stale,
            DecisionOwner::Service,
            "delivery was proven absent, but exact task or control authority changed before restart reconciliation",
            if fresh_dispatch_valid { "continue" } else { "refresh_and_reconcile" },
            fresh_dispatch_valid && continue_allowed,
        )
    } else if state == "admitting" {
        (
            "restart.admission_in_progress",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            "exact resume admission is durably owned and has no elapsed-time expiration",
            "wait_for_service",
            false,
        )
    } else if state == "pending_reconciliation" {
        (
            "restart.reconciliation_pending",
            DecisionDisposition::Waiting,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            "recorded process ownership must reconcile before any restart admission",
            "wait_for_service",
            false,
        )
    } else if facts.original_folder {
        let gate = RestartGate::OriginalFolderRetired;
        (
            gate.reason_code(),
            DecisionDisposition::Held,
            DecisionEvidenceState::Stale,
            gate.owner(),
            gate.message(),
            "refresh_and_reconcile",
            false,
        )
    } else if state == "queued_capacity"
        && facts.task_access_hold.is_none()
        && due.is_some_and(|due| due > now)
    {
        (
            "restart.capacity_deferred",
            DecisionDisposition::RetryDeferred,
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            facts
                .candidate_reason
                .as_deref()
                .unwrap_or("Exact resume is queued until its next capacity check."),
            "wait_for_capacity",
            false,
        )
    } else if matches!(state, "parked" | "queued_capacity" | "failed")
        && admission_gate.is_none()
        && facts.trip_readiness_error.is_none()
        && !native_resume_forbidden
    {
        if state == "queued_capacity" && facts.task_access_hold.is_none() {
            (
                "restart.queued_due",
                DecisionDisposition::Waiting,
                DecisionEvidenceState::Satisfied,
                DecisionOwner::Service,
                "the durable restart member is due for one serialized coordinator admission",
                "wait_for_service",
                false,
            )
        } else {
            (
                "restart.resumable_now",
                DecisionDisposition::Ready,
                DecisionEvidenceState::Satisfied,
                DecisionOwner::Human,
                if facts.task_access_hold == Some(RestartGate::ExplicitResumeRequired) {
                    RestartGate::ExplicitResumeRequired.message()
                } else {
                    "recorded facts permit a revalidated exact-resume request"
                },
                "restart_resume",
                true,
            )
        }
    } else if fresh_dispatch_valid
        && (native_resume_forbidden
            || matches!(state, "blocked" | "skipped")
            || matches!(admission_gate, Some(RestartGate::FreshOnlyRole)))
    {
        (
            "restart.fresh_dispatch_hold_releasable",
            DecisionDisposition::Held,
            DecisionEvidenceState::Satisfied,
            DecisionOwner::Human,
            "positive recorded quiescence permits only explicit release of the fresh-dispatch hold",
            "continue",
            continue_allowed,
        )
    } else if let Some(gate) = admission_gate {
        (
            gate.reason_code(),
            DecisionDisposition::Held,
            DecisionEvidenceState::Stale,
            gate.owner(),
            gate.message(),
            "refresh_and_reconcile",
            false,
        )
    } else if let Some(error) = facts.trip_readiness_error.as_deref() {
        (
            "restart.trip_not_ready",
            DecisionDisposition::Held,
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            error,
            "refresh_and_reconcile",
            false,
        )
    } else {
        (
            "restart.recovery_required",
            DecisionDisposition::Held,
            DecisionEvidenceState::Uncertain,
            DecisionOwner::Human,
            facts
                .candidate_reason
                .as_deref()
                .unwrap_or("restart ownership requires explicit recovery"),
            "resolve_recovery",
            false,
        )
    };
    let binding = DecisionActionBinding {
        project_id: Some(facts.project_id.clone()),
        task_id: Some(facts.task_id.clone()),
        attempt_id: Some(facts.attempt_id.clone()),
        session_id: Some(facts.session_id.clone()),
        role_generation_id: Some(facts.role_generation_id.clone()),
        recovery_id: if bound_recovery {
            recovery_id.map(str::to_owned)
        } else {
            None
        },
        expected_task_version: Some(facts.task_version),
        expected_project_version: Some(facts.project_version),
        settings_revision: Some(facts.configuration_revision),
        selected_checks_revision: Some(facts.selected_checks_revision),
        candidate_state: facts.candidate_state.clone(),
        plan_hash: facts.plan_hash.clone(),
        candidate_hash: facts.candidate_hash.clone(),
        ..DecisionActionBinding::default()
    };
    let primary = DecisionPrerequisite {
        code: reason_code.to_owned(),
        state: evidence_state,
        owner,
        evidence: serde_json::json!({
            "candidate_state":state,
            "replacement_failure_count":replacement_failures,
            "capacity_deferral_count":capacity_deferrals,
            "next_due_at":metadata.and_then(|metadata| metadata.next_due_at.as_deref()),
            "batch_operation_id":metadata.and_then(|metadata| metadata.batch.as_ref()).map(|batch| batch.operation_id.as_str()),
            "batch_membership":metadata.and_then(|metadata| metadata.batch.as_ref()).map(|batch| batch.membership),
            "process_group_quiescent":facts.process_group_quiescent,
            "attempt_status":facts.attempt_status.as_str(),
            "task_attention":facts.attention.as_str(),
            "unresolved_recovery":facts.unresolved_recovery,
        }),
        message: Some(message.to_owned()),
    };
    let ready = disposition == DecisionDisposition::Ready;
    Ok(DecisionExplanation {
        decision_schema: DECISION_SCHEMA_V1,
        reason_code: reason_code.to_owned(),
        disposition,
        subject: DecisionSubject {
            project_id: Some(facts.project_id),
            task_id: Some(facts.task_id),
            attempt_id: Some(facts.attempt_id),
            session_id: Some(facts.session_id),
            role_generation_id: Some(facts.role_generation_id),
            recovery_id: if bound_recovery { recovery_id.map(str::to_owned) } else { None },
        },
        observed_revision: DecisionObservedRevision {
            task_version: Some(facts.task_version),
            project_version: Some(facts.project_version),
            attempt_phase: Some(facts.phase),
            configuration_revision: Some(facts.configuration_revision),
            selected_checks_revision: Some(facts.selected_checks_revision),
            plan_hash: facts.plan_hash,
            candidate_hash: facts.candidate_hash,
        },
        primary_blocker: (!ready).then_some(primary.clone()),
        prerequisites: vec![primary],
        ownership: DecisionOwnership {
            owner,
            state: reason_code.to_owned(),
            binding: binding.clone(),
        },
        next_action: (operation != "none").then_some(DecisionNextAction {
            operation: operation.to_owned(),
            enabled,
            owner: if enabled { DecisionOwner::Human } else { owner },
            binding,
            accounting_note: Some(
                "Recorded restart status is descriptive; every action revalidates durable authority."
                    .to_owned(),
            ),
        }),
        control_policy: DecisionControlPolicy {
            allowed_controls: enabled.then(|| vec![operation.to_owned()]).unwrap_or_default(),
            disabled_reason_code: (!enabled).then_some(reason_code.to_owned()),
        },
    })
}

fn preview_session(
    facts: RestartSessionFacts,
    observation: SessionProcessObservation,
    restore_hold: bool,
    dispatch_enabled: bool,
    draining: bool,
) -> RestartPreviewSession {
    let explicit_approval = facts.lifecycle == "awaiting_review"
        || matches!(
            facts.phase.as_str(),
            "awaiting_plan_approval" | "awaiting_implementation_authorization"
        )
        || !facts.queue_open
        || !facts.controls_clear
        || (matches!(
            facts.attention.as_str(),
            "paused" | "needs_input" | "resume_failed"
        ) && !(facts.candidate_state.as_deref() == Some("failed")
            && facts.attention == "resume_failed"));
    let completed = facts.archived || matches!(facts.lifecycle.as_str(), "done" | "cancelled");
    let process_uncertain = matches!(&observation, SessionProcessObservation::Uncertain(_));
    let process_live = matches!(&observation, SessionProcessObservation::Live(_));
    let preparation_gate = facts.preparation_gate();
    let consumed_candidate = matches!(
        facts.candidate_state.as_deref(),
        Some("resumed" | "cancelled")
    );
    let current_running_cycle = facts.session_status == "running";

    let (
        classification,
        can_resume_now,
        could_resume_after_confirmed_shutdown,
        reason_code,
        primary,
    ) = if completed || (consumed_candidate && !current_running_cycle) {
        (
            RestartPreviewClassification::Complete,
            false,
            false,
            "restart.complete".to_owned(),
            preview_blocker(
                "restart.complete",
                DecisionEvidenceState::Satisfied,
                DecisionOwner::Service,
                "this session has no pending restart action",
                serde_json::json!({"candidate_state":facts.candidate_state.as_deref()}),
            ),
        )
    } else if restore_hold {
        (
            RestartPreviewClassification::Blocked,
            false,
            false,
            "restart.restore_hold_active".to_owned(),
            preview_blocker(
                "restart.restore_hold_active",
                DecisionEvidenceState::Pending,
                DecisionOwner::Human,
                "database restore reconciliation holds execution",
                serde_json::json!({"state":"attention_required"}),
            ),
        )
    } else if facts.unresolved_recovery || process_uncertain {
        let message = match &observation {
            SessionProcessObservation::Uncertain(reason) => reason.clone(),
            _ => "recorded process ownership remains unresolved".to_owned(),
        };
        (
            RestartPreviewClassification::Uncertain,
            false,
            false,
            "restart.process_evidence_uncertain".to_owned(),
            preview_blocker(
                "restart.process_evidence_uncertain",
                DecisionEvidenceState::Uncertain,
                DecisionOwner::Service,
                &message,
                serde_json::json!({"unresolved_recovery":facts.unresolved_recovery}),
            ),
        )
    } else if let Some(gate) = facts.task_access_gate(false) {
        preview_gate_outcome(gate, &facts)
    } else if explicit_approval
        && matches!(
            facts.session_status.as_str(),
            "launch_reserved" | "interrupt_requested"
        )
    {
        (
            RestartPreviewClassification::AwaitingApproval,
            false,
            false,
            "restart.awaiting_human_authority".to_owned(),
            preview_blocker(
                "restart.awaiting_human_authority",
                DecisionEvidenceState::Pending,
                DecisionOwner::Human,
                "workflow approval, task attention, queue, or manager control holds restoration",
                serde_json::json!({"phase":facts.phase.as_str(),"lifecycle":facts.lifecycle.as_str(),"attention":facts.attention.as_str(),"queue_paused":!facts.queue_open,"control_held":!facts.controls_clear}),
            ),
        )
    } else if matches!(
        facts.session_status.as_str(),
        "launch_reserved" | "interrupt_requested"
    ) {
        (
                RestartPreviewClassification::FreshOnly,
                false,
                false,
                "restart.not_captured_for_exact_resume".to_owned(),
                preview_blocker(
                    "restart.not_captured_for_exact_resume",
                    DecisionEvidenceState::Missing,
                    DecisionOwner::Service,
                    "launch-reserved and interrupt-requested sessions are not captured as exact restart intent",
                    serde_json::json!({"session_status":facts.session_status.as_str(),"launch_state":facts.launch_state.as_str()}),
                ),
            )
    } else if facts.candidate_state.is_some() && !consumed_candidate {
        let gate = if process_live {
            facts.potential_admission_gate()
        } else {
            facts.admission_gate(false)
        };
        if let Some(gate) = gate {
            preview_gate_outcome(gate, &facts)
        } else if let Some(error) = facts.trip_readiness_error.as_deref() {
            preview_trip_block(error)
        } else if process_live {
            (
                RestartPreviewClassification::Resumable,
                false,
                true,
                "restart.eligible_after_confirmed_shutdown".to_owned(),
                preview_blocker(
                    "restart.process_still_live",
                    DecisionEvidenceState::Pending,
                    DecisionOwner::Service,
                    "the exact process is live; admission requires later proven quiescence",
                    observation_evidence(&observation),
                ),
            )
        } else if !dispatch_enabled || draining {
            (
                RestartPreviewClassification::Blocked,
                false,
                false,
                "restart.service_dispatch_disabled".to_owned(),
                preview_blocker(
                    "restart.service_dispatch_disabled",
                    DecisionEvidenceState::Pending,
                    DecisionOwner::Service,
                    "the service is draining or dispatch is disabled",
                    serde_json::json!({"dispatch_enabled":dispatch_enabled,"draining":draining}),
                ),
            )
        } else {
            (
                RestartPreviewClassification::Resumable,
                true,
                false,
                "restart.resumable_now".to_owned(),
                preview_blocker(
                    "restart.resumable_now",
                    DecisionEvidenceState::Satisfied,
                    DecisionOwner::Human,
                    "current exact restart authority is established for revalidated admission",
                    serde_json::json!({"candidate_state":facts.candidate_state.as_deref()}),
                ),
            )
        }
    } else if let Some(gate) = preparation_gate {
        preview_gate_outcome(gate, &facts)
    } else if let Some(error) = facts.trip_readiness_error.as_deref() {
        preview_trip_block(error)
    } else if explicit_approval {
        (
            RestartPreviewClassification::AwaitingApproval,
            false,
            false,
            "restart.awaiting_human_authority".to_owned(),
            preview_blocker(
                "restart.awaiting_human_authority",
                DecisionEvidenceState::Pending,
                DecisionOwner::Human,
                "workflow approval, task attention, queue, or manager control holds restoration",
                serde_json::json!({"phase":facts.phase.as_str(),"lifecycle":facts.lifecycle.as_str(),"attention":facts.attention.as_str(),"queue_paused":!facts.queue_open,"control_held":!facts.controls_clear}),
            ),
        )
    } else if facts.session_status == "running" && process_live {
        (
                RestartPreviewClassification::Resumable,
                false,
                true,
                "restart.eligible_after_confirmed_shutdown".to_owned(),
                preview_blocker(
                    "restart.process_still_live",
                    DecisionEvidenceState::Pending,
                    DecisionOwner::Service,
                    "the live session could become eligible only after drain captures it and quiescence is proven",
                    observation_evidence(&observation),
                ),
            )
    } else if facts.session_status == "running" {
        (
            RestartPreviewClassification::Uncertain,
            false,
            false,
            "restart.database_process_mismatch".to_owned(),
            preview_blocker(
                "restart.database_process_mismatch",
                DecisionEvidenceState::Uncertain,
                DecisionOwner::Service,
                "the database reports running while fresh process evidence reports quiescence",
                observation_evidence(&observation),
            ),
        )
    } else {
        (
            RestartPreviewClassification::FreshOnly,
            false,
            false,
            "restart.not_captured".to_owned(),
            preview_blocker(
                "restart.not_captured",
                DecisionEvidenceState::Missing,
                DecisionOwner::Service,
                "this session has no durable exact restart candidate",
                serde_json::json!({"session_status":facts.session_status.as_str()}),
            ),
        )
    };

    let binding = DecisionActionBinding {
        project_id: Some(facts.project_id.clone()),
        task_id: Some(facts.task_id.clone()),
        attempt_id: Some(facts.attempt_id.clone()),
        session_id: Some(facts.session_id.clone()),
        role_generation_id: Some(facts.role_generation_id.clone()),
        expected_task_version: Some(facts.task_version),
        expected_project_version: Some(facts.project_version),
        settings_revision: Some(facts.configuration_revision),
        selected_checks_revision: Some(facts.selected_checks_revision),
        candidate_state: facts.candidate_state.clone(),
        plan_hash: facts.plan_hash.clone(),
        candidate_hash: facts.candidate_hash.clone(),
        ..DecisionActionBinding::default()
    };
    let mut prerequisites = preview_prerequisites(&facts, &observation, restore_hold);
    if !prerequisites.iter().any(|item| item.code == primary.code) {
        prerequisites.insert(0, primary.clone());
    }
    let owner = primary.owner;
    let primary_blocker = (!can_resume_now).then_some(primary);
    RestartPreviewSession {
        classification,
        can_resume_now,
        could_resume_after_confirmed_shutdown,
        decision: DecisionExplanation {
            decision_schema: DECISION_SCHEMA_V1,
            reason_code,
            disposition: match classification {
                RestartPreviewClassification::Resumable if can_resume_now => {
                    DecisionDisposition::Ready
                }
                RestartPreviewClassification::Resumable
                | RestartPreviewClassification::FreshOnly
                | RestartPreviewClassification::AwaitingApproval => DecisionDisposition::Waiting,
                RestartPreviewClassification::Blocked
                | RestartPreviewClassification::Uncertain => DecisionDisposition::Held,
                RestartPreviewClassification::Complete => DecisionDisposition::Terminal,
            },
            subject: DecisionSubject {
                project_id: Some(facts.project_id),
                task_id: Some(facts.task_id),
                attempt_id: Some(facts.attempt_id),
                session_id: Some(facts.session_id),
                role_generation_id: Some(facts.role_generation_id),
                recovery_id: None,
            },
            observed_revision: DecisionObservedRevision {
                task_version: Some(facts.task_version),
                project_version: Some(facts.project_version),
                attempt_phase: Some(facts.phase),
                configuration_revision: Some(facts.configuration_revision),
                selected_checks_revision: Some(facts.selected_checks_revision),
                plan_hash: facts.plan_hash,
                candidate_hash: facts.candidate_hash,
            },
            primary_blocker,
            prerequisites,
            ownership: DecisionOwnership {
                owner,
                state: if can_resume_now {
                    "exact_restart_authority_current"
                } else {
                    "preview_only_revalidation_required"
                }
                .to_owned(),
                binding: binding.clone(),
            },
            next_action: can_resume_now.then_some(DecisionNextAction {
                operation: "restart_resume".to_owned(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding,
                accounting_note: Some(
                    "Preview grants no authority; admission re-reads all facts before native resume."
                        .to_owned(),
                ),
            }),
            control_policy: DecisionControlPolicy {
                allowed_controls: can_resume_now
                    .then(|| vec!["restart_resume".to_owned()])
                    .unwrap_or_default(),
                disabled_reason_code: (!can_resume_now).then_some(
                    "restart.preview_requires_revalidation_or_prerequisite".to_owned(),
                ),
            },
        },
    }
}

fn preview_gate_outcome(
    gate: RestartGate,
    facts: &RestartSessionFacts,
) -> (
    RestartPreviewClassification,
    bool,
    bool,
    String,
    DecisionPrerequisite,
) {
    let classification = match gate {
        RestartGate::TerminalTask if facts.lifecycle == "awaiting_review" => {
            RestartPreviewClassification::AwaitingApproval
        }
        RestartGate::TerminalTask => RestartPreviewClassification::Complete,
        RestartGate::CurrentAttemptMissing
            if facts.lifecycle == "awaiting_review"
                || matches!(
                    facts.phase.as_str(),
                    "awaiting_plan_approval" | "awaiting_implementation_authorization"
                ) =>
        {
            RestartPreviewClassification::AwaitingApproval
        }
        RestartGate::QueueHeld
        | RestartGate::ControlHeld
        | RestartGate::AttentionHeld
        | RestartGate::TaskAccessChanged
        | RestartGate::ExplicitResumeRequired => RestartPreviewClassification::AwaitingApproval,
        RestartGate::CandidateUnavailable
            if matches!(
                facts.candidate_state.as_deref(),
                Some("skipped" | "released_fresh_dispatch")
            ) =>
        {
            RestartPreviewClassification::FreshOnly
        }
        RestartGate::CandidateUnavailable
        | RestartGate::OriginalFolderRetired
        | RestartGate::AttemptNotRunning
        | RestartGate::WorkflowPhaseUnsupported
        | RestartGate::MetadataMalformed
        | RestartGate::ReplacementLimitReached => RestartPreviewClassification::Blocked,
        RestartGate::NativeBindingUnavailable
        | RestartGate::NativeHistoryMissing
        | RestartGate::CurrentCapabilityMissing
        | RestartGate::IsolatedValidation
        | RestartGate::CurrentAttemptMissing
        | RestartGate::CurrentGenerationMissing
        | RestartGate::CurrentConfigurationMissing
        | RestartGate::ReviewDeliveryMissing
        | RestartGate::FreshOnlyRole => RestartPreviewClassification::FreshOnly,
    };
    let state = if matches!(
        classification,
        RestartPreviewClassification::AwaitingApproval
    ) {
        DecisionEvidenceState::Pending
    } else {
        DecisionEvidenceState::Stale
    };
    (
        classification,
        false,
        false,
        gate.reason_code().to_owned(),
        preview_blocker(
            gate.reason_code(),
            state,
            if matches!(
                classification,
                RestartPreviewClassification::AwaitingApproval
            ) {
                DecisionOwner::Human
            } else {
                gate.owner()
            },
            gate.message(),
            serde_json::json!({"candidate_state":facts.candidate_state.as_deref(),"session_status":facts.session_status.as_str(),"desired_running":facts.desired_running}),
        ),
    )
}

fn preview_trip_block(
    error: &str,
) -> (
    RestartPreviewClassification,
    bool,
    bool,
    String,
    DecisionPrerequisite,
) {
    (
        RestartPreviewClassification::Blocked,
        false,
        false,
        "restart.trip_not_ready".to_owned(),
        preview_blocker(
            "restart.trip_not_ready",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            error,
            serde_json::json!({"ready":false}),
        ),
    )
}

fn preview_prerequisites(
    facts: &RestartSessionFacts,
    observation: &SessionProcessObservation,
    restore_hold: bool,
) -> Vec<DecisionPrerequisite> {
    let review_authorized = if facts.candidate_state.is_some() {
        facts.admission_review_authorized
    } else {
        facts.preparation_review_delivered
    };
    let human_holds_clear = facts.queue_open
        && facts.task_access_gate(false).is_none()
        && facts.controls_clear
        && (matches!(facts.attention.as_str(), "none" | "restart_parked")
            || (facts.candidate_state.as_deref() == Some("failed")
                && facts.attention == "resume_failed"));
    vec![
        preview_blocker(
            "restart.restore_hold_absent",
            if restore_hold {
                DecisionEvidenceState::Pending
            } else {
                DecisionEvidenceState::Satisfied
            },
            DecisionOwner::Human,
            "database restore execution hold",
            serde_json::json!({"active":restore_hold}),
        ),
        preview_blocker(
            "restart.process_quiescence",
            match observation {
                SessionProcessObservation::Quiescent(_) => DecisionEvidenceState::Satisfied,
                SessionProcessObservation::Live(_) => DecisionEvidenceState::Pending,
                SessionProcessObservation::Uncertain(_) => DecisionEvidenceState::Uncertain,
            },
            DecisionOwner::Service,
            "fresh process evidence is a snapshot and must be revalidated at admission",
            observation_evidence(observation),
        ),
        preview_blocker(
            "restart.capture",
            if facts.candidate_state.is_some() {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Missing
            },
            DecisionOwner::Service,
            "durable restart capture",
            serde_json::json!({"candidate_state":facts.candidate_state.as_deref(),"candidate_source":facts.candidate_source.as_deref()}),
        ),
        preview_blocker(
            "restart.native_history",
            if facts.native_history {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Missing
            },
            DecisionOwner::Provider,
            "same-generation native history",
            serde_json::json!({"present":facts.native_history}),
        ),
        preview_blocker(
            "restart.current_supported_capability",
            if facts.current_capability && facts.capability_identity {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Stale
            },
            DecisionOwner::Human,
            "current Supported evidence for the frozen capability identity",
            serde_json::json!({"supported":facts.current_capability,"identity_recorded":facts.capability_identity}),
        ),
        preview_blocker(
            "restart.latest_attempt_and_generation",
            if facts.latest_attempt && facts.latest_generation {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Stale
            },
            DecisionOwner::Service,
            "latest attempt and role generation",
            serde_json::json!({"latest_attempt":facts.latest_attempt,"latest_generation":facts.latest_generation,"attempt_status":facts.attempt_status.as_str(),"generation_status":facts.generation_status.as_str()}),
        ),
        preview_blocker(
            "restart.current_configuration",
            if facts.current_configuration {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Stale
            },
            DecisionOwner::Human,
            "exact saved role configuration authority",
            serde_json::json!({"current":facts.current_configuration,"configuration_revision":facts.configuration_revision}),
        ),
        preview_blocker(
            "restart.review_delivery",
            if review_authorized {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Missing
            },
            DecisionOwner::Service,
            "role review delivery authority",
            serde_json::json!({"authorized":review_authorized,"role":facts.role.as_str()}),
        ),
        preview_blocker(
            "restart.trip_readiness",
            if facts.trip_readiness_error.is_none() {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Stale
            },
            DecisionOwner::Human,
            facts
                .trip_readiness_error
                .as_deref()
                .unwrap_or("current TRIP workflow readiness is established"),
            serde_json::json!({"ready":facts.trip_readiness_error.is_none()}),
        ),
        preview_blocker(
            "restart.human_and_queue_holds",
            if human_holds_clear {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Pending
            },
            DecisionOwner::Human,
            "project queue and manager controls",
            serde_json::json!({"queue_paused":!facts.queue_open,"control_held":!facts.controls_clear,"attention":facts.attention.as_str()}),
        ),
        preview_blocker(
            "restart.provider_authentication_and_reset",
            DecisionEvidenceState::Unknown,
            DecisionOwner::Provider,
            "provider authentication and reset limits are not probed by preview",
            serde_json::json!({"evaluated":false}),
        ),
        preview_blocker(
            "restart.launch_preflight",
            DecisionEvidenceState::Unknown,
            DecisionOwner::Service,
            "launch-time preflight is intentionally not executed by preview",
            serde_json::json!({"evaluated":false}),
        ),
    ]
}

fn observation_evidence(observation: &SessionProcessObservation) -> serde_json::Value {
    match observation {
        SessionProcessObservation::Quiescent(evidence)
        | SessionProcessObservation::Live(evidence) => evidence.clone(),
        SessionProcessObservation::Uncertain(reason) => {
            serde_json::json!({"state":"uncertain","reason":reason})
        }
    }
}

fn preview_blocker(
    code: &str,
    state: DecisionEvidenceState,
    owner: DecisionOwner,
    message: &str,
    evidence: serde_json::Value,
) -> DecisionPrerequisite {
    DecisionPrerequisite {
        code: code.to_owned(),
        state,
        owner,
        evidence,
        message: Some(message.to_owned()),
    }
}
