use super::results::decidable_single_agent_result;
use super::{
    activated_writer_identity, progression, require_schedule_knowledge_preview,
    require_supported_attempt_execution, require_workspace_execution_supported, rework_basis,
    single_agent_quiescence, target_admission, task_access, task_family, LineageChild,
    LineageScope, SingleAgentDecision, TerminalReplan, MAX_REWORK_FEEDBACK_BYTES,
    TERMINAL_REPLAN_FENCES,
};
use crate::delivery::target::gate;
use crate::store::{json_hash, Store};
use anyhow::{bail, ensure, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(crate) fn publication_rework(
    store: &Store,
    tx: &Transaction<'_>,
    target: &crate::snapshot::comparison::Request,
    operation: &str,
    request: &str,
    feedback: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let task = &target.task_id;
    let parent = &target.attempt_id;
    let (version,base,config):(i64,String,i64)=tx.query_row(
        "SELECT t.version,a.base_revision,a.configuration_revision FROM tasks t JOIN attempts a ON a.task_id=t.id
         WHERE t.id=?1 AND a.id=?2 AND a.accepted_snapshot_id=?3 AND a.candidate_hash=?4
         AND a.status='done' AND t.lifecycle='done' AND t.archived_at IS NULL
         AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id AND rowid>a.rowid)
         AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
         AND NOT EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=t.id AND authorization_id IS NOT NULL)",
        params![task,parent,target.snapshot_id,target.candidate_hash],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    for (reason, sql) in crate::operations::REWORK_PARENT_FENCES {
        ensure!(
            !tx.query_row(sql, [parent], |r| r.get::<_, bool>(0))?,
            "{reason}"
        );
    }
    require_supported_attempt_execution(tx, parent)?;
    require_workspace_execution_supported(tx, task)?;
    crate::delivery::round::require(tx, parent)?;
    ensure!(
        crate::store::provider_failure_hold_in_attempt(tx, parent)?.is_none(),
        "Resolve the provider hold first."
    );
    let child=if task_family(tx,task)?==crate::domain::WorkflowFamily::SingleAgent {
        let binding:String=tx.query_row("SELECT id FROM workflow_result_bindings WHERE attempt_id=?1 AND snapshot_id=?2 AND state='accepted'",
            params![parent,target.snapshot_id],|r|r.get(0))?;
        stage_single_agent_rework(store,tx,operation,request,&SingleAgentDecision{
            task_id:task,attempt_id:parent,expected_version:version,result_binding_id:&binding,
            candidate_hash:&target.candidate_hash},feedback,true,&now)?
    }else{
        let scope=current_lineage_scope(tx,task,&base,config)?;
        stage_rework_lineage(tx,&store.compatibility_bundles,&LineageChild{
            task_id:task,parent_attempt_id:parent,operation_id:operation,phase:"planning",base_revision:&base,
            scope:&scope,carried_plan_hash:None,carry_plan_approval:false,accepted_snapshot_id:None,
            source_snapshot_id:&target.snapshot_id,feedback,continuation_kind:"trip_rework",
            result_binding:&target.snapshot_id,review_binding:None,
        },&now)?.map(|(child,_)|child)
    }.context("Review continuation knowledge before requesting changes.")?;
    ensure!(
        tx.execute(
            "UPDATE rework_intents SET state='paused' WHERE new_attempt_id=?1 AND state='reserved'",
            [&child]
        )? == 1,
        "The rework reservation changed."
    );
    tx.execute("UPDATE attempts SET status='held' WHERE id=?1", [child])?;
    tx.execute("UPDATE tasks SET attention='paused' WHERE id=?1", [task])?;
    Ok(())
}

