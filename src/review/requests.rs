use super::{replacement, require_review_input, review_prompt, ReviewDispatch, ReviewService};
use crate::delivery::target::gate::{self, Step};
use crate::operations::target_admission;
use crate::store::Store;
use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

impl ReviewService {
    pub fn reserve_request(
        &self,
        attempt_id: &str,
        kind: &str,
        prompt: &str,
        handoff: serde_json::Value,
    ) -> Result<ReviewDispatch> {
        self.reserve_request_inner(attempt_id, kind, prompt, handoff, false)
    }

    pub(crate) fn reserve_switch_request(
        &self,
        attempt_id: &str,
        kind: &str,
        prompt: &str,
        handoff: serde_json::Value,
    ) -> Result<ReviewDispatch> {
        self.reserve_request_inner(attempt_id, kind, prompt, handoff, true)
    }

    fn reserve_request_inner(
        &self,
        attempt_id: &str,
        kind: &str,
        prompt: &str,
        handoff: serde_json::Value,
        switch_dispatch: bool,
    ) -> Result<ReviewDispatch> {
        let role = match kind {
            "plan" => crate::domain::RoleKind::PlanReviewer,
            "code" => crate::domain::RoleKind::CodeReviewer,
            "final" => crate::domain::RoleKind::FinalReviewer,
            _ => bail!("invalid review kind"),
        };
        if prompt.trim().is_empty()
            || prompt.len() > 256 * 1024
            || !handoff.is_object()
            || serde_json::to_vec(&handoff)?.len() > 256 * 1024
        {
            bail!("review prompt and structured handoff are required")
        }
        if kind != "plan" {
            crate::delivery::round::live(&self.store, attempt_id)?;
        }
        let step = match kind {
            "code" => Step::CodeReview,
            "final" => Step::FinalReview,
            _ => Step::InitialWork,
        };
        // Existing deliveries must remain readable even if inspection fails.
        let active = self.store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1 AND review_kind=?2
             AND delivery_state IN ('reserved','launching','delivered','ambiguous'))",
            params![attempt_id, kind],
            |r| r.get::<_, bool>(0),
        )?;
        let mut permit = if active {
            None
        } else {
            gate::prepare(&self.store, attempt_id, step)?
        };
        let inspected = if permit.is_some() {
            crate::trip::ReviewerInspection::read(&self.store, attempt_id, role)?
        } else {
            None
        };
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if kind != "plan" {
            crate::delivery::round::require(&transaction, attempt_id)?;
        }
        if switch_dispatch {
            crate::store::require_switch_dispatch_unpaused(&transaction, attempt_id)?;
        }
        if let Some(request) = replacement::pending(&transaction, attempt_id, kind)? {
            if switch_dispatch || request.handoff != handoff || request.prompt != prompt {
                bail!("The replacement must use the exact saved review handoff.")
            }
            return Ok(request);
        }
        let candidate:Option<String>=transaction.query_row("SELECT CASE WHEN ?1='plan' THEN plan_hash ELSE candidate_hash END FROM attempts WHERE id=?2",params![kind,attempt_id],|row|row.get(0))?;
        let candidate = candidate.ok_or_else(|| anyhow!("review candidate is not frozen"))?;
        let existing=transaction.query_row(
            "SELECT id,prompt_hash,handoff_hash,delivery_state,prompt_text,handoff_json FROM review_requests WHERE attempt_id=?1 AND review_kind=?2 AND delivery_state IN ('reserved','launching','delivered','ambiguous')",
            params![attempt_id,kind],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,Option<String>>(4)?,row.get::<_,Option<String>>(5)?))).optional()?;
        // Decided before any reviewer binding can change: in the final repair
        // round a code review runs only as the receipt's dedicated recheck,
        // including one that is already launching, delivered or ambiguous.
        let mut retained_recheck = false;
        if kind == "code" {
            if switch_dispatch
                && transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE attempt_id=?1)",
                    [attempt_id],
                    |row| row.get::<_, bool>(0),
                )?
            {
                bail!("A dedicated recheck cannot switch reviewers.")
            }
            match final_repair_code_review_binding(
                &transaction,
                Some(&self.store.compatibility_bundles),
                attempt_id,
                existing
                    .as_ref()
                    .map(|request| (request.0.as_str(), request.3 != "reserved")),
            )? {
                RecheckBinding::Held(reason) => {
                    let released = hold_final_repair_recheck(
                        &transaction,
                        attempt_id,
                        &reason,
                        &Utc::now().to_rfc3339(),
                    )?;
                    transaction.commit()?;
                    if let Some(request_id) = released {
                        return Err(ReleasedRecheck { request_id, reason }.into());
                    }
                    bail!("final-repair recheck held: {reason}")
                }
                RecheckBinding::Retained => retained_recheck = true,
                RecheckBinding::Ordinary => {}
            }
        }
        if existing.is_none() {
            anyhow::ensure!(!active, gate::Held);
            if let Some(proof) = &permit {
                use anyhow::Context;
                proof
                    .recheck(&transaction, attempt_id, step)
                    .context(gate::Held)?;
                if kind == "plan"
                    && gate::latest_relevant(&transaction, attempt_id, Some("plan"))?.is_some()
                {
                    gate::ordinary(&transaction, attempt_id, Step::FreshWork)?;
                }
            }
        }
        // Before a reviewer session exists for this request, the reviewer
        // moves to its newest activated profile; a request is never launched
        // for reviewer settings that were replaced. The dedicated recheck
        // keeps its receipt's retained reviewer instead.
        if !retained_recheck
            && existing
                .as_ref()
                .is_none_or(|request| request.3 == "reserved")
        {
            let now = Utc::now().to_rfc3339();
            let boundary = if let Some(proof) = permit.as_mut().filter(|_| existing.is_none()) {
                proof.materialize_reviewer(
                    &transaction,
                    &self.store.compatibility_bundles,
                    inspected,
                    &now,
                )?
            } else {
                crate::trip::materialize_read_only_profile(
                    &transaction,
                    &self.store.compatibility_bundles,
                    attempt_id,
                    role,
                    &now,
                )?
            };
            if let crate::trip::ReadOnlyProfileBoundary::Pending { message, .. } = boundary {
                bail!("reviewer profile change pending: {message}")
            }
        }
        if let Some((id, stored_prompt, stored_handoff, state, prompt_text, handoff_json)) =
            existing
        {
            if stored_prompt != crate::store::json_hash(&prompt)?
                || stored_handoff != crate::store::json_hash(&handoff)?
            {
                bail!("active review request must resume with identical prompt and handoff")
            }
            transaction.commit()?;
            return Ok(ReviewDispatch {
                request_id: id,
                attempt_id: attempt_id.into(),
                role,
                candidate_hash: candidate,
                prompt: prompt_text.unwrap_or_else(|| prompt.into()),
                handoff: handoff_json
                    .map(|value| serde_json::from_str(&value))
                    .transpose()?
                    .unwrap_or(handoff),
                state,
            });
        }
        if !crate::workflow::progression::has_capacity(&transaction, attempt_id, 1)? {
            let now = Utc::now().to_rfc3339();
            transaction.execute(
                "UPDATE tasks SET attention='needs_review_budget',version=version+1,updated_at=?1
                WHERE id=(SELECT task_id FROM attempts WHERE id=?2) AND attention='none'",
                params![now, attempt_id],
            )?;
            transaction.commit()?;
            bail!(
                "The task review limit is exhausted. Increase the limit or decide how to proceed."
            )
        }
        if kind == "code" {
            let now = Utc::now().to_rfc3339();
            match final_repair_recheck_lane(
                &transaction,
                attempt_id,
                &candidate,
                prompt,
                &handoff,
                &now,
            )? {
                RecheckLane::Ordinary => {}
                RecheckLane::Dispatch(request_id, state) => {
                    target_admission::bind_review(
                        &transaction,
                        &self.store.compatibility_bundles,
                        attempt_id,
                        &request_id,
                        permit,
                    )?;
                    transaction.commit()?;
                    return Ok(ReviewDispatch {
                        request_id,
                        attempt_id: attempt_id.into(),
                        role,
                        candidate_hash: candidate,
                        prompt: prompt.into(),
                        handoff,
                        state,
                    });
                }
                RecheckLane::Closed => {
                    transaction.commit()?;
                    bail!("the final-repair recheck ended without a verdict; the attempt has no further code review")
                }
            }
        }
        if !review_available(&transaction, attempt_id, kind)? {
            let now = Utc::now().to_rfc3339();
            transaction.execute("UPDATE tasks SET attention='needs_review_budget',version=version+1,updated_at=?1 WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",params![now,attempt_id])?;
            transaction.execute(
                "UPDATE attempts SET status='needs_input',updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            transaction.commit()?;
            bail!("review budget exhausted")
        }
        let id = insert_review_request(
            &transaction,
            attempt_id,
            kind,
            &candidate,
            prompt,
            &handoff,
            &Utc::now().to_rfc3339(),
        )?;
        target_admission::bind_review(
            &transaction,
            &self.store.compatibility_bundles,
            attempt_id,
            &id,
            permit,
        )?;
        transaction.commit()?;
        Ok(ReviewDispatch {
            request_id: id,
            attempt_id: attempt_id.into(),
            role,
            candidate_hash: candidate,
            prompt: prompt.into(),
            handoff,
            state: "reserved".into(),
        })
    }

    pub fn bind_delivery(
        &self,
        request_id: &str,
        session_id: &str,
        generation_id: &str,
        settings_revision: i64,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (attempt,kind,spent):(String,String,Option<String>)=transaction.query_row("SELECT attempt_id,review_kind,budget_spent_at FROM review_requests WHERE id=?1 AND delivery_state='launching' AND role_generation_id=?2 AND session_id=?3 AND settings_revision=?4",params![request_id,generation_id,session_id,settings_revision],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        transaction.execute("UPDATE review_requests SET delivery_state='delivered',budget_spent_at=COALESCE(budget_spent_at,?1),updated_at=?1 WHERE id=?2 AND delivery_state='launching'",params![now,request_id])?;
        if final_repair_recheck_request(&transaction, request_id)? {
            spend_final_repair_recheck(&transaction, request_id, &now)?;
        } else if spent.is_none() {
            transaction.execute(
                "UPDATE review_budgets SET spent=spent+1 WHERE attempt_id=?1 AND review_kind=?2",
                params![attempt, kind],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn bind_launch_intent(
        &self,
        request_id: &str,
        session_id: &str,
        generation_id: &str,
        settings_revision: i64,
    ) -> Result<()> {
        let mut db = self.store.lock()?;
        let connection = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt: String = connection
            .query_row(
                "SELECT attempt_id FROM review_requests WHERE id=?1",
                [request_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(gate::Held)?;
        let bundles = &self.store.compatibility_bundles;
        target_admission::review(&connection, bundles, &attempt, request_id)?;
        if gate::pin(&connection, bundles, &attempt)?.is_some() {
            require_review_input(
                &connection,
                request_id,
                session_id,
                generation_id,
                settings_revision,
            )?;
        }
        let now = Utc::now().to_rfc3339();
        if final_repair_recheck_request(&connection, request_id)? {
            bail!("A dedicated recheck must resume the retained reviewer through native dispatch.")
        }
        if connection.query_row(
            "SELECT replacement_of IS NOT NULL FROM review_requests WHERE id=?1",
            [request_id],
            |row| row.get::<_, bool>(0),
        )? {
            replacement::bind(
                &connection,
                &self.store.compatibility_bundles,
                request_id,
                session_id,
                generation_id,
                settings_revision,
                &now,
            )?;
        }
        // Lineage guard: the launch must use the reviewer settings the attempt
        // is bound to now, not a revision replaced after the request was made.
        let changed = connection.execute(
            "UPDATE review_requests SET role_generation_id=?1,session_id=?2,settings_revision=?3,
               delivery_state='launching',ambiguity_state='none',updated_at=?4
             WHERE id=?5 AND delivery_state IN ('reserved','nondelivered')
               AND (delivery_state='reserved' OR ambiguity_state='proven_nondelivery')
               AND budget_spent_at IS NULL
               AND NOT EXISTS(SELECT 1 FROM review_requests newer
                 WHERE newer.attempt_id=review_requests.attempt_id AND newer.review_kind=review_requests.review_kind
                   AND newer.rowid>review_requests.rowid)
               AND NOT EXISTS(SELECT 1 FROM trip_attempt_profiles ap
                 WHERE ap.attempt_id=review_requests.attempt_id
                   AND ap.role=CASE review_requests.review_kind WHEN 'plan' THEN 'plan_reviewer'
                     WHEN 'code' THEN 'code_reviewer' WHEN 'final' THEN 'final_verifier' END
                   AND ap.settings_revision!=?3)",
            params![generation_id,session_id,settings_revision,now,request_id],
        )?;
        if changed != 1 {
            bail!("review request is not available for this launch intent")
        }
        connection.commit()?;
        Ok(())
    }

    pub fn mark_delivery_failure(
        &self,
        request_id: &str,
        session_id: Option<&str>,
        ambiguous: bool,
        reason: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (attempt, kind, candidate, spent_at, initial, extension, spent_before): (
            String,
            String,
            String,
            Option<String>,
            i64,
            i64,
            i64,
        ) = transaction.query_row(
            "SELECT r.attempt_id,r.review_kind,r.candidate_hash,r.budget_spent_at,
                    b.initial_allowance,b.extension_allowance,b.spent
             FROM review_requests r JOIN review_budgets b
               ON b.attempt_id=r.attempt_id AND b.review_kind=r.review_kind
             WHERE r.id=?1",
            params![request_id],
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
        let (state, bound_session): (String, Option<String>) = transaction.query_row(
            "SELECT delivery_state,session_id FROM review_requests WHERE id=?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if let (Some(bound), Some(supplied)) = (bound_session.as_deref(), session_id) {
            if bound != supplied {
                bail!("This review belongs to a different session. Check the request status.")
            }
        }
        let session_id = session_id.or(bound_session.as_deref());
        if (ambiguous && state == "ambiguous") || (!ambiguous && state == "nondelivered") {
            return Ok(());
        }
        if !matches!(state.as_str(), "reserved" | "launching" | "delivered")
            || (!ambiguous && spent_at.is_some())
        {
            bail!("This delivery is settled or requires recovery. Check the request status.")
        }
        let recheck = final_repair_recheck_request(&transaction, request_id)?;
        if ambiguous && recheck {
            spend_final_repair_recheck(&transaction, request_id, &now)?;
        } else if ambiguous && spent_at.is_none() {
            transaction.execute(
                "UPDATE review_budgets SET spent=spent+1 WHERE attempt_id=?1 AND review_kind=?2",
                params![attempt, kind],
            )?;
        }
        transaction.execute("UPDATE review_requests SET session_id=COALESCE(?1,session_id),delivery_state=?2,ambiguity_state=?3,budget_spent_at=CASE WHEN ?4 THEN COALESCE(budget_spent_at,?5) ELSE budget_spent_at END,feedback=?6,updated_at=?5 WHERE id=?7",
            params![session_id,if ambiguous{"ambiguous"}else{"nondelivered"},if ambiguous{"delivery_unknown"}else{"proven_nondelivery"},ambiguous,now,reason,request_id])?;
        if ambiguous {
            let (spent_after, budget_spent_at): (i64, Option<String>) = transaction.query_row(
                "SELECT b.spent,r.budget_spent_at FROM review_budgets b JOIN review_requests r
                   ON r.attempt_id=b.attempt_id AND r.review_kind=b.review_kind
                 WHERE r.id=?1",
                params![request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let allowance = initial + extension;
            transaction.execute(
                "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
                params![now, attempt],
            )?;
            transaction.execute("UPDATE tasks SET version=version+CASE WHEN attention='needs_recovery' THEN 0 ELSE 1 END,attention='needs_recovery',updated_at=?1 WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",params![now,attempt])?;
            transaction.execute(
                "UPDATE claims SET state='unknown',updated_at=?1 WHERE attempt_id=?2",
                params![now, attempt],
            )?;
            let existing: Option<(String, String)> = session_id.map(|session| {
                transaction.query_row(
                    "SELECT id,detail_json FROM recovery_records WHERE session_id=?1 AND state='attention_required' ORDER BY created_at LIMIT 1",
                    params![session],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()
            }).transpose()?.flatten();
            let mut review_detail = serde_json::json!({
                "kind":"provider_delivery_unknown",
                "review_request_id":request_id,
                "candidate_hash":candidate,
                "review_kind":kind,
                "review_delivery":"ambiguous",
                "spent_round_retained":true,
                "budget_spent_at":budget_spent_at,
                "budget_spent_at_before":spent_at,
                "budget_spent_at_after":budget_spent_at,
                "budget_before":{
                    "initial_allowance":initial,
                    "extension_allowance":extension,
                    "allowance_total":allowance,
                    "spent":spent_before,
                    "remaining":allowance-spent_before
                },
                "budget_after":{
                    "initial_allowance":initial,
                    "extension_allowance":extension,
                    "allowance_total":allowance,
                    "spent":spent_after,
                    "remaining":allowance-spent_after
                },
                "replacement_allowed_after_quiescence":!recheck,
                "review_delivery_reason":reason,
            });
            if recheck {
                review_detail["accounting_lane"] = serde_json::json!("final_repair_recheck");
            }
            if let Some((record, detail)) = existing {
                let mut merged: serde_json::Value =
                    serde_json::from_str(&detail).unwrap_or_default();
                if let (Some(target), Some(source)) =
                    (merged.as_object_mut(), review_detail.as_object())
                {
                    target.extend(source.clone());
                } else {
                    merged = review_detail;
                }
                transaction.execute(
                    "UPDATE recovery_records SET detail_json=?1,updated_at=?2 WHERE id=?3",
                    params![merged.to_string(), now, record],
                )?;
            } else {
                let mut incident_detail = review_detail;
                if let Some(target) = incident_detail.as_object_mut() {
                    target.insert("reason".to_owned(), serde_json::json!(reason));
                }
                transaction.execute(
                    "INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at) VALUES(?1,?2,?3,'attention_required',?4,?5,?5)",
                    params![uuid::Uuid::new_v4().to_string(),session_id,attempt,incident_detail.to_string(),now],
                )?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

/// Native rechecks start a new turn of the exact stopped reviewer. Re-read
/// this binding under the resume transaction after provider preparation.
#[derive(PartialEq)]
pub(crate) struct RetainedReview {
    pub attempt: String,
    pub request: String,
    pub session: String,
    pub native: String,
    pub epoch: String,
    pub prompt: String,
}

pub(crate) fn retained_review(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    request: &str,
) -> Result<Option<RetainedReview>> {
    if !final_repair_recheck_request(db, request)? {
        return Ok(None);
    }
    let (turn, prompt, hash, handoff, prompt_hash, handoff_hash):
        (RetainedReview, String, String, String, String, String) = db.query_row(
        "SELECT a.id,s.id,s.native_session_id,s.transcript_epoch,r.prompt_text,r.candidate_hash,r.handoff_json,
                r.prompt_hash,r.handoff_hash
         FROM final_repair_rechecks f JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
         JOIN attempts a ON a.id=f.attempt_id AND a.phase='code_review' AND a.status='running'
         JOIN tasks t ON t.id=a.task_id AND t.attention='none' AND t.archived_at IS NULL
         JOIN review_requests r ON r.id=f.review_request_id AND r.attempt_id=a.id
           AND r.review_kind='code' AND r.candidate_hash=a.candidate_hash AND r.candidate_hash=f.candidate_hash
         JOIN snapshots snap ON snap.id=f.candidate_snapshot_id AND snap.attempt_id=a.id
           AND snap.kind='candidate' AND snap.complete=1 AND snap.manifest_hash=r.candidate_hash
         JOIN role_generations g ON g.id=f.reviewer_generation_id AND g.attempt_id=a.id
           AND g.status='exited' AND g.role='code_reviewer' AND g.config_revision=f.reviewer_settings_revision
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role AND rs.effective_generation_id=g.id
         JOIN sessions s ON s.id=f.reviewer_session_id AND s.role_generation_id=g.id
           AND s.native_session_id=pin.native_session_id AND s.native_session_id!=''
           AND s.transcript_epoch=pin.prior_epoch AND s.status='exited' AND s.validation_cell IS NULL
           AND EXISTS(SELECT 1 FROM review_requests previous
             WHERE previous.id=json_extract(s.invocation_input_json,'$.review_request_id')
               AND previous.session_id=s.id AND previous.role_generation_id=g.id
               AND previous.attempt_id=a.id AND previous.review_kind='code'
               AND (previous.id=r.id OR previous.delivery_state IN ('finished','abandoned')))
           AND json_extract(s.exit_json,'$.process_group_quiescent')=1
         WHERE f.review_request_id=?1 AND f.state='reserved' AND r.budget_spent_at IS NULL
           AND r.replacement_of IS NULL AND r.delivery_state IN ('reserved','nondelivered')
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)",
        [request], |row| {
            let prompt: String = row.get(4)?;
            let hash: String = row.get(5)?;
            let handoff: String = row.get(6)?;
            Ok((RetainedReview {
                attempt: row.get(0)?,
                request: request.to_owned(), session: row.get(1)?, native: row.get(2)?, epoch: row.get(3)?,
                prompt: review_prompt(&prompt, request, &hash, &handoff),
            }, prompt, hash, handoff, row.get(7)?, row.get(8)?))
        },
    ).optional()?.ok_or_else(|| anyhow!("The original reviewer's stopped native conversation is unavailable. Review the task."))?;
    let handoff: serde_json::Value = serde_json::from_str(&handoff)?;
    if hash.is_empty()
        || turn.prompt.len() > 512 * 1024
        || prompt_hash != crate::store::json_hash(&prompt)?
        || handoff_hash != crate::store::json_hash(&handoff)?
    {
        bail!("The retained review request no longer matches its saved input.")
    }
    match final_repair_code_review_binding(db, Some(bundles), &turn.attempt, None)? {
        RecheckBinding::Retained => Ok(Some(turn)),
        RecheckBinding::Held(reason) => bail!("{reason}"),
        RecheckBinding::Ordinary => bail!("The retained recheck changed. Refresh the task."),
    }
}

impl RetainedReview {
    pub(crate) fn bind(
        &self,
        db: &Connection,
        bundles: &crate::provider_compatibility::BundleSet,
        now: &str,
    ) -> Result<()> {
        crate::delivery::round::require(db, &self.attempt)?;
        if retained_review(db, bundles, &self.request)?.as_ref() != Some(self) {
            bail!("The retained review changed during resume preparation.")
        }
        target_admission::review(db, bundles, &self.attempt, &self.request)?;
        if db.execute(
            "UPDATE review_requests SET session_id=?1,role_generation_id=f.reviewer_generation_id,
                settings_revision=f.reviewer_settings_revision,delivery_state='launching',
                ambiguity_state='none',updated_at=?2
             FROM final_repair_rechecks f WHERE review_requests.id=?3 AND f.review_request_id=?3
               AND (review_requests.delivery_state='reserved' OR review_requests.ambiguity_state='proven_nondelivery')
               AND review_requests.delivery_state IN ('reserved','nondelivered')",
            params![self.session, now, self.request],
        )? != 1 {
            bail!("The dedicated review was already dispatched.")
        }
        db.execute(
            "UPDATE sessions SET invocation_input_json=json_set(invocation_input_json,
                '$.prompt',?1,'$.prompt_hash',?2,'$.review_request_id',?3) WHERE id=?4",
            params![
                self.prompt,
                crate::store::json_hash(&self.prompt)?,
                self.request,
                self.session
            ],
        )?;
        Ok(())
    }
}

pub(crate) fn reserve_review_resume(
    db: &Connection,
    session: &str,
    epoch: &str,
    dedicated: bool,
) -> Result<()> {
    let (request, attempt, kind): (String, String, String) = db.query_row(
        "SELECT r.id,a.id,r.review_kind FROM review_requests r
         JOIN attempts a ON a.id=r.attempt_id JOIN sessions s ON s.id=r.session_id
         JOIN role_generations g ON g.id=s.role_generation_id AND g.id=r.role_generation_id
           AND g.attempt_id=a.id AND g.config_revision=r.settings_revision
         WHERE s.id=?1 AND s.transcript_epoch=?2 AND r.delivery_state=?3
           AND r.review_kind=CASE g.role WHEN 'plan_reviewer' THEN 'plan' WHEN 'code_reviewer' THEN 'code' END
           AND r.candidate_hash=CASE r.review_kind WHEN 'plan' THEN a.plan_hash ELSE a.candidate_hash END
           AND r.id=json_extract(s.invocation_input_json,'$.review_request_id')
           AND (?3='launching' OR r.budget_spent_at IS NOT NULL)
           AND a.id=(SELECT id FROM attempts WHERE task_id=a.task_id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=s.id
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id AND rr.consumed_at IS NULL)",
        params![session,epoch,if dedicated { "launching" } else { "delivered" }],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).optional()?.ok_or_else(||anyhow!("Only the exact outstanding review may resume."))?;
    if dedicated != final_repair_recheck_request(db, &request)? {
        bail!("A delivered dedicated recheck cannot spend another review.")
    }
    if !dedicated {
        gate::ordinary(db, &attempt, Step::FreshWork)?;
    }
    if kind != "plan" {
        crate::delivery::round::require(db, &attempt)?;
    }
    if !crate::workflow::progression::has_capacity(db, &attempt, if dedicated { 0 } else { 1 })? {
        bail!("The task review limit is exhausted. Increase it before resuming.")
    }
    if !dedicated && !review_available(db, &attempt, &kind)? {
        bail!("The review budget is exhausted. Add capacity before resuming.")
    }
    if db.execute(
        "INSERT INTO trip_review_resumes(invocation_id,request_id,dedicated)
         SELECT id,?1,?2 FROM resume_invocations WHERE session_id=?3 AND transcript_epoch=?4 AND state='reserved'",
        params![request,dedicated,session,epoch],
    )? != 1 {
        bail!("Missing native review reservation.")
    }
    Ok(())
}

pub(crate) fn reservation_current(
    db: &Connection,
    attempt: &str,
    request: &str,
    kind: &str,
) -> Result<bool> {
    let scope = replacement::scope_hash(db, attempt, kind)?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
         WHERE r.attempt_id=?1 AND r.id=?2 AND r.review_kind=?3 AND r.review_scope_hash IS ?4
           AND a.phase=?3||'_review' AND a.status='running' AND r.replacement_of IS NULL
           AND NOT EXISTS(SELECT 1 FROM attempts newer WHERE newer.task_id=a.task_id AND newer.rowid>a.rowid))",
        params![attempt, request, kind, scope], |r| r.get(0),
    )?)
}

pub(crate) fn review_available(db: &Connection, attempt: &str, kind: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_review_balances WHERE attempt_id=?1 AND review_kind=?2
           AND initial_left+extension_left+followup>0)",
        params![attempt, kind],
        |r| r.get(0),
    )?)
}

pub(super) fn insert_review_request(
    connection: &Connection,
    attempt_id: &str,
    kind: &str,
    candidate: &str,
    prompt: &str,
    handoff: &serde_json::Value,
    now: &str,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let operation_key = crate::store::json_hash(
        &serde_json::json!({"attempt_id":attempt_id,"kind":kind,"candidate":candidate,"prompt":prompt,"handoff":handoff}),
    )?;
    if kind != "plan" {
        crate::delivery::round::require(connection, attempt_id)?;
    }
    let scope = replacement::scope_hash(connection, attempt_id, kind)?;
    connection.execute(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
          delivery_state,created_at,updated_at,operation_key,prompt_text,handoff_json,review_scope_hash)
         VALUES(?1,?2,?3,?4,?5,?6,'reserved',?7,?7,?8,?9,?10,?11)",
        params![id,attempt_id,kind,candidate,crate::store::json_hash(&prompt)?,
            crate::store::json_hash(handoff)?,now,operation_key,prompt,handoff.to_string(),scope],
    )?;
    Ok(id)
}

pub(super) enum RecheckLane {
    Ordinary,
    Dispatch(String, String),
    Closed,
}

/// A receipt replaces the ordinary allowance for the attempt's code reviews:
/// it binds one candidate and request, and once spent or settled it never
/// admits another code review.
pub(super) fn final_repair_recheck_lane(
    connection: &Connection,
    attempt_id: &str,
    candidate: &str,
    prompt: &str,
    handoff: &serde_json::Value,
    now: &str,
) -> Result<RecheckLane> {
    let receipt: Option<(String, Option<String>, Option<String>)> = connection
        .query_row(
            "SELECT state,candidate_hash,review_request_id
             FROM final_repair_rechecks WHERE attempt_id=?1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    // `final_repair_code_review_binding` already held a final-repair attempt
    // without a valid receipt, so no receipt here means an ordinary attempt.
    let Some((state, bound, request)) = receipt else {
        return Ok(RecheckLane::Ordinary);
    };
    match state.as_str() {
        "authorized" => {
            let snapshot: String = connection
                .query_row(
                    "SELECT id FROM snapshots WHERE attempt_id=?1 AND kind='candidate'
                       AND manifest_hash=?2 AND complete=1",
                    params![attempt_id, candidate],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| anyhow!("the repaired candidate has no complete frozen snapshot"))?;
            let id = insert_review_request(
                connection, attempt_id, "code", candidate, prompt, handoff, now,
            )?;
            if connection.execute(
                "UPDATE final_repair_rechecks SET state='reserved',candidate_hash=?1,
                   candidate_snapshot_id=?2,review_request_id=?3,updated_at=?4
                 WHERE attempt_id=?5 AND state='authorized'",
                params![candidate, snapshot, id, now, attempt_id],
            )? != 1
            {
                bail!("the final-repair recheck receipt changed during reservation")
            }
            Ok(RecheckLane::Dispatch(id, "reserved".into()))
        }
        "reserved" => {
            if bound.as_deref() != Some(candidate) {
                bail!("the final-repair recheck is bound to a different candidate")
            }
            let request = request
                .ok_or_else(|| anyhow!("the reserved final-repair recheck lost its request"))?;
            let (delivery, prompt_hash, handoff_hash): (String, String, String) = connection
                .query_row(
                    "SELECT delivery_state,prompt_hash,handoff_hash FROM review_requests
                     WHERE id=?1",
                    params![request],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            if delivery != "nondelivered" {
                bail!("the final-repair recheck request is {delivery}")
            }
            if prompt_hash != crate::store::json_hash(&prompt)?
                || handoff_hash != crate::store::json_hash(handoff)?
            {
                bail!("the final-repair recheck must retry with identical prompt and handoff")
            }
            Ok(RecheckLane::Dispatch(request, delivery))
        }
        "spent" => {
            // Delivered and ambiguous requests resume before this point, so the
            // spent request left delivery without any verdict.
            close_final_repair_recheck(connection, attempt_id, "delivery_failed", now)?;
            Ok(RecheckLane::Closed)
        }
        _ => bail!("the final-repair recheck is settled; the attempt has no further code review"),
    }
}

/// Closes a spent receipt without a verdict and ends the attempt incomplete.
/// The request and its spend stay recorded.
fn close_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
    reason: &str,
    now: &str,
) -> Result<()> {
    if connection.execute(
        "UPDATE final_repair_rechecks SET state='closed',closed_reason=?1,updated_at=?2
         WHERE attempt_id=?3 AND state='spent'",
        params![reason, now, attempt_id],
    )? != 1
    {
        bail!("the final-repair recheck receipt is not spent")
    }
    connection.execute(
        "UPDATE attempts SET phase='needs_input',updated_at=?1 WHERE id=?2",
        params![now, attempt_id],
    )?;
    connection.execute(
        "UPDATE tasks SET version=version+1,
         attention=CASE WHEN attention IN ('paused','pause_requested','needs_recovery')
           THEN attention ELSE 'needs_input' END,updated_at=?1
         WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",
        params![now, attempt_id],
    )?;
    crate::trip::retire_unmatchable_transition_proposals(
        connection,
        attempt_id,
        "final_repair_recheck_closed",
        now,
    )?;
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.final_repair_recheck.closed','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt_id,
            serde_json::json!({"closed_reason":reason}).to_string(),
            now
        ],
    )?;
    Ok(())
}

/// The delivered final-repair recheck whose reviewer session exited without
/// an eligible structured result. The exited session can never report, so the
/// delivery consumed the one shot.
pub(crate) fn unanswered_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT r.id FROM final_repair_rechecks f
             JOIN review_requests r ON r.id=f.review_request_id
             JOIN sessions s ON s.id=r.session_id
             WHERE f.attempt_id=?1 AND f.state='spent' AND r.delivery_state='delivered'
               AND s.status='exited'
               AND NOT EXISTS(SELECT 1 FROM role_results rr
                 WHERE rr.role_generation_id=r.role_generation_id AND rr.session_id=r.session_id
                   AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
                   AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
                   AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash)",
            params![attempt_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Retires the unanswered recheck request and closes its receipt; returns the
/// request, or `None` when there is nothing left to close.
pub(crate) fn close_unanswered_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
    now: &str,
) -> Result<Option<String>> {
    let Some(request) = unanswered_final_repair_recheck(connection, attempt_id)? else {
        return Ok(None);
    };
    connection.execute(
        "UPDATE review_requests SET delivery_state='abandoned',feedback=?1,updated_at=?2
         WHERE id=?3 AND delivery_state='delivered'",
        params![
            "the final-repair recheck reviewer exited without an eligible structured result",
            now,
            request
        ],
    )?;
    close_final_repair_recheck(
        connection,
        attempt_id,
        "reviewer_exited_without_result",
        now,
    )?;
    Ok(Some(request))
}

fn final_repair_recheck_request(connection: &Connection, request_id: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE review_request_id=?1)",
        params![request_id],
        |row| row.get(0),
    )?)
}

