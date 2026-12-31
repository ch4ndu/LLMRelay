use super::restart_receipts::{
    changed_restart_reviews, checked_restart_result, held_restart_outcome,
    insert_restart_receipt_in, pending_restart_result, restart_access_gate,
    restart_operation_result, restart_receipt_in, update_restart_receipt_in,
    validate_restart_receipt,
};
use super::{
    browser_launch_dispatch_result, Application, RestartAdmissionStart, RestartAdmissionTicket,
    RestartReceiptRequest, RestartReview, MAX_RESTART_BATCH, MAX_RESTART_REPLACEMENT_FAILURES,
    REVIEW_CHANGED,
};
use crate::coordinator::StepEffect;
use crate::domain::{
    RestartAdmissionV1, RestartBatchMembership, RestartBatchV1, RestartCandidateResult,
    ValidationLaunchResult,
};
use crate::store::{json_hash, RoleResumeCapacityError};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration as ChronoDuration, Utc};
use rusqlite::{OptionalExtension, Transaction};
use std::collections::{HashMap, HashSet};

impl Application {
    pub fn resume_restart_sessions(
        &self,
        operation_id: &str,
        selected: Option<&[String]>,
    ) -> Result<serde_json::Value> {
        self.resume_restart_sessions_inner(operation_id, selected, None)
    }

    pub fn resume_reviewed_restart_sessions(
        &self,
        operation_id: &str,
        selected: &[String],
        reviews: &[RestartReview],
    ) -> Result<serde_json::Value> {
        self.resume_restart_sessions_inner(operation_id, Some(selected), Some(reviews))
    }

