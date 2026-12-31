use super::{
    cleanup_member_evidence, hold_uncertain_validation_session_in, require_session_worktree,
    session_owner_in, PriorCapture, RestartAdmissionBinding, ResumeConflict, ResumeHold,
    ResumeRefusal, Store,
};
use crate::domain::{RestartCandidateResult, SessionOwner};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

impl Store {
    pub fn restore_resume_after_proven_nondelivery(
        &self,
        session_id: &str,
        reason: &str,
    ) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let capture = Self::refusal_capture(&transaction, session_id, true)?;
        Self::restore_resume_in(
            &transaction,
            session_id,
            ResumeRefusal::Launch(reason),
            capture,
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn recover_reserved_resume_in(
        transaction: &Transaction<'_>,
        session_id: &str,
    ) -> Result<bool> {
        match Self::refusal_capture(transaction, session_id, true) {
            Ok(None) => {
                Self::restore_resume_in(
                    transaction,
                    session_id,
                    ResumeRefusal::ServiceRestart,
                    None,
                )?;
                Ok(true)
            }
            Ok(Some(_)) => bail!("The interrupted resume already spent its launch intent."),
            Err(error) => {
                let reason = format!(
                    "Service restarted before resume. Cannot verify the prior capture: {error:#}"
                );
                Self::hold_nondelivery_in(transaction, session_id, &reason, true)?;
                Ok(false)
            }
        }
    }

    pub(super) fn refusal_capture(
        db: &Connection,
        session: &str,
        resumed: bool,
    ) -> Result<Option<PriorCapture>> {
        let (epoch, spent, failure, dedicated, sequence) = db.query_row(
            "SELECT s.transcript_epoch,s.launch_state='spawning',s.capture_error,
                    coalesce(m.dedicated,0),s.transcript_last_sequence
             FROM sessions s LEFT JOIN resume_invocations i ON i.session_id=s.id
               AND i.transcript_epoch=s.transcript_epoch AND i.resume_ordinal=s.resume_count
             LEFT JOIN trip_review_resumes m ON m.invocation_id=i.id
             WHERE s.id=?1 AND s.status='launch_reserved' AND (s.resume_count>0)=?2
               AND (NOT ?2 OR i.state=s.launch_state)
               AND ((s.launch_state='reserved' AND i.process_identity_json IS NULL)
                 OR (s.launch_state='spawning' AND s.process_identity_json IS NULL
                   AND s.exit_json IS NULL AND length(trim(s.launch_boot_identity))>0
                   AND (s.capture_state='capturing' OR s.capture_error IS NOT NULL)
                   AND ((s.recovery_anchor_json IS NULL AND s.recovery_root_pid IS NULL
                     AND s.recovery_process_group_id IS NULL) OR (
                     s.recovery_root_pid>1 AND s.recovery_process_group_id=s.recovery_root_pid
                     AND json_extract(s.recovery_anchor_json,'$.pid')=s.recovery_root_pid
                     AND json_extract(s.recovery_anchor_json,'$.process_group_id')=s.recovery_process_group_id
                     AND json_extract(s.recovery_anchor_json,'$.boot_identity')=s.launch_boot_identity
                     AND length(trim(json_extract(s.recovery_anchor_json,'$.native_start_marker')))>0))
                   AND (NOT ?2 OR (
                     json_type(i.process_identity_json,'$.provider_spawned')='false'
                     AND json_extract(i.process_identity_json,'$.launch_boot_identity')=s.launch_boot_identity
                     AND json_extract(i.process_identity_json,'$.root_pid') IS s.recovery_root_pid
                     AND json_extract(i.process_identity_json,'$.process_group_id') IS s.recovery_process_group_id
                     AND json_type(i.process_identity_json,'$.observed_members')='array'
                     AND (s.recovery_root_pid IS NOT NULL OR (
                       json_type(i.process_identity_json,'$.wrapper_anchor')='null'
                       AND json_array_length(i.process_identity_json,'$.observed_members')=0))
                     AND json_extract(i.process_identity_json,'$.wrapper_anchor.native_start_marker')
                       IS json_extract(s.recovery_anchor_json,'$.native_start_marker')))))",
            params![session, resumed],
            |r| Ok((
                r.get::<_, String>(0)?,
                r.get::<_, bool>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, i64>(4)?,
            )),
        ).context("The launch or terminal evidence changed before refusal.")?;
        if !spent {
            if resumed {
                // The previous capture is still in place, but its reservation
                // must pass the same checks as it would before spending intent.
                PriorCapture::predecessor(db, session, &epoch)?;
            }
            return Ok(None);
        }
        if let Some(error) = failure {
            bail!("Startup capture failed: {error}")
        }
        if sequence < 0 {
            bail!("Invalid startup transcript position.")
        }
        let capture = resumed
            .then(|| PriorCapture::predecessor(db, session, &epoch))
            .transpose()?;
        if dedicated
            && capture
                .as_ref()
                .is_none_or(|prior| prior.sequence != sequence)
        {
            bail!("The retained review transcript position changed before delivery.")
        }
        Ok(capture)
    }

    pub(super) fn restore_resume_in(
        transaction: &Transaction<'_>,
        session_id: &str,
        refusal: ResumeRefusal<'_>,
        capture: Option<PriorCapture>,
    ) -> Result<()> {
        let (reason, launch_error) = match refusal {
            ResumeRefusal::Launch(reason) => {
                (reason, format!("resume proven not delivered: {reason}"))
            }
            ResumeRefusal::ServiceRestart => (
                "service restarted before native resume spawn began",
                "resume proven not delivered before service restart".to_owned(),
            ),
        };
        let now = Utc::now().to_rfc3339();
        let prior: Option<(Option<String>,Option<String>,Option<String>,Option<String>,Option<i64>,Option<i32>)> = transaction.query_row(
            "SELECT prior_exit_json,prior_transcript_epoch,prior_launch_boot_identity,prior_recovery_anchor_json,prior_recovery_root_pid,prior_recovery_process_group_id FROM resume_invocations
             WHERE session_id=?1 AND transcript_epoch=(SELECT transcript_epoch FROM sessions WHERE id=?1)
               AND resume_ordinal=(SELECT resume_count FROM sessions WHERE id=?1)
               AND state IN ('reserved','spawning')",
            params![session_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
        ).optional()?;
        let (prior_exit, prior_epoch, prior_boot, prior_anchor, prior_root, prior_group) =
            prior.ok_or_else(|| anyhow!("session has no current resumable invocation history"))?;
        let prior_epoch = prior_epoch.ok_or_else(|| {
            anyhow!("resume history predates preservation of its prior transcript epoch")
        })?;
        let mut prior_exit = prior_exit;
        if let Some(capture) = capture {
            prior_exit = capture.exit;
            if transaction.execute(
                "UPDATE sessions SET capture_state=?1,capture_error=?2,process_identity_json=?3,
                    transcript_last_sequence=?4 WHERE id=?5 AND launch_state='spawning'
                    AND capture_state='capturing' AND capture_error IS NULL",
                params![
                    capture.state,
                    capture.error,
                    capture.process,
                    capture.sequence,
                    session_id
                ],
            )? != 1
            {
                bail!("Could not restore the previous terminal capture.")
            }
        }
        let changed = transaction.execute(
            "UPDATE resume_invocations SET state='proven_nondelivery',error=?1,updated_at=?2,prior_exit_json=?4
             WHERE session_id=?3 AND transcript_epoch=(SELECT transcript_epoch FROM sessions WHERE id=?3)
               AND resume_ordinal=(SELECT resume_count FROM sessions WHERE id=?3)
               AND state IN ('reserved','spawning')",
            params![reason, now, session_id, prior_exit],
        )?;
        if changed != 1 {
            bail!("session has no current resumable invocation failure to restore")
        }
        if transaction.execute(
            "UPDATE sessions SET status='exited',launch_state='finished',launch_error=?1,
                    exit_json=?2,
                    transcript_epoch=?3,launch_boot_identity=?4,recovery_anchor_json=?5,recovery_root_pid=?6,
                    recovery_process_group_id=?7,readiness_state='unknown',updated_at=?8 WHERE id=?9",
            params![launch_error,prior_exit,prior_epoch,prior_boot,prior_anchor,prior_root,prior_group,now,session_id],
        )? != 1 {
            bail!("Could not restore the previous invocation.")
        }
        transaction.execute(
            "UPDATE role_generations SET status='exited',updated_at=?1
             WHERE id=(SELECT role_generation_id FROM sessions WHERE id=?2)",
            params![now, session_id],
        )?;
        Ok(())
    }

    pub fn hold_session_after_proven_nondelivery(
        &self,
        session_id: &str,
        reason: &str,
        resumed: bool,
    ) -> Result<()> {
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::hold_nondelivery_in(&transaction, session_id, reason, resumed)?;
        transaction.commit()?;
        Ok(())
    }

    pub(super) fn hold_nondelivery_in(
        transaction: &Transaction<'_>,
        session_id: &str,
        reason: &str,
        resumed: bool,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        if let SessionOwner::ProviderValidationInvocation(invocation_id) =
            session_owner_in(transaction, session_id)?
        {
            hold_uncertain_validation_session_in(
                transaction,
                session_id,
                &invocation_id,
                "provider_nondelivery_cleanup_unknown",
                reason,
                &now,
            )?;
            return Ok(());
        }
        let (attempt, task, reserved_epoch): (String, String, Option<String>) = transaction.query_row(
            "SELECT rg.attempt_id,a.task_id,CASE WHEN s.launch_state='reserved' THEN s.transcript_epoch END
             FROM sessions s
             JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN attempts a ON a.id=rg.attempt_id WHERE s.id=?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if transaction.execute(
            "UPDATE sessions SET status='recovery_required',launch_state='provider_nondelivery_cleanup_unknown',
                    launch_error=?1,readiness_state='unknown',updated_at=?2 WHERE id=?3",
            params![reason, now, session_id],
        )? != 1 {
            bail!("Could not retain the launch for recovery.")
        }
        let changed = transaction.execute(
            "UPDATE resume_invocations SET state='proven_nondelivery_cleanup_unknown',error=?1,updated_at=?2
             WHERE session_id=?3 AND transcript_epoch=(SELECT transcript_epoch FROM sessions WHERE id=?3)
               AND resume_ordinal=(SELECT resume_count FROM sessions WHERE id=?3)
               AND state IN ('reserved','spawning')",
            params![reason, now, session_id],
        )?;
        if resumed && changed != 1 {
            bail!("Could not retain the resume for recovery.")
        }
        transaction.execute(
            "UPDATE role_generations SET status='recovery_required',updated_at=?1
             WHERE id=(SELECT role_generation_id FROM sessions WHERE id=?2)",
            params![now, session_id],
        )?;
        transaction.execute(
            "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
            params![now, attempt],
        )?;
        transaction.execute(
            "UPDATE tasks SET version=version+CASE WHEN attention='needs_recovery' THEN 0 ELSE 1 END,
                    attention='needs_recovery',updated_at=?1 WHERE id=?2
                    AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?2)",
            params![now, task],
        )?;
        transaction.execute(
            "UPDATE claims SET state='unknown',updated_at=?1 WHERE attempt_id=?2",
            params![now, attempt],
        )?;
        crate::permissions::expire_session_in_transaction(
            transaction,
            session_id,
            "owned wrapper cleanup remained uncertain after proven provider nondelivery",
        )?;
        let (anchor, boot, root_pid, process_group_id): (
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<i32>,
        ) = transaction.query_row(
            "SELECT recovery_anchor_json,launch_boot_identity,recovery_root_pid,recovery_process_group_id
             FROM sessions WHERE id=?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let members = cleanup_member_evidence(transaction, session_id)?;
        let fallback_process_evidence = serde_json::json!({
            "provider_spawned":false,
            "wrapper_anchor":anchor.and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok()),
            "launch_boot_identity":boot,
            "root_pid":root_pid,
            "process_group_id":process_group_id,
            "observed_members":members
        });
        let unspent_resume = resumed && reserved_epoch.is_some();
        let mut detail = serde_json::json!({
            "kind":"provider_nondelivery_cleanup_unknown",
            "provider_delivery":"proven_nondelivery",
            "owned_process_state":"uncertain",
            "reason":reason,
            "resume_invocation":resumed,
            "additional_review_round_spent":false,
            "exact_retry_allowed_after_positive_quiescence":resumed && !unspent_resume,
            "fresh_replacement_allowed_after_positive_quiescence":!unspent_resume
        });
        let failed_process_evidence = if resumed {
            let (id, ordinal, epoch, generation, process) = transaction.query_row(
                "SELECT i.id,i.resume_ordinal,i.transcript_epoch,s.role_generation_id,i.process_identity_json
                 FROM sessions s JOIN resume_invocations i ON i.session_id=s.id
                 WHERE s.id=?1 AND i.resume_ordinal=s.resume_count AND i.transcript_epoch=s.transcript_epoch
                   AND i.state='proven_nondelivery_cleanup_unknown'",
                [session_id],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                )),
            )?;
            detail["resume_invocation_id"] = id.into();
            detail["resume_ordinal"] = ordinal.into();
            detail["transcript_epoch"] = epoch.into();
            detail["role_generation_id"] = generation.into();
            process
                .and_then(|value| serde_json::from_str(&value).ok())
                .unwrap_or(fallback_process_evidence)
        } else {
            fallback_process_evidence
        };
        if unspent_resume {
            detail["launch_state"] = "reserved".into();
        } else if resumed {
            Self::correct_dedicated_recheck_guidance(transaction, session_id, &mut detail)?;
        }
        let existing: Option<(String, String)> = transaction
            .query_row(
                "SELECT id,detail_json FROM recovery_records
                 WHERE session_id=?1 AND state='attention_required' AND NOT ?2 ORDER BY created_at LIMIT 1",
                params![session_id, resumed],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let recorded = if let Some((record, prior)) = existing {
            let mut merged = serde_json::from_str::<serde_json::Value>(&prior)
                .unwrap_or_else(|_| serde_json::json!({}));
            if let (Some(target), Some(source)) = (merged.as_object_mut(), detail.as_object()) {
                target.extend(source.clone());
            } else {
                merged = detail;
            }
            transaction.execute(
                "UPDATE recovery_records SET detail_json=?1,process_identity_json=?2,updated_at=?3 WHERE id=?4",
                params![merged.to_string(), failed_process_evidence.to_string(), now, record],
            )?
        } else {
            transaction.execute(
                "INSERT INTO recovery_records(id,session_id,attempt_id,state,process_identity_json,detail_json,created_at,updated_at)
                 SELECT ?1,s.id,?2,'attention_required',?3,?4,?5,?5
                 FROM sessions s WHERE s.id=?6",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    attempt,
                    failed_process_evidence.to_string(),
                    detail.to_string(),
                    now,
                    session_id
                ],
            )?
        };
        if recorded != 1 {
            bail!("Could not record the launch recovery hold.")
        }
        Ok(())
    }