fn spend_final_repair_recheck(connection: &Connection, request_id: &str, now: &str) -> Result<()> {
    if connection.execute(
        "UPDATE final_repair_rechecks SET state='spent',spent_at=?1,updated_at=?1
         WHERE review_request_id=?2 AND state='reserved'",
        params![now, request_id],
    )? != 1 && !connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE review_request_id=?1 AND state='spent')",
        [request_id],|r|r.get::<_,bool>(0))? {
        bail!("The recheck delivery is no longer current.")
    }
    Ok(())
}

/// Records the verdict when `request_id` is the final-repair recheck and
/// returns whether it was. Only an explicit approval continues; any other
/// verdict closes the lane and the caller ends the attempt incomplete.
pub(crate) fn settle_final_repair_recheck(
    connection: &Connection,
    request_id: &str,
    verdict: &str,
    now: &str,
) -> Result<bool> {
    if !final_repair_recheck_request(connection, request_id)? {
        return Ok(false);
    }
    if connection.execute(
        "UPDATE final_repair_rechecks SET
           state=CASE WHEN ?1='approved' THEN 'approved' ELSE 'closed' END,verdict=?1,
           closed_reason=CASE WHEN ?1='approved' THEN NULL ELSE 'nonapproval' END,updated_at=?2
         WHERE review_request_id=?3 AND state='spent'",
        params![verdict, now, request_id],
    )? != 1
    {
        bail!("the final-repair recheck verdict does not match its spent receipt")
    }
    if verdict == "approved" {
        // Older approvals did not distinguish a pending follow-up from an already issued one.
        connection.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             SELECT 'final-recheck:'||f.review_request_id,f.operation_id,'service',
                'attempt.final_recheck.approved','attempt',f.attempt_id,
                json_object('cycle',a.final_repair_round,'request_id',f.review_request_id,
                    'candidate_hash',f.candidate_hash),?2
             FROM final_repair_rechecks f JOIN attempts a ON a.id=f.attempt_id
             WHERE f.review_request_id=?1",
            params![request_id, now],
        )?;
        connection.execute(
            "UPDATE trip_recheck_lineage SET native_session_id=s.native_session_id
             FROM review_requests r JOIN sessions s ON s.id=r.session_id
             WHERE r.id=?1 AND r.replacement_operation=trip_recheck_lineage.operation_id
               AND s.transcript_epoch=trip_recheck_lineage.prior_epoch
               AND trip_recheck_lineage.native_session_id IS NULL",
            [request_id],
        )?;
    }
    Ok(true)
}

