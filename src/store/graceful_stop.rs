use super::{
    failure_stop_fence, read_json_object, PriorCapture, Store, OBSERVED_CURRENT_ATTEMPT_SQL,
    SWITCH_NON_HOLD_STATES_SQL, SWITCH_SETTLED_STATES_SQL,
};
use crate::domain::RestartCandidateResult;
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::BTreeMap;

impl Store {
    pub(crate) fn settle_confirmed_terminal_stop(
        transaction: &mut Transaction<'_>,
        session_id: &str,
        recovery_id: &str,
        now: &str,
    ) -> Result<bool> {
        let terminal: Option<(String, String, Option<String>, String)> = transaction
            .query_row(
                "SELECT r.process_identity_json,json_extract(r.detail_json,'$.transcript_epoch'),
                        s.interrupt_requested_at,
                        json_set(s.exit_json,'$.app_stop_requested',json('true'))
                   FROM recovery_records r JOIN sessions s ON s.id=r.session_id
                  WHERE r.id=?1 AND r.session_id=?2 AND r.state='resolved_quiescent'
                    AND json_extract(r.detail_json,'$.kind')='terminal_unresolved'
                    AND EXISTS(SELECT 1 FROM recovery_records d
                                WHERE d.session_id=r.session_id AND d.attempt_id=r.attempt_id
                                  AND d.state='attention_required'
                                  AND json_extract(d.detail_json,'$.kind')='graceful_stop_deadline')",
                params![recovery_id, session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((process, epoch, requested_at, exit)) = terminal else {
            return Ok(false);
        };
        // Both incidents must settle together or the deadline loses its Stop actions.
        if requested_at.is_none()
            || !Self::settle_graceful_stop_recovery_after_quiescence(
                transaction,
                session_id,
                &epoch,
                &process,
                requested_at.as_deref(),
                &exit,
                now,
            )?
        {
            bail!("Could not settle the matching Stop deadline. Refresh recovery.")
        }
        transaction.execute(
            "UPDATE sessions SET launch_state='finished',interrupt_requested_at=NULL,exit_json=?1
              WHERE id=?2",
            params![exit, session_id],
        )?;
        Ok(true)
    }

    pub(super) fn settle_graceful_stop_recovery_after_quiescence(
        transaction: &mut Transaction<'_>,
        session_id: &str,
        transcript_epoch: &str,
        process_json: &str,
        requested_at: Option<&str>,
        exit_json: &str,
        now: &str,
    ) -> Result<bool> {
        let recovery: Option<(String, String, String, String)> = transaction
            .query_row(
                &format!("SELECT r.id,r.attempt_id,t.id,rg.id
                   FROM recovery_records r
                   JOIN sessions s ON s.id=r.session_id
                   JOIN role_generations rg ON rg.id=s.role_generation_id
                   JOIN attempts a ON a.id=r.attempt_id
                   JOIN tasks t ON t.id=a.task_id
                  WHERE r.session_id=?1 AND r.state='attention_required'
                    AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'
                    AND NOT EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=r.attempt_id)
                    AND r.process_identity_json=?2 AND s.process_identity_json=?2
                    AND rg.attempt_id=r.attempt_id
                    AND s.transcript_epoch=?3
                    AND {OBSERVED_CURRENT_ATTEMPT_SQL}
                    AND json_extract(r.detail_json,'$.interrupt_requested_at') IS ?4
                    AND json_extract(r.detail_json,'$.role_generation_id')=rg.id
                    AND json_extract(r.detail_json,'$.transcript_epoch')=s.transcript_epoch
                    AND s.status='exited' AND rg.status='exited'
                    AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1
                  ORDER BY r.created_at DESC,r.rowid DESC LIMIT 1"),
                params![session_id, process_json, transcript_epoch, requested_at],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((recovery_id, attempt_id, task_id, generation_id)) = recovery else {
            return Ok(false);
        };
        let other_unresolved_recovery: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records
                            WHERE attempt_id=?1 AND state='attention_required' AND id!=?2
                              AND json_extract(detail_json,'$.kind') IS NOT 'coordinator_failure')
                 OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1 AND status='recovery_required')",
            params![attempt_id, recovery_id],
            |row| row.get(0),
        )?;
        let other_unresolved_session_ownership: bool = transaction.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sessions other
                JOIN role_generations other_generation ON other_generation.id=other.role_generation_id
                 WHERE other_generation.attempt_id=?1 AND other.id!=?2
                   AND other.status='recovery_required'
            )",
            params![attempt_id, session_id],
            |row| row.get(0),
        )?;
        let other_exact_live_ownership: bool = transaction.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sessions other
                JOIN role_generations other_generation ON other_generation.id=other.role_generation_id
                 WHERE other_generation.attempt_id=?1 AND other.id!=?2
                   AND other.status IN ('launch_reserved','running','interrupt_requested')
            )",
            params![attempt_id, session_id],
            |row| row.get(0),
        )?;
        let disposition = if other_unresolved_recovery || other_unresolved_session_ownership {
            "remaining_exact_ownership"
        } else if let Some(disposition) = Self::finish_graceful_stops(
            transaction,
            &attempt_id,
            &task_id,
            Some((session_id, &generation_id)),
            now,
        )? {
            disposition
        } else {
            return Ok(false);
        };
        let resolution = serde_json::json!({
            "process_group_quiescent":true,
            "session_id":session_id,
            "transcript_epoch":transcript_epoch,
            "process_identity":serde_json::from_str::<serde_json::Value>(process_json)
                .unwrap_or_else(|_| serde_json::json!({"unparseable":process_json})),
            "exit":serde_json::from_str::<serde_json::Value>(exit_json)
                .unwrap_or_else(|_| serde_json::json!({"unparseable":exit_json})),
            "next_disposition":disposition,
            "other_exact_live_ownership":other_exact_live_ownership,
            "other_unresolved_session_ownership":other_unresolved_session_ownership,
            "automatic_resume":false,
            "fresh_dispatch_started":false,
        });
        transaction.execute(
            "UPDATE recovery_records
                SET state='resolved_graceful_stop_quiescent',resolved_at=?1,updated_at=?1,
                    detail_json=json_set(detail_json,'$.quiescence_resolution',json(?2),
                      '$.next_disposition',?3)
              WHERE id=?4 AND state='attention_required'",
            params![now, resolution.to_string(), disposition, recovery_id],
        )?;
        transaction.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES(?1,?2,'service','session.graceful_stop.recovery_quiescent','session',?3,?4,?5)",
            params![
                uuid::Uuid::new_v4().to_string(),
                uuid::Uuid::new_v4().to_string(),
                session_id,
                serde_json::json!({
                    "recovery_id":recovery_id,
                    "attempt_id":attempt_id,
                    "task_id":task_id,
                    "role_generation_id":generation_id,
                    "positive_quiescence":true,
                    "next_disposition":disposition,
                    "automatic_resume":false,
                    "fresh_dispatch_started":false
                }).to_string(),
                now
            ],
        )?;
        Ok(true)
    }

    fn recovered_refusal_snapshot(
        db: &Connection,
        session: &str,
        ordinal: i64,
        epoch: &str,
        prior_process: Option<&crate::domain::ProcessIdentity>,
    ) -> Result<String> {
        // Older records have no invocation key. Identical childless failures on
        // one boot cannot share a resolution, even when their evidence matches.
        // A malformed record matching this process must count against uniqueness.
        let mut statement = db.prepare(
            "SELECT i.prior_exit_json,i.process_identity_json,r.detail_json,
                    r.state='resolved_quiescent' AND r.resolved_at IS NOT NULL AND json_valid(r.detail_json)
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN resume_invocations i ON i.session_id=s.id
             JOIN recovery_records r ON r.session_id=s.id AND r.attempt_id=g.attempt_id
               AND r.process_identity_json=i.process_identity_json
             WHERE s.id=?1 AND i.resume_ordinal=?2 AND i.transcript_epoch=?3
               AND i.state='proven_nondelivery_cleanup_unknown'
               AND NOT EXISTS(SELECT 1 FROM trip_review_resumes m WHERE m.invocation_id=i.id AND m.dedicated=1)
               AND CASE WHEN json_valid(r.detail_json) THEN
                 json_extract(r.detail_json,'$.kind')='provider_nondelivery_cleanup_unknown'
                 AND ((json_extract(r.detail_json,'$.resume_invocation_id')=i.id
                   AND json_extract(r.detail_json,'$.resume_ordinal')=i.resume_ordinal
                   AND json_extract(r.detail_json,'$.transcript_epoch')=i.transcript_epoch
                   AND json_extract(r.detail_json,'$.role_generation_id')=g.id)
                 OR (json_type(r.detail_json,'$.resume_invocation_id') IS NULL
                   AND json_type(r.detail_json,'$.resume_ordinal') IS NULL
                   AND json_type(r.detail_json,'$.transcript_epoch') IS NULL
                   AND json_type(r.detail_json,'$.role_generation_id') IS NULL
                   AND NOT EXISTS(SELECT 1 FROM resume_invocations other WHERE other.session_id=s.id
                     AND other.id!=i.id AND other.state='proven_nondelivery_cleanup_unknown'
                     AND other.process_identity_json=i.process_identity_json)))
               ELSE 1 END",
        )?;
        let mut records = statement.query(params![session, ordinal, epoch])?;
        let record = records.next()?.context("Missing resolved resume refusal")?;
        let raw: String = record.get(0)?;
        let process: serde_json::Value = serde_json::from_str(&record.get::<_, String>(1)?)?;
        let record_detail: String = record.get(2)?;
        let detail: serde_json::Value = serde_json::from_str(&record_detail)?;
        let resolved: bool = record.get(3)?;
        if !resolved
            || records.next()?.is_some()
            || detail["provider_delivery"] != "proven_nondelivery"
            || detail["resume_invocation"] != true
            || detail["exact_retry_allowed_after_positive_quiescence"] != true
            || detail["verification"]["session_id"] != session
            || detail
                .get("failed_invocation_process_evidence")
                .is_some_and(|v| v != &process)
            || detail
                .get("resume_invocation_state")
                .is_some_and(|v| v != "proven_nondelivery_cleanup_unknown")
        {
            bail!("The resume refusal is not uniquely cleared for retry.")
        }
        let boot = process["launch_boot_identity"]
            .as_str()
            .context("Missing launch boot")?;
        let binding = PriorCapture::binding(db, session, epoch, Some(boot), ordinal)?;
        let capture = PriorCapture::decode(db, &binding, &raw)?;
        let previous: Option<crate::domain::ProcessIdentity> = capture
            .process
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?;
        if previous.as_ref() != prior_process {
            bail!("The refused resume has a different predecessor.")
        }
        // Confirmation merge-patches recovery detail, but the successor keeps
        // the full exit, including null proof fields. Compare the same projection.
        let verification: String = db.query_row(
            "WITH successor AS (
                SELECT CASE WHEN state='proven_nondelivery_cleanup_unknown'
                    THEN json_extract(prior_exit_json,'$._prior_capture.exit') ELSE prior_exit_json END AS exit
                FROM resume_invocations WHERE session_id=?1 AND resume_ordinal=?2+1
                  AND prior_transcript_epoch=?3)
             SELECT json_extract(exit,'$.verification') FROM successor
             WHERE json_type(exit,'$.verification')='object'
               AND (json_type(exit,'$.verification.admission_proof')='null'
                 OR (json_type(exit,'$.verification.admission_proof.applicable')='true'
                   AND json_extract(exit,'$.verification.admission_proof.invocation_epoch')=?3
                   AND json_extract(exit,'$.verification.admission_proof.session_epoch')=?3))
               AND json_extract(?4,'$.verification')=json_patch('{}',json_extract(exit,'$.verification'))",
            params![session, ordinal, epoch, record_detail],
            |r| r.get(0),
        ).context("The successor lacks the confirmed resume proof")?;
        let verification: serde_json::Value = serde_json::from_str(&verification)?;
        if verification["ownership_proof"]
            .as_str()
            .is_none_or(|proof| {
                proof.len() != 64 || !proof.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            || verification["verification"]["recorded_identities"]
                .as_u64()
                .is_none()
            || detail["human_annotation"]
                .as_str()
                .is_none_or(|text| text.trim().is_empty())
        {
            bail!("The resume refusal is missing its ownership proof or confirmation.")
        }
        Self::confirmed_wrapper_snapshot(&detail, &process, boot, &verification)
    }

    fn confirmed_wrapper_snapshot(
        detail: &serde_json::Value,
        process: &serde_json::Value,
        boot: &str,
        verification: &serde_json::Value,
    ) -> Result<String> {
        let proof = &verification["verification"];
        let anchor: Option<crate::domain::ProcessGenerationAnchor> = serde_json::from_value(
            process
                .get("wrapper_anchor")
                .context("Missing wrapper evidence")?
                .clone(),
        )?;
        let root = process.get("root_pid").context("Missing wrapper root")?;
        let group = process
            .get("process_group_id")
            .context("Missing wrapper group")?;
        let exact_wrapper = match &anchor {
            Some(a) => {
                a.process_group_id > 1
                    && i32::try_from(a.pid) == Ok(a.process_group_id)
                    && *root == a.pid
                    && *group == a.process_group_id
                    && a.boot_identity == boot
                    && !a.native_start_marker.trim().is_empty()
            }
            None => {
                root.is_null()
                    && group.is_null()
                    && process["observed_members"] == serde_json::json!([])
            }
        };
        let verified = match proof["source"].as_str() {
            Some("operating_system_boot_changed") => {
                proof["recorded_boot"] == boot
                    && proof["current_boot"].as_str().is_some_and(|current| {
                        crate::supervisor::boot_identity_proves_reboot(boot, current)
                    })
            }
            Some(
                "generation_anchor_and_group_absent"
                | "generation_anchor_pid_reused_group_absent"
                | "process_group_leader_generation_replaced",
            ) => {
                anchor.as_ref().is_some_and(|a| {
                    proof["source"] != "process_group_leader_generation_replaced"
                        || proof["replacement_start"].as_str().is_some_and(|start| {
                            !start.trim().is_empty()
                                && !crate::domain::same_process_start(start, &a.native_start_marker)
                        })
                }) && proof["anchor_pid"] == *root
                    && proof["process_group_id"] == *group
            }
            _ => false,
        };
        if !exact_wrapper || !verified {
            bail!("The recovered wrapper does not match the confirmed process evidence.")
        }
        let exit = serde_json::json!({
            "process_group_quiescent":true,"source":"recorded_process_inventory_reconciled",
            "verification":verification,"human_annotation":detail["human_annotation"]
        });
        let anchor = anchor.as_ref().map(serde_json::to_string).transpose()?;
        Ok(serde_json::json!([exit.to_string(), boot, anchor, root, group]).to_string())
    }

    fn restart_history_matches(
        db: &Connection,
        session: &str,
        restart: i64,
        stopped: i64,
    ) -> Result<bool> {
        let mut statement = db.prepare(
            "WITH history AS (
               SELECT *,CASE WHEN state='proven_nondelivery_cleanup_unknown'
                 THEN json_extract(prior_exit_json,'$._prior_capture.exit') ELSE prior_exit_json END AS original_exit
               FROM resume_invocations WHERE session_id=?1 AND resume_ordinal>=?2
             )
             SELECT resume_ordinal,transcript_epoch,state,process_identity_json,
                    prior_transcript_epoch,prior_recovery_process_group_id,
                    json_extract(prior_recovery_anchor_json,'$.native_start_marker') AS leader_start,
                    json_array(original_exit,prior_launch_boot_identity,prior_recovery_anchor_json,
                               prior_recovery_root_pid,prior_recovery_process_group_id) AS snapshot,
                    json_extract(original_exit,'$.process_group_quiescent')=1
                      AND json_extract(original_exit,'$.delivery') IS NULL
                      AND NOT EXISTS(SELECT 1 FROM json_tree(original_exit) GROUP BY parent,key
                                     HAVING key='_prior_capture' OR count(*)>1)
                      AND (prior_recovery_root_pid IS NULL OR prior_recovery_root_pid=prior_recovery_process_group_id)
                      AND (prior_recovery_anchor_json IS NULL OR (
                        length(trim(prior_launch_boot_identity))>0
                        AND json_extract(prior_recovery_anchor_json,'$.pid')=prior_recovery_root_pid
                        AND json_extract(prior_recovery_anchor_json,'$.process_group_id')=prior_recovery_process_group_id
                        AND json_extract(prior_recovery_anchor_json,'$.boot_identity')=prior_launch_boot_identity
                        AND length(trim(json_extract(prior_recovery_anchor_json,'$.native_start_marker')))>0))
                      AS prior_quiescent,
                    process_identity_json IS NULL OR (
                      json_type(process_identity_json,'$.provider_spawned')='false'
                      AND length(trim(json_extract(process_identity_json,'$.launch_boot_identity')))>0
                      AND json_type(process_identity_json,'$.observed_members')='array'
                      AND json_type(process_identity_json,'$.pid') IS NULL) AS not_spawned
             FROM history ORDER BY resume_ordinal",
        )?;
        let mut rows = statement.query(params![session, restart])?;
        let mut delivered: Option<(String, crate::domain::ProcessIdentity)> = None;
        let mut recovered_epoch: Option<String> = None;
        let mut refused_snapshot: Option<String> = None;
        for ordinal in restart..=stopped {
            let Some(row) = rows.next()? else {
                return Ok(false);
            };
            let epoch: String = row.get("transcript_epoch")?;
            let state: String = row.get("state")?;
            if row.get::<_, i64>("resume_ordinal")? != ordinal || epoch.trim().is_empty() {
                return Ok(false);
            }
            if let Some((prior_epoch, prior)) = &delivered {
                let predecessor: Option<String> = row.get("prior_transcript_epoch")?;
                let group: Option<i32> = row.get("prior_recovery_process_group_id")?;
                let leader_start: Option<String> = row.get("leader_start")?;
                let matching_provider = group == Some(prior.process_group_id)
                    && (i32::try_from(prior.pid) != Ok(prior.process_group_id)
                        || leader_start.as_deref().is_none_or(|start| {
                            crate::domain::same_process_start(start, &prior.native_start_marker)
                        }));
                if predecessor.as_ref() != Some(recovered_epoch.as_ref().unwrap_or(prior_epoch))
                    || row.get::<_, Option<bool>>("prior_quiescent")? != Some(true)
                    || (recovered_epoch.is_none() && !matching_provider)
                {
                    return Ok(false);
                }
                let snapshot: String = row.get("snapshot")?;
                if refused_snapshot
                    .as_ref()
                    .is_some_and(|saved| saved != &snapshot)
                {
                    return Ok(false);
                }
                if state == "proven_nondelivery"
                    && row.get::<_, Option<bool>>("not_spawned")? == Some(true)
                {
                    refused_snapshot = Some(snapshot);
                    continue;
                }
                // Unlike a clean refusal, recovery preserves the attempted epoch
                // and wrapper snapshot. The last delivered provider stays unchanged.
                if state == "proven_nondelivery_cleanup_unknown"
                    && row.get::<_, Option<bool>>("not_spawned")? == Some(true)
                {
                    refused_snapshot = Some(Self::recovered_refusal_snapshot(
                        db,
                        session,
                        ordinal,
                        &epoch,
                        recovered_epoch.is_none().then_some(prior),
                    )?);
                    recovered_epoch = Some(epoch);
                    continue;
                }
            }
            if state != "exited" {
                return Ok(false);
            }
            let process: crate::domain::ProcessIdentity =
                serde_json::from_str(&row.get::<_, String>("process_identity_json")?)?;
            if process.pid <= 1
                || process.process_group_id <= 1
                || process.native_start_marker.trim().is_empty()
                || process.observed_started_at.trim().is_empty()
                || delivered.as_ref().is_some_and(|(_, prior)| {
                    prior.pid == process.pid
                        && crate::domain::same_process_start(
                            &prior.native_start_marker,
                            &process.native_start_marker,
                        )
                })
            {
                return Ok(false);
            }
            delivered = Some((epoch, process));
            recovered_epoch = None;
            refused_snapshot = None;
        }
        Ok(delivered.is_some() && refused_snapshot.is_none() && rows.next()?.is_none())
    }

    fn stopped_restart_candidate(
        transaction: &Transaction<'_>,
        session: &str,
        attempt: &str,
        task: &str,
    ) -> Result<RestartCandidateResult> {
        let candidate: Option<(String, String, bool, Option<i64>)> = transaction
            .query_row(
                "SELECT rc.state,rc.result_json,rc.attempt_id=?2 AND rc.task_id=?3,
                        (SELECT i.resume_ordinal FROM resume_invocations i JOIN sessions s ON s.id=i.session_id
                          WHERE s.id=rc.session_id AND s.status='exited' AND i.state='exited'
                            AND i.resume_ordinal=s.resume_count AND i.resume_ordinal>0
                            AND i.transcript_epoch=s.transcript_epoch AND trim(i.transcript_epoch)!=''
                            AND i.process_identity_json=s.process_identity_json)
                   FROM restart_candidates rc WHERE rc.session_id=?1",
                params![session, attempt, task],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((state, raw, owned, exited_ordinal)) = candidate else {
            return RestartCandidateResult::parse("{}");
        };
        let result = RestartCandidateResult::parse(&raw)?;
        result.validate_candidate_state(&state, session)?;
        if !owned
            || matches!(
                state.as_str(),
                "admitting" | "released_fresh_dispatch" | "cancelled"
            )
        {
            bail!("The restart decision changed. Refresh recovery.")
        }
        if state == "resumed" {
            let (Some(ordinal), Some(admission), Some(outcome)) = (
                exited_ordinal,
                result.get("last_admission"),
                result.get("last_resume_outcome"),
            ) else {
                bail!("The completed restart is missing its session evidence. Refresh recovery.")
            };
            let restart_ordinal = admission["expected_resume_ordinal"]
                .as_i64()
                .filter(|value| *value > 0)
                .context("The completed restart is missing its ordinal. Refresh recovery.")?;
            if outcome["state"] != "resumed"
                || outcome["delivery"] != "running"
                || outcome["invocation_state"] != "running"
                || outcome["admission_id"]
                    .as_str()
                    .is_none_or(|id| id.trim().is_empty())
                || outcome["admission_id"] != admission["id"]
                || outcome["expected_resume_ordinal"] != restart_ordinal
                || result.restart.next_due_at.is_some()
                || !Self::restart_history_matches(transaction, session, restart_ordinal, ordinal)?
            {
                bail!("The completed restart does not match the stopped session. Refresh recovery.")
            }
        }
        Ok(result)
    }

    pub(crate) fn finish_graceful_stops(
        transaction: &mut Transaction<'_>,
        attempt_id: &str,
        task_id: &str,
        current: Option<(&str, &str)>,
        now: &str,
    ) -> Result<Option<&'static str>> {
        // An exit can precede the last terminal or sibling confirmation. Consume
        // only the outstanding disposition, keeping the original exit and audit.
        let mut stops = BTreeMap::new();
        let mut deferred = Vec::new();
        {
            let mut statement = transaction.prepare(&format!(
                "SELECT r.id,s.id,g.id,s.exit_json,json_extract(r.detail_json,'$.quiescence_resolution.exit')
                   FROM recovery_records r JOIN sessions s ON s.id=r.session_id
                   JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=r.attempt_id
                   JOIN attempts a ON a.id=r.attempt_id JOIN tasks t ON t.id=a.task_id
                  WHERE r.attempt_id=?1 AND a.task_id=?2 AND a.status='needs_recovery'
                    AND {OBSERVED_CURRENT_ATTEMPT_SQL}
                    AND r.state='resolved_graceful_stop_quiescent' AND r.resolved_at IS NOT NULL
                    AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'
                    AND json_extract(r.detail_json,'$.next_disposition')='remaining_exact_ownership'
                    AND json_extract(r.detail_json,'$.quiescence_resolution.next_disposition')='remaining_exact_ownership'
                    AND json_extract(r.detail_json,'$.quiescence_resolution.process_group_quiescent')=1
                    AND json_extract(r.detail_json,'$.quiescence_resolution.session_id')=s.id
                    AND json_extract(r.detail_json,'$.quiescence_resolution.transcript_epoch')=s.transcript_epoch
                    AND json_extract(r.detail_json,'$.role_generation_id')=g.id
                    AND json_extract(r.detail_json,'$.transcript_epoch')=s.transcript_epoch
                    AND r.process_identity_json=s.process_identity_json
                    AND s.status='exited' AND s.launch_state='finished' AND g.status='exited'
                    AND s.interrupt_requested_at IS NULL
                    AND json_extract(s.exit_json,'$.app_stop_requested')=1
                    AND json_extract(s.exit_json,'$.process_group_quiescent')=1
                    AND NOT EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=a.id)
                    AND NOT EXISTS(SELECT 1 FROM recovery_records newer WHERE newer.session_id=s.id
                      AND json_extract(newer.detail_json,'$.kind')='graceful_stop_deadline'
                      AND (newer.created_at>r.created_at OR (newer.created_at=r.created_at AND newer.rowid>r.rowid)))"
            ))?;
            let mut rows = statement.query(params![attempt_id, task_id])?;
            while let Some(row) = rows.next()? {
                let exit: String = row.get(3)?;
                let recorded: String = row.get(4)?;
                if serde_json::from_str::<serde_json::Value>(&exit)?
                    != serde_json::from_str::<serde_json::Value>(&recorded)?
                {
                    bail!("The stopped session changed. Refresh recovery.")
                }
                deferred.push(row.get::<_, String>(0)?);
                stops.insert(row.get::<_, String>(1)?, row.get::<_, String>(2)?);
            }
        }
        if let Some((session, generation)) = current {
            stops.insert(session.to_owned(), generation.to_owned());
        }
        if stops.is_empty() {
            return Ok(None);
        }
        if current.is_none()
            && transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                                WHERE g.attempt_id=?1 AND s.status='recovery_required')
                     OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1 AND status='recovery_required')",
                [attempt_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            bail!("Another agent or check still needs recovery. Refresh recovery.")
        }
        let candidates = stops
            .keys()
            .map(|session| {
                let candidate =
                    Self::stopped_restart_candidate(transaction, session, attempt_id, task_id)?;
                Ok((session, candidate))
            })
            .collect::<Result<Vec<_>>>()?;
        let emergency_controls = {
            let mut statement = transaction.prepare(
                "SELECT id,kind,state,payload_json FROM controls
                 WHERE attempt_id=?1 AND kind IN ('pause_now','pause_after_role','cancel')
                   AND state IN ('requested','draining','recovery_required')
                 ORDER BY created_at,rowid",
            )?;
            let rows = statement.query_map([attempt_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    read_json_object(row.get_ref(3)?),
                ))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut manager_stop_held = None;
        let mut manager_changes = Vec::new();
        {
            let mut statement = transaction.prepare(
                "SELECT id,kind,payload_json FROM controls WHERE attempt_id=?1
                   AND ((kind='manager_stop' AND state='held')
                     OR (kind='manager_change'
                       AND state NOT IN ('finished','cancelled','superseded','rejected','failed')))
                 ORDER BY created_at DESC,rowid DESC",
            )?;
            let mut rows = statement.query([attempt_id])?;
            while let Some(row) = rows.next()? {
                let Some(payload) = read_json_object(row.get_ref(2)?) else {
                    continue;
                };
                let kind: String = row.get(1)?;
                match kind.as_str() {
                    "manager_stop" if manager_stop_held.is_none() => {
                        if let Some(generation) = payload
                            .get("manager_session_id")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|session| stops.get(session))
                        {
                            manager_stop_held =
                                Some((row.get::<_, String>(0)?, generation, payload));
                        }
                    }
                    "manager_change" => {
                        if let Some(generation) = payload
                            .get("old_generation_id")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|old| stops.values().find(|id| id.as_str() == old))
                        {
                            manager_changes.push((row.get::<_, String>(0)?, generation, payload));
                        }
                    }
                    _ => {}
                }
            }
        }
        let generations = serde_json::to_string(&stops)?;
        let switch_needs_recovery: bool = transaction.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM switch_intents
                 WHERE attempt_id=?1 AND old_generation_id IN (SELECT value FROM json_each(?2))
                   AND state NOT IN {SWITCH_NON_HOLD_STATES_SQL})"
            ),
            params![attempt_id, generations],
            |row| row.get(0),
        )?;
        let disposition = if let Some((_, kind, _, _)) = emergency_controls.first() {
            let kind = kind.clone();
            let requeue = transaction.savepoint()?;
            for (id, _, state, payload) in emergency_controls {
                let mut payload = payload.unwrap_or_else(|| {
                    serde_json::Map::from_iter([("malformed_payload".into(), true.into())])
                });
                payload.insert("recovered_quiescent".into(), true.into());
                payload.insert(
                    "next_action".into(),
                    "The exact stopped process is quiescent. Apply this already-requested control without launching or resuming a provider.".into(),
                );
                let changed = requeue.execute(
                    "UPDATE controls SET state='requested',payload_json=?1,updated_at=?2
                     WHERE id=?3 AND attempt_id=?4 AND state=?5",
                    params![serde_json::to_string(&payload)?, now, id, attempt_id, state],
                )?;
                if changed != 1 {
                    // Ordinary exits can commit even when the control batch must roll back.
                    requeue.finish()?;
                    if current.is_none() {
                        bail!("Could not restore the pending Stop control. Refresh recovery.")
                    }
                    return Ok(None);
                }
            }
            requeue.commit()?;
            let kind = kind.as_str();
            transaction.execute(
                "UPDATE claims SET state='running',updated_at=?1
                  WHERE attempt_id=?2 AND state='unknown'",
                params![now, attempt_id],
            )?;
            transaction.execute(
                "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            transaction.execute(
                "UPDATE tasks SET attention=?1,version=version+CASE WHEN attention=?1 THEN 0 ELSE 1 END,
                        updated_at=?2 WHERE id=?3",
                params![
                    if matches!(kind, "pause_now" | "cancel")
                        || failure_stop_fence(transaction, attempt_id)?.is_some()
                    {
                        "pause_requested"
                    } else {
                        "none"
                    },
                    now,
                    task_id
                ],
            )?;
            match kind {
                "pause_now" => "pause_now_pending",
                "pause_after_role" => "pause_after_role_pending",
                "cancel" => "cancel_pending",
                _ => "control_pending",
            }
        } else if let Some((control_id, generation_id, mut payload)) = manager_stop_held {
            payload.extend([
                ("quiescent".into(), true.into()),
                ("recovered_quiescent".into(), 1.into()),
                ("native_resume_forbidden".into(), 1.into()),
                ("resume_fence_generation_id".into(), generation_id.as_str().into()),
                ("next_action".into(), "Manager is verified stopped. Continue manager releases only this hold; Change manager requires a new current authority decision.".into()),
            ]);
            transaction.execute(
                "UPDATE controls SET payload_json=?1,updated_at=?2
                 WHERE id=?3 AND kind='manager_stop' AND state='held'",
                params![serde_json::to_string(&payload)?, now, control_id],
            )?;
            transaction.execute(
                "UPDATE claims SET state='running',updated_at=?1
                  WHERE attempt_id=?2 AND state='unknown'",
                params![now, attempt_id],
            )?;
            transaction.execute(
                "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            transaction.execute(
                "UPDATE tasks SET attention='none',version=version+CASE WHEN attention='none' THEN 0 ELSE 1 END,
                        updated_at=?1 WHERE id=?2",
                params![now, task_id],
            )?;
            "manager_stop_quiescent"
        } else if switch_needs_recovery || !manager_changes.is_empty() {
            let switches = {
                let mut statement = transaction.prepare(&format!(
                    "SELECT id,old_generation_id,handoff_json FROM switch_intents
                     WHERE attempt_id=?1 AND old_generation_id IN (SELECT value FROM json_each(?2))
                       AND state NOT IN {SWITCH_SETTLED_STATES_SQL}"
                ))?;
                let rows = statement.query_map(params![attempt_id, generations], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        read_json_object(row.get_ref(2)?),
                    ))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            for (id, generation_id, handoff) in switches {
                let mut handoff = handoff.unwrap_or_else(|| {
                    serde_json::Map::from_iter([("malformed_handoff".into(), true.into())])
                });
                handoff.extend([
                    ("recovery_failure".into(), "The old generation stopped after exact recovery; submit a corrected current switch rather than dispatching from this recovered intent.".into()),
                    ("native_resume_forbidden".into(), 1.into()),
                    ("resume_fence_generation_id".into(), generation_id.as_str().into()),
                ]);
                transaction.execute(
                    "UPDATE switch_intents SET state='rejected',handoff_json=?1,updated_at=?2
                     WHERE id=?3",
                    params![serde_json::to_string(&handoff)?, now, id],
                )?;
            }
            for (id, generation_id, mut payload) in manager_changes {
                payload.extend([
                    ("failure".into(), "The old manager stopped after exact recovery.".into()),
                    ("next_action".into(), "Submit a corrected manager change with the current task version; this recovery never dispatches a replacement automatically.".into()),
                    ("native_resume_forbidden".into(), 1.into()),
                    ("resume_fence_generation_id".into(), generation_id.as_str().into()),
                ]);
                transaction.execute(
                    "UPDATE controls SET state='failed',payload_json=?1,updated_at=?2 WHERE id=?3",
                    params![serde_json::to_string(&payload)?, now, id],
                )?;
            }
            transaction.execute(
                "UPDATE claims SET state='running',updated_at=?1
                  WHERE attempt_id=?2 AND state='unknown'",
                params![now, attempt_id],
            )?;
            transaction.execute(
                "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            transaction.execute(
                "UPDATE tasks SET attention='none',version=version+CASE WHEN attention='none' THEN 0 ELSE 1 END,
                        updated_at=?1 WHERE id=?2",
                params![now, task_id],
            )?;
            "switch_rejected_after_quiescence"
        } else {
            transaction.execute(
                "UPDATE claims SET state='running',updated_at=?1
                  WHERE attempt_id=?2 AND state='unknown'",
                params![now, attempt_id],
            )?;
            let (status, attention) = Self::resume_conflict_disposition(transaction, attempt_id)?
                .unwrap_or(("restart_parked", "restart_parked"));
            transaction.execute(
                "UPDATE attempts SET status=?3,updated_at=?1 WHERE id=?2",
                params![now, attempt_id, status],
            )?;
            transaction.execute(
                "UPDATE tasks SET attention=?3,version=version+CASE WHEN attention=?3 THEN 0 ELSE 1 END,
                         updated_at=?1 WHERE id=?2",
                params![now, task_id, attention],
            )?;
            for (session_id, mut candidate_result) in candidates {
                transaction.execute(
                    "UPDATE sessions SET desired_running=0 WHERE id=?1",
                    params![session_id],
                )?;
                candidate_result.restart.terminalize_batch();
                candidate_result.set("kind", "graceful_stop_quiescent".into());
                candidate_result.set("native_resume_forbidden", true.into());
                candidate_result.set("fresh_dispatch_requires_explicit_continue", true.into());
                candidate_result.set("automatic_resume", false.into());
                candidate_result.set("fresh_dispatch_started", false.into());
                transaction.execute(
                    "INSERT INTO restart_candidates(session_id,attempt_id,task_id,source,state,reason,result_json,created_at,updated_at)
                     VALUES(?1,?2,?3,'graceful_stop_recovery','parked',?4,?5,?6,?6)
                     ON CONFLICT(session_id) DO UPDATE SET
                       source=excluded.source,state=excluded.state,reason=excluded.reason,
                       result_json=excluded.result_json,updated_at=excluded.updated_at",
                    params![
                        session_id,
                        attempt_id,
                        task_id,
                        "exact graceful-stop recovery reached positive quiescence; native resume remains blocked until you release the fresh-dispatch hold separately",
                        candidate_result.encode()?,
                        now
                    ],
                )?;
            }
            "fresh_dispatch_hold_available"
        };
        for id in deferred {
            if transaction.execute(
                "UPDATE recovery_records SET updated_at=?1,
                   detail_json=json_set(detail_json,'$.next_disposition',?2)
                 WHERE id=?3 AND state='resolved_graceful_stop_quiescent'
                   AND json_extract(detail_json,'$.next_disposition')='remaining_exact_ownership'",
                params![now, disposition, id],
            )? != 1
            {
                bail!("The pending Stop decision changed. Refresh recovery.")
            }
        }
        Ok(Some(disposition))
    }
}