    // Quiescence can clear process ownership, but cannot repair a conflicting predecessor.
    pub(crate) fn resume_conflicts(
        db: &Connection,
        attempt: &str,
        session: Option<&str>,
    ) -> Result<Vec<ResumeConflict>> {
        let mut statement = db.prepare(
            "SELECT s.id,rc.state IS 'admitting',a.status='cancelled' AND t.lifecycle='cancelled',
                    count(r.id),r.id,r.state,r.process_identity_json,
                    CASE WHEN json_valid(r.detail_json) THEN
                      i.resume_ordinal>0 AND length(trim(i.transcript_epoch))>0
                      AND length(trim(r.id))>0 AND s.status IN ('recovery_required','exited')
                      AND json_extract(r.detail_json,'$.provider_delivery')='proven_nondelivery'
                      AND (json_extract(r.detail_json,'$.launch_state')='reserved'
                        OR (r.state='resolved_quiescent'
                          AND json_extract(r.detail_json,'$.launch_state')='provider_nondelivery_cleanup_unknown'))
                      AND json_type(r.detail_json,'$.resume_invocation')='true'
                      AND json_extract(r.detail_json,'$.role_generation_id')=g.id
                      AND json_extract(r.detail_json,'$.resume_invocation_id')=i.id
                      AND json_type(r.detail_json,'$.resume_ordinal')='integer'
                      AND json_extract(r.detail_json,'$.resume_ordinal')=i.resume_ordinal
                      AND json_type(r.detail_json,'$.exact_retry_allowed_after_positive_quiescence')='false'
                      AND json_type(r.detail_json,'$.fresh_replacement_allowed_after_positive_quiescence')='false'
                      AND (rc.state IS NOT 'admitting' OR (rc.attempt_id=a.id AND rc.task_id=t.id))
                      AND ((r.state='attention_required' AND r.resolved_at IS NULL)
                        OR (r.resolved_at IS NOT NULL AND s.status='exited'
                         AND ((r.state='resolved_cancelled' AND EXISTS(
                           SELECT 1 FROM json_each(r.detail_json,'$.verification.verification') proof
                           JOIN json_each(CASE WHEN proof.type='object' THEN proof.value END,'$.sessions') member
                           WHERE CASE WHEN proof.type='object' AND member.type='object' THEN
                             json_extract(proof.value,'$.attempt_id')=a.id
                             AND json_extract(member.value,'$.session_id')=s.id END))
                         OR (r.state='resolved_quiescent'
                           AND json_extract(r.detail_json,'$.verification.session_id')=s.id
                           AND json_type(r.detail_json,'$.verification.verification')='object'
                           AND json_type(r.detail_json,'$.verification.ownership_proof')='text'))))
                    ELSE 0 END
             FROM role_generations g JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN sessions s ON s.role_generation_id=g.id
             JOIN resume_invocations i ON i.session_id=s.id AND i.resume_ordinal=s.resume_count
               AND i.transcript_epoch=s.transcript_epoch
             LEFT JOIN restart_candidates rc ON rc.session_id=s.id
             LEFT JOIN recovery_records r ON r.session_id=s.id AND r.attempt_id=g.attempt_id
               AND CASE WHEN json_valid(r.detail_json) THEN
                 json_extract(r.detail_json,'$.kind')='provider_nondelivery_cleanup_unknown'
                 AND json_extract(r.detail_json,'$.transcript_epoch')=i.transcript_epoch
               ELSE 0 END
             WHERE g.attempt_id=?1 AND (?2 IS NULL OR s.id=?2) AND g.status NOT IN ('replaced','revoked')
               AND i.state='proven_nondelivery_cleanup_unknown' AND i.process_identity_json IS NULL
             GROUP BY i.id",
        )?;
        let mut rows = statement.query(params![attempt, session])?;
        let mut conflicts = Vec::new();
        while let Some(row) = rows.next()? {
            let session: String = row.get(0)?;
            let identity: Option<String> = row.get(6)?;
            let state = match identity {
                Some(identity)
                    if row.get::<_, i64>(3)? == 1
                        && row.get::<_, Option<bool>>(7)? == Some(true)
                        && crate::workflow::nondelivery_recovery_identity_current(
                            db, &session, &identity,
                        )? =>
                {
                    match (row.get::<_, String>(5)?.as_str(), row.get::<_, bool>(2)?) {
                        ("resolved_cancelled" | "resolved_quiescent", true) => {
                            ResumeHold::Cancelled
                        }
                        ("attention_required", false) => ResumeHold::Open(row.get(4)?),
                        ("resolved_quiescent", false) => ResumeHold::Confirmed(row.get(4)?),
                        _ => ResumeHold::Unbound,
                    }
                }
                _ => ResumeHold::Unbound,
            };
            conflicts.push(ResumeConflict {
                state,
                admitting: row.get(1)?,
            });
        }
        Ok(conflicts)
    }