/// Opens a dedicated final repair when a final review asks for
/// changes. Both result consumers call this in the transaction that then
/// consumes `final_result_id` and applies the verdict, so the receipt, the
/// repair round and the verdict commit together or not at all. Every binding
/// is derived from the ledger: the delivered final request and its unconsumed
/// authenticated result, the latest finished code approval of the same
/// candidate, and that approval's reviewer, who is retained for the recheck.
/// Invalid evidence aborts the transaction. A valid rejection with no available
/// repair returns false so the caller can record the verdict and wait.
pub(crate) fn try_begin_normal_final_repair(
    connection: &Connection,
    bundles: Option<&crate::provider_compatibility::BundleSet>,
    attempt_id: &str,
    final_request_id: &str,
    final_result_id: &str,
    now: &str,
) -> Result<bool> {
    type AttemptState = (
        String,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let (task_id, round, task_version, plan_hash, configuration_hash, candidate): AttemptState =
        connection.query_row(
            "SELECT a.task_id,a.final_repair_round,t.version,a.plan_hash,a.configuration_hash,
                    a.candidate_hash
             FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1",
            params![attempt_id],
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
    let (Some(plan_hash), Some(candidate)) = (plan_hash, candidate) else {
        bail!("final request_changes requires the approved plan and the frozen candidate")
    };
    let final_bound: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_requests r
           JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=r.attempt_id
             AND g.role='final_verifier'
           JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id
           JOIN role_results rr ON rr.id=?3 AND rr.role_generation_id=g.id AND rr.session_id=s.id
           WHERE r.id=?2 AND r.attempt_id=?1 AND r.review_kind='final'
             AND r.candidate_hash=?4 AND rr.outcome IN ('request_changes','needs_rework')
             AND NOT EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=rr.id)
             AND ((r.delivery_state='delivered' AND rr.consumed_at IS NULL AND rr.outcome='request_changes')
               OR (r.delivery_state='finished' AND r.verdict=rr.outcome AND rr.consumed_at IS NOT NULL))
             AND r.id=?5
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
             AND json_extract(rr.metadata_json,'$.review_kind')='final'
             AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash)",
        params![attempt_id, final_request_id, final_result_id, candidate,
            gate::latest_relevant(connection, attempt_id, None)?],
        |row| row.get(0),
    )?;
    if !final_bound {
        bail!("final request_changes is not the delivered final request's unconsumed authenticated result for the frozen candidate")
    }
    let approval: Option<(String, String, String, i64)> = connection
        .query_row(
            "SELECT id,role_generation_id,session_id,settings_revision FROM review_requests
         WHERE attempt_id=?1 AND review_kind='code' AND delivery_state='finished'
           AND verdict='approved' AND candidate_hash=?2
           AND rowid=(SELECT MAX(rowid) FROM review_requests WHERE attempt_id=?1
             AND review_kind='code' AND delivery_state='finished')",
            params![attempt_id, candidate],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((approved, generation, session, revision)) = approval else {
        // A later final request has superseded the waiver as the latest review.
        // Its saved publication can still explain the absence of a code approval.
        let waived: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM trip_progression_decisions d
             WHERE d.attempt_id=?1 AND d.action='waive' AND d.gate='code_review'
               AND json_extract(d.detail_json,'$.candidate.manifest_hash')=?2
               AND json_extract(d.detail_json,'$.candidate.freeze_id') IS
                 (SELECT id FROM freeze_intents WHERE attempt_id=?1 AND kind='candidate'
                   AND state='complete' ORDER BY rowid DESC LIMIT 1))",
            params![attempt_id, candidate],
            |row| row.get(0),
        )?;
        if waived {
            return Ok(false);
        }
        bail!("The latest code review does not approve this candidate.")
    };
    let reviewer_bound: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id
           WHERE g.id=?2 AND s.id=?3 AND g.attempt_id=?1 AND g.role='code_reviewer')",
        params![attempt_id, generation, session],
        |row| row.get(0),
    )?;
    if !reviewer_bound {
        bail!("the approving code reviewer's generation and session do not belong to this attempt")
    }
    if round > 0 {
        let approved_recheck: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks f
             JOIN review_requests r ON r.id=f.review_request_id AND r.attempt_id=f.attempt_id
             WHERE f.attempt_id=?1 AND f.state='approved' AND f.review_request_id=?2
               AND f.candidate_hash=?3 AND f.reviewer_generation_id=?4 AND f.reviewer_session_id=?5
               AND (r.replacement_of IS NULL OR (r.replacement_operation=f.operation_id
                 AND json_extract(f.detail_json,'$.replacement_of')=r.replacement_of
                 AND json_extract(f.detail_json,'$.replacement_generation_id')=?4
                 AND json_extract(f.detail_json,'$.replacement_session_id')=?5
                 AND EXISTS(SELECT 1 FROM trip_repair_history h WHERE h.attempt_id=f.attempt_id
                   AND h.review_request_id=r.replacement_of AND h.state='closed' AND h.verdict IS NULL))))",
            params![attempt_id, approved, candidate, generation, session],
            |r| r.get(0),
        )?;
        if !approved_recheck {
            bail!("The latest approval is not the prior repair's exact recheck.")
        }
    }
    if let Err(error) = gate::ordinary(connection, attempt_id, Step::FreshWork) {
        if !gate::held(&error) {
            return Err(error);
        }
        return Ok(false);
    }
    if !crate::workflow::progression::repair_available(connection, attempt_id)? {
        return Ok(false);
    }
    let profile_hash: Option<String> = connection
        .query_row(
            "SELECT p.profile_hash FROM trip_attempt_profiles p JOIN sessions s ON s.id=?3
         WHERE p.attempt_id=?1 AND p.role='code_reviewer' AND p.settings_revision=?2
           AND CASE WHEN json_valid(s.invocation_input_json)
             THEN json_extract(s.invocation_input_json,'$.review_request_id')=?4 ELSE 0 END
           AND (?5=0 OR EXISTS(SELECT 1 FROM final_repair_rechecks f
             JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
             WHERE f.attempt_id=?1 AND pin.native_session_id=s.native_session_id))",
            params![attempt_id, revision, session, approved, round],
            |row| row.get(0),
        )
        .optional()?;
    let Some(profile_hash) = profile_hash else {
        return Ok(false);
    };
    if !matches!(
        retained_reviewer_binding(
            connection,
            bundles,
            attempt_id,
            &task_id,
            &generation,
            &session,
            revision,
            &profile_hash,
        )?,
        RecheckBinding::Retained
    ) {
        return Ok(false);
    }
    let budget: Option<(i64, i64)> = connection
        .query_row(
            "SELECT initial_allowance+extension_allowance,spent FROM review_budgets
             WHERE attempt_id=?1 AND review_kind='code'",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let epoch: String = connection.query_row(
        "SELECT transcript_epoch FROM sessions WHERE id=?1",
        [&session],
        |r| r.get(0),
    )?;
    if round > 0 {
        archive_repair(connection, attempt_id, round)?;
    }
    let cycle = round
        .checked_add(1)
        .ok_or_else(|| anyhow!("Repair history is out of range"))?;
    let detail = serde_json::json!({
        "cycle":cycle,"reviewer_epoch":epoch,
        "provenance_kind":"normal_final_request_changes",
        "attempt_id":attempt_id,"task_version":task_version,"plan_hash":plan_hash,
        "configuration_hash":configuration_hash,
        "prior_code_approval":{"review_request_id":approved,"candidate_hash":candidate},
        "final_request_changes":{"review_request_id":final_request_id,
            "role_result_id":final_result_id,"candidate_hash":candidate},
        "retained_code_reviewer":{"role_generation_id":generation,"session_id":session,
            "settings_revision":revision,"profile_hash":profile_hash},
        "ordinary_code_budget":budget.map(|(allowance, spent)| serde_json::json!({"allowance":allowance,"spent":spent})),
        "final_repair_recheck":{"allowance":1,"spent":0},
    });
    connection.execute(
        "INSERT INTO final_repair_rechecks(attempt_id,task_id,provenance_kind,operation_id,
           request_hash,authorized_task_version,plan_hash,configuration_hash,
           approved_code_request_id,prior_candidate_hash,final_request_id,final_result_id,
           reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,
           reviewer_profile_hash,detail_json,state,created_at,updated_at)
         VALUES(?1,?2,'normal_final_request_changes',?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,
           ?15,?16,'authorized',?17,?17)",
        params![
            attempt_id,
            task_id,
            format!("final-repair:{final_result_id}"),
            crate::store::json_hash(&detail)?,
            task_version,
            plan_hash,
            configuration_hash,
            approved,
            candidate,
            final_request_id,
            final_result_id,
            generation,
            session,
            revision,
            profile_hash,
            detail.to_string(),
            now
        ],
    )?;
    if connection.execute(
        "UPDATE attempts SET final_repair_round=final_repair_round+1 WHERE id=?1 AND final_repair_round=?2",
        params![attempt_id,round],
    )? != 1
    {
        bail!("the attempt's final repair round changed before the receipt was created")
    }
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.final_repair_recheck.authorized','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            format!("final-repair:{final_result_id}"),
            attempt_id,
            detail.to_string(),
            now
        ],
    )?;
    Ok(true)
}

