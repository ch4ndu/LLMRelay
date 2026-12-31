use super::{
    current_single_agent_hold, require_supported_attempt_execution,
    require_workspace_execution_supported, result, selected_check_receipts,
    single_agent_probe_admission, target_admission, task_guidance, DecidableResult,
    InactiveReworkAdmission, LessonDecision, LessonEvidence, PreparedLesson,
    SingleAgentCheckDecision, SingleAgentDecision, SINGLE_AGENT_QUIESCENCE_FENCES,
    SINGLE_AGENT_SLOT,
};
use crate::delivery::target::gate::Step as TargetStep;
use crate::domain::OperationResult;
use crate::ledger::{LessonBinding, LessonTarget};
use crate::store::{json_hash, Store};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::time::{Duration, Instant};

/// The exact current result a human decision binds: the task version, the
/// task's latest Single agent attempt, its one current result binding and the
/// frozen candidate. Any drift refuses the decision.
pub(super) fn decidable_single_agent_result(
    connection: &Connection,
    decision: &SingleAgentDecision<'_>,
    allowed_states: &[&str],
) -> Result<DecidableResult> {
    require_supported_attempt_execution(connection, decision.attempt_id)?;
    let row: Option<(String, String, String, String, String, Option<String>, i64, String, String)> = connection
        .query_row(
            "SELECT r.snapshot_id,r.criteria_hash,r.profile_binding_hash,b.definition_hash,
                    a.candidate_hash,b.execution_config_hash,r.selected_check_revision,r.state,t.lifecycle
             FROM tasks t JOIN attempts a ON a.task_id=t.id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
               AND b.definition_state='available'
             JOIN workflow_result_bindings r ON r.attempt_id=a.id
             JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=a.id AND s.complete=1
               AND s.manifest_hash=r.candidate_hash
             WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND r.id=?4 AND r.candidate_hash=?5
               AND t.archived_at IS NULL AND (a.status IN ('running','held','needs_input')
                 OR (a.status='done' AND t.lifecycle='done' AND r.state='accepted'
                   AND a.accepted_snapshot_id=r.snapshot_id AND a.human_acceptance_at IS NOT NULL))
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
            params![
                decision.task_id,
                decision.attempt_id,
                decision.expected_version,
                decision.result_binding_id,
                decision.candidate_hash
            ],
            |row| {
                Ok((
                    row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?,
                    row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        snapshot_id,
        criteria_hash,
        profile_binding_hash,
        definition_hash,
        attempt_candidate,
        execution_config_hash,
        selected_check_revision,
        result_state,
        lifecycle,
    )) = row
    else {
        bail!("The task, its current Single agent attempt, result or candidate changed; reload before deciding")
    };
    if single_agent_probe_admission(connection, decision.task_id)?.is_some() {
        bail!("A profile probe's result is admission evidence; AgentPane settles it and a person activates the admission instead")
    }
    if attempt_candidate != decision.candidate_hash {
        bail!("The attempt's frozen candidate differs from the result being decided")
    }
    if !allowed_states.contains(&result_state.as_str()) {
        bail!("This result is {result_state}, so that decision is not available")
    }
    if !matches!(lifecycle.as_str(), "awaiting_review" | "in_progress")
        && !(lifecycle == "done" && result_state == "accepted")
    {
        bail!("task state {lifecycle} does not allow a result decision")
    }
    Ok(DecidableResult {
        snapshot_id,
        criteria_hash,
        profile_binding_hash,
        definition_hash,
        execution_config_hash,
        selected_check_revision,
        result_state,
    })
}

/// Approved guidance files the frozen candidate changes, against the
/// identities the run's configuration approved at its base. A person
/// accepting the result repeats the returned hash; nothing is restored.
pub(crate) fn single_agent_guidance_changes(
    connection: &Connection,
    attempt_id: &str,
    snapshot_id: &str,
) -> Result<(
    Vec<crate::domain::SingleAgentGuidanceChangeDto>,
    Option<String>,
)> {
    let (config_json, base_revision, manifest_json, candidate_hash): (
        Option<String>,
        String,
        String,
        String,
    ) = connection.query_row(
        "SELECT c.config_json,a.base_revision,s.manifest_json,s.manifest_hash
             FROM attempts a JOIN workflow_run_bindings b ON b.attempt_id=a.id
             LEFT JOIN execution_config_revisions c ON c.id=b.execution_config_revision_id
             JOIN snapshots s ON s.id=?2 AND s.attempt_id=a.id
             WHERE a.id=?1",
        params![attempt_id, snapshot_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let Some(config_json) = config_json else {
        return Ok((Vec::new(), None));
    };
    let mut config: serde_json::Value = serde_json::from_str(&config_json)?;
    task_guidance(connection, attempt_id, &mut config)?;
    let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(&manifest_json)?;
    let mut changes = Vec::new();
    for approved in config["guidance"].as_array().into_iter().flatten() {
        let (Some(path), Some(approved_sha256)) =
            (approved["path"].as_str(), approved["sha256"].as_str())
        else {
            bail!("the run's execution configuration has a malformed guidance identity")
        };
        if manifest.baseline_snapshot_id.is_some()
            && !manifest
                .task_changed_paths
                .iter()
                .any(|changed| changed == path)
        {
            continue;
        }
        let candidate_sha256 = manifest
            .entries
            .iter()
            .find(|entry| entry.path == path && !entry.deleted && entry.kind == "file")
            .and_then(|entry| entry.hash.clone());
        if candidate_sha256.as_deref() != Some(approved_sha256) {
            changes.push(crate::domain::SingleAgentGuidanceChangeDto {
                path: path.to_owned(),
                base_revision: base_revision.clone(),
                approved_sha256: approved_sha256.to_owned(),
                candidate_sha256,
            });
        }
    }
    if changes.is_empty() {
        return Ok((changes, None));
    }
    let hash = json_hash(&serde_json::json!({
        "attempt_id": attempt_id,
        "snapshot_id": snapshot_id,
        "candidate_hash": candidate_hash,
        "changes": changes,
    }))?;
    Ok((changes, Some(hash)))
}

/// Moves a Single agent result from its selected checks to the person once
/// every selected check has a current authorized pass. Returns false when the
/// result is no longer awaiting checks.
pub(crate) fn complete_single_agent_checks(store: &Store, attempt_id: &str) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    require_supported_attempt_execution(&connection, attempt_id)?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<(String, String, String, i64)> = transaction
        .query_row(
            "SELECT r.id,a.task_id,a.candidate_hash,r.selected_check_revision
             FROM attempts a JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.state='awaiting_checks'
               AND r.candidate_hash=a.candidate_hash
             WHERE a.id=?1 AND a.phase='awaiting_checks' AND a.status='running'",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((binding_id, task_id, candidate_hash, revision)) = current else {
        return Ok(false);
    };
    for (blocker, sql) in SINGLE_AGENT_QUIESCENCE_FENCES {
        if transaction.query_row(sql, params![attempt_id], |row| row.get::<_, bool>(0))? {
            bail!("the selected checks cannot complete because {blocker}")
        }
    }
    let receipts = selected_check_receipts(&transaction, attempt_id, &candidate_hash, revision)?;
    let next = "awaiting_human";
    transaction.execute(
        "UPDATE workflow_result_bindings SET state=?4,state_reason=?1,updated_at=?2
         WHERE id=?3 AND state='awaiting_checks'",
        params![
            "Every selected check passed against this candidate; waiting for you to accept the result or request changes",
            now,
            binding_id,
            next
        ],
    )?;
    transaction.execute(
        "UPDATE attempts SET phase=?3,updated_at=?1 WHERE id=?2 AND phase='awaiting_checks'",
        params![now, attempt_id, next],
    )?;
    if transaction.execute(
        "UPDATE tasks SET lifecycle='awaiting_review',attention='none',version=version+1,updated_at=?1
         WHERE id=?2 AND lifecycle='in_progress'",
        params![now, task_id],
    )? != 1
    {
        bail!("the task changed before its checked Single agent result could await review")
    }
    crate::scheduler::run_controls::settle_places(&transaction)?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','single_agent.checks.passed','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt_id,
            serde_json::json!({"result_binding_id": binding_id, "check_runs": receipts}).to_string(),
            now
        ],
    )?;
    transaction.commit()?;
    Ok(true)
}

/// The recorded quiescence a human decision binds, refusing while any fence
/// above holds.
pub(crate) fn single_agent_quiescence(
    connection: &Connection,
    attempt_id: &str,
) -> Result<serde_json::Value> {
    for (blocker, sql) in SINGLE_AGENT_QUIESCENCE_FENCES {
        let blocked: bool = connection.query_row(sql, params![attempt_id], |row| row.get(0))?;
        if blocked {
            bail!("No decision can be recorded yet because {blocker}")
        }
    }
    let mut statement = connection.prepare(
        "SELECT s.id,s.transcript_epoch,s.status,s.process_identity_json FROM sessions s
         JOIN role_generations g ON g.id=s.role_generation_id WHERE g.attempt_id=?1 ORDER BY s.created_at,s.id",
    )?;
    let sessions = statement
        .query_map(params![attempt_id], |row| {
            Ok(serde_json::json!({
                "session_id": row.get::<_, String>(0)?,
                "transcript_epoch": row.get::<_, String>(1)?,
                "status": row.get::<_, String>(2)?,
                "process_identity": row.get::<_, Option<String>>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        serde_json::json!({"source":"supervisor_recorded_process_group_quiescence","sessions":sessions}),
    )
}

pub(super) fn prepare_accepted_lesson(
    store: &Store,
    attempt: &str,
    decision: LessonDecision<'_>,
) -> Result<Option<PreparedLesson>> {
    let evidence = {
        let db = store.lock()?;
        acceptance_lesson_evidence(&db, attempt, decision, false)?
    };
    let Some(evidence) = evidence else {
        return Ok(None);
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let file = match crate::snapshot::comparison::prepare_lesson_file(
        store,
        &evidence.binding.target,
        deadline,
    ) {
        Ok(None) => return Ok(None),
        Ok(Some(file)) => Some(file),
        // A missed admission pins the source for deferred verification only.
        Err(_) => None,
    };
    Ok(Some(PreparedLesson { evidence, file }))
}

pub(super) fn record_accepted_lesson(
    tx: &Transaction<'_>,
    prepared: Option<PreparedLesson>,
    decision: LessonDecision<'_>,
) -> Result<()> {
    let Some(prepared) = prepared else {
        return Ok(());
    };
    let binding = &prepared.evidence.binding;
    let attempt = &binding.target.source.attempt_id;
    if acceptance_lesson_evidence(tx, attempt, decision, true)?.as_ref() != Some(&prepared.evidence)
    {
        return Ok(());
    }
    tx.execute_batch("SAVEPOINT bind_lesson")?;
    let inserted = crate::ledger::bind_lesson(tx, binding, prepared.file.as_ref());
    if inserted.is_err() {
        tx.execute_batch("ROLLBACK TO bind_lesson")?;
    }
    tx.execute_batch("RELEASE bind_lesson")?;
    inserted.context("bind accepted lesson evidence")?;
    Ok(())
}

fn acceptance_lesson_evidence(
    db: &Connection,
    attempt: &str,
    decision: LessonDecision<'_>,
    accepted: bool,
) -> Result<Option<LessonEvidence>> {
    let (origin, single_binding) = match decision {
        LessonDecision::Single(id) => (
            "SELECT b.role_result_id,b.id,NULL,b.snapshot_id,b.candidate_hash,NULL
             FROM workflow_result_bindings b JOIN lesson_proposals p ON p.result_id=b.role_result_id
             JOIN role_results r ON r.id=b.role_result_id AND r.session_id=b.session_id
               AND r.role_generation_id=b.role_generation_id AND r.outcome='result_ready'
             WHERE b.attempt_id=?1 AND b.id=?2 AND b.transcript_epoch=p.transcript_epoch
               AND b.selected_check_revision=p.selected_revision
               AND b.state=CASE WHEN ?3 THEN 'accepted' ELSE 'awaiting_human' END",
            Some(id),
        ),
        // A repeated publication can reuse the candidate snapshot. The latest
        // freeze itself must strictly predate the request, even for equal bytes.
        LessonDecision::Trip => (
            "SELECT r.id,q.id,f.id,a.accepted_snapshot_id,a.candidate_hash,f.updated_at
             FROM attempts a JOIN review_requests q ON q.rowid=(
               SELECT rowid FROM review_requests WHERE attempt_id=a.id AND review_kind='code'
               ORDER BY rowid DESC LIMIT 1)
             JOIN role_generations g ON g.id=q.role_generation_id AND g.attempt_id=a.id
               AND g.role='code_reviewer' AND g.config_revision=q.settings_revision
             JOIN role_settings rs ON rs.task_id=a.task_id AND rs.role=g.role
               AND rs.effective_generation_id=g.id
             JOIN role_results r ON r.role_generation_id=g.id AND r.session_id=q.session_id
               AND r.consumed_at=q.updated_at AND r.outcome='approved'
               AND json_extract(r.metadata_json,'$.review_request_id')=q.id
               AND json_extract(r.metadata_json,'$.review_kind')='code'
               AND json_extract(r.metadata_json,'$.candidate_hash')=q.candidate_hash
             JOIN lesson_proposals p ON p.result_id=r.id AND p.selected_revision=a.selected_checks_revision
             JOIN trip_selected_checks sc ON sc.attempt_id=a.id AND sc.revision=p.selected_revision
               AND sc.required=1 AND sc.check_id=p.check_id
             JOIN freeze_intents f ON f.rowid=(
               SELECT rowid FROM freeze_intents WHERE attempt_id=a.id AND kind='candidate'
                 AND state='complete' ORDER BY rowid DESC LIMIT 1)
             JOIN snapshots candidate ON candidate.id=f.result_snapshot_id AND candidate.attempt_id=a.id
               AND candidate.complete=1 AND candidate.kind='candidate' AND candidate.manifest_hash=a.candidate_hash
             JOIN freeze_intents accepted ON accepted.rowid=(
               SELECT rowid FROM freeze_intents WHERE attempt_id=a.id AND kind='accepted'
                 AND state='complete' ORDER BY rowid DESC LIMIT 1)
               AND accepted.rowid>f.rowid AND accepted.result_snapshot_id=a.accepted_snapshot_id
             WHERE a.id=?1 AND q.candidate_hash=a.candidate_hash
               AND q.delivery_state='finished' AND q.verdict='approved'
               AND rtrim(replace(f.updated_at,'+00:00',''),'Z') < rtrim(replace(q.created_at,'+00:00',''),'Z')
               AND rtrim(replace(q.updated_at,'+00:00',''),'Z') <= rtrim(replace(accepted.created_at,'+00:00',''),'Z')
               AND NOT EXISTS(SELECT 1 FROM freeze_intents other WHERE other.attempt_id=a.id
                 AND other.kind='candidate' AND other.state='complete' AND other.id!=f.id
                 AND rtrim(replace(other.updated_at,'+00:00',''),'Z') >= rtrim(replace(f.updated_at,'+00:00',''),'Z'))",
            None,
        ),
    };
    let sql = format!(
        "WITH origin(result_id,binding_id,freeze_id,snapshot_id,candidate_hash,published_at) AS ({origin})
         SELECT o.result_id,o.binding_id,o.freeze_id,o.snapshot_id,o.candidate_hash,c.id,
                w.id,w.repository_identity,w.base_revision,w.policy_json
         FROM origin o JOIN lesson_proposals p ON p.result_id=o.result_id
         JOIN role_results r ON r.id=o.result_id
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=r.role_generation_id
           AND s.transcript_epoch=p.transcript_epoch
         JOIN attempts a ON a.id=?1 AND a.candidate_hash=o.candidate_hash
         JOIN snapshots snap ON snap.id=o.snapshot_id AND snap.attempt_id=a.id
           AND snap.manifest_hash=o.candidate_hash AND snap.complete=1
         JOIN workspaces w ON w.id=snap.workspace_id AND w.attempt_id=a.id AND w.base_revision=a.base_revision
         JOIN projects project ON project.id=p.project_id AND project.repository_identity=w.repository_identity
         JOIN check_runs c ON c.id=(SELECT latest.id FROM check_runs latest
           WHERE latest.attempt_id=a.id AND latest.check_id=p.check_id AND latest.candidate_hash=o.candidate_hash
           ORDER BY latest.rowid DESC LIMIT 1)
         WHERE c.selected_check_revision=p.selected_revision AND c.status='finished'
           AND c.exit_code=0 AND c.freshness_state='current' AND c.inputs_hash IS NOT NULL
           AND (o.published_at IS NULL OR rtrim(replace(c.created_at,'+00:00',''),'Z')
                > rtrim(replace(o.published_at,'+00:00',''),'Z'))
           AND (?3=0 OR a.accepted_snapshot_id=o.snapshot_id)
           AND (?2 IS NULL OR ?3=0 OR EXISTS(
             SELECT 1 FROM workflow_result_acceptances ac,json_each(ac.check_receipts_json,'$.check_runs') run
             WHERE ac.result_binding_id=o.binding_id AND ac.decision='accepted'
               AND ac.candidate_hash=o.candidate_hash AND run.value=c.id))
           AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=a.id
             AND state IN ('reserved','capturing','recovery_required'))
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
         LIMIT 2"
    );
    let mut statement = db.prepare(&sql)?;
    let mut rows = statement.query(params![attempt, single_binding, accepted])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let result_id: String = row.get(0)?;
    let Some(source) = crate::ledger::lesson_source(db, attempt, &result_id)? else {
        return Ok(None);
    };
    let evidence = LessonEvidence {
        binding: LessonBinding {
            binding_id: row.get(1)?,
            freeze_id: row.get(2)?,
            target: LessonTarget {
                source,
                snapshot_id: row.get(3)?,
                candidate_hash: row.get(4)?,
            },
            run_id: row.get(5)?,
        },
        workspace_id: row.get(6)?,
        repository_identity: row.get(7)?,
        base_revision: row.get(8)?,
        policy: row.get(9)?,
    };
    if rows.next()?.is_some() {
        return Ok(None);
    }
    Ok(Some(evidence))
}

/// Everything an acceptance binds. The projection offers Accept only when
/// this succeeds, so the button and the handler share one predicate.
pub(super) fn acceptance_basis(
    connection: &Connection,
    decision: &SingleAgentDecision<'_>,
) -> Result<(
    DecidableResult,
    serde_json::Value,
    Vec<String>,
    Option<String>,
)> {
    let result = decidable_single_agent_result(connection, decision, &["awaiting_human"])?;
    let quiescence = single_agent_quiescence(connection, decision.attempt_id)?;
    let receipts = selected_check_receipts(
        connection,
        decision.attempt_id,
        decision.candidate_hash,
        result.selected_check_revision,
    )?;
    let (_, guidance_change_hash) =
        single_agent_guidance_changes(connection, decision.attempt_id, &result.snapshot_id)?;
    Ok((result, quiescence, receipts, guidance_change_hash))
}

/// What a rework request binds, shared with the projection's Request changes.
pub(super) fn rework_basis(
    connection: &Connection,
    decision: &SingleAgentDecision<'_>,
) -> Result<(DecidableResult, serde_json::Value)> {
    require_workspace_execution_supported(connection, decision.task_id)?;
    crate::workspace::branch::verify(connection, decision.attempt_id)?;
    let result = decidable_single_agent_result(
        connection,
        decision,
        &["awaiting_human", "awaiting_checks"],
    )?;
    let quiescence = single_agent_quiescence(connection, decision.attempt_id)?;
    let admission_current: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM workflow_run_profiles rp JOIN profile_admissions pa ON pa.id=rp.admission_id
           WHERE rp.attempt_id=?1 AND rp.slot_key=?2 AND pa.state='activated')",
        params![decision.attempt_id, SINGLE_AGENT_SLOT],
        |row| row.get(0),
    )?;
    if !admission_current {
        return Err(InactiveReworkAdmission.into());
    }
    Ok((result, quiescence))
}

pub(super) fn accept_single_agent_result(
    transaction: &Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    decision: &SingleAgentDecision<'_>,
    reviewed_guidance_change: Option<&str>,
    target: &target_admission::Proof,
    now: &str,
) -> Result<()> {
    let (result, quiescence, receipts, guidance_change) = acceptance_basis(transaction, decision)?;
    match (guidance_change.as_deref(), reviewed_guidance_change) {
        (Some(current), Some(reviewed)) if current == reviewed => {}
        (Some(_), Some(_)) => bail!("The result's guidance changes differ from the ones you reviewed; reload and review them again"),
        (Some(_), None) => bail!("This result changes approved guidance files; review those changes and accept them explicitly, or request changes"),
        (None, Some(_)) => bail!("The guidance changes you reviewed are no longer part of this result; reload it"),
        (None, None) => {}
    }
    let owner = crate::workspace::branch::prepare_acceptance(transaction, decision.attempt_id)?;
    target.recheck(transaction, decision.attempt_id, TargetStep::Accept)?;
    transaction.execute(
        "INSERT INTO workflow_result_acceptances(id,result_binding_id,operation_id,request_hash,decision,
           expected_task_version,candidate_hash,definition_hash,profile_binding_hash,criteria_hash,
           check_receipts_json,feedback,child_attempt_id,created_at)
         VALUES(?1,?2,?3,?4,'accepted',?5,?6,?7,?8,?9,?10,NULL,NULL,?11)",
        params![
            uuid::Uuid::new_v4().to_string(),
            decision.result_binding_id,
            operation_id,
            request_hash,
            decision.expected_version,
            decision.candidate_hash,
            result.definition_hash,
            result.profile_binding_hash,
            result.criteria_hash,
            serde_json::json!({
                "check_runs": receipts,
                "execution_config_hash": result.execution_config_hash,
                "guidance_change_hash": guidance_change,
                "quiescence": quiescence,
            })
            .to_string(),
            now
        ],
    )?;
    transaction.execute(
        "UPDATE workflow_result_bindings SET state='accepted',updated_at=?1 WHERE id=?2 AND state='awaiting_human'",
        params![now, decision.result_binding_id],
    )?;
    transaction.execute(
        "UPDATE attempts SET status='done',human_acceptance_at=?1,accepted_snapshot_id=?2,updated_at=?1 WHERE id=?3",
        params![now, result.snapshot_id, decision.attempt_id],
    )?;
    if transaction.execute(
        "UPDATE tasks SET lifecycle='done',attention='none',version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, decision.task_id, decision.expected_version],
    )? != 1
    {
        bail!("task version is stale")
    }
    transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL", params![now, decision.attempt_id])?;
    crate::workspace::branch::accept(transaction, decision.attempt_id, now, owner)?;
    Ok(())
}

// After limited permission is withdrawn, an approval that cannot release the
// current wait would only replace a valid one.
fn require_wait_after_withdrawal(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    decision: &SingleAgentCheckDecision<'_>,
    identity: &crate::checks::SingleAgentCheckIdentity,
    answers_hold: bool,
) -> Result<()> {
    use super::task_access;
    if !task_access::withdrawn(db, decision.attempt_id)? {
        return Ok(());
    }
    let once = matches!(
        decision.lifetime,
        crate::domain::CheckAuthorizationLifetime::Once
    );
    let allowed = matches!(
        crate::checks::single_agent_check_authorization(
            db,
            bundles,
            decision.attempt_id,
            decision.check_id,
            identity,
        )?,
        crate::checks::SingleAgentCheckAuthorization::Authorized(_)
    );
    if !once
        || allowed
        || !answers_hold
        || !task_access::withdrawn_wait_current(db, decision.attempt_id, decision.check_id)?
    {
        bail!("Task permission was withdrawn. Allow each check once, only while it waits for you.")
    }
    Ok(())
}

/// Records a person's decision on one selected check of the task's current
/// Single agent result. An authorization also releases the check hold it
/// answers, so the coordinator runs the check on its next pass.
pub(super) fn authorize_single_agent_check(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    decision: SingleAgentCheckDecision<'_>,
    now: &str,
) -> Result<OperationResult> {
    require_supported_attempt_execution(transaction, decision.attempt_id)?;
    use crate::domain::{CheckAuthorizationDecision, CheckAuthorizationLifetime};
    if decision.decision == CheckAuthorizationDecision::Authorized {
        require_workspace_execution_supported(transaction, decision.task_id)?;
    }
    let current: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
           WHERE a.id=?1 AND t.id=?2 AND t.archived_at IS NULL AND a.phase='awaiting_checks'
             AND a.status IN ('running','needs_input')
             AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
               ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1))",
        params![decision.attempt_id, decision.task_id],
        |row| row.get(0),
    )?;
    if !current {
        bail!("This run's result is no longer waiting for its selected checks; reload the task")
    }
    let identity = crate::checks::single_agent_check_identity(
        transaction,
        decision.attempt_id,
        decision.check_id,
    )?
    .ok_or_else(|| {
        anyhow!(
            "check {} is not selected for this result",
            decision.check_id
        )
    })?;
    let latest = crate::checks::single_agent_check_run(
        transaction,
        decision.attempt_id,
        decision.check_id,
        &identity,
    )?;
    if identity.command_hash != decision.exact_command_hash
        || crate::checks::single_agent_decision_scope(
            transaction,
            decision.attempt_id,
            decision.check_id,
            &identity,
            latest.as_ref(),
        )? != decision.scope_hash
    {
        bail!("The check, its result or its permission changed since you reviewed it. Reload and review it again.")
    }
    if decision.decision == CheckAuthorizationDecision::Authorized {
        target_admission::current(transaction, decision.attempt_id)?;
        identity.require_local()?;
    }
    if !crate::checks::single_agent_check_clear(transaction, decision.attempt_id, None)?
        || latest
            .as_ref()
            .is_some_and(|run| run.uncertain() || run.pending() || run.passed == Some(true))
    {
        bail!("Check ownership or recovery changed. Refresh before making a decision.")
    }
    if latest
        .as_ref()
        .is_some_and(|run| run.status == "not_started")
    {
        if !matches!(decision.lifetime, CheckAuthorizationLifetime::Once)
            || (decision.decision == CheckAuthorizationDecision::Authorized
                && matches!(
                    crate::checks::single_agent_check_authorization(
                        transaction,
                        bundles,
                        decision.attempt_id,
                        decision.check_id,
                        &identity,
                    )?,
                    crate::checks::SingleAgentCheckAuthorization::Authorized(_)
                ))
        {
            bail!("Review the check that did not start and choose Allow one check again.")
        }
    }
    // A person may preauthorize a different selected check while this one
    // is held. Older refusal events carried only the run ID.
    let answers_hold =
        current_single_agent_hold(transaction, decision.attempt_id)?.is_none_or(|hold| {
            hold.check_id
                .as_deref()
                .is_none_or(|id| id == decision.check_id)
                && hold.check_run_id.as_deref().is_none_or(|id| {
                    latest
                        .as_ref()
                        .is_some_and(|run| run.status == "not_started" && run.id == id)
                })
        });
    if decision.decision == CheckAuthorizationDecision::Authorized {
        require_wait_after_withdrawal(transaction, bundles, &decision, &identity, answers_hold)?;
    }
    let id = uuid::Uuid::new_v4().to_string();
    transaction.execute(
        "INSERT INTO workflow_check_authorizations(id,attempt_id,check_id,selected_revision,exact_command_hash,
           scope_hash,decision,lifetime,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            id,
            decision.attempt_id,
            decision.check_id,
            identity.selected_revision,
            identity.command_hash,
            identity.scope_hash,
            match decision.decision {
                CheckAuthorizationDecision::Authorized => "authorized",
                CheckAuthorizationDecision::Denied => "denied",
            },
            match decision.lifetime {
                CheckAuthorizationLifetime::Once => "once",
                CheckAuthorizationLifetime::Run => "run",
            },
            now
        ],
    )?;
    let released = decision.decision == CheckAuthorizationDecision::Authorized
        && answers_hold
        && transaction.execute(
            "UPDATE attempts SET status='running',updated_at=?1
             WHERE id=?2 AND status='needs_input' AND phase='awaiting_checks'
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?2 AND state='attention_required')",
            params![now, decision.attempt_id],
        )? == 1;
    if released {
        transaction.execute(
            "UPDATE tasks SET attention='none',version=version+1,updated_at=?1 WHERE id=?2",
            params![now, decision.task_id],
        )?;
    }
    let version: i64 = transaction.query_row(
        "SELECT version FROM tasks WHERE id=?1",
        params![decision.task_id],
        |row| row.get(0),
    )?;
    let mut recorded = result(
        decision.operation_id,
        "check_authorization",
        id,
        Some(version),
        match decision.decision {
            CheckAuthorizationDecision::Authorized => "authorized",
            CheckAuthorizationDecision::Denied => "denied",
        },
    );
    recorded.detail = serde_json::json!({
        "attempt_id": decision.attempt_id,
        "check_id": decision.check_id,
        "hold_released": released,
    });
    // Both choices bind the human audit and replay receipt to the reviewed
    // run. Keep the stored command and candidate scope stable for acceptance.
    if let Some(run) = latest {
        if run.status == "not_started" {
            recorded.detail["refused_run_id"] = run.id.into();
        } else if run.passed == Some(false) {
            recorded.detail["failed_run_id"] = run.id.into();
        }
    }
    Ok(recorded)
}