    pub(crate) fn held_restart_admission(
        db: &Connection,
        attempt: &str,
        session: &str,
    ) -> Result<bool> {
        Ok(Self::resume_conflicts(db, attempt, Some(session))?
            .iter()
            .any(ResumeConflict::owns_admission))
    }

    pub(crate) fn has_resume_conflict(db: &Connection, attempt: &str) -> Result<bool> {
        Ok(Self::resume_conflicts(db, attempt, None)?
            .iter()
            .any(|conflict| !matches!(conflict.state, ResumeHold::Cancelled)))
    }

    pub(crate) fn require_consistent_resume_history(db: &Connection, attempt: &str) -> Result<()> {
        if !Self::resume_conflicts(db, attempt, None)?.is_empty() {
            bail!(
                "Conflicting resume evidence prevents retry or replacement. Review task recovery."
            )
        }
        Ok(())
    }

    pub(crate) fn resume_conflict_disposition(
        db: &Connection,
        attempt: &str,
    ) -> Result<Option<(&'static str, &'static str)>> {
        if !Self::has_resume_conflict(db, attempt)? {
            return Ok(None);
        }
        let active: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             WHERE g.attempt_id=?1 AND s.status IN ('launch_reserved','running','interrupt_requested'))",
            [attempt],
            |r| r.get(0),
        )?;
        Ok(Some(if active {
            ("running", "none")
        } else {
            ("held", "paused")
        }))
    }

    pub fn release_restart_hold_for_fresh_dispatch(
        &self,
        attempt_id: &str,
        source: &str,
    ) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let mut connection = self.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let released = Self::release_restart_hold_for_fresh_dispatch_in(
            &transaction,
            attempt_id,
            source,
            &now,
        )?;
        transaction.commit()?;
        Ok(released)
    }

    pub(crate) fn release_restart_hold_for_fresh_dispatch_in(
        transaction: &Transaction<'_>,
        attempt_id: &str,
        source: &str,
        now: &str,
    ) -> Result<usize> {
        if !matches!(source, "human_continue" | "human_recovery") {
            bail!("To release the restart hold, choose Continue or a recovery action")
        }
        Self::require_consistent_resume_history(transaction, attempt_id)?;
        let candidates = {
            let mut statement = transaction.prepare(
                "SELECT rc.session_id,s.status,COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0),rc.state,rc.result_json
                 FROM restart_candidates rc JOIN sessions s ON s.id=rc.session_id
                 WHERE rc.attempt_id=?1 AND rc.state NOT IN ('resumed','released_fresh_dispatch','cancelled')",
            )?;
            let rows = statement
                .query_map(params![attempt_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if candidates.is_empty() {
            return Ok(0);
        }
        if candidates
            .iter()
            .any(|(_, status, quiescent, _, _)| status != "exited" || !quiescent)
        {
            bail!("restart hold release requires every captured prior-running session to have positive quiescence evidence")
        }
        let unresolved_recovery: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')",
            params![attempt_id],
            |row| row.get(0),
        )?;
        if unresolved_recovery {
            bail!("restart hold release is blocked by unresolved recovery evidence")
        }
        for (session_id, _, _, state, result_json) in &candidates {
            if !matches!(
                state.as_str(),
                "pending_reconciliation"
                    | "parked"
                    | "queued_capacity"
                    | "failed"
                    | "blocked"
                    | "skipped"
                    | "admitting"
            ) {
                bail!("restart hold has an unsupported durable candidate state")
            }
            let mut result = RestartCandidateResult::parse(result_json)?;
            result.validate_candidate_state(state, session_id)?;
            result.restart.terminalize_batch();
            result.set(
                "fresh_dispatch_release",
                serde_json::json!({"source":source,"native_resume_implied":false}),
            );
            transaction.execute(
                "UPDATE restart_candidates SET state='released_fresh_dispatch',requested_by=?1,
                        reason='The user released the restart hold after activity stopped. This did not request a resume or a new launch.',
                        result_json=?2,updated_at=?3 WHERE session_id=?4",
                params![source, result.encode()?, now, session_id],
            )?;
            transaction.execute(
                "UPDATE sessions SET desired_running=0 WHERE id=?1",
                params![session_id],
            )?;
            transaction.execute(
                "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES(?1,?2,'human','restart.hold.released','session',?3,?4,?5)",
                params![
                    uuid::Uuid::new_v4().to_string(),
                    uuid::Uuid::new_v4().to_string(),
                    session_id,
                    serde_json::json!({
                        "attempt_id":attempt_id,
                        "source":source,
                        "positive_quiescence":true,
                        "native_resume_implied":false,
                        "fresh_dispatch_implied":false
                    }).to_string(),
                    now
                ],
            )?;
        }
        Ok(candidates.len())
    }
}

pub(crate) fn require_restart_role_authority(
    db: &Connection,
    attempt: &str,
    generation: &str,
) -> Result<()> {
    let (explorer, session): (bool, String) = db
        .query_row(
            "SELECT g.role='explorer',s.id FROM role_generations g
         JOIN sessions s ON s.role_generation_id=g.id
         JOIN restart_candidates c ON c.session_id=s.id AND c.attempt_id=g.attempt_id
         JOIN attempts a ON a.id=c.attempt_id AND a.task_id=c.task_id
         WHERE g.id=?1 AND g.attempt_id=?2 GROUP BY g.id HAVING count(*)=1",
            params![generation, attempt],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .context("The restart candidate changed. Refresh the task.")?;
    if explorer {
        require_explorer_resume(db, attempt, generation)?;
    }
    require_session_worktree(db, &session)
}

pub(super) fn require_explorer_resume(
    db: &Connection,
    attempt: &str,
    generation: &str,
) -> Result<()> {
    let owner =
        crate::workflow::progression::pending_explorer(db, attempt)?.and_then(|(_, owner)| owner);
    if owner.as_deref() != Some(generation) {
        bail!("This Explorer no longer owns an active decision. Refresh the task.")
    }
    Ok(())
}

pub(super) fn require_current_restart_admission(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    session_id: &str,
    admission: RestartAdmissionBinding<'_>,
) -> Result<()> {
    // Revocation also increments the task version checked below. Recheck the
    // bound configuration here in case it changed without a task edit.
    if crate::workflow::task_access::restart_allowed_in(
        transaction,
        bundles,
        admission.attempt_id,
        false,
    )? == Some(false)
    {
        bail!("Task access changed before restart. Review the task before resuming.")
    }
    let candidate: Option<(String, String)> = transaction
        .query_row(
            "SELECT rc.state,rc.result_json FROM restart_candidates rc
             JOIN sessions s ON s.id=rc.session_id
             JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
             WHERE rc.session_id=?1 AND rc.attempt_id=?2 AND rc.task_id=?3
               AND a.id=?2 AND t.id=?3 AND rg.id=?4 AND t.version=?5
               AND s.transcript_epoch=?6 AND s.resume_count+1=?7",
            params![
                session_id,
                admission.attempt_id,
                admission.task_id,
                admission.role_generation_id,
                admission.expected_task_version,
                admission.prior_transcript_epoch,
                admission.expected_resume_ordinal
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let owned = candidate.is_some_and(|(state, result)| {
        state == "admitting"
            && RestartCandidateResult::parse(&result)
                .ok()
                .and_then(|result| result.restart.admission)
                .is_some_and(|durable| {
                    durable.id == admission.admission_id
                        && durable.attempt_id == admission.attempt_id
                        && durable.role_generation_id == admission.role_generation_id
                        && durable.expected_task_version == admission.expected_task_version
                        && durable.prior_transcript_epoch == admission.prior_transcript_epoch
                        && durable.expected_resume_ordinal == admission.expected_resume_ordinal
                })
    });
    if !owned {
        bail!("host-restart admission was superseded before its exact resume was reserved")
    }
    Ok(())
}