pub(crate) fn archive_repair(db: &Connection, attempt: &str, round: i64) -> Result<()> {
    // Reopening a rejected dedicated review consumes another repair. Merely
    // recording its verdict does not pass through this boundary.
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE attempt_id=?1
         AND state='closed' AND verdict IS NOT NULL)",
        [attempt],
        |r| r.get::<_, bool>(0),
    )? {
        gate::ordinary(db, attempt, Step::FreshWork)?;
    }
    if db.execute(
        "INSERT INTO trip_repair_history SELECT ?1,f.* FROM final_repair_rechecks f
         WHERE attempt_id=?2 AND state IN ('approved','closed') AND spent_at IS NOT NULL",
        params![round, attempt],
    )? != 1
    {
        bail!("Resolve the previous repair delivery before starting another cycle.")
    }
    db.execute(
        "DELETE FROM final_repair_rechecks WHERE attempt_id=?1",
        [attempt],
    )?;
    Ok(())
}

/// How a code review of this attempt must be reserved.
pub(crate) enum RecheckBinding {
    /// Outside the final repair round: the ordinary allowance applies.
    Ordinary,
    /// The receipt governs the review, under its retained reviewer only.
    Retained,
    /// Nothing may be reserved or spent until a person resolves this.
    Held(String),
}