    pub(crate) fn auto_resume_one(
        &self,
        deferred_attempts: &HashSet<String>,
    ) -> Result<Option<serde_json::Value>> {
        let enabled: bool = {
            let connection = self.store.lock()?;
            connection.query_row(
                "SELECT auto_resume_eligible FROM instance_settings WHERE singleton=1",
                [],
                |row| row.get(0),
            )?
        };
        let due = Utc::now();
        // A held attempt gets no automatic restart, while a person's queued
        // restart stops only on its own unresolved failure or provider hold.
        let candidates = {
            let deferred_json = serde_json::to_string(deferred_attempts)?;
            let connection = self.store.lock()?;
            let mut statement = connection.prepare(&format!(
                "SELECT rc.session_id,rc.requested_by,rc.state,rc.result_json,rc.attempt_id,
                        NOT {},
                        EXISTS(SELECT 1 FROM recovery_records failure
                          WHERE failure.attempt_id=rc.attempt_id
                            AND failure.state='attention_required'
                            AND json_extract(failure.detail_json,'$.kind')='coordinator_failure'
                            AND json_extract(failure.detail_json,'$.operation')='auto_resume'
                            AND json_extract(failure.detail_json,'$.causal_identity.session_id')=rc.session_id)
                 FROM restart_candidates rc JOIN sessions s ON s.id=rc.session_id
                 JOIN role_generations rg ON rg.id=s.role_generation_id
                 WHERE rc.state IN ('parked','queued_capacity') AND NOT {}
                   AND rc.attempt_id NOT IN (SELECT value FROM json_each(?1))
                 ORDER BY CASE rg.role WHEN 'manager' THEN 0 ELSE 1 END,rc.created_at,rc.session_id",
                crate::coordinator::coordinator_hold_absent("rc.attempt_id"),
                crate::store::provider_failure_hold_restricts("rc.attempt_id", "rg.role", "rg.lane_id")
            ))?;
            let rows = statement
                .query_map(rusqlite::params![deferred_json], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, bool>(5)?,
                        row.get::<_, bool>(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut due_human = None;
        let mut due_automatic = None;
        for (session, requested_by, state, result_json, attempt, held, own_failure) in candidates {
            {
                let reader = self.store.independent_reader()?;
                let connection = reader.lock()?;
                let task: String = connection.query_row(
                    "SELECT task_id FROM attempts WHERE id=?1",
                    [&attempt],
                    |row| row.get(0),
                )?;
                if crate::workflow::task_execution_retirement_problem(&connection, &task)?.is_some()
                    || crate::workflow::checkout_authorization_problem(&connection, &task)?
                        .is_some()
                    || !crate::store::session_workspace_supported(&connection, &session)?
                {
                    continue;
                }
                if crate::store::failure_stop_fence(&connection, &attempt)?.is_some() {
                    continue;
                }
                use crate::delivery::target::gate::{self, Status, Step};
                if !matches!(
                    gate::poll(&connection, &attempt, Step::FreshWork),
                    Status::Ordinary | Status::CheckApproval
                ) {
                    continue;
                }
                // A batch selected before revocation is not fresh consent to resume.
                if crate::workflow::task_access::restart_allowed_in(
                    &connection,
                    &self.store.compatibility_bundles,
                    &attempt,
                    true,
                )? == Some(false)
                {
                    continue;
                }
            }
            if own_failure {
                continue;
            }
            let result = match RestartCandidateResult::parse(&result_json).and_then(|result| {
                result.validate_candidate_state(&state, &session)?;
                Ok(result)
            }) {
                Ok(result) => result,
                Err(_) => continue,
            };
            let human_member =
                requested_by.as_deref() == Some("human") && result.restart.active_batch().is_some();
            if (held && !human_member)
                || result.restart.replacement_failures >= MAX_RESTART_REPLACEMENT_FAILURES
                || !restart_due(&result.restart.next_due_at, &due).map_err(|error| {
                    auto_resume_failure(error, &session, &attempt, StepEffect::None)
                })?
            {
                continue;
            }
            if human_member && due_human.is_none() {
                due_human = Some((session, attempt));
            } else if !human_member && due_automatic.is_none() {
                due_automatic = Some((session, attempt));
            }
        }
        let selected = due_human.map(|candidate| (candidate, false)).or_else(|| {
            enabled
                .then_some(due_automatic)
                .flatten()
                .map(|candidate| (candidate, true))
        });
        let Some(((session, attempt), automatic)) = selected else {
            return Ok(None);
        };
        // Admission is one transaction; finishing it may already have resumed the session.
        let start = self
            .start_restart_admission(&session, automatic, false, None, None)
            .map_err(|error| auto_resume_failure(error, &session, &attempt, StepEffect::None))?;
        let result = self.finish_restart_admission(start).map_err(|error| {
            auto_resume_failure(error, &session, &attempt, StepEffect::Possible)
        })?;
        Ok(Some(
            serde_json::json!({"action":"auto_resume","result":result}),
        ))
    }

    pub(crate) fn restart_receipt_page(
        &self,
        request: RestartReceiptRequest,
    ) -> Result<serde_json::Value> {
        let (ids, request_hash) = Self::restart_request(
            &request.operation_id,
            Some(&request.session_ids),
            Some(&request.reviews),
        )?;
        let mut result = self
            .store
            .operation_receipt(
                &request.operation_id,
                "human_control",
                "restart_resume",
                &request_hash,
            )?
            .context("No matching restart receipt is available. Check again before retrying.")?;
        validate_restart_receipt(&request.operation_id, &request.reviews, &result)?;
        let digest = json_hash(&result)?;
        let boot = self.service_boot_id();
        let identity = serde_json::json!({
            "operation_id":request.operation_id,"request_hash":request_hash,"receipt_digest":digest
        });
        // A receipt can settle while it is being inspected. Only that change or
        // a service change invalidates this cursor, not an unrelated workspace edit.
        let position =
            crate::workflow::history_read_position(request.cursor.as_deref(), boot, 1, &identity)?;
        let start = match position.as_slice() {
            [] if request.cursor.is_none() => 0,
            [ordinal] => {
                let start = ordinal.parse::<usize>()?;
                if start == 0
                    || start >= ids.len()
                    || start % 40 != 0
                    || request.cursor.as_ref()
                        != Some(&crate::workflow::history_cursor(
                            boot,
                            1,
                            &identity,
                            vec![start.to_string()],
                        )?)
                {
                    bail!("Invalid restart receipt page. Check the request again.")
                }
                start
            }
            _ => bail!("Invalid restart receipt page. Check the request again."),
        };
        let end = (start + 40).min(ids.len());
        let next = if end < ids.len() {
            Some(crate::workflow::history_cursor(
                boot,
                1,
                &identity,
                vec![end.to_string()],
            )?)
        } else {
            None
        };
        let outcomes = result["outcomes"]
            .as_array_mut()
            .context("Missing restart outcomes")?;
        outcomes.truncate(end);
        outcomes.drain(..start);
        Ok(serde_json::json!({
            "instance_key":self.paths.root_key(),"incarnation":boot,"request_hash":request_hash,
            "receipt_digest":digest,"cursor":request.cursor,"next_cursor":next,
            "start":start,"total":ids.len(),"result":result
        }))
    }

    fn resume_restart_sessions_inner(
        &self,
        operation_id: &str,
        selected: Option<&[String]>,
        reviews: Option<&[RestartReview]>,
    ) -> Result<serde_json::Value> {
        let (ids, request_hash) = Self::restart_request(operation_id, selected, reviews)?;
        // Drain must wait to capture desired-running sessions until direct launch and settlement finish.
        let _coordinator = self
            .coordinator_lock
            .lock()
            .map_err(|_| anyhow!("coordinator mutex is poisoned"))?;
        if reviews.is_none() {
            self.store
                .require_execution_unheld("restart session resume")?;
            if !self.dispatch_enabled() {
                bail!("service is draining; restart resume is disabled")
            }
            if let Some(receipt) = self.store.operation_receipt(
                operation_id,
                "human_control",
                "restart_resume",
                &request_hash,
            )? {
                return Ok(receipt);
            }
        }
        if selected.is_some() && ids.len() == 1 {
            let start = self.start_restart_admission(
                &ids[0],
                false,
                true,
                Some((operation_id, &request_hash)),
                reviews.map(|rows| &rows[0]),
            )?;
            return self.finish_restart_admission(start);
        }
        self.queue_restart_batch(
            operation_id,
            &request_hash,
            selected.map(|_| ids.as_slice()),
            reviews,
        )
    }

    fn require_reviewed_restart_dispatch(&self, tx: &Transaction<'_>) -> Result<()> {
        if !self.dispatch_enabled() || self.is_draining() {
            bail!("service is draining; restart resume is disabled")
        }
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records
             WHERE id='database-restore-hold' AND state='attention_required')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            bail!("restart session resume is disabled by the database restore hold")
        }
        Ok(())
    }

    fn queue_restart_batch(
        &self,
        operation_id: &str,
        request_hash: &str,
        selected: Option<&[String]>,
        reviews: Option<&[RestartReview]>,
    ) -> Result<serde_json::Value> {
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(receipt) = restart_receipt_in(&tx, operation_id, request_hash, reviews)? {
            return Ok(receipt);
        }
        let changed = if let Some(rows) = reviews {
            self.require_reviewed_restart_dispatch(&tx)?;
            Some(changed_restart_reviews(&tx, rows)?)
        } else {
            None
        };
        let candidates = {
            let scope = if selected.is_some() {
                "rc.session_id IN (SELECT value FROM json_each(?1))"
            } else {
                "?1 IS NULL"
            };
            let mut statement = tx.prepare(&format!(
                "SELECT rc.session_id,rc.state,rc.reason,rc.result_json
                 FROM restart_candidates rc JOIN sessions s ON s.id=rc.session_id
                 JOIN role_generations rg ON rg.id=s.role_generation_id
                 WHERE {scope}
                 ORDER BY CASE rg.role WHEN 'manager' THEN 0 ELSE 1 END,rc.created_at,rc.session_id",
            ))?;
            let rows = statement
                .query_map([selected.map(serde_json::to_string).transpose()?], |row| {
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
        let known = candidates
            .iter()
            .map(|candidate| candidate.0.clone())
            .collect::<HashSet<_>>();
        let mut queued = Vec::new();
        let mut omitted = Vec::new();
        let mut outcomes = Vec::new();
        let mut accepted = Vec::new();
        for (session, state, reason, raw_result) in candidates {
            if !matches!(state.as_str(), "parked" | "queued_capacity" | "failed") {
                if selected.is_none() {
                    continue;
                }
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,
                    "state":"omitted",
                    "reason":if state=="resumed"{"session was already resumed"}else{reason.as_str()},
                    "candidate_state":state,
                }));
                continue;
            }
            // Ordinary ineligibility is an omission. Invalid accounting makes the
            // entire batch unsafe, including any earlier selections in this transaction.
            let invalid = || {
                format!("No sessions were queued by this request. Restart candidate {session} has invalid durable accounting. Review its recovery details before retrying Resume eligible.")
            };
            let result = match checked_restart_result(&raw_result, &state, &session) {
                Ok(result) => result,
                Err(_) if reviews.is_some() => {
                    // Nothing is written until every qualifying member has been checked.
                    let ids = selected.context("Missing reviewed selection")?;
                    let reason = invalid();
                    let refused = ids.iter().map(|id| serde_json::json!({
                        "session_id":id,"state":"omitted","reason_code":"restart.invalid_accounting",
                        "reason":reason,"invalid_session_id":session
                    })).collect();
                    let result = restart_operation_result(
                        Some(operation_id),
                        "selected",
                        ids,
                        &[],
                        ids,
                        refused,
                    );
                    insert_restart_receipt_in(&tx, operation_id, request_hash, &result, &now)?;
                    tx.commit()?;
                    return Ok(result);
                }
                Err(error) => return Err(error.context(invalid())),
            };
            if changed
                .as_ref()
                .is_some_and(|ids| ids.contains(session.as_str()))
            {
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,"state":"omitted","reason":REVIEW_CHANGED,
                    "reason_code":"restart.review_changed"
                }));
                continue;
            }
            if let Some(batch) = result.restart.active_batch() {
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,
                    "state":"omitted",
                    "reason":"candidate already belongs to an active restart batch",
                    "batch_operation_id":batch.operation_id,
                }));
                continue;
            }
            if reviews.is_some() && state == "queued_capacity" {
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,"state":"omitted","reason":"This session is already queued."
                }));
                continue;
            }
            if let Some(held) = crate::store::provider_failure_hold_for_session(&tx, &session)? {
                omitted.push(session.clone());
                outcomes.push(held_restart_outcome(&session, &held));
                continue;
            }
            let mut facts = crate::recovery::restart_session_facts(
                &tx,
                &self.store.compatibility_bundles,
                Some(&session),
            )?;
            let Some(facts) = facts.pop() else {
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({"session_id":session,"state":"omitted","reason":"session is not a durable restart candidate"}));
                continue;
            };
            if reviews.is_some()
                && crate::store::failure_stop_fence(&tx, &facts.attempt_id)?.is_some()
            {
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,"state":"held","reason_code":"restart.stop_pending",
                    "reason":"The failed-session stop keeps this task paused."
                }));
                continue;
            }
            if let Some(gate) =
                restart_access_gate(&tx, &facts, true)?.or_else(|| facts.admission_gate(false))
            {
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,"state":"omitted","reason":gate.message(),"reason_code":gate.reason_code()
                }));
                continue;
            }
            if let Err(error) = crate::trip::require_attempt_ready(&tx, &facts.attempt_id, None) {
                if reviews.is_some() && error.is::<rusqlite::Error>() {
                    return Err(error);
                }
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,"state":"omitted","reason":format!("{error:#}"),"reason_code":"restart.trip_not_ready"
                }));
                continue;
            }
            if let Err(error) = crate::store::require_restart_role_authority(
                &tx,
                &facts.attempt_id,
                &facts.role_generation_id,
            ) {
                if reviews.is_some() && error.is::<rusqlite::Error>() {
                    return Err(error);
                }
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,"state":"omitted","reason":error.to_string(),"reason_code":"restart.explorer_inactive"
                }));
                continue;
            }
            if accepted.len() == MAX_RESTART_BATCH {
                omitted.push(session.clone());
                outcomes.push(serde_json::json!({
                    "session_id":session,"state":"omitted","reason":"bounded restart batch capacity is four sessions"
                }));
                continue;
            }
            accepted.push((session, state, raw_result, result));
        }
        if let Some(selected) = selected {
            for session in selected {
                if !known.contains(session) {
                    omitted.push(session.clone());
                    outcomes.push(serde_json::json!({
                        "session_id":session,"state":"omitted","reason":"session is not a durable restart candidate"
                    }));
                }
            }
        }
        let members = accepted
            .iter()
            .map(|candidate| candidate.0.clone())
            .collect::<Vec<_>>();
        for (index, (session, state, raw_result, mut result)) in accepted.into_iter().enumerate() {
            result.restart.begin_batch(RestartBatchV1 {
                operation_id: operation_id.to_owned(),
                ordinal: u8::try_from(index + 1).expect("restart batch is bounded to four"),
                members: members.clone(),
                membership: RestartBatchMembership::Queued,
            })?;
            result.restart.next_due_at = Some(now.clone());
            result.restart.admission = None;
            result.set(
                "queue",
                serde_json::json!({"operation_id":operation_id,"ordinal":index + 1}),
            );
            let changed = tx.execute(
                "UPDATE restart_candidates SET state='queued_capacity',requested_by='human',
                        reason='queued for serialized exact-resume admission',result_json=?1,updated_at=?2
                 WHERE session_id=?3 AND state=?4 AND result_json=?5",
                rusqlite::params![result.encode()?, now, session, state, raw_result],
            )?;
            if changed != 1 {
                bail!("restart candidate {session} changed while its batch was being recorded")
            }
            queued.push(session.clone());
            outcomes.push(serde_json::json!({
                "session_id":session,"state":"queued","reason":"queued for serialized exact-resume admission",
                "batch_operation_id":operation_id,"ordinal":index + 1
            }));
        }
        if let Some(reviews) = reviews {
            let order: HashMap<_, _> = reviews
                .iter()
                .enumerate()
                .map(|(i, row)| (row.session_id.as_str(), i))
                .collect();
            outcomes.sort_by_key(|row| {
                row["session_id"]
                    .as_str()
                    .and_then(|id| order.get(id).copied())
            });
        }
        let result = restart_operation_result(
            Some(operation_id),
            if selected.is_some() {
                "selected"
            } else {
                "eligible"
            },
            selected.unwrap_or_default(),
            &queued,
            &omitted,
            outcomes,
        );
        insert_restart_receipt_in(&tx, operation_id, request_hash, &result, &now)?;
        tx.commit()?;
        Ok(result)
    }

    fn start_restart_admission(
        &self,
        session: &str,
        automatic: bool,
        bypass_capacity_delay: bool,
        receipt: Option<(&str, &str)>,
        review: Option<&RestartReview>,
    ) -> Result<RestartAdmissionStart> {
        let now = Utc::now();
        let now_text = now.to_rfc3339();
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some((operation_id, request_hash)) = receipt {
            if let Some(existing) = restart_receipt_in(
                &tx,
                operation_id,
                request_hash,
                review.map(std::slice::from_ref),
            )? {
                return Ok(RestartAdmissionStart::Finished(existing));
            }
        }
        if review.is_some() {
            self.require_reviewed_restart_dispatch(&tx)?;
        }
        let finish =
            |tx: Transaction<'_>, outcome: serde_json::Value| -> Result<RestartAdmissionStart> {
                let ids = [session.to_owned()];
                let result = restart_operation_result(
                    receipt.map(|value| value.0),
                    if automatic { "auto" } else { "selected" },
                    &ids,
                    &[],
                    &ids,
                    vec![outcome],
                );
                if let Some((operation_id, request_hash)) = receipt {
                    insert_restart_receipt_in(&tx, operation_id, request_hash, &result, &now_text)?;
                }
                tx.commit()?;
                Ok(RestartAdmissionStart::Finished(result))
            };
        let candidate: Option<(String, String, String)> = tx
            .query_row(
                "SELECT state,reason,result_json FROM restart_candidates WHERE session_id=?1",
                rusqlite::params![session],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((candidate_state, candidate_reason, raw_result)) = candidate else {
            let outcome = serde_json::json!({
                "session_id":session,"state":"omitted","reason":"session is not a durable restart candidate"
            });
            return finish(tx, outcome);
        };
        let mut candidate_result = match checked_restart_result(
            &raw_result,
            &candidate_state,
            session,
        ) {
            Ok(result) => result,
            Err(_) if review.is_some() => {
                return finish(
                    tx,
                    serde_json::json!({
                        "session_id":session,"state":"omitted","reason_code":"restart.invalid_accounting",
                        "reason":"This session has invalid durable accounting. Check recovery before trying again."
                    }),
                )
            }
            Err(error) => {
                return Err(error.context(format!(
                    "restart candidate {session} has invalid durable accounting"
                )))
            }
        };
        if let Some(row) = review {
            if !changed_restart_reviews(&tx, std::slice::from_ref(row))?.is_empty() {
                return finish(
                    tx,
                    serde_json::json!({
                        "session_id":session,"state":"omitted","reason_code":"restart.review_changed",
                        "reason":REVIEW_CHANGED
                    }),
                );
            }
        }
        if candidate_state == "admitting" {
            let outcome = serde_json::json!({
                "session_id":session,
                "state":"omitted",
                "reason":"an existing serialized restart admission still owns this candidate"
            });
            return finish(tx, outcome);
        }
        if !matches!(
            candidate_state.as_str(),
            "parked" | "queued_capacity" | "failed"
        ) {
            let outcome = serde_json::json!({
                "session_id":session,
                "state":"omitted",
                "reason":candidate_reason,
                "candidate_state":candidate_state
            });
            return finish(tx, outcome);
        }
        if !bypass_capacity_delay && !restart_due(&candidate_result.restart.next_due_at, &now)? {
            let outcome = serde_json::json!({
                "session_id":session,"state":"queued_capacity","reason":"restart candidate is not due yet",
                "next_due_at":candidate_result.restart.next_due_at
            });
            tx.commit()?;
            return Ok(RestartAdmissionStart::Finished(restart_operation_result(
                receipt.map(|value| value.0),
                if automatic { "auto" } else { "selected" },
                &[session.to_owned()],
                &[],
                &[session.to_owned()],
                vec![outcome],
            )));
        }
        let reviewed_queue = review.is_some() && candidate_state == "queued_capacity";
        if let Some((operation_id, _)) = receipt {
            if !reviewed_queue && candidate_result.restart.active_batch().is_none() {
                candidate_result.restart.begin_batch(RestartBatchV1 {
                    operation_id: operation_id.to_owned(),
                    ordinal: 1,
                    members: vec![session.to_owned()],
                    membership: RestartBatchMembership::Queued,
                })?;
            }
        }
        if let Some(held) = crate::store::provider_failure_hold_for_session(&tx, session)? {
            if review.is_some() {
                return finish(tx, held_restart_outcome(session, &held));
            }
            return Ok(RestartAdmissionStart::Finished(restart_operation_result(
                receipt.map(|value| value.0),
                if automatic { "auto" } else { "selected" },
                &[session.to_owned()],
                &[],
                &[session.to_owned()],
                vec![held_restart_outcome(session, &held)],
            )));
        }
        let mut facts = crate::recovery::restart_session_facts(
            &tx,
            &self.store.compatibility_bundles,
            Some(session),
        )?;
        let Some(facts) = facts.pop() else {
            if review.is_none() {
                bail!("session is not a durable restart candidate")
            }
            return finish(
                tx,
                serde_json::json!({
                    "session_id":session,"state":"omitted","reason":"This session is no longer a restart candidate."
                }),
            );
        };
        // Revocation stops the background worker. Only a fresh explicit request
        // may resume that member, keeping its original batch and ordinal.
        let access_gate = restart_access_gate(&tx, &facts, receipt.is_none())?;
        if reviewed_queue
            && access_gate != Some(crate::recovery::RestartGate::OriginalFolderRetired)
            && (facts.task_access_gate(true)
                != Some(crate::recovery::RestartGate::ExplicitResumeRequired)
                || candidate_result
                    .get("native_resume_forbidden")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true))
        {
            return finish(
                tx,
                serde_json::json!({
                    "session_id":session,"state":"omitted","reason":"This session is already queued or being admitted."
                }),
            );
        }
        if let Err(error) = crate::store::require_failure_stop_released(&tx, &facts.attempt_id) {
            if review.is_none() || error.is::<rusqlite::Error>() {
                return Err(error);
            }
            return finish(
                tx,
                serde_json::json!({
                    "session_id":session,"state":"held","reason_code":"restart.stop_pending","reason":error.to_string()
                }),
            );
        }
        // Recheck in the admission transaction. A preference or grant change
        // during selection must leave the candidate parked for manual resume.
        let held = if automatic
            && !tx.query_row(
                "SELECT auto_resume_eligible FROM instance_settings WHERE singleton=1",
                [],
                |row| row.get::<_, bool>(0),
            )? {
            Some((
                "restart.automatic_resume_disabled",
                "Automatic resume is off.",
            ))
        } else {
            access_gate.map(|gate| (gate.reason_code(), gate.message()))
        };
        if let Some((code, reason)) = held {
            return finish(
                tx,
                serde_json::json!({
                    "session_id":session,"state":"omitted","reason":reason,"reason_code":code
                }),
            );
        }
        let refusal = if let Some(gate) = facts.admission_gate(automatic) {
            Some((gate.reason_code(), gate.message().to_owned()))
        } else if let Err(error) = crate::store::require_restart_role_authority(
            &tx,
            &facts.attempt_id,
            &facts.role_generation_id,
        ) {
            if review.is_some() && error.is::<rusqlite::Error>() {
                return Err(error);
            }
            Some(("restart.explorer_inactive", error.to_string()))
        } else if let Err(error) = crate::trip::require_attempt_ready(&tx, &facts.attempt_id, None)
        {
            if review.is_some() && error.is::<rusqlite::Error>() {
                return Err(error);
            }
            Some(("restart.trip_not_ready", format!("{error:#}")))
        } else {
            None
        };
        if let Some((reason_code, reason)) = refusal {
            if reviewed_queue {
                return finish(
                    tx,
                    serde_json::json!({
                        "session_id":session,"state":"omitted","reason_code":reason_code,"reason":reason
                    }),
                );
            }
            candidate_result.restart.terminalize_batch();
            candidate_result.set(
                "admission_rejection",
                serde_json::json!({"reason_code":reason_code,"reason":reason}),
            );
            let changed = tx.execute(
                "UPDATE restart_candidates SET state='blocked',reason=?1,result_json=?2,updated_at=?3
                 WHERE session_id=?4 AND state=?5 AND result_json=?6",
                rusqlite::params![
                    reason,
                    candidate_result.encode()?,
                    now_text,
                    session,
                    candidate_state,
                    raw_result
                ],
            )?;
            if changed != 1 {
                bail!("restart candidate changed while admission refusal was recorded")
            }
            let outcome = serde_json::json!({
                "session_id":session,"state":"blocked","reason":reason,"reason_code":reason_code,
                "prior_reason":candidate_reason
            });
            return finish(tx, outcome);
        }
        if let Err(error) = crate::scheduler::run_controls::reacquire(&tx, &facts.attempt_id) {
            if review.is_none() || error.is::<rusqlite::Error>() {
                return Err(error);
            }
            return finish(
                tx,
                serde_json::json!({
                    "session_id":session,"state":"held","reason_code":"restart.workspace_held",
                    "reason":error.to_string()
                }),
            );
        }
        let (prior_transcript_epoch, resume_count): (String, i64) = tx.query_row(
            "SELECT transcript_epoch,resume_count FROM sessions WHERE id=?1",
            rusqlite::params![session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let expected_resume_ordinal = u32::try_from(
            resume_count
                .checked_add(1)
                .ok_or_else(|| anyhow!("resume ordinal overflow"))?,
        )
        .map_err(|_| anyhow!("resume ordinal is outside the supported range"))?;
        let admission_id = uuid::Uuid::new_v4().to_string();
        candidate_result.restart.admission = Some(RestartAdmissionV1 {
            id: admission_id.clone(),
            attempt_id: facts.attempt_id.clone(),
            role_generation_id: facts.role_generation_id.clone(),
            expected_task_version: facts.task_version,
            prior_candidate_state: candidate_state.clone(),
            prior_transcript_epoch: prior_transcript_epoch.clone(),
            expected_resume_ordinal,
            requested_by: if automatic { "auto" } else { "human" }.to_owned(),
        });
        if let Some(batch) = candidate_result.restart.batch.as_mut() {
            if batch.membership.active() {
                batch.membership = RestartBatchMembership::Admitting;
            }
        }
        candidate_result.set(
            "last_admission",
            serde_json::json!({"id":admission_id,"expected_resume_ordinal":expected_resume_ordinal}),
        );
        let changed = tx.execute(
            "UPDATE restart_candidates SET state='admitting',requested_by=?1,
                    reason='serialized exact-resume admission granted',result_json=?2,updated_at=?3
             WHERE session_id=?4 AND state=?5 AND result_json=?6",
            rusqlite::params![
                if automatic { "auto" } else { "human" },
                candidate_result.encode()?,
                now_text,
                session,
                candidate_state,
                raw_result
            ],
        )?;
        if changed != 1 {
            bail!("restart candidate changed while admission authority was reserved")
        }
        tx.execute(
            "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2",
            rusqlite::params![now_text, facts.attempt_id],
        )?;
        tx.execute(
            "UPDATE tasks SET attention='none',updated_at=?1 WHERE id=?2",
            rusqlite::params![now_text, facts.task_id],
        )?;
        tx.execute(
            "UPDATE claims SET state='running',updated_at=?1 WHERE attempt_id=?2 AND state='unknown'",
            rusqlite::params![now_text, facts.attempt_id],
        )?;
        if let Some((operation_id, request_hash)) = receipt {
            let mut reserved = pending_restart_result(operation_id, session, &admission_id);
            if let Some(row) = review {
                reserved["outcomes"][0]["review_digest"] = row.review_digest.as_str().into();
            }
            insert_restart_receipt_in(&tx, operation_id, request_hash, &reserved, &now_text)?;
        }
        tx.commit()?;
        Ok(RestartAdmissionStart::Started(RestartAdmissionTicket {
            session_id: session.to_owned(),
            attempt_id: facts.attempt_id,
            task_id: facts.task_id,
            role_generation_id: facts.role_generation_id,
            expected_task_version: facts.task_version,
            admission_id,
            expected_resume_ordinal,
            prior_transcript_epoch,
            automatic,
            receipt: receipt.map(|(operation_id, request_hash)| {
                (operation_id.to_owned(), request_hash.to_owned())
            }),
        }))
    }

    fn finish_restart_admission(&self, start: RestartAdmissionStart) -> Result<serde_json::Value> {
        let ticket = match start {
            RestartAdmissionStart::Started(ticket) => ticket,
            RestartAdmissionStart::Finished(result) => return Ok(result),
        };
        let resume = self
            .resume_role_session_inner(
                &ticket.session_id,
                "",
                None,
                false,
                Some(ticket.binding()),
                None,
            )
            .and_then(browser_launch_dispatch_result);
        self.record_restart_admission_outcome(ticket, resume)
    }

    fn record_restart_admission_outcome(
        &self,
        ticket: RestartAdmissionTicket,
        resume: Result<ValidationLaunchResult>,
    ) -> Result<serde_json::Value> {
        let now = Utc::now();
        let now_text = now.to_rfc3339();
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current: Option<(String, String)> = tx
            .query_row(
                "SELECT state,result_json FROM restart_candidates WHERE session_id=?1",
                rusqlite::params![ticket.session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((candidate_state, raw_result)) = current else {
            let result = finish_stale_restart_outcome(
                &tx,
                &ticket,
                "restart candidate was removed",
                &now_text,
            )?;
            tx.commit()?;
            return Ok(result);
        };
        let mut candidate_result = RestartCandidateResult::parse(&raw_result)?;
        candidate_result.validate_candidate_state(&candidate_state, &ticket.session_id)?;
        let admission_matches = candidate_state == "admitting"
            && candidate_result
                .restart
                .admission
                .as_ref()
                .is_some_and(|admission| {
                    admission.id == ticket.admission_id
                        && admission.attempt_id == ticket.attempt_id
                        && admission.role_generation_id == ticket.role_generation_id
                        && admission.expected_task_version == ticket.expected_task_version
                        && admission.expected_resume_ordinal == ticket.expected_resume_ordinal
                        && admission.prior_transcript_epoch == ticket.prior_transcript_epoch
                });
        if !admission_matches {
            let result = finish_stale_restart_outcome(
                &tx,
                &ticket,
                "newer restart authority replaced this admission",
                &now_text,
            )?;
            tx.commit()?;
            return Ok(result);
        }
        let (
            session_status,
            resume_count,
            transcript_epoch,
            generation,
            attempt_status,
            task_attention,
            task_version,
            current_configuration,
            controls_clear,
        ): (String, i64, String, String, String, String, i64, bool, bool) = tx.query_row(
            "SELECT s.status,s.resume_count,s.transcript_epoch,s.role_generation_id,
                    a.status,t.attention,t.version,
                    EXISTS(SELECT 1 FROM role_settings setting
                      WHERE setting.task_id=t.id AND setting.role=rg.role
                        AND setting.revision=rg.config_revision
                        AND setting.effective_generation_id=rg.id)
                      OR (rg.role='implementer' AND rg.lane_id!='default' AND EXISTS(
                        SELECT 1 FROM lane_generations lane WHERE lane.lane_id=rg.lane_id
                          AND lane.effective_generation_id=rg.id)),
                    NOT EXISTS(SELECT 1 FROM controls control WHERE control.attempt_id=a.id
                      AND ((control.kind IN ('pause_now','pause_after_role','cancel')
                            AND control.state IN ('requested','draining','recovery_required'))
                        OR (control.kind IN ('manager_stop','manager_change')
                            AND control.state NOT IN ('finished','cancelled','superseded','rejected'))))
             FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
             WHERE s.id=?1 AND rg.attempt_id=?2 AND t.id=?3",
            rusqlite::params![ticket.session_id, ticket.attempt_id, ticket.task_id],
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
                ))
            },
        )?;
        let invocation: Option<(String, String)> = tx
            .query_row(
                "SELECT state,transcript_epoch FROM resume_invocations
                 WHERE session_id=?1 AND resume_ordinal=?2",
                rusqlite::params![ticket.session_id, ticket.expected_resume_ordinal],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let authority_current = attempt_status == "running"
            && task_attention == "none"
            && task_version == ticket.expected_task_version
            && current_configuration
            && controls_clear;
        let unchanged_preflight = invocation.is_none()
            && session_status == "exited"
            && resume_count + 1 == i64::from(ticket.expected_resume_ordinal)
            && transcript_epoch == ticket.prior_transcript_epoch
            && generation == ticket.role_generation_id;
        if !authority_current {
            let result = if resume.is_err() && unchanged_preflight {
                block_unreserved_stale_admission(
                    &tx,
                    &ticket,
                    &raw_result,
                    candidate_result,
                    current_configuration,
                    &now_text,
                )?
            } else {
                finish_stale_restart_outcome(
                    &tx,
                    &ticket,
                    "task, attempt, control, or role-generation authority changed during exact resume",
                    &now_text,
                )?
            };
            tx.commit()?;
            return Ok(result);
        }
        let exact_success = resume.as_ref().ok().is_some_and(|result| {
            result.session_id == ticket.session_id
                && result.role_generation_id == ticket.role_generation_id
                && generation == ticket.role_generation_id
                && session_status == "running"
                && resume_count == i64::from(ticket.expected_resume_ordinal)
                && invocation
                    .as_ref()
                    .is_some_and(|(state, epoch)| state == "running" && epoch == &transcript_epoch)
        });
        let proven_nondelivery = invocation.as_ref().is_some_and(|(state, _)| {
            state == "proven_nondelivery"
                && session_status == "exited"
                && resume_count == i64::from(ticket.expected_resume_ordinal)
                && transcript_epoch == ticket.prior_transcript_epoch
                && generation == ticket.role_generation_id
        });
        let typed_capacity = resume
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<RoleResumeCapacityError>())
            .filter(|_| unchanged_preflight);
        let (state, reason, delivery) = if exact_success {
            (
                "resumed",
                "exact native resume is running".to_owned(),
                "running",
            )
        } else if let Some(capacity) = typed_capacity {
            candidate_result.restart.capacity_deferrals = candidate_result
                .restart
                .capacity_deferrals
                .saturating_add(1);
            let delay = restart_capacity_delay(candidate_result.restart.capacity_deferrals);
            let due = now + ChronoDuration::seconds(delay);
            candidate_result.restart.next_due_at = Some(due.to_rfc3339());
            candidate_result.restart.admission = None;
            if let Some(batch) = candidate_result.restart.batch.as_mut() {
                if batch.membership.active() {
                    batch.membership = RestartBatchMembership::Queued;
                }
            }
            (
                "queued_capacity",
                format!("{capacity} Retry deferred until {}", due.to_rfc3339()),
                "not_attempted_capacity",
            )
        } else {
            let counted = resume.is_err() && (unchanged_preflight || proven_nondelivery);
            if counted {
                candidate_result.restart.replacement_failures = candidate_result
                    .restart
                    .replacement_failures
                    .saturating_add(1)
                    .min(MAX_RESTART_REPLACEMENT_FAILURES);
            }
            candidate_result.restart.terminalize_batch();
            let uncertain = !counted;
            let capped =
                candidate_result.restart.replacement_failures >= MAX_RESTART_REPLACEMENT_FAILURES;
            let error = resume
                .as_ref()
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_else(|| {
                    "resume returned success without matching durable invocation evidence"
                        .to_owned()
                });
            (
                if uncertain || capped {
                    "blocked"
                } else {
                    "failed"
                },
                if capped {
                    format!(
                        "three proven preflight or nondelivery failures exhausted exact retry authority; last failure: {error}"
                    )
                } else if uncertain {
                    format!("resume delivery is uncertain and cannot retry automatically: {error}")
                } else {
                    error
                },
                if uncertain {
                    "uncertain_or_delivered"
                } else if proven_nondelivery {
                    "proven_nondelivery"
                } else {
                    "preflight_failure"
                },
            )
        };
        if exact_success {
            candidate_result.restart.admission = None;
            candidate_result.restart.next_due_at = None;
            if let Some(batch) = candidate_result.restart.batch.as_mut() {
                if batch.membership.active() {
                    batch.membership = RestartBatchMembership::Completed;
                }
            }
        }
        candidate_result.set(
            "last_resume_outcome",
            serde_json::json!({
                "admission_id":ticket.admission_id,"state":state,"delivery":delivery,
                "expected_resume_ordinal":ticket.expected_resume_ordinal,
                "invocation_state":invocation.as_ref().map(|value| value.0.as_str())
            }),
        );
        let replacement_failures = candidate_result.restart.replacement_failures;
        let encoded = candidate_result.encode()?;
        let changed = tx.execute(
            "UPDATE restart_candidates SET state=?1,reason=?2,result_json=?3,updated_at=?4
             WHERE session_id=?5 AND state='admitting' AND result_json=?6",
            rusqlite::params![
                state,
                reason,
                encoded,
                now_text,
                ticket.session_id,
                raw_result
            ],
        )?;
        if changed != 1 {
            let result = finish_stale_restart_outcome(
                &tx,
                &ticket,
                "restart candidate changed before its outcome committed",
                &now_text,
            )?;
            tx.commit()?;
            return Ok(result);
        }
        let active_restored: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM restart_candidates rc JOIN sessions s ON s.id=rc.session_id
             WHERE rc.attempt_id=?1 AND rc.session_id!=?2 AND rc.state='resumed' AND s.status='running')",
            rusqlite::params![ticket.attempt_id, ticket.session_id],
            |row| row.get(0),
        )?;
        match state {
            "resumed" => {
                tx.execute(
                    "UPDATE sessions SET desired_running=0 WHERE id=?1 AND role_generation_id=?2",
                    rusqlite::params![ticket.session_id, ticket.role_generation_id],
                )?;
                tx.execute(
                    "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2",
                    rusqlite::params![now_text, ticket.attempt_id],
                )?;
                tx.execute(
                    "UPDATE tasks SET attention='none',updated_at=?1 WHERE id=?2",
                    rusqlite::params![now_text, ticket.task_id],
                )?;
            }
            "queued_capacity" => {
                tx.execute(
                    "UPDATE attempts SET status=CASE WHEN ?1 THEN 'running' ELSE 'restart_parked' END,updated_at=?2 WHERE id=?3",
                    rusqlite::params![active_restored, now_text, ticket.attempt_id],
                )?;
                tx.execute(
                    "UPDATE tasks SET attention=CASE WHEN ?1 THEN 'none' ELSE 'restart_parked' END,updated_at=?2 WHERE id=?3",
                    rusqlite::params![active_restored, now_text, ticket.task_id],
                )?;
            }
            "failed" => {
                tx.execute(
                    "UPDATE attempts SET status=CASE WHEN ?1 THEN 'running' ELSE 'needs_input' END,updated_at=?2 WHERE id=?3",
                    rusqlite::params![active_restored, now_text, ticket.attempt_id],
                )?;
                tx.execute(
                    "UPDATE tasks SET attention=CASE WHEN ?1 THEN 'none' ELSE 'resume_failed' END,updated_at=?2 WHERE id=?3",
                    rusqlite::params![active_restored, now_text, ticket.task_id],
                )?;
            }
            _ => {
                tx.execute(
                    "UPDATE attempts SET status=CASE WHEN ?1 THEN 'running' ELSE 'needs_recovery' END,updated_at=?2 WHERE id=?3",
                    rusqlite::params![active_restored, now_text, ticket.attempt_id],
                )?;
                tx.execute(
                    "UPDATE tasks SET attention=CASE WHEN ?1 THEN 'none' ELSE 'needs_recovery' END,updated_at=?2 WHERE id=?3",
                    rusqlite::params![active_restored, now_text, ticket.task_id],
                )?;
                if !active_restored {
                    tx.execute(
                        "UPDATE claims SET state='unknown',updated_at=?1 WHERE attempt_id=?2",
                        rusqlite::params![now_text, ticket.attempt_id],
                    )?;
                }
            }
        }
        let outcome = serde_json::json!({
            "session_id":ticket.session_id,"state":state,"reason":reason,"delivery":delivery,
            "replacement_failures":replacement_failures,
        });
        let queued = (state == "queued_capacity").then(|| vec![ticket.session_id.clone()]);
        let omitted = (!matches!(state, "resumed" | "queued_capacity"))
            .then(|| vec![ticket.session_id.clone()]);
        let result = restart_operation_result(
            ticket.receipt.as_ref().map(|value| value.0.as_str()),
            if ticket.automatic { "auto" } else { "selected" },
            &[ticket.session_id.clone()],
            queued.as_deref().unwrap_or_default(),
            omitted.as_deref().unwrap_or_default(),
            vec![outcome],
        );
        update_restart_receipt_in(&tx, &ticket, &result)?;
        tx.commit()?;
        Ok(result)
    }
}