pub(super) fn stage_single_agent_rework(
    store: &Store,
    transaction: &Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    decision: &SingleAgentDecision<'_>,
    feedback: &str,
    published: bool,
    now: &str,
) -> Result<Option<String>> {
    require_supported_attempt_execution(transaction, decision.attempt_id)?;
    require_workspace_execution_supported(transaction, decision.task_id)?;
    {
        let scheduled: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=?1 AND authorization_id IS NOT NULL)",
            [decision.task_id], |row| row.get(0),
        )?;
        if scheduled {
            bail!("Request changes cannot create a child under this schedule's execution grant. Create a separate draft and authorize a new grant for that work.")
        }
    }
    let scheduled_scope =
        store.require_schedule_preparation_in(transaction, decision.attempt_id)?;
    let feedback = if published { feedback } else { feedback.trim() };
    if feedback.trim().is_empty() || feedback.len() > MAX_REWORK_FEEDBACK_BYTES {
        bail!("Describe the changes you want (at most {MAX_REWORK_FEEDBACK_BYTES} bytes)")
    }
    let (result, quiescence) = if published {
        (
            decidable_single_agent_result(transaction, decision, &["accepted"])?,
            single_agent_quiescence(transaction, decision.attempt_id)?,
        )
    } else {
        rework_basis(transaction, decision)?
    };
    crate::delivery::round::require(transaction, decision.attempt_id)?;
    target_admission::same_base(transaction, decision.attempt_id)?;
    let (base_revision, configuration_revision, configuration_hash): (String, i64, Option<String>) =
        transaction.query_row(
            "SELECT a.base_revision,a.configuration_revision,a.configuration_hash FROM attempts a
             JOIN workspaces w ON w.attempt_id=a.id AND w.base_revision=a.base_revision
             JOIN snapshots s ON s.id=?2 AND s.attempt_id=a.id AND s.complete=1
             LEFT JOIN task_workspace_plans plan ON plan.task_id=a.task_id
             WHERE a.id=?1 AND (plan.reserved_base=a.base_revision
                OR (plan.task_id IS NULL AND s.snapshot_base=a.base_revision))",
            params![decision.attempt_id, result.snapshot_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).context("The Single agent result no longer matches its reserved workspace.")?;
    if !store.compatibility_bundles.is_synthetic() {
        let admission: Option<String> = transaction
            .query_row(
                "SELECT rp.admission_id FROM workflow_run_profiles rp
             JOIN agent_profile_revisions r ON r.id=rp.profile_revision_id
             WHERE rp.attempt_id=?1 AND rp.slot_key='single_agent' AND r.provider='codex'",
                [decision.attempt_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(admission) = admission {
            activated_writer_identity(transaction, &store.compatibility_bundles, &admission)?
                .context(
                    "The saved writer check is no longer available. Check this agent again.",
                )?;
        }
    }
    let scope: (String, String, String) = transaction.query_row(
        "SELECT title,description,acceptance_criteria_json FROM tasks WHERE id=?1",
        params![decision.task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let scope_hash = json_hash(&serde_json::json!({
        "title": scope.0,
        "description": scope.1,
        "acceptance_criteria": serde_json::from_str::<serde_json::Value>(&scope.2)?,
        "base_revision": base_revision,
    }))?;
    let child = uuid::Uuid::new_v4().to_string();
    let knowledge = match (|| -> Result<crate::knowledge::TaskKnowledgeConfirmation> {
        let knowledge = crate::knowledge::continuation_knowledge_in(
            transaction,
            decision.task_id,
            decision.attempt_id,
            "single_agent_rework",
            decision.result_binding_id,
            None,
        )?;
        if let Some(scope) = &scheduled_scope {
            let preview = crate::knowledge::knowledge_preview_in(transaction, &knowledge.request)?;
            require_schedule_knowledge_preview(scope, &preview)?;
        }
        Ok(knowledge)
    })() {
        Ok(knowledge) => knowledge,
        Err(error) => {
            let authorization = crate::knowledge::NextRunAuthorization::SingleAgentRework {
                feedback: feedback.into(),
            };
            crate::knowledge::record_knowledge_hold_in(
                transaction,
                decision.task_id,
                decision.attempt_id,
                "single_agent_rework",
                decision.result_binding_id,
                None,
                &error.to_string(),
                authorization,
            )?;
            return Ok(None);
        }
    };
    transaction.execute(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,
           parent_attempt_id,scope_hash,configuration_hash,workflow_version,workflow_hash,legacy_migration_required)
         SELECT ?1,a.task_id,?2,'agent_execution',?3,?4,'materialization_pending',?5,?5,a.id,?6,?7,
                a.workflow_version,a.workflow_hash,0
         FROM attempts a WHERE a.id=?8",
        params![
            child,
            uuid::Uuid::new_v4().to_string(),
            base_revision,
            configuration_revision,
            now,
            scope_hash,
            configuration_hash,
            decision.attempt_id
        ],
    )?;
    task_access::end_for_child_in(transaction, decision.attempt_id)?;
    crate::knowledge::freeze_task_knowledge_in(transaction, &knowledge, &child)?;
    transaction.execute(
        "INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,
           evaluator_revision,execution_config_revision_id,execution_config_hash,selection_hash,scope_hash,
           parent_attempt_id,source_snapshot_id,created_at)
         SELECT ?1,family,definition_id,definition_hash,definition_state,evaluator_revision,
                execution_config_revision_id,execution_config_hash,selection_hash,?2,attempt_id,?3,?4
         FROM workflow_run_bindings WHERE attempt_id=?5",
        params![child, scope_hash, result.snapshot_id, now, decision.attempt_id],
    )?;
    transaction.execute(
        "INSERT INTO workflow_run_profiles(attempt_id,slot_key,profile_revision_id,admission_id,policy_hash,
           session_contract,profile_hash,created_at)
         SELECT ?1,slot_key,profile_revision_id,admission_id,policy_hash,session_contract,profile_hash,?2
         FROM workflow_run_profiles WHERE attempt_id=?3",
        params![child, now, decision.attempt_id],
    )?;
    transaction.execute(
        "INSERT INTO workflow_check_selections(attempt_id,revision,check_id,selected_by,created_at)
         SELECT ?1,1,check_id,selected_by,?2 FROM workflow_check_selections WHERE attempt_id=?3 AND revision=?4",
        params![child, now, decision.attempt_id, result.selected_check_revision],
    )?;
    if !published {
        transaction.execute(
        "INSERT INTO workflow_result_acceptances(id,result_binding_id,operation_id,request_hash,decision,
           expected_task_version,candidate_hash,definition_hash,profile_binding_hash,criteria_hash,
           check_receipts_json,feedback,child_attempt_id,created_at)
         VALUES(?1,?2,?3,?4,'changes_requested',?5,?6,?7,?8,?9,?10,?11,?12,?13)",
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
            serde_json::json!({"quiescence": quiescence}).to_string(),
            feedback,
            child,
            now
        ],
    )?;
        transaction.execute(
        "UPDATE workflow_result_bindings SET state='changes_requested',updated_at=?1 WHERE id=?2 AND state=?3",
        params![now, decision.result_binding_id, result.result_state],
    )?;
    }
    transaction.execute(
        "UPDATE attempts SET status='rework_staging',updated_at=?1 WHERE id=?2",
        params![now, decision.attempt_id],
    )?;
    transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL", params![now, decision.attempt_id])?;
    let intent = uuid::Uuid::new_v4().to_string();
    transaction.execute(
        "INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,feedback,
           carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,0,?7,?8,'reserved',?9,?9)",
        params![
            intent,
            operation_id,
            decision.attempt_id,
            child,
            result.snapshot_id,
            feedback,
            scope_hash,
            configuration_hash,
            now
        ],
    )?;
    if transaction.execute(
        "UPDATE tasks SET lifecycle='in_progress',attention='none',version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, decision.task_id, decision.expected_version],
    )? != 1
    {
        bail!("task version is stale")
    }
    store.require_schedule_preparation_in(transaction, &child)?;
    Ok(Some(child))
}