/// Decides whether a code review may be reserved, launched or have its
/// result consumed, before any reviewer binding could be refreshed. `active`
/// is an existing request and whether it already left `reserved`. A
/// final-repair attempt without a valid receipt never falls back to the
/// ordinary allowance, and in that round any existing request must be the
/// receipt's own recheck of the repaired candidate. A receipt that is still
/// open keeps its retained reviewer: a newer activated profile, changed
/// binding or stale capability evidence holds the attempt rather than
/// substituting. A request already launched keeps its retained reviewer as it
/// was checked at reservation.
pub(crate) fn final_repair_code_review_binding(
    connection: &Connection,
    bundles: Option<&crate::provider_compatibility::BundleSet>,
    attempt_id: &str,
    active: Option<(&str, bool)>,
) -> Result<RecheckBinding> {
    let (task_id, round, plan_hash, configuration_hash): (
        String,
        i64,
        Option<String>,
        Option<String>,
    ) = connection.query_row(
        "SELECT task_id,final_repair_round,plan_hash,configuration_hash FROM attempts WHERE id=?1",
        params![attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    type Receipt = (
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
    );
    let receipt: Option<Receipt> = connection
        .query_row(
            "SELECT task_id,plan_hash,configuration_hash,state,reviewer_generation_id,
                    reviewer_session_id,reviewer_settings_revision,reviewer_profile_hash,
                    review_request_id,candidate_hash
             FROM final_repair_rechecks WHERE attempt_id=?1",
            params![attempt_id],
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
                    row.get(8)?,
                    row.get(9)?,
                ))
            },
        )
        .optional()?;
    let held = |reason: &str| Ok(RecheckBinding::Held(reason.to_owned()));
    let receipt = match (round, receipt) {
        (0, None) => return Ok(RecheckBinding::Ordinary),
        (1.., Some(receipt)) => receipt,
        (0, Some(_)) => {
            return held("a final-repair recheck receipt exists outside the final repair round")
        }
        (1.., None) => return held("the final repair round has no dedicated recheck receipt, and an ordinary code review cannot replace it"),
        (_, _) => return held("invalid final repair round"),
    };
    let (
        receipt_task,
        receipt_plan,
        receipt_configuration,
        state,
        generation,
        session,
        revision,
        profile,
        receipt_request,
        receipt_candidate,
    ) = receipt;
    if receipt_task != task_id
        || plan_hash.as_deref() != Some(receipt_plan.as_str())
        || receipt_configuration != configuration_hash
    {
        return held("the recheck receipt no longer binds this attempt's task, approved plan and configuration");
    }
    if let Some((request_id, launched)) = active {
        let dedicated: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
               WHERE r.id=?1 AND r.attempt_id=?2 AND r.review_kind='code'
                 AND r.candidate_hash=a.candidate_hash AND r.candidate_hash IS ?3)",
            params![request_id, attempt_id, receipt_candidate],
            |row| row.get(0),
        )?;
        if !dedicated
            || receipt_request.as_deref() != Some(request_id)
            || !matches!(state.as_str(), "reserved" | "spent")
        {
            return held("the attempt's active code review is not its receipt's dedicated recheck of the repaired candidate");
        }
        if launched {
            if !connection.query_row(
                "SELECT count(*)=2 FROM sqlite_schema WHERE type='table'
                 AND name IN ('trip_recheck_lineage','trip_review_resumes')",
                [],
                |row| row.get::<_, bool>(0),
            )? {
                return held("The retained conversation has no native invocation proof.");
            }
            if replacement::linked_recheck(connection, request_id)? {
                return Ok(RecheckBinding::Retained);
            }
            let exact: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_requests r
                 JOIN final_repair_rechecks f ON f.review_request_id=r.id
                 JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
                 JOIN sessions s ON s.id=f.reviewer_session_id AND s.native_session_id=pin.native_session_id
                   AND s.role_generation_id=f.reviewer_generation_id
                   AND json_extract(s.invocation_input_json,'$.review_request_id')=r.id
                 JOIN trip_review_resumes m ON m.request_id=r.id AND m.dedicated=1
                 JOIN resume_invocations i ON i.id=m.invocation_id AND i.session_id=s.id
                   AND i.transcript_epoch=s.transcript_epoch AND i.prior_transcript_epoch=pin.prior_epoch
                   AND i.resume_ordinal=s.resume_count
                   AND ((r.delivery_state='launching' AND i.state IN ('reserved','spawning'))
                     OR (r.delivery_state IN ('delivered','ambiguous') AND f.state='spent'
                       AND i.state IN ('running','exited','delivery_unknown')))
                 WHERE r.id=?1 AND r.replacement_of IS NULL AND r.session_id=s.id
                   AND r.role_generation_id=f.reviewer_generation_id
                   AND r.settings_revision=f.reviewer_settings_revision)",
                [request_id], |row| row.get(0),
            )?;
            if !exact {
                return held("The dedicated review lost its retained conversation binding.");
            }
            return Ok(RecheckBinding::Retained);
        }
    }
    if !matches!(state.as_str(), "authorized" | "reserved") {
        return Ok(RecheckBinding::Retained);
    }
    if !connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='trip_recheck_lineage')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return held("The original reviewer conversation has no saved identity.");
    }
    let pinned: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks f
         JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
         JOIN sessions s ON s.id=f.reviewer_session_id AND s.native_session_id=pin.native_session_id
           AND s.transcript_epoch=pin.prior_epoch
         WHERE f.attempt_id=?1 AND COALESCE(json_extract(f.detail_json,'$.reviewer_epoch'),pin.prior_epoch)=pin.prior_epoch)",
        [attempt_id], |row| row.get(0),
    )?;
    if !pinned {
        return held("The original code reviewer conversation is unavailable.");
    }
    retained_reviewer_binding(
        connection,
        bundles,
        attempt_id,
        &task_id,
        &generation,
        &session,
        revision,
        &profile,
    )
}

