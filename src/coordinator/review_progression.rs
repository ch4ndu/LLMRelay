use super::{
    blocked_attempt_decision, profile_change_decision, provider_hold_decision, provider_hold_wait,
    ready_attempt_decision, record_attention_hold, role_dispatch_decision,
    running_result_session_on, unless_provider_held, Attempt, AttemptAdvance, AttemptDecision,
    AttemptDecisionFlow, AttentionHold, ReviewAction, ReviewSelection, TargetStep,
};
use crate::domain::{
    DecisionDisposition, DecisionEvidenceState, DecisionOwner, DecisionPrerequisite, RoleKind,
};
use crate::operations::Application;
use crate::workflow::task_access;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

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

pub(super) fn evaluate_review(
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

pub(super) fn advance_review(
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
    let limited_revision = kind == "plan"
        && matches!(observed.2.as_str(), "needs_rework" | "request_changes")
        && task_access::LimitedAccess::linked(&read, &attempt.id)?;
    let access = if kind == "plan" && (observed.2 == "needs_rework" || limited_revision) {
        let plan = attempt
            .plan_hash
            .as_deref()
            .context("Missing reviewed plan.")?;
        if let Some(authority) = task_access::PlanAuthority::select(
            &read,
            &app.store.compatibility_bundles,
            &attempt.id,
            plan,
            task_access::PlanStep::Revision,
        )? {
            let target = if limited_revision {
                authority.inspect(app)?;
                crate::trip::verify_policy_files(&read, &attempt.id)?;
                Some(crate::workflow::target_admission::Proof::read(
                    &app.store,
                    &attempt.id,
                    TargetStep::FreshWork,
                )?)
            } else {
                None
            };
            Some((
                authority,
                plan,
                crate::workspace::admission::Inspected::read(&read, &attempt.id)?,
                target,
            ))
        } else {
            None
        }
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
        Some((authority, plan, workspace, target))
            if authority.matches_result(&request_id, &result_id)
                && authority.current(
                    &transaction,
                    &app.store.compatibility_bundles,
                    &attempt.id,
                    plan,
                    task_access::PlanStep::Revision,
                )? =>
        {
            workspace.recheck(&transaction)?;
            if let Some(target) = target {
                target.recheck(&transaction, &attempt.id, TargetStep::FreshWork)?;
                crate::trip::require_attempt_ready_state(&transaction, &attempt.id, None)?;
            }
            Some(authority)
        }
        _ => None,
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
    let needs_decision =
        (verdict == "needs_rework" || limited_revision) && plan_revision_grant.is_none();
    transaction.execute(
        "UPDATE tasks SET version=version+1,
         attention=CASE
           WHEN ?1 AND attention NOT IN ('paused','pause_requested','needs_recovery')
             THEN 'needs_input'
           ELSE attention
         END,
         updated_at=?2 WHERE id=?3",
        params![
            needs_decision || repair_held || (recheck && clearing),
            now,
            attempt.task_id
        ],
    )?;
    if needs_decision {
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
    if let Some(authority) = plan_revision_grant {
        detail["plan_revision_grant_id"] = authority.grant().into();
        authority.record(&mut detail);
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