pub(super) fn current_lineage_scope(
    transaction: &Transaction<'_>,
    task_id: &str,
    base: &str,
    parent_configuration_revision: i64,
) -> Result<LineageScope> {
    let task_scope: (String, String, String) = transaction.query_row(
        "SELECT title,description,acceptance_criteria_json FROM tasks WHERE id=?1",
        params![task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let scope_hash = json_hash(
        &serde_json::json!({"title":task_scope.0,"description":task_scope.1,"acceptance_criteria":serde_json::from_str::<serde_json::Value>(&task_scope.2)?,"base_revision":base}),
    )?;
    let configurations = {
        let mut statement=transaction.prepare("SELECT role,revision,config_json FROM role_settings r WHERE task_id=?1 AND revision=(SELECT MAX(revision) FROM role_settings WHERE task_id=r.task_id AND role=r.role) ORDER BY role")?;
        let rows = statement
            .query_map(params![task_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    Ok(LineageScope {
        scope_hash,
        configuration_hash: json_hash(&configurations)?,
        configuration_revision: configurations
            .iter()
            .map(|(_, revision, _)| *revision)
            .max()
            .unwrap_or(parent_configuration_revision),
    })
}

/// Stages a rework child and its reserved intent in the caller's transaction:
/// the child copies the parent's attempt profiles and inherits unspent review
/// allowances, and the parent's roles are revoked and asked to stop. The
/// workspace is materialized later by `prepare_rework`. Returns the child and
/// intent ids.
pub(super) fn stage_rework_lineage(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    child: &LineageChild<'_>,
    now: &str,
) -> Result<Option<(String, String)>> {
    require_workspace_execution_supported(transaction, child.task_id)?;
    target_admission::same_base(transaction, child.parent_attempt_id)?;
    if child.continuation_kind != "terminal_replan" {
        crate::trip::require_attempt_writer(transaction, bundles, child.parent_attempt_id)?;
    }
    let knowledge = match crate::knowledge::continuation_knowledge_in(
        transaction,
        child.task_id,
        child.parent_attempt_id,
        child.continuation_kind,
        child.result_binding,
        child.review_binding,
    ) {
        Ok(knowledge) => knowledge,
        Err(error) => {
            if child.continuation_kind != "terminal_replan" {
                crate::knowledge::record_knowledge_hold_in(
                    transaction,
                    child.task_id,
                    child.parent_attempt_id,
                    child.continuation_kind,
                    child.result_binding,
                    child.review_binding,
                    &error.to_string(),
                    crate::knowledge::NextRunAuthorization::TripRework {
                        feedback: child.feedback.into(),
                        carry_plan_approval: child.carry_plan_approval,
                    },
                )?;
                return Ok(None);
            }
            return Err(error);
        }
    };
    let digest =
        crate::knowledge::knowledge_preview_in(transaction, &knowledge.request)?.effective_digest;
    let knowledge_changed = digest
        != crate::knowledge::attempt_knowledge_digest_in(transaction, child.parent_attempt_id)?;
    let carry = child.carry_plan_approval && !knowledge_changed;
    let phase = if child.carry_plan_approval && !carry {
        "planning"
    } else {
        child.phase
    };
    let new_attempt = uuid::Uuid::new_v4().to_string();
    transaction.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,parent_attempt_id,plan_hash,plan_approved_at,accepted_snapshot_id,scope_hash,configuration_hash,workflow_version,workflow_hash,upstream_source_hash,overlay_hash,legacy_migration_required)
        VALUES(?1,?2,?3,?4,?5,?6,'materialization_pending',?7,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,0)",
        params![new_attempt, child.task_id, uuid::Uuid::new_v4().to_string(), phase, child.base_revision, child.scope.configuration_revision, now, child.parent_attempt_id,
            if carry { child.carried_plan_hash } else { None }, carry.then_some(now), if knowledge_changed { None } else { child.accepted_snapshot_id }, child.scope.scope_hash, child.scope.configuration_hash, crate::workflow_resources::WORKFLOW_VERSION, crate::workflow_resources::workflow_hash(), crate::trip::source_hash(), crate::trip::overlay_hash()])?;
    task_access::end_for_child_in(transaction, child.parent_attempt_id)?;
    crate::knowledge::freeze_task_knowledge_in(transaction, &knowledge, &new_attempt)?;
    transaction.execute("INSERT INTO trip_attempt_profiles(attempt_id,role,settings_revision,activation_id,source,profile_json,profile_hash,project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,capability_id,capability_key,capability_proof_hash,first_use_id,bound_at)
        SELECT ?1,role,settings_revision,activation_id,source,profile_json,profile_hash,project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,capability_id,capability_key,capability_proof_hash,first_use_id,?2 FROM trip_attempt_profiles WHERE attempt_id=?3",
        params![new_attempt, now, child.parent_attempt_id])?;
    progression::seed(transaction, &new_attempt)?;
    transaction.execute("UPDATE tasks SET lifecycle='in_progress',attention='none',version=version+1,description=description,updated_at=?1 WHERE id=?2", params![now, child.task_id])?;
    transaction.execute(
        "UPDATE attempts SET status='rework_staging',updated_at=?1 WHERE id=?2",
        params![now, child.parent_attempt_id],
    )?;
    transaction.execute("UPDATE role_credentials SET revoked_at=?1 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2) AND revoked_at IS NULL", params![now, child.parent_attempt_id])?;
    transaction.execute("UPDATE role_generations SET status='stopping',updated_at=?1 WHERE attempt_id=?2 AND status IN ('launch_reserved','running')", params![now, child.parent_attempt_id])?;
    let intent = uuid::Uuid::new_v4().to_string();
    transaction.execute("INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,feedback,carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'reserved',?10,?10)",
        params![intent, child.operation_id, child.parent_attempt_id, new_attempt, child.source_snapshot_id, child.feedback, carry, child.scope.scope_hash, child.scope.configuration_hash, now])?;
    transaction.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
        VALUES(?1,?2,'human','rework.lineage.created','attempt',?3,?4,?5)", params![uuid::Uuid::new_v4().to_string(), child.operation_id, new_attempt,
            serde_json::json!({"parent_attempt_id":child.parent_attempt_id,"feedback":child.feedback,"carry_plan_approval":carry}).to_string(), now])?;
    Ok(Some((new_attempt, intent)))
}

/// Bind the recovery to the frozen, independently reviewed candidate, never
/// to an accepted result. Re-evaluate the selection under the caller's transaction.
pub(crate) fn missing_checks_source(
    connection: &Connection,
    attempt: &str,
    candidate: &str,
) -> Result<Option<(String, String, String)>> {
    Ok(connection.query_row(
        "SELECT r.id,rr.id,s.id FROM attempts a
         JOIN tasks t ON t.id=a.task_id
         JOIN review_requests r ON r.attempt_id=a.id AND r.candidate_hash=a.candidate_hash
         JOIN role_results rr ON json_extract(rr.metadata_json,'$.review_request_id')=r.id
         JOIN snapshots s ON s.attempt_id=a.id AND s.kind='candidate' AND s.complete=1 AND s.manifest_hash=a.candidate_hash
         WHERE a.id=?1 AND a.candidate_hash=?2 AND a.phase='checks' AND a.status='needs_input'
           AND t.attention='needs_input' AND t.archived_at IS NULL AND a.accepted_snapshot_id IS NULL
           AND r.review_kind='code' AND r.verdict='approved' AND r.delivery_state='finished'
           AND rr.consumed_at IS NOT NULL AND rr.outcome=r.verdict AND rr.session_id=r.session_id
           AND NOT EXISTS(SELECT 1 FROM trip_selected_checks sc WHERE sc.attempt_id=a.id
             AND sc.revision=a.selected_checks_revision AND sc.required=1)
           AND rr.role_generation_id=r.role_generation_id
           AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
           AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
           AND r.id=?3
           AND (SELECT COUNT(*) FROM role_results other WHERE json_extract(other.metadata_json,'$.review_request_id')=r.id)=1
         ORDER BY r.rowid DESC,s.rowid DESC LIMIT 1",
        params![attempt,candidate,gate::latest_relevant(connection, attempt, None)?],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
    ).optional()?)
}

pub(super) const REPLAN_ALREADY_CONTINUED: &str =
    "this attempt already has a continuation lineage; it cannot be replanned again";

pub(super) fn has_rework_continuation(
    db: &Connection,
    task_id: &str,
    parent: &str,
    exclude_operation: Option<&str>,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM rework_intents i JOIN attempts a ON a.id=i.parent_attempt_id
         WHERE a.task_id=?1 AND i.parent_attempt_id=?2 AND (?3 IS NULL OR i.operation_id<>?3))",
        params![task_id, parent, exclude_operation],
        |row| row.get(0),
    )?)
}