fn retained_reviewer_binding(
    connection: &Connection,
    bundles: Option<&crate::provider_compatibility::BundleSet>,
    attempt_id: &str,
    task_id: &str,
    generation: &str,
    session: &str,
    revision: i64,
    profile: &str,
) -> Result<RecheckBinding> {
    let held = |reason: &str| Ok(RecheckBinding::Held(reason.to_owned()));
    let input: Option<String> = connection.query_row(
        "SELECT s.invocation_input_json FROM role_generations g
         JOIN role_settings rs ON rs.task_id=?4 AND rs.role=g.role AND rs.effective_generation_id=g.id
         JOIN sessions s ON s.role_generation_id=g.id AND s.id=?3
         JOIN review_requests r ON r.id=CASE WHEN json_valid(s.invocation_input_json)
             THEN json_extract(s.invocation_input_json,'$.review_request_id') END
           AND r.role_generation_id=g.id AND r.session_id=s.id AND r.attempt_id=g.attempt_id
           AND r.review_kind='code' AND r.settings_revision=g.config_revision
         WHERE g.id=?2 AND g.attempt_id=?1 AND g.role='code_reviewer' AND g.config_revision=?5
           AND g.status='exited' AND s.status='exited' AND s.validation_cell IS NULL
           AND length(trim(s.native_session_id))>0 AND length(s.transcript_epoch)>0
           AND CASE WHEN json_valid(s.exit_json) THEN json_extract(s.exit_json,'$.process_group_quiescent')=1 ELSE 0 END
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE session_id=s.id AND state!='resolved_quiescent')
           AND NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=g.attempt_id
               AND newer.role=g.role AND newer.lane_id=g.lane_id AND newer.generation>g.generation)",
        params![attempt_id, generation, session, task_id, revision], |row| row.get(0),
    ).optional()?;
    let Some(input) = input else {
        return held(
            "The original code reviewer is unavailable. Review the task before continuing.",
        );
    };
    let input = serde_json::from_str(&input)?;
    if let Err(error) = Store::validate_resume_provenance_in(connection, session, &input) {
        return held(&format!(
            "The original reviewer input could not be verified. Review the task before continuing. {error}"
        ));
    }
    let bound: Option<(i64, String, String, Option<String>)> = connection
        .query_row(
            "SELECT settings_revision,profile_hash,project_config_revision_id,capability_id
             FROM trip_attempt_profiles WHERE attempt_id=?1 AND role='code_reviewer'",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((bound_revision, bound_profile, configuration, capability)) = bound else {
        return held("the attempt has no code reviewer profile binding");
    };
    if bound_revision != revision || bound_profile != profile {
        return held("the attempt's code reviewer profile is no longer the retained reviewer's");
    }
    let replacement_pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_task_profile_activations
           WHERE task_id=?1 AND role='code_reviewer' AND project_config_revision_id=?2
             AND settings_revision>?3)",
        params![task_id, configuration, revision],
        |row| row.get(0),
    )?;
    if replacement_pending {
        return held("a newer activated code reviewer profile is waiting; the dedicated recheck keeps the retained reviewer, so a person must decide how to continue");
    }
    let current_capability: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM capabilities c
           JOIN trip_attempt_profiles p ON p.capability_id=c.id AND p.capability_key=c.config_hash
           JOIN sessions s ON s.id=?3 AND s.capability_key=p.capability_key
           WHERE p.attempt_id=?2 AND p.role='code_reviewer' AND c.role=p.role
             AND c.provider=s.provider AND c.executable_version=s.executable_version
             AND c.id=?1 AND c.mode='interactive_pty' AND c.status='supported')",
        params![capability, attempt_id, session],
        |row| row.get(0),
    )?;
    if (!current_capability && capability.is_some())
        || (capability.is_none()
            && crate::trip::first_use::session_binding(connection, session)?.is_none())
        || !crate::store::session_capability_is_current_in(connection, session, bundles)?
    {
        return held("the retained code reviewer's capability evidence is no longer current");
    }
    Ok(RecheckBinding::Retained)
}

