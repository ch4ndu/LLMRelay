use super::*;
use crate::delivery::target::gate::{self, Status, Step};

pub(super) fn single_hold(
    db: &Connection,
    attempt: &str,
    step: &SingleAgentStep,
) -> Option<Status> {
    let step = match step {
        SingleAgentStep::Dispatch => Step::InitialWork,
        SingleAgentStep::Resume => Step::FreshWork,
        _ => return None,
    };
    match gate::poll(db, attempt, step) {
        Status::Ordinary | Status::FinishRound | Status::CheckApproval => None,
        status => Some(status),
    }
}

fn next(advance: &AttemptAdvance) -> Option<Step> {
    match advance {
        AttemptAdvance::Review(ReviewSelection {
            kind,
            action: ReviewAction::Dispatch,
            ..
        }) => Some(match *kind {
            "code" => Step::CodeReview,
            "final" => Step::FinalReview,
            _ => Step::InitialWork,
        }),
        AttemptAdvance::DispatchExplorer { .. }
        | AttemptAdvance::TaskApproval(_)
        | AttemptAdvance::Planning(PlanningSelection::DispatchManager)
        | AttemptAdvance::Implementation(
            ImplementationSelection::DispatchManager
            | ImplementationSelection::DispatchImplementer
            | ImplementationSelection::DispatchLane { .. }
            | ImplementationSelection::DispatchIntegration { .. },
        ) => Some(Step::InitialWork),
        AttemptAdvance::Checks(
            ChecksSelection::DispatchConformanceManager
            | ChecksSelection::DispatchFinalExplorerManager,
        )
        | AttemptAdvance::Handoff(HandoffSelection::DispatchManager) => Some(Step::FreshWork),
        _ => None,
    }
}

fn reason(status: Status) -> &'static str {
    match status {
        Status::Ordinary => "Check the workspace, any parked originals and task access. Refresh the task before retrying.",
        Status::Unknown => "Check the registered project and both local branches.",
        Status::Pending => "Resolve the pending target operation before continuing.",
        Status::Diverged => "The target diverged. Review a linked revision.",
        Status::Held => "Inspect the held target decision and choose the current task.",
        _ => "Choose Finish typing in Watch or Release keyboard control in cmux. Choose Pause now and wait for the task to pause. Detach any open pane and close the task workspace in cmux. Open Target changes.",
    }
}

pub(super) fn hold(attempt: &Attempt, status: Status) -> AttemptDecision {
    let action = if status == Status::Changed && attempt.candidate_hash.is_none() {
        "The target changed. If there is no review to compare, pause the task or cancel it and start a new task on the current target."
    } else {
        reason(status)
    };
    let mut decision = blocked_attempt_decision(
        attempt,
        "workflow.target_review_required",
        DecisionDisposition::Held,
        DecisionEvidenceState::Pending,
        DecisionOwner::Human,
        serde_json::json!({"candidate_hash":attempt.candidate_hash}),
        Some(action.into()),
        Vec::new(),
        serde_json::json!({"action":"held","for":"target_review","attempt_id":attempt.id}),
        AttemptDecisionFlow::Skip,
        None,
        Vec::new(),
    );
    decision.advance = AttemptAdvance::TargetHold;
    decision
}

pub(super) fn observe(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    attempt: &Attempt,
    decision: &mut AttemptDecision,
) -> Result<()> {
    let mut step = next(&decision.advance);
    if matches!(
        &decision.advance,
        AttemptAdvance::Review(ReviewSelection {
            kind: "plan",
            action: ReviewAction::Dispatch,
            ..
        })
    ) && gate::latest_relevant(db, &attempt.id, Some("plan"))?.is_some()
    {
        step = Some(Step::FreshWork);
    }
    let status = gate::poll(db, &attempt.id, step.unwrap_or(Step::FreshWork));
    if let AttemptAdvance::Review(ReviewSelection {
        kind,
        action: ReviewAction::Dispatch,
        ..
    }) = &decision.advance
    {
        if let Some(id) = reserved(db, &attempt.id, kind)? {
            match crate::operations::target_admission::review(db, bundles, &attempt.id, &id) {
                Ok(()) => return Ok(()),
                Err(error) if gate::held(&error) => *decision = hold(attempt, status),
                Err(error) => return Err(error),
            }
            return Ok(());
        }
    }
    if status == Status::Ordinary {
        return Ok(());
    }
    if step.is_some() && !matches!(status, Status::FinishRound | Status::CheckApproval) {
        *decision = hold(attempt, status);
    } else if status != Status::CheckApproval {
        decision
            .explanation
            .prerequisites
            .push(attempt_prerequisite(
                "workflow.target_review_pending",
                DecisionEvidenceState::Pending,
                DecisionOwner::Human,
                serde_json::json!({"candidate_hash":attempt.candidate_hash}),
                Some(reason(status).into()),
            ));
    }
    Ok(())
}

fn reserved(db: &Connection, attempt: &str, kind: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT id FROM review_requests WHERE attempt_id=?1 AND review_kind=?2
         AND delivery_state='reserved'",
            params![attempt, kind],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn settle(app: &Application, attempt: &Attempt) -> Result<Option<serde_json::Value>> {
    if let Some(kind) = attempt.phase.strip_suffix("_review") {
        let observed = reserved(&*app.store.lock()?, &attempt.id, kind)?;
        if let Some(id) = observed {
            return release_unlaunched(app, attempt, kind, &id);
        }
    }
    Ok(
        quiesce_manager_for_obligation(app, attempt, "target_review")?
            .filter(|value| value["signal_attempted"] == true),
    )
}

fn release_unlaunched(
    app: &Application,
    attempt: &Attempt,
    kind: &str,
    id: &str,
) -> Result<Option<serde_json::Value>> {
    let mut db = app.store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if reserved(&tx, &attempt.id, kind)?.as_deref() != Some(id)
        || !crate::review::reservation_current(&tx, &attempt.id, id, kind)?
    {
        return Ok(None);
    }
    match crate::operations::target_admission::review(
        &tx,
        &app.store.compatibility_bundles,
        &attempt.id,
        id,
    ) {
        Ok(()) => return Ok(None),
        Err(error) if gate::held(&error) => {}
        Err(error) => return Err(error),
    }
    if tx.execute(
        "UPDATE review_requests SET delivery_state='nondelivered',
           ambiguity_state='proven_nondelivery',updated_at=?3
         WHERE id=?1 AND attempt_id=?2 AND delivery_state='reserved'
           AND session_id IS NULL AND role_generation_id IS NULL AND replacement_of IS NULL
           AND budget_spent_at IS NULL AND verdict IS NULL AND ambiguity_state='none'
           AND rowid=(SELECT max(rowid) FROM review_requests WHERE attempt_id=?2)
           AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=?2 AND state='issued')
           AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?2 AND status='launch_reserved')
           AND EXISTS(SELECT 1 FROM attempts WHERE id=?2 AND
             CASE review_requests.review_kind WHEN 'plan' THEN plan_hash ELSE candidate_hash END
             =review_requests.candidate_hash)
           AND NOT EXISTS(SELECT 1 FROM target_frozen_attempts WHERE id=?2)",
        params![id, attempt.id, Utc::now().to_rfc3339()],
    )? == 1 {
        tx.commit()?;
        return Ok(Some(serde_json::json!({"action":"review_not_dispatched","request_id":id})));
    }
    Ok(None)
}