/// Stages the explicitly requested fresh planning attempt after the parent's
/// terminal nonapproving review or an approved candidate held for missing checks. Every binding is derived from
/// the ledger: the parent's latest review, its single consumed result, the
/// complete reviewed candidate snapshot, and a closed dedicated recheck when
/// one exists. The child starts from that candidate as a source only, with no
/// plan, approval, checks, conformance or accepted snapshot, and remaining
/// allowances. Parent requests, results, budgets, receipts and snapshots are
/// not changed. Returns the child and its immutable provenance.
pub(super) fn stage_terminal_replan(
    transaction: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    runtime: Option<&crate::trip::CapabilityRuntime>,
    operation_id: &str,
    request: &TerminalReplan<'_>,
    now: &str,
) -> Result<(Option<String>, serde_json::Value)> {
    let reason = request.reason.trim();
    if reason.is_empty() || reason.len() > 4096 {
        bail!("a replan reason of at most 4096 bytes is required")
    }
    let missing_checks = request.missing_required_checks;
    if missing_checks {
        crate::trip::require_attempt_ready(transaction, request.attempt_id, None)?;
        if !missing_checks_source(transaction, request.attempt_id, request.candidate_hash)?
            .is_some_and(|(review, result, snapshot)| {
                review == request.review_request_id
                    && result == request.role_result_id
                    && snapshot == request.snapshot_id
            })
        {
            bail!("The required checks or the reviewed candidate changed. Refresh the task.");
        }
    }
    let parent: Option<(String, i64)> = transaction
        .query_row(
            "SELECT a.base_revision,a.configuration_revision
             FROM tasks t JOIN attempts a ON a.task_id=t.id
             WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND t.archived_at IS NULL
               AND t.lifecycle IN ('in_progress','validation')
               AND t.attention IN ('none','needs_input')
               AND a.status IN ('running','needs_input','held')
               AND ((a.phase='needs_input' AND a.candidate_hash IS NULL) OR ?4
                 OR (a.phase IN ('implementation','code_review') AND a.candidate_hash IS NULL
                   AND EXISTS(SELECT 1 FROM review_budgets b WHERE b.attempt_id=a.id
                     AND b.review_kind='code' AND b.spent>=b.initial_allowance+b.extension_allowance)))
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
            params![
                request.task_id,
                request.attempt_id,
                request.expected_version,
                missing_checks
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((base, configuration_revision)) = parent else {
        bail!("task version is stale, or the attempt is not the task's current attempt left incomplete by a terminal review")
    };
    if has_rework_continuation(transaction, request.task_id, request.attempt_id, None)? {
        bail!(REPLAN_ALREADY_CONTINUED)
    }
    let terminal: Option<(String, String)> = transaction
        .query_row(
            "SELECT r.review_kind,r.verdict FROM review_requests r
             JOIN role_results rr ON rr.id=?3 AND rr.role_generation_id=r.role_generation_id
               AND rr.session_id=r.session_id AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
               AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
               AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
               AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
             JOIN snapshots s ON s.id=?5 AND s.attempt_id=r.attempt_id AND s.kind='candidate'
               AND s.complete=1 AND s.manifest_hash=r.candidate_hash
             WHERE r.id=?2 AND r.attempt_id=?1 AND r.review_kind IN ('code','final')
               AND r.delivery_state='finished' AND (r.verdict IN ('request_changes','needs_rework') OR (?6 AND r.review_kind='code' AND r.verdict='approved'))
               AND r.candidate_hash=?4
               AND r.id=?7
               AND (SELECT COUNT(*) FROM role_results other
                 WHERE json_extract(other.metadata_json,'$.review_request_id')=r.id)=1",
            params![
                request.attempt_id,
                request.review_request_id,
                request.role_result_id,
                request.candidate_hash,
                request.snapshot_id, missing_checks,
                gate::latest_relevant(transaction, request.attempt_id, None)?
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((review_kind, verdict)) = terminal else {
        bail!("the review, its consumed result and the complete candidate snapshot are not the attempt's latest nonapproving code or final review")
    };
    let recheck: Option<(String, Option<String>, Option<String>, Option<String>)> = transaction
        .query_row(
            "SELECT state,review_request_id,verdict,closed_reason FROM final_repair_rechecks
             WHERE attempt_id=?1",
            params![request.attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let exhausted: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_budgets WHERE attempt_id=?1 AND review_kind=?2
           AND spent>=initial_allowance+extension_allowance)",
        params![request.attempt_id, review_kind],
        |r| r.get(0),
    )?;
    match &recheck {
        None if verdict == "needs_rework" || missing_checks || exhausted => {}
        Some((state,_,_,_)) if state=="approved" && review_kind=="final" => {}
        None => bail!("a request_changes verdict leaves the attempt open for repair; only a terminal review can be replanned"),
        Some((state, Some(recheck_request), _, _))
            if state == "closed" && recheck_request == request.review_request_id => {}
        Some(_) => bail!("the attempt's dedicated final-repair recheck is not the closed review given"),
    }
    for (blocker, sql) in TERMINAL_REPLAN_FENCES {
        let blocked: bool =
            transaction.query_row(sql, params![request.attempt_id], |row| row.get(0))?;
        if blocked {
            bail!("the attempt cannot be replanned while {blocker}")
        }
    }
    if let Some(held) =
        crate::store::provider_failure_hold_in_attempt(transaction, request.attempt_id)?
    {
        return Err(anyhow::Error::from(held).context(
            "replanning waits for the provider failure hold to end because it would replace the held work",
        ));
    }
    let parent_budgets: String = transaction.query_row(
        "SELECT json_group_object(review_kind,json_object('allowance',
           initial_allowance+extension_allowance,'spent',spent))
         FROM review_budgets WHERE attempt_id=?1",
        params![request.attempt_id],
        |row| row.get(0),
    )?;
    let scope = current_lineage_scope(transaction, request.task_id, &base, configuration_revision)?;
    if let Err(error) = crate::knowledge::continuation_knowledge_in(
        transaction,
        request.task_id,
        request.attempt_id,
        "terminal_replan",
        request.role_result_id,
        Some(request.review_request_id),
    ) {
        crate::knowledge::record_knowledge_hold_in(
            transaction,
            request.task_id,
            request.attempt_id,
            "terminal_replan",
            request.role_result_id,
            Some(request.review_request_id),
            &error.to_string(),
            crate::knowledge::NextRunAuthorization::TerminalReplan {
                missing_required_checks: missing_checks,
                review_request_id: request.review_request_id.into(),
                role_result_id: request.role_result_id.into(),
                candidate_hash: request.candidate_hash.into(),
                snapshot_id: request.snapshot_id.into(),
                reason: reason.into(),
            },
        )?;
        return Ok((None, serde_json::json!({"state":"knowledge_hold"})));
    }
    let (child, intent) = stage_rework_lineage(
        transaction,
        bundles,
        &LineageChild {
            task_id: request.task_id,
            parent_attempt_id: request.attempt_id,
            operation_id,
            phase: "planning",
            base_revision: &base,
            scope: &scope,
            carried_plan_hash: None,
            carry_plan_approval: false,
            accepted_snapshot_id: None,
            source_snapshot_id: request.snapshot_id,
            feedback: reason,
            continuation_kind: "terminal_replan",
            result_binding: request.role_result_id,
            review_binding: Some(request.review_request_id),
        },
        now,
    )?
    .context("The validated terminal continuation could not freeze knowledge")?;
    {
        // A check-only correction can advance the project's active revision
        // while this parent stays frozen. Only the new child takes current
        // settings and ordinary capability proofs. Failure rolls back staging.
        let rebind_root: Option<String> = transaction.query_row(
            "SELECT p.repository_path FROM projects p JOIN tasks t ON t.project_id=p.id
             JOIN trip_project_state ps ON ps.project_id=p.id
             WHERE t.id=?1 AND (EXISTS(SELECT 1 FROM trip_attempt_profiles ap
               WHERE ap.attempt_id=?2 AND ap.project_config_revision_id!=ps.active_config_revision_id)
               OR EXISTS(SELECT 1 FROM attempts WHERE id=?3 AND (legacy_migration_required=1
                 OR workflow_version!=?4 OR workflow_hash!=?5)))",
            params![request.task_id,child,request.attempt_id,crate::workflow_resources::WORKFLOW_VERSION,
                crate::workflow_resources::workflow_hash()], |r|r.get(0)
        ).optional()?;
        if let Some(root) = rebind_root {
            let runtime = runtime
                .context("Current runtime verification is required for the new planning attempt")?;
            transaction.execute(
                "DELETE FROM trip_attempt_profiles WHERE attempt_id=?1",
                [&child],
            )?;
            crate::trip::bind_attempt_profiles(
                transaction,
                request.task_id,
                &child,
                std::path::Path::new(&root),
                runtime,
                now,
            )
            .context("Review the team on the task before starting the new planning attempt.")?;
        }
    }
    crate::trip::require_attempt_writer(transaction, bundles, &child)?;
    let child_profiles: String = transaction.query_row(
        "SELECT json_group_array(json_object('role',role,'settings_revision',settings_revision,
           'profile_hash',profile_hash))
         FROM (SELECT role,settings_revision,profile_hash FROM trip_attempt_profiles
               WHERE attempt_id=?1 ORDER BY role)",
        params![child],
        |row| row.get(0),
    )?;
    let parent_recheck = recheck.map(|(state, recheck_request, recheck_verdict, closed_reason)| {
        serde_json::json!({"state":state,"review_request_id":recheck_request,
            "verdict":recheck_verdict,"closed_reason":closed_reason})
    });
    let child_budgets: String = transaction.query_row(
        "SELECT json_group_object(review_kind,json_object('allowance',initial_allowance+extension_allowance,'spent',spent))
         FROM review_budgets WHERE attempt_id=?1", [&child], |row| row.get(0))?;
    let child_budgets: serde_json::Value = serde_json::from_str(&child_budgets)?;
    let parent_budgets: serde_json::Value = serde_json::from_str(&parent_budgets)?;
    let child_profiles: serde_json::Value = serde_json::from_str(&child_profiles)?;
    let detail = serde_json::json!({
        "intent_id":intent,"parent_attempt_id":request.attempt_id,"child_attempt_id":child,
        "source_snapshot_id":request.snapshot_id,"candidate_hash":request.candidate_hash,
        "missing_required_checks":missing_checks,
        "terminal_review":{"review_request_id":request.review_request_id,"review_kind":review_kind,
            "verdict":verdict,"role_result_id":request.role_result_id},
        "parent_final_repair_recheck":parent_recheck,
        "parent_review_budgets":parent_budgets,
        "child_review_budgets":child_budgets,
        "child_profiles":child_profiles,
        "reason":reason,"accepted_authority_inherited":false,"plan_approval_carried":false,
        "parent_lifecycle":{"status":"rework_staging","credentials_revoked":true,
            "live_roles_stopping":true},
        "materialization":"pending_parent_quiescence",
    });
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','rework.terminal_replan.created','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            child,
            detail.to_string(),
            now
        ],
    )?;
    Ok((Some(child), detail))
}