#[derive(Debug, thiserror::Error)]
#[error("final-repair recheck held: {reason}")]
pub(crate) struct ReleasedRecheck {
    pub request_id: String,
    reason: String,
}

/// Release only an untouched reservation. Native binding writes the session,
/// invocation and launch state atomically, so any of them fences recovery.
pub(crate) fn hold_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
    reason: &str,
    now: &str,
) -> Result<Option<String>> {
    let released: Option<String> = connection.query_row(
        "UPDATE review_requests SET delivery_state='nondelivered',
            ambiguity_state='proven_nondelivery',updated_at=?2
         WHERE attempt_id=?1 AND review_kind='code' AND delivery_state='reserved'
           AND ambiguity_state='none' AND budget_spent_at IS NULL AND verdict IS NULL
           AND session_id IS NULL AND role_generation_id IS NULL AND settings_revision IS NULL
           AND EXISTS(SELECT 1 FROM final_repair_rechecks f WHERE f.attempt_id=?1
             AND f.review_request_id=review_requests.id AND f.state='reserved' AND f.spent_at IS NULL
             AND f.candidate_hash=review_requests.candidate_hash)
           AND NOT EXISTS(SELECT 1 FROM trip_review_resumes m WHERE m.request_id=review_requests.id)
           AND NOT EXISTS(SELECT 1 FROM role_results rr JOIN final_repair_rechecks f
               ON f.reviewer_session_id=rr.session_id AND f.attempt_id=?1
               WHERE json_extract(rr.metadata_json,'$.review_request_id')=review_requests.id)
         RETURNING id",
        params![attempt_id, now], |row| row.get(0),
    ).optional()?;
    connection.execute(
        "UPDATE tasks SET version=version+1,
         attention=CASE WHEN attention IN ('paused','pause_requested','needs_recovery')
           THEN attention ELSE 'needs_input' END,updated_at=?1
         WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",
        params![now, attempt_id],
    )?;
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.final_repair_recheck.held','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt_id,
            serde_json::json!({"reason":reason,"released_request_id":released}).to_string(),
            now
        ],
    )?;
    Ok(released)
}
