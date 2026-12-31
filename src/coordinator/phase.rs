use super::failure_containment::{subject_failure, StepEffect, SubjectStep};
use super::{
    active_attempts_from_connection, advance_manager_boundary, approval_wait_message,
    blocked_check_on, check_display_name, check_failure_hold, consume_completed_checks,
    consume_completed_handoff, dispatch_or_resume_manager, dispatch_or_resume_retained_role,
    evaluate_attempt, file_wait_message, implementation_lane_waiting, latest_rework_feedback,
    planning_explorer_evidence_notice, provider_hold_wait, publish_check_hold,
    publish_check_safety_hold, queue_manager_notice, queue_manager_notice_on,
    quiesce_manager_for_obligation, retired_workspace_decision, settle_selected_check_result,
    waiting, Attempt, AttemptAdvance, AttentionHold, ChecksSelection, HandoffSelection,
    ImplementationSelection, PlanningSelection, TaskApproval, YieldedLaneWriterState,
    CANDIDATE_FROZEN_NOTICE, CONFORMANCE_NOTICE, FINAL_EXPLORER_NOTICE, INTEGRATION_READY_NOTICE,
};
use crate::checks::{CheckChanged, CheckFilesUnavailable};
use crate::domain::RoleKind;
use crate::operations::Application;
use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

pub(super) fn advance_task_approval(
    app: &Application,
    attempt: &Attempt,
    approval: TaskApproval,
) -> Result<serde_json::Value> {
    use crate::domain::{HumanCommand, TripHumanAction};
    let operation_id = uuid::Uuid::new_v4().to_string();
    let (command, authority) = match approval {
        TaskApproval::Plan(plan_hash, authority) => (
            HumanCommand::ApprovePlan {
                operation_id,
                task_id: attempt.task_id.clone(),
                attempt_id: attempt.id.clone(),
                expected_version: attempt.task_version,
                plan_hash,
            },
            authority,
        ),
        TaskApproval::Implementation(plan_hash, authority) => (
            HumanCommand::Trip {
                operation_id,
                action: TripHumanAction::AuthorizeImplementation {
                    task_id: attempt.task_id.clone(),
                    attempt_id: attempt.id.clone(),
                    expected_task_version: attempt.task_version,
                    plan_hash,
                },
            },
            authority,
        ),
    };
    // Run the existing exact-plan transitions independently. Revocation can
    // win either race, including between plan approval and permission to edit.
    let result = crate::workflow::execute_authorized(app, &attempt.id, &command, &authority)?;
    Ok(serde_json::json!({
        "action":result.state,"attempt_id":attempt.id,"operation_id":result.operation_id,
        "authority":"task_access"
    }))
}

pub(super) fn advance_planning(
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
                let decision =
                    evaluate_attempt(&transaction, &app.store.compatibility_bundles, &current)?;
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

pub(super) fn advance_implementation(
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

pub(super) fn advance_checks(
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
                    if let (Some(retired), Some(candidate)) = (
                        error.downcast_ref::<crate::checks::CheckWorkspaceRetired>(),
                        attempt.candidate_hash.as_deref(),
                    ) {
                        let mut db = app.store.lock()?;
                        let read = db.transaction()?;
                        let proven = retired.matches_trip_refusal(
                            &read,
                            &app.store.compatibility_bundles,
                            &attempt.id,
                            candidate,
                            &check_id,
                            &launch.0,
                            &observed,
                        )?;
                        read.commit()?;
                        if proven {
                            // Publishing a retry prompt would require live access to the retired workspace.
                            return Ok(retired_workspace_decision(attempt, Vec::new()).legacy);
                        }
                    }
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

pub(super) fn final_handoff_notice(connection: &Connection, attempt: &Attempt) -> Result<String> {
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

pub(super) fn advance_handoff(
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

pub(super) fn eligible_manager_transition(
    connection: &Connection,
    attempt: &Attempt,
    target: &str,
) -> Result<Option<(String, String)>> {
    current_manager_transition(connection, attempt, target, true)
}

pub(super) fn current_manager_transition(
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
