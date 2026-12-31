use super::{
    verify_session_quiescent, RecordedProcesses, RestartGate, RestartSessionFacts,
    SessionProcessFacts, RESTART_WINDOW,
};
use crate::domain::{RestartBatchMembership, RestartCandidateResult};
use crate::store::Store;
use anyhow::{bail, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::{HashMap, HashSet};

pub(crate) fn restart_session_facts(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    session_id: Option<&str>,
) -> Result<Vec<RestartSessionFacts>> {
    load_restart_session_facts(connection, bundles, session_id, false)
}

pub(super) fn restart_owner(
    db: &Connection,
    task: &str,
    attempt: &str,
    session: &str,
) -> Result<bool> {
    if !crate::scheduler::run_controls::sources_parked(db, task)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN role_generations g ON g.attempt_id=a.id
         JOIN sessions s ON s.role_generation_id=g.id
         WHERE a.task_id=?1 AND a.id=?2 AND s.id=?3
           AND NOT EXISTS(SELECT 1 FROM restart_candidates r WHERE r.session_id=s.id
             AND (r.attempt_id!=a.id OR r.task_id!=a.task_id))
           AND NOT EXISTS(SELECT 1 FROM target_frozen_attempts WHERE id=a.id))",
        params![task, attempt, session],
        |r| r.get(0),
    )?)
}

// SQLite's JSON object test cannot prove that the stored text parses with the
// same namespace and batch ownership as admission. Retain only the exceptions.
pub(crate) fn unproved_restart_ids(db: &Connection) -> Result<HashSet<String>> {
    let mut statement = db.prepare(
        "SELECT c.session_id,c.state,c.result_json,c.attempt_id,c.task_id,COALESCE(g.id,'')
         FROM restart_candidates c LEFT JOIN sessions s ON s.id=c.session_id
         LEFT JOIN attempts a ON a.id=c.attempt_id AND a.task_id=c.task_id
         LEFT JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=a.id
         WHERE c.session_id IS NOT NULL",
    )?;
    let mut rows = statement.query([])?;
    let mut unproved = HashSet::new();
    while let Some(row) = rows.next()? {
        let session = row.get_ref(0)?.as_str()?;
        let state = row.get_ref(1)?.as_str()?;
        let raw = row.get_ref(2)?.as_str()?;
        let attempt = row.get_ref(3)?.as_str()?;
        let task = row.get_ref(4)?.as_str()?;
        let generation = row.get_ref(5)?.as_str()?;
        let valid = RestartCandidateResult::parse(raw).is_ok_and(|result| {
            result.validate_candidate_state(state, session).is_ok()
                && result.restart.admission.as_ref().is_none_or(|admission| {
                    admission.attempt_id == attempt && admission.role_generation_id == generation
                })
        });
        if !valid
            || [session, attempt, task, generation]
                .iter()
                .any(|id| id.trim().is_empty())
        {
            unproved.insert(session.to_owned());
        }
    }
    Ok(unproved)
}

pub(crate) fn restart_review_digests(
    db: &Connection,
    ids: &[&str],
) -> Result<HashMap<String, String>> {
    // Use the stored result text verbatim. A digest must not normalize damaged accounting.
    let mut query = db.prepare(
        "SELECT s.id,json_array(p.id,p.version,p.display_name,p.repository_identity,p.repository_path,
            t.id,t.version,t.title,a.id,a.phase,a.configuration_revision,a.configuration_hash,
            a.selected_checks_revision,a.plan_hash,a.candidate_hash,g.id,g.role,g.lane_id,g.generation,
            g.authority_generation,g.config_revision,rs.config_json,rs.effective_generation_id,
            g.provider,s.provider,s.executable_version,s.launch_config_json,s.capability_identity_json,
            s.id,s.transcript_epoch,s.resume_count,s.native_session_id,s.capability_key,
            c.state,c.source,c.created_at,c.updated_at,c.requested_by,c.reason,c.result_json)
         FROM json_each(?1) requested JOIN restart_candidates c ON c.session_id=requested.value
         JOIN sessions s ON s.id=c.session_id JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id AND a.id=c.attempt_id
         JOIN tasks t ON t.id=a.task_id AND t.id=c.task_id JOIN projects p ON p.id=t.project_id
         LEFT JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role AND rs.revision=g.config_revision",
    )?;
    let mut rows = query.query([serde_json::to_string(ids)?])?;
    let mut digests = HashMap::new();
    while let Some(row) = rows.next()? {
        let fields: String = row.get(1)?;
        digests.insert(
            row.get(0)?,
            crate::store::json_hash(&("restart_review_v1", fields))?,
        );
    }
    Ok(digests)
}