fn auto_resume_failure(
    error: anyhow::Error,
    session: &str,
    attempt: &str,
    effect: StepEffect,
) -> anyhow::Error {
    crate::coordinator::subject_failure(
        error,
        attempt,
        crate::coordinator::SubjectStep::AutoResume,
        effect,
        serde_json::json!({"session_id":session}),
    )
}

fn restart_due(next_due_at: &Option<String>, now: &chrono::DateTime<Utc>) -> Result<bool> {
    let Some(next_due_at) = next_due_at.as_deref() else {
        return Ok(true);
    };
    let due = chrono::DateTime::parse_from_rfc3339(next_due_at)
        .map_err(|_| anyhow!("restart candidate next_due_at is malformed"))?;
    Ok(due.with_timezone(&Utc) <= now.clone())
}

fn restart_capacity_delay(deferrals: u32) -> i64 {
    match deferrals {
        0 | 1 => 2,
        2 => 4,
        3 => 8,
        4 => 16,
        5 => 30,
        _ => 60,
    }
}

fn block_unreserved_stale_admission(
    tx: &Transaction<'_>,
    ticket: &RestartAdmissionTicket,
    raw_result: &str,
    mut candidate_result: RestartCandidateResult,
    generation_current: bool,
    now: &str,
) -> Result<serde_json::Value> {
    let reason = "Restart authorization changed before the resume was reserved. Nothing was delivered. Your decision is required.";
    candidate_result.restart.terminalize_batch();
    candidate_result.set(
        "startup_admission_reconciliation",
        serde_json::json!({
            "delivery":"proven_nondelivery_or_preflight",
            "authority":"stale",
            "invocation_state":"not_reserved",
            "expected_resume_ordinal":ticket.expected_resume_ordinal,
            "prior_transcript_epoch":ticket.prior_transcript_epoch,
            "admission_id":ticket.admission_id,
            "role_generation_id":ticket.role_generation_id,
            "recovery_id":serde_json::Value::Null,
        }),
    );
    candidate_result.set(
        "last_resume_outcome",
        serde_json::json!({
            "admission_id":ticket.admission_id,"state":"blocked","delivery":"proven_nondelivery",
            "expected_resume_ordinal":ticket.expected_resume_ordinal,"invocation_state":serde_json::Value::Null
        }),
    );
    let replacement_failures = candidate_result.restart.replacement_failures;
    let changed = tx.execute(
        "UPDATE restart_candidates SET state='blocked',reason=?1,result_json=?2,updated_at=?3
         WHERE session_id=?4 AND state='admitting' AND result_json=?5",
        rusqlite::params![
            reason,
            candidate_result.encode()?,
            now,
            ticket.session_id,
            raw_result
        ],
    )?;
    if changed != 1 {
        return finish_stale_restart_outcome(
            tx,
            ticket,
            "restart candidate changed before its outcome committed",
            now,
        );
    }
    // Only this admission's own running hand-off is undone; a newer control, generation,
    // task decision or still-running restored peer keeps the attempt and task as they are.
    let reparked = generation_current
        && tx.execute(
            "UPDATE attempts SET status='restart_parked',updated_at=?1
             WHERE id=?2 AND task_id=?3 AND status='running'
               AND id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=?3
                       ORDER BY latest.created_at DESC LIMIT 1)
               AND EXISTS(SELECT 1 FROM tasks t WHERE t.id=?3 AND t.attention='none'
                 AND t.archived_at IS NULL AND t.lifecycle IN ('in_progress','validation'))
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?2
                 AND c.kind!='transition_proposal'
                 AND c.state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned'))
               AND NOT EXISTS(SELECT 1 FROM restart_candidates peer JOIN sessions s ON s.id=peer.session_id
                 WHERE peer.attempt_id=?2 AND peer.session_id!=?4 AND peer.state='resumed'
                   AND s.status='running')",
            rusqlite::params![now, ticket.attempt_id, ticket.task_id, ticket.session_id],
        )? == 1;
    if reparked {
        tx.execute(
            "UPDATE tasks SET attention='restart_parked',updated_at=?1 WHERE id=?2 AND attention='none'",
            rusqlite::params![now, ticket.task_id],
        )?;
    }
    let result = restart_operation_result(
        ticket.receipt.as_ref().map(|value| value.0.as_str()),
        if ticket.automatic { "auto" } else { "selected" },
        &[ticket.session_id.clone()],
        &[],
        &[ticket.session_id.clone()],
        vec![serde_json::json!({
            "session_id":ticket.session_id,"state":"blocked","reason":reason,
            "delivery":"proven_nondelivery","replacement_failures":replacement_failures,
            "admission_id":ticket.admission_id,
        })],
    );
    update_restart_receipt_in(tx, ticket, &result)?;
    Ok(result)
}

fn finish_stale_restart_outcome(
    tx: &Transaction<'_>,
    ticket: &RestartAdmissionTicket,
    reason: &str,
    _now: &str,
) -> Result<serde_json::Value> {
    let result = restart_operation_result(
        ticket.receipt.as_ref().map(|value| value.0.as_str()),
        if ticket.automatic { "auto" } else { "selected" },
        &[ticket.session_id.clone()],
        &[],
        &[ticket.session_id.clone()],
        vec![serde_json::json!({
            "session_id":ticket.session_id,
            "state":"stale_outcome_ignored",
            "reason":reason,
            "admission_id":ticket.admission_id,
        })],
    );
    update_restart_receipt_in(tx, ticket, &result)?;
    Ok(result)
}