pub(super) fn load_restart_session_facts(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    session_id: Option<&str>,
    candidates_only: bool,
) -> Result<Vec<RestartSessionFacts>> {
    let mut bindings: Vec<(&str, &dyn rusqlite::ToSql)> = vec![(":session", &session_id)];
    let excluded;
    let (window, filter, unproved) = if candidates_only {
        let unproved = unproved_restart_ids(connection)?;
        excluded = serde_json::to_string(&unproved)?;
        bindings.push((":unproved", &excluded));
        (
            RESTART_WINDOW,
            "AND s.id IN (SELECT session_id FROM projected_restart)",
            unproved,
        )
    } else {
        ("", "", HashSet::new())
    };
    let mut statement = connection.prepare(&format!(
        "{window} SELECT s.id,rg.id,a.id,t.id,p.id,s.status,s.launch_state,s.desired_running,
                s.validation_cell,s.native_session_id IS NOT NULL AND s.native_session_id!='',
                s.capability_identity_json IS NOT NULL,rg.role,rg.status,a.status,a.phase,t.lifecycle,
                t.attention,t.archived_at IS NOT NULL,
                a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                      ORDER BY latest.created_at DESC LIMIT 1),
                NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=a.id
                  AND newer.role=rg.role AND newer.lane_id=rg.lane_id AND newer.generation>rg.generation),
                EXISTS(SELECT 1 FROM role_settings rs WHERE rs.task_id=t.id AND rs.role=rg.role
                  AND rs.revision=rg.config_revision AND rs.effective_generation_id=rg.id)
                  OR (rg.role='implementer' AND rg.lane_id!='default' AND EXISTS(
                    SELECT 1 FROM lane_generations lg WHERE lg.lane_id=rg.lane_id
                      AND lg.effective_generation_id=rg.id)),
                CASE WHEN rg.role IN ('explorer','plan_reviewer','code_reviewer','final_verifier')
                  THEN EXISTS(SELECT 1 FROM review_requests review WHERE review.session_id=s.id
                    AND review.role_generation_id=rg.id AND review.delivery_state='delivered') ELSE 1 END,
                rg.role NOT IN ('explorer','plan_reviewer','code_reviewer','final_verifier')
                  OR rg.role='explorer' OR EXISTS(SELECT 1 FROM review_requests review
                    WHERE review.session_id=s.id AND review.role_generation_id=rg.id
                      AND review.delivery_state='delivered'),
                p.queue_paused=0,
                NOT EXISTS(SELECT 1 FROM controls control WHERE control.attempt_id=a.id
                  AND control.kind IN ('manager_stop','manager_change')
                  AND control.state NOT IN ('finished','cancelled','superseded','rejected')),
                EXISTS(SELECT 1 FROM restart_candidates admitted JOIN sessions running
                  ON running.id=admitted.session_id WHERE admitted.attempt_id=a.id
                  AND admitted.state='resumed' AND running.status='running'),
                t.version,p.version,rg.config_revision,a.selected_checks_revision,a.plan_hash,
                a.candidate_hash,restart.state,restart.reason,restart.source,restart.result_json,
                EXISTS(SELECT 1 FROM recovery_records recovery WHERE recovery.session_id=s.id
                  AND recovery.state='attention_required'),
                s.process_identity_json,s.recovery_process_group_id,s.recovery_anchor_json,
                s.launch_boot_identity,COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)
         FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
         JOIN attempts a ON a.id=rg.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id
         LEFT JOIN restart_candidates restart ON restart.session_id=s.id
         WHERE (:session IS NULL OR s.id=:session)
           {filter}
           AND NOT EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=a.id)
           -- Single agent writers own their resume rule; reviewers are fresh-only.
           AND rg.role NOT IN ('single_agent','single_agent_reviewer')
           AND NOT EXISTS(SELECT 1 FROM execution_bindings eb
             WHERE eb.role_generation_id=rg.id
               AND (eb.actor='single_agent_reviewer' OR eb.slot_key='single_agent_reviewer'))
         ORDER BY s.created_at,s.id",
    ))?;
    let mut rows = statement
        .query_map(bindings.as_slice(), |row| {
            let session_id = row.get::<_, String>(0)?;
            let candidate_state = row.get::<_, Option<String>>(32)?;
            let candidate_result_raw = row.get::<_, Option<String>>(35)?;
            let parsed_candidate = candidate_result_raw.as_deref().map(|raw| {
                RestartCandidateResult::parse(raw).and_then(|result| {
                    if let Some(state) = candidate_state.as_deref() {
                        result.validate_candidate_state(state, &session_id)?;
                    }
                    if unproved.contains(&session_id) {
                        bail!("restart candidate ownership does not match the recorded session")
                    }
                    Ok(result)
                })
            });
            let (candidate_result, candidate_metadata_error) = match parsed_candidate {
                Some(Ok(result)) => (Some(result), None),
                Some(Err(error)) => (None, Some(format!("{error:#}"))),
                None => (None, None),
            };
            Ok(RestartSessionFacts {
                session_id,
                role_generation_id: row.get(1)?,
                attempt_id: row.get(2)?,
                task_id: row.get(3)?,
                project_id: row.get(4)?,
                session_status: row.get(5)?,
                launch_state: row.get(6)?,
                desired_running: row.get(7)?,
                validation_cell: row.get(8)?,
                native_history: row.get(9)?,
                current_capability: false,
                capability_identity: row.get(10)?,
                role: row.get(11)?,
                generation_status: row.get(12)?,
                attempt_status: row.get(13)?,
                phase: row.get(14)?,
                lifecycle: row.get(15)?,
                attention: row.get(16)?,
                archived: row.get(17)?,
                latest_attempt: row.get(18)?,
                latest_generation: row.get(19)?,
                current_configuration: row.get(20)?,
                preparation_review_delivered: row.get(21)?,
                admission_review_authorized: row.get(22)?,
                queue_open: row.get(23)?,
                task_access_hold: None,
                original_folder: false,
                controls_clear: row.get(24)?,
                active_restored_peer: row.get(25)?,
                task_version: row.get(26)?,
                project_version: row.get(27)?,
                configuration_revision: row.get(28)?,
                selected_checks_revision: row.get(29)?,
                plan_hash: row.get(30)?,
                candidate_hash: row.get(31)?,
                candidate_state,
                candidate_reason: row.get(33)?,
                candidate_source: row.get(34)?,
                candidate_result,
                candidate_metadata_error,
                unresolved_recovery: row.get(36)?,
                processes: SessionProcessFacts::from_row(row)?,
                process_group_quiescent: row.get(41)?,
                trip_readiness_error: None,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for facts in &mut rows {
        facts.original_folder =
            crate::workflow::checkout_authorization_problem(connection, &facts.task_id)?.is_some();
        facts.current_capability = crate::store::session_capability_is_current_in(
            connection,
            &facts.session_id,
            Some(bundles),
        )?;
        if facts.candidate_state.is_some() || facts.considered_for_preparation() {
            if !restart_owner(
                connection,
                &facts.task_id,
                &facts.attempt_id,
                &facts.session_id,
            )? {
                facts.task_access_hold = Some(RestartGate::CurrentAttemptMissing);
                continue;
            }
            if Store::has_resume_conflict(connection, &facts.attempt_id)? {
                facts.task_access_hold = Some(RestartGate::NativeBindingUnavailable);
                continue;
            }
            if facts.original_folder {
                continue;
            }
            use crate::workflow::task_access::restart_allowed_in;
            // A task grant replaces only the project queue check. Revocation
            // requires a new, explicit request even for a previously queued batch.
            if let Some(allowed) = restart_allowed_in(connection, bundles, &facts.attempt_id, true)?
            {
                facts.queue_open = true;
                if !allowed {
                    facts.task_access_hold = Some(
                        if restart_allowed_in(connection, bundles, &facts.attempt_id, false)?
                            == Some(true)
                        {
                            RestartGate::ExplicitResumeRequired
                        } else {
                            RestartGate::TaskAccessChanged
                        },
                    );
                }
            }
        }
    }
    Ok(rows)
}

pub(super) fn recorded_session_processes(
    connection: &Connection,
    session_id: Option<&str>,
) -> Result<HashMap<String, RecordedProcesses>> {
    let mut statement = connection.prepare(
        "SELECT session_id,pid,native_start_marker,process_group_id
         FROM session_processes WHERE (?1 IS NULL OR session_id=?1)
         ORDER BY session_id,pid",
    )?;
    let rows = statement
        .query_map(params![session_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i32>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut by_session = HashMap::<_, Vec<_>>::new();
    for (session_id, pid, start, group) in rows {
        by_session
            .entry(session_id)
            .or_default()
            .push((pid, start, group));
    }
    Ok(by_session)
}

pub fn capture_desired_running_before_drain(store: &Store) -> Result<Vec<String>> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let transaction = connection.transaction()?;
    transaction.execute(
        "UPDATE sessions SET desired_running=0 WHERE status IN ('launch_reserved','running')",
        [],
    )?;
    let mut statement = transaction
        .prepare("SELECT id FROM sessions WHERE status='running' AND role_generation_id IS NOT NULL
            AND NOT EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
                           WHERE g.id=sessions.role_generation_id)
            AND (NOT EXISTS(SELECT 1 FROM execution_bindings eb WHERE eb.role_generation_id=sessions.role_generation_id)
              -- A Single agent writer still working resumes after the restart;
              -- one that already reported its result does not.
              OR EXISTS(SELECT 1 FROM execution_bindings eb JOIN attempts a ON a.id=eb.attempt_id
                WHERE eb.role_generation_id=sessions.role_generation_id AND a.phase='agent_execution'))
            ORDER BY created_at")?;
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for id in &ids {
        transaction.execute(
            "UPDATE sessions SET desired_running=1,updated_at=?1 WHERE id=?2",
            params![now, id],
        )?;
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','restart.desired_running.captured','instance','local',?3,?4)",
        params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),serde_json::json!({"sessions":ids}).to_string(),now],
    )?;
    transaction.commit()?;
    Ok(ids)
}

pub fn prepare_restart_candidates(store: &Store) -> Result<Vec<serde_json::Value>> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.admission_connection()?;
    let transaction = connection.transaction()?;
    let rows = restart_session_facts(&transaction, &store.compatibility_bundles, None)?
        .into_iter()
        .filter(RestartSessionFacts::considered_for_preparation)
        .collect::<Vec<_>>();
    let mut results = Vec::new();
    for facts in rows {
        let conflicts =
            Store::resume_conflicts(&transaction, &facts.attempt_id, Some(&facts.session_id))?;
        if conflicts.iter().any(|conflict| conflict.owns_admission()) {
            continue;
        }
        if let Some(error) = facts.candidate_metadata_error.as_deref() {
            bail!(
                "restart candidate {} has invalid durable accounting: {error}",
                facts.session_id
            )
        }
        if facts.candidate_state.as_deref().is_some_and(|state| {
            !matches!(
                state,
                "pending_reconciliation"
                    | "parked"
                    | "queued_capacity"
                    | "failed"
                    | "blocked"
                    | "skipped"
                    | "admitting"
                    | "resumed"
                    | "released_fresh_dispatch"
                    | "cancelled"
            )
        }) {
            bail!(
                "restart candidate {} has an unsupported durable state",
                facts.session_id
            )
        }
        if !conflicts.is_empty()
            || facts.task_access_hold == Some(RestartGate::CurrentAttemptMissing)
        {
            continue;
        }
        if facts.candidate_state.as_deref() == Some("admitting") {
            results.push(serde_json::json!({
                "session_id":facts.session_id,
                "attempt_id":facts.attempt_id,
                "task_id":facts.task_id,
                "source":facts.candidate_source,
                "state":"admitting"
            }));
            continue;
        }
        let source = if facts.desired_running {
            "planned_shutdown"
        } else {
            "unclean_shutdown"
        };
        let reason = facts.preparation_gate().map(RestartGate::message);
        let state = if reason.is_some() {
            "skipped"
        } else if facts.session_status == "exited" {
            "parked"
        } else {
            "pending_reconciliation"
        };
        // Preparation follows prior-boot reconciliation. An exited session
        // cannot acquire fresh restart authority from that second pass.
        let state = match (facts.candidate_state.as_deref(), state) {
            (Some(saved @ ("failed" | "blocked" | "queued_capacity")), "parked") => saved,
            (_, state) => state,
        };
        let persisted_reason = if matches!(state, "failed" | "blocked" | "queued_capacity") {
            facts.candidate_reason.clone().ok_or_else(|| {
                anyhow::anyhow!("restart candidate state {state} has no persisted reason")
            })?
        } else {
            reason
                .unwrap_or("eligible exact native binding is parked")
                .to_owned()
        };
        let mut result = facts
            .candidate_result
            .clone()
            .unwrap_or(RestartCandidateResult::parse("{}")?);
        if state != "queued_capacity" && result.restart.active_batch().is_some() {
            result.restart.terminalize_batch();
        }
        result.set("role", serde_json::Value::String(facts.role.clone()));
        result.set(
            "prior_status",
            serde_json::Value::String(facts.session_status.clone()),
        );
        transaction.execute(
            "INSERT INTO restart_candidates(session_id,attempt_id,task_id,source,state,reason,result_json,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)
             ON CONFLICT(session_id) DO UPDATE SET source=excluded.source,state=excluded.state,reason=excluded.reason,
               result_json=excluded.result_json,updated_at=excluded.updated_at",
            params![&facts.session_id,&facts.attempt_id,&facts.task_id,source,state,persisted_reason,result.encode()?,now],
        )?;
        if facts.validation_cell.is_none()
            && facts.attempt_status == "running"
            && facts.attention == "none"
            && !facts.archived
            && !matches!(
                facts.lifecycle.as_str(),
                "awaiting_review" | "done" | "cancelled"
            )
        {
            transaction.execute(
                "UPDATE attempts SET status='restart_parked',updated_at=?1 WHERE id=?2",
                params![now, &facts.attempt_id],
            )?;
            transaction.execute(
                "UPDATE tasks SET attention='restart_parked',updated_at=?1 WHERE id=?2",
                params![now, &facts.task_id],
            )?;
        }
        if state == "skipped" {
            transaction.execute(
                "UPDATE sessions SET desired_running=0 WHERE id=?1",
                params![&facts.session_id],
            )?;
        } else if state != "parked" {
            transaction.execute(
                "UPDATE sessions SET desired_running=1 WHERE id=?1",
                params![&facts.session_id],
            )?;
        }
        results.push(serde_json::json!({"session_id":facts.session_id,"attempt_id":facts.attempt_id,"task_id":facts.task_id,"source":source,"state":state}));
    }
    transaction.commit()?;
    Ok(results)
}

pub fn reconcile_restart_candidates(store: &Store) -> Result<Vec<serde_json::Value>> {
    let pending = {
        let connection = store.lock()?;
        let mut statement = connection.prepare(
            "SELECT session_id,result_json FROM restart_candidates
             WHERE state='pending_reconciliation' ORDER BY created_at,session_id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let mut results = Vec::new();
    for (session, expected_result) in pending {
        let verification = verify_session_quiescent(store, &session).and_then(|proof| {
            // Automatic restart owns only the prior-boot incident. Leave a
            // separate operator decision in place, even after terminal EOF.
            if store.lock()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM recovery_records r JOIN restart_candidates c
                 ON c.session_id=r.session_id WHERE r.session_id=?1 AND r.state='attention_required'
                   AND (r.attempt_id IS NOT c.attempt_id OR json_extract(r.detail_json,'$.kind') IS NOT NULL))",
                [&session], |row| row.get::<_, bool>(0),
            )? {
                bail!("A separate session recovery decision is still pending.")
            }
            Ok(proof)
        });
        match verification {
            Ok(verified) => {
                let now = Utc::now().to_rfc3339();
                let mut connection = store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                crate::workflow::revalidate_admission_proofs(&tx, &verified)?;
                let current: Option<(String, String, String)> = tx
                    .query_row(
                        "SELECT c.attempt_id,c.task_id,c.result_json FROM restart_candidates c
                         JOIN sessions s ON s.id=c.session_id
                         JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=c.attempt_id
                         JOIN attempts a ON a.id=g.attempt_id AND a.task_id=c.task_id
                         WHERE c.session_id=?1 AND c.state='pending_reconciliation' AND c.result_json=?2",
                        params![session, expected_result],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()?;
                let Some((attempt, task, result_json)) = current else {
                    tx.rollback()?;
                    continue;
                };
                if !restart_owner(&tx, &task, &attempt, &session)?
                    || !Store::resume_conflicts(&tx, &attempt, Some(&session))?.is_empty()
                {
                    tx.rollback()?;
                    continue;
                }
                let mut candidate_result = RestartCandidateResult::parse(&result_json)?;
                candidate_result.validate_candidate_state("pending_reconciliation", &session)?;
                let retired =
                    crate::workflow::checkout_authorization_problem(&tx, &task)?.is_some();
                let queued = candidate_result.restart.active_batch().is_some();
                if retired {
                    candidate_result.restart.terminalize_batch();
                    tx.execute(
                        "UPDATE sessions SET desired_running=0 WHERE id=?1",
                        [&session],
                    )?;
                } else if let Some(batch) = candidate_result.restart.batch.as_mut() {
                    if batch.membership.active() {
                        batch.membership = RestartBatchMembership::Queued;
                    }
                }
                candidate_result.restart.admission = None;
                candidate_result.set("verification", verified.clone());
                tx.execute(
                    "UPDATE recovery_records SET state='resolved_quiescent',resolved_at=?1,updated_at=?1,
                       detail_json=json_set(detail_json,'$.machine_verification',json(?2))
                     WHERE session_id=?3 AND attempt_id=?4 AND state='attention_required'
                       AND json_extract(detail_json,'$.kind') IS NULL",
                    params![now, verified.to_string(), session, attempt],
                )?;
                tx.execute("UPDATE sessions SET status='exited',launch_state='finished',readiness_state='unknown',exit_json=?1,interrupt_requested_at=NULL,updated_at=?2 WHERE id=?3",params![serde_json::json!({"process_group_quiescent":true,"source":"restart_machine_reconciliation","verification":verified}).to_string(),now,session])?;
                tx.execute("UPDATE role_generations SET status='exited',updated_at=?1 WHERE id=(SELECT role_generation_id FROM sessions WHERE id=?2) AND status NOT IN ('replaced','revoked')",params![now,session])?;
                tx.execute("UPDATE role_credentials SET revoked_at=COALESCE(revoked_at,?1) WHERE role_generation_id=(SELECT role_generation_id FROM sessions WHERE id=?2)",params![now,session])?;
                let (status, attention) = Store::resume_conflict_disposition(&tx, &attempt)?
                    .unwrap_or(if retired {
                        ("held", "paused")
                    } else {
                        ("restart_parked", "restart_parked")
                    });
                tx.execute(
                    "UPDATE attempts SET status=?3,updated_at=?1 WHERE id=?2
                     AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?2
                       AND state='attention_required')",
                    params![now, attempt, status],
                )?;
                tx.execute(
                    "UPDATE tasks SET attention=?3,updated_at=?1 WHERE id=?2
                     AND NOT EXISTS(SELECT 1 FROM recovery_records r JOIN attempts a ON a.id=r.attempt_id
                       WHERE a.task_id=?2 AND r.state='attention_required')",
                    params![now, task, attention],
                )?;
                let (state, reason) = if retired {
                    ("skipped", RestartGate::OriginalFolderRetired.message())
                } else if queued {
                    (
                        "queued_capacity",
                        "machine-verified quiescent; durable batch member returned to its queue",
                    )
                } else {
                    (
                        "parked",
                        "machine-verified quiescent; exact native resume is available",
                    )
                };
                tx.execute(
                    "UPDATE restart_candidates SET state=?1,reason=?2,result_json=?3,updated_at=?4
                     WHERE session_id=?5 AND state='pending_reconciliation' AND result_json=?6",
                    params![
                        state,
                        reason,
                        candidate_result.encode()?,
                        now,
                        session,
                        expected_result
                    ],
                )?;
                tx.commit()?;
                results.push(
                    serde_json::json!({"session_id":session,"state":state,"verification":verified}),
                );
            }
            Err(error) => {
                let reason = format!("{error:#}");
                let mut connection = store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let result_json: Option<String> = tx
                    .query_row(
                        "SELECT result_json FROM restart_candidates
                         WHERE session_id=?1 AND state='pending_reconciliation' AND result_json=?2",
                        params![session, expected_result],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(result_json) = result_json else {
                    tx.rollback()?;
                    continue;
                };
                let mut candidate_result = RestartCandidateResult::parse(&result_json)?;
                candidate_result.validate_candidate_state("pending_reconciliation", &session)?;
                candidate_result.restart.terminalize_batch();
                candidate_result.set(
                    "verification",
                    serde_json::Value::String("uncertain_or_occupied".to_owned()),
                );
                tx.execute(
                    "UPDATE restart_candidates SET state='blocked',reason=?1,result_json=?2,updated_at=?3
                     WHERE session_id=?4 AND state='pending_reconciliation' AND result_json=?5",
                    params![
                        reason,
                        candidate_result.encode()?,
                        Utc::now().to_rfc3339(),
                        session,
                        expected_result
                    ],
                )?;
                tx.commit()?;
                results.push(
                    serde_json::json!({"session_id":session,"state":"blocked","reason":reason}),
                );
            }
        }
    }
    Ok(results)
}
