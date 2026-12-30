use super::{
    attempt_workspace_binding, contains_prohibited_key, explicit_task_activation,
    lookup_trip_receipt, operation_result, parse_parallel_lane_ownership, pending_plan_revision,
    persist_trip_receipt, plan_revision_notice, read_only_profile_fence, replace_attempt_profile,
    require_attempt_ready_state, retire_unmatchable_transition_proposals, sha256,
    verify_policy_files, verify_ready_workspace_policy, CapabilityRuntime, CommandReceipt,
    FinalRepairLedger, PreparedProfiles, TaskProfileAuthority, GUIDANCE_REAUTHORIZATION_FENCES,
    WORKFLOW_ID,
};
use crate::delivery::target::gate;
use crate::domain::{OperationResult, RoleContext, RoleKind, RoleResultReport};
use crate::store::{json_hash, Store};
use crate::workflow::{progression, target_admission};
use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::BTreeSet;

pub(super) fn extend_review_budget(
    store: &Store,
    receipt: &CommandReceipt<'_>,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
    kind: &str,
    additional: i64,
) -> Result<OperationResult> {
    let operation_id = receipt.operation_id;
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    let total = progression::extend_review_budget(
        &tx,
        task_id,
        attempt_id,
        expected_version,
        kind,
        additional,
    )?;
    tx.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, task_id, expected_version],
    )?;
    let result = operation_result(
        operation_id,
        "task",
        task_id,
        Some(expected_version + 1),
        "review_budget_extended",
        serde_json::json!({"review_kind":kind,"total_allowance":total}),
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn authorize_implementation(
    store: &Store,
    runtime: &CapabilityRuntime,
    receipt: &CommandReceipt<'_>,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
    plan_hash: &str,
) -> Result<OperationResult> {
    let mut connection = store.admission_connection()?;
    let read = connection.transaction()?;
    if let Some(result) = lookup_trip_receipt(&read, receipt)? {
        return Ok(result);
    }
    let inspected = crate::workspace::admission::Inspected::read(&read, attempt_id)?;
    verify_policy_files(&read, attempt_id)?;
    require_attempt_ready_state(&read, attempt_id, None)?;
    let prepared = PreparedProfiles::for_implementation(
        &read,
        task_id,
        attempt_id,
        expected_version,
        plan_hash,
        runtime,
    )?;
    read.commit()?;

    let target = target_admission::Proof::read(store, attempt_id, gate::Step::InitialWork)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // A concurrent replay may have advanced the task while we checked the workspace.
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    inspected.recheck(&tx)?;
    require_attempt_ready_state(&tx, attempt_id, None)?;
    target.recheck(&tx, attempt_id, gate::Step::InitialWork)?;
    let result = authorize_implementation_in(
        &tx,
        runtime,
        prepared,
        receipt.operation_id,
        task_id,
        attempt_id,
        expected_version,
        plan_hash,
        &Utc::now().to_rfc3339(),
    )?;
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}

// A project default may have been checked explicitly after this attempt was
// reserved. Preserve that receipt only if it proves the exact current launch.
fn bind_checked_default(
    tx: &rusqlite::Transaction<'_>,
    attempt: &str,
    profile: &mut TaskProfileAuthority,
    now: &str,
) -> Result<()> {
    if profile.source != "project_default" {
        return Ok(());
    }
    let role = profile.role.to_string();
    let (previous, old_key): (Option<String>, String) = tx.query_row(
        "SELECT activation_id,capability_key FROM trip_attempt_profiles
         WHERE attempt_id=?1 AND role=?2 AND source='project_default'",
        params![attempt, role],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let renewed = old_key != profile.capability_key && profile.role == RoleKind::PlanReviewer;
    if previous.is_none() && !renewed {
        return Ok(());
    }
    let recorded = explicit_task_activation(tx, profile.clone(), Some(profile))?;
    ensure!(
        profile.same_evidence(&recorded),
        "The task profile evidence changed."
    );
    profile.activation_id = recorded.activation_id;
    if !renewed {
        return Ok(());
    }

    // A service update can change the reviewer's hook path. A new paid proof
    // and an explicit activation after approval may refresh the same settings.
    // The review, original session and spent delivery remain immutable.
    let approved: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN trip_attempt_profiles p ON p.attempt_id=a.id AND p.role='plan_reviewer'
         JOIN trip_structured_plans sp ON sp.id=a.structured_plan_id AND sp.attempt_id=a.id
         JOIN review_requests r ON r.id=sp.review_request_id AND r.attempt_id=a.id
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=r.role_generation_id
         JOIN trip_task_profile_activations x ON x.id=?2 AND x.task_id=t.id AND x.role=p.role
         WHERE a.id=?1 AND a.status='running' AND t.lifecycle='in_progress' AND t.archived_at IS NULL
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND a.phase='awaiting_implementation_authorization' AND a.plan_hash=sp.plan_hash
           AND sp.approved_at IS NOT NULL AND sp.implementation_authorized_at IS NULL
           AND r.review_kind='plan' AND r.verdict='approved' AND r.delivery_state='finished'
           AND r.candidate_hash=sp.plan_hash AND r.ambiguity_state='none' AND r.budget_spent_at IS NOT NULL
           AND r.settings_revision=p.settings_revision AND s.capability_key=p.capability_key
           AND p.capability_id IS NOT NULL AND x.capability_id IS NOT NULL
           AND x.activated_at>sp.approved_at AND x.settings_revision=p.settings_revision
           AND x.profile_hash=p.profile_hash AND x.project_config_revision_id=p.project_config_revision_id
           AND x.project_configuration_hash=p.project_configuration_hash
           AND x.adapter_name=p.adapter_name AND x.adapter_hash=p.adapter_hash)",
        params![attempt,profile.activation_id], |row| row.get(0)
    )?;
    ensure!(
        approved && read_only_profile_fence(tx, attempt, &role, Some("plan"))?.is_none(),
        "The Plan Reviewer changed. Verify its access for this approved plan before continuing."
    );
    require_attempt_ready_state(tx, attempt, None)?;
    replace_attempt_profile(tx, attempt, profile, now)?;
    require_attempt_ready_state(tx, attempt, None)?;
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','task.profile.approved_review_reverified','attempt',?3,?4,?5)",
        params![uuid::Uuid::new_v4().to_string(),uuid::Uuid::new_v4().to_string(),attempt,
            serde_json::json!({"role":role,"previous_activation_id":previous,"activation_id":profile.activation_id,
            "previous_capability_key":old_key,"capability_key":profile.capability_key}).to_string(),now],
    )?;
    Ok(())
}

pub(super) fn approved_implementation(
    db: &Connection,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
    plan_hash: &str,
) -> Result<(String, String)> {
    db.query_row(
        "SELECT sp.id,w.path FROM trip_structured_plans sp JOIN attempts a ON a.id=sp.attempt_id
         JOIN tasks t ON t.id=a.task_id
         JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
         WHERE sp.attempt_id=?1 AND a.task_id=?2 AND t.version=?3 AND sp.plan_hash=?4
           AND sp.approved_at IS NOT NULL AND sp.implementation_authorized_at IS NULL
           AND a.phase='awaiting_implementation_authorization' AND a.plan_hash=sp.plan_hash",
        params![attempt_id, task_id, expected_version, plan_hash],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()?
    .context("implementation authorization is stale or exact plan approval is missing")
}

pub(crate) fn authorize_implementation_in(
    tx: &rusqlite::Transaction<'_>,
    runtime: &CapabilityRuntime,
    prepared: PreparedProfiles,
    operation_id: &str,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
    plan_hash: &str,
    now: &str,
) -> Result<OperationResult> {
    let (plan_id, _) =
        approved_implementation(tx, task_id, attempt_id, expected_version, plan_hash)?;
    crate::workflow::require_workspace_execution_supported(tx, task_id)?;
    for mut profile in prepared.validate(tx, task_id, runtime)? {
        bind_checked_default(tx, attempt_id, &mut profile, now)?;
        let matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM trip_attempt_profiles WHERE attempt_id=?1 AND role=?2
               AND settings_revision=?3 AND profile_hash=?4 AND project_config_revision_id=?5
               AND adapter_hash=?6 AND capability_key=?7 AND capability_id IS ?8
               AND capability_proof_hash IS ?9 AND first_use_id IS ?10 AND activation_id IS ?11)",
            params![
                attempt_id,
                profile.role.to_string(),
                profile.settings_revision,
                profile.profile_hash,
                profile.project_config_revision_id,
                profile.adapter_hash,
                profile.capability_key,
                profile.capability_id,
                profile.capability_proof_hash,
                profile.first_use_id,
                profile.activation_id
            ],
            |row| row.get(0),
        )?;
        if !matches {
            bail!("The {} profile changed before implementation", profile.role)
        }
    }
    tx.execute(
        "UPDATE trip_structured_plans SET implementation_authorized_at=?1 WHERE id=?2 AND implementation_authorized_at IS NULL",
        params![now, plan_id],
    )?;
    tx.execute(
        "UPDATE attempts SET phase='implementation',updated_at=?1 WHERE id=?2 AND structured_plan_id=?3",
        params![now, attempt_id, plan_id],
    )?;
    tx.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, task_id, expected_version],
    )?;
    let result = operation_result(
        operation_id,
        "task",
        task_id,
        Some(expected_version + 1),
        "implementation_authorized",
        serde_json::json!({
            "attempt_id":attempt_id,"plan_hash":plan_hash,"structured_plan_id":plan_id
        }),
    );
    Ok(result)
}

pub(super) fn authorize_additional_explorer(
    store: &Store,
    receipt: &CommandReceipt<'_>,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
    stage: &str,
    justification: &str,
) -> Result<OperationResult> {
    let operation_id = receipt.operation_id;
    if stage != "rescue" {
        bail!("only a second rescue Explorer can receive additional authorization")
    }
    let justification = justification.trim();
    if justification.is_empty() || justification.len() > 4_000 {
        bail!("additional Explorer authorization requires a bounded manager justification")
    }
    if contains_prohibited_key(&serde_json::json!({"justification":justification})) {
        bail!("Explorer authorization justification contains prohibited sensitive material")
    }
    let target = target_admission::Proof::read(store, attempt_id, gate::Step::FreshWork)?;
    let now = Utc::now().to_rfc3339();
    let mut connection = store.admission_connection()?;
    let tx = connection.transaction()?;
    let workspace_binding = attempt_workspace_binding(&tx, attempt_id)?;
    verify_ready_workspace_policy(&tx, attempt_id)?;
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    require_attempt_ready_state(&tx, attempt_id, None)?;
    if attempt_workspace_binding(&tx, attempt_id)? != workspace_binding {
        bail!("attempt workspace binding changed during authorization")
    }
    let eligible: bool = tx.query_row(
        "SELECT t.id=?2 AND t.version=?3 AND a.phase IN ('implementation','code_review','checks')
           AND (SELECT COUNT(*) FROM trip_explorer_decisions d WHERE d.attempt_id=a.id AND d.stage='rescue' AND d.activated=1)=1
         FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1",
        params![attempt_id,task_id,expected_version], |row| row.get(0),
    )?;
    if !eligible {
        bail!("additional Explorer authorization requires exactly one prior rescue and current task authority")
    }
    target.recheck(&tx, attempt_id, gate::Step::FreshWork)?;
    tx.execute(
        "INSERT INTO trip_explorer_extensions(id,attempt_id,stage,justification,authorized_at) VALUES(?1,?2,'rescue',?3,?4)",
        params![uuid::Uuid::new_v4().to_string(),attempt_id,justification,now],
    )?;
    tx.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, task_id, expected_version],
    )?;
    let result = operation_result(
        operation_id,
        "task",
        task_id,
        Some(expected_version + 1),
        "additional_explorer_authorized",
        serde_json::json!({"attempt_id":attempt_id,"stage":"rescue","allowance":1}),
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}

/// Bindings are derived from the ledger and only compared with the caller's
/// reviewed values. Historical ordinary requests, results, verdicts and budget
/// are never relabeled or refunded: the receipt is a separate one-shot lane.
pub(super) fn authorize_final_repair_recheck(
    store: &Store,
    receipt: &CommandReceipt<'_>,
    task_id: &str,
    attempt_id: &str,
    expected_version: i64,
    reviewed: &FinalRepairLedger<'_>,
) -> Result<OperationResult> {
    let operation_id = receipt.operation_id;
    let request_hash = receipt.request_hash;
    let now = Utc::now().to_rfc3339();
    let mut connection = store.admission_connection()?;
    let tx = connection.transaction()?;
    let workspace_binding = attempt_workspace_binding(&tx, attempt_id)?;
    let recorded_domain: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE attempt_id=?1 AND operation_id=?2)",
        params![attempt_id, operation_id],
        |row| row.get(0),
    )?;
    if !recorded_domain {
        verify_ready_workspace_policy(&tx, attempt_id)?;
    }
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    let recorded: Option<(String, String, i64, String)> = tx
        .query_row(
            "SELECT operation_id,request_hash,authorized_task_version,detail_json
             FROM trip_repair_cycles WHERE attempt_id=?1 AND operation_id=?2",
            params![attempt_id, operation_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    if let Some((operation, hash, version, detail)) = recorded {
        if operation != operation_id || hash != request_hash {
            bail!("a final-repair recheck was already authorized for this attempt")
        }
        let result = operation_result(
            operation_id,
            "attempt",
            attempt_id,
            Some(version + 1),
            "final_repair_recheck_authorized",
            serde_json::from_str(&detail)?,
        );
        persist_trip_receipt(&tx, receipt, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE attempt_id=?1)",
        [attempt_id],
        |row| row.get::<_, bool>(0),
    )? {
        bail!("a final-repair recheck was already authorized for this attempt")
    }
    require_attempt_ready_state(&tx, attempt_id, None)?;
    if attempt_workspace_binding(&tx, attempt_id)? != workspace_binding {
        bail!("attempt workspace binding changed during authorization")
    }
    let current: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT a.plan_hash,a.configuration_hash
             FROM tasks t JOIN attempts a ON a.task_id=t.id
             WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND t.archived_at IS NULL
               AND t.lifecycle IN ('in_progress','validation') AND t.attention='needs_input'
               AND a.status='running' AND a.phase='needs_input' AND a.final_repair_round=1
               AND a.candidate_hash IS NULL AND a.plan_hash IS NOT NULL
               AND a.plan_approved_at IS NOT NULL
               AND a.id=(SELECT latest.id FROM attempts latest WHERE latest.task_id=t.id
                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
            params![task_id, attempt_id, expected_version],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((plan_hash, configuration_hash)) = current else {
        bail!("final-repair recheck recovery requires the task's current attempt at the given version, in its final repair round and held in needs_input")
    };
    target_admission::same_base(&tx, attempt_id)?;
    ensure!(
        progression::repair_available(&tx, attempt_id)?,
        "Allow a repair and two review deliveries on the current task."
    );
    retire_unmatchable_transition_proposals(
        &tx,
        attempt_id,
        "final_repair_recheck_recovery",
        &now,
    )?;
    for (reason, sql) in GUIDANCE_REAUTHORIZATION_FENCES {
        let blocked: bool = tx.query_row(sql, params![attempt_id], |row| row.get(0))?;
        if blocked {
            bail!("final-repair recheck recovery cannot proceed while {reason}")
        }
    }
    type Derived = (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
    );
    let derived: Option<Derived> = tx
        .query_row(
            "SELECT approved.id,final_changes.id,final_changes.candidate_hash,rejected.id,
                    result.id,reviewer.id,session.id,rejected.candidate_hash,
                    rejected.settings_revision,profile.profile_hash
             FROM review_requests final_changes
             JOIN review_requests approved ON approved.id=(
               SELECT code.id FROM review_requests code
               WHERE code.attempt_id=final_changes.attempt_id AND code.review_kind='code'
                 AND code.delivery_state='finished' AND code.verdict='approved'
                 AND code.candidate_hash=final_changes.candidate_hash
                 AND code.rowid<final_changes.rowid
               ORDER BY code.rowid DESC LIMIT 1)
             JOIN review_requests rejected ON rejected.id=?2 AND rejected.attempt_id=final_changes.attempt_id
             JOIN role_results result ON result.role_generation_id=rejected.role_generation_id
               AND result.session_id=rejected.session_id AND result.outcome='needs_rework'
               AND result.consumed_at IS NOT NULL
               AND json_extract(result.metadata_json,'$.review_request_id')=rejected.id
               AND json_extract(result.metadata_json,'$.review_kind')='code'
               AND json_extract(result.metadata_json,'$.candidate_hash')=rejected.candidate_hash
             JOIN role_generations reviewer ON reviewer.id=rejected.role_generation_id
               AND reviewer.attempt_id=final_changes.attempt_id AND reviewer.role='code_reviewer'
               AND reviewer.status NOT IN ('launch_reserved','running','stopping')
             JOIN sessions session ON session.id=rejected.session_id
               AND session.role_generation_id=reviewer.id AND session.status='exited'
             JOIN trip_attempt_profiles profile ON profile.attempt_id=final_changes.attempt_id
               AND profile.role='code_reviewer'
               AND profile.settings_revision=rejected.settings_revision
             WHERE final_changes.attempt_id=?1 AND final_changes.review_kind='final'
               AND final_changes.delivery_state='finished'
               AND final_changes.verdict='request_changes'
               AND (SELECT COUNT(*) FROM review_requests other
                 WHERE other.attempt_id=final_changes.attempt_id
                   AND other.review_kind='final' AND other.verdict='request_changes')=1
               AND rejected.review_kind='code' AND rejected.delivery_state='finished'
               AND rejected.verdict='needs_rework' AND rejected.budget_spent_at IS NOT NULL
               AND rejected.rowid>final_changes.rowid
               AND rejected.candidate_hash!=final_changes.candidate_hash
               AND NOT EXISTS(SELECT 1 FROM role_results duplicate
                 WHERE json_extract(duplicate.metadata_json,'$.review_request_id')=rejected.id
                   AND duplicate.id!=result.id)
               AND NOT EXISTS(SELECT 1 FROM role_generations newer
                 WHERE newer.attempt_id=reviewer.attempt_id AND newer.role=reviewer.role
                   AND newer.lane_id=reviewer.lane_id AND newer.generation>reviewer.generation)",
            params![attempt_id, gate::latest_relevant(&tx, attempt_id, None)?],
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
    let Some((
        approved,
        final_request,
        prior_candidate,
        rejected,
        result,
        reviewer,
        session,
        repaired_candidate,
        settings_revision,
        profile_hash,
    )) = derived
    else {
        bail!("the ledger lacks an exact final-repair history: ordinary code approval, one final request_changes on that candidate, and a latest ordinary needs_rework of a repaired candidate with one consumed result from a quiescent, latest code reviewer under the pinned profile")
    };
    let (allowance, spent): (i64, i64) = tx.query_row(
        "SELECT initial_allowance+extension_allowance,spent FROM review_budgets
         WHERE attempt_id=?1 AND review_kind='code'",
        params![attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let detail = serde_json::json!({
        "attempt_id":attempt_id,"task_version":expected_version,"plan_hash":plan_hash,
        "configuration_hash":configuration_hash,
        "prior_code_approval":{"review_request_id":approved,"candidate_hash":prior_candidate},
        "final_request_changes":{"review_request_id":final_request,
            "candidate_hash":prior_candidate},
        "ordinary_needs_rework":{"review_request_id":rejected,"role_result_id":result,
            "candidate_hash":repaired_candidate},
        "retained_code_reviewer":{"role_generation_id":reviewer,"session_id":session,
            "settings_revision":settings_revision,"profile_hash":profile_hash},
        "ordinary_code_budget":{"allowance":allowance,"spent":spent},
        "final_repair_recheck":{"allowance":1,"spent":0},
    });
    // The removed ordinary exception admitted exactly one call past the
    // five-call maximum, which the rejected review spent. Any other shape is
    // not that historical error and receives no receipt.
    if allowance != 6 || spent != 6 {
        bail!("final-repair recheck recovery requires the historical ordinary code budget of exactly 6 allowed and 6 spent: {detail}")
    }
    if approved != reviewed.approved_code_request_id
        || prior_candidate != reviewed.prior_candidate_hash
        || final_request != reviewed.final_request_id
        || rejected != reviewed.rejected_code_request_id
        || reviewer != reviewed.reviewer_generation_id
    {
        bail!("the reviewed final-repair bindings differ from the ledger: {detail}")
    }
    // The final result is recorded only when exactly one authenticated
    // matching result exists, as migration 032 derived it for older receipts.
    let final_result: Option<String> = tx.query_row(
        "SELECT CASE WHEN COUNT(*)=1 THEN MIN(result.id) END
         FROM review_requests final
         JOIN role_results result ON result.role_generation_id=final.role_generation_id
           AND result.session_id=final.session_id
         JOIN role_generations verifier ON verifier.id=result.role_generation_id
           AND verifier.attempt_id=final.attempt_id AND verifier.role='final_verifier'
         WHERE final.id=?1 AND final.review_kind='final'
           AND result.outcome='request_changes' AND result.consumed_at IS NOT NULL
           AND json_extract(result.metadata_json,'$.review_request_id')=final.id
           AND json_extract(result.metadata_json,'$.review_kind')='final'
           AND json_extract(result.metadata_json,'$.candidate_hash')=final.candidate_hash",
        params![final_request],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO final_repair_rechecks(attempt_id,task_id,operation_id,request_hash,
           authorized_task_version,plan_hash,configuration_hash,approved_code_request_id,
           prior_candidate_hash,final_request_id,rejected_code_request_id,rejected_code_result_id,
           reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,
           reviewer_profile_hash,detail_json,state,created_at,updated_at,
           provenance_kind,final_result_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,'authorized',?18,?18,
           'historical_sixth_review_recovery',?19)",
        params![
            attempt_id,
            task_id,
            operation_id,
            request_hash,
            expected_version,
            plan_hash,
            configuration_hash,
            approved,
            prior_candidate,
            final_request,
            rejected,
            result,
            reviewer,
            session,
            settings_revision,
            profile_hash,
            detail.to_string(),
            now,
            final_result
        ],
    )?;
    if tx.execute(
        "UPDATE attempts SET phase='implementation',updated_at=?1
         WHERE id=?2 AND phase='needs_input' AND final_repair_round=1 AND candidate_hash IS NULL",
        params![now, attempt_id],
    )? != 1
    {
        bail!("the attempt changed while the final-repair recheck was being authorized")
    }
    if tx.execute(
        "UPDATE tasks SET attention='none',version=version+1,updated_at=?1
         WHERE id=?2 AND version=?3 AND attention='needs_input'",
        params![now, task_id, expected_version],
    )? != 1
    {
        bail!("task version is stale")
    }
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','attempt.final_repair_recheck.authorized','attempt',?3,?4,?5)",
        params![uuid::Uuid::new_v4().to_string(), operation_id, attempt_id, detail.to_string(), now],
    )?;
    let result = operation_result(
        operation_id,
        "attempt",
        attempt_id,
        Some(expected_version + 1),
        "final_repair_recheck_authorized",
        detail,
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn record_structured_plan(
    connection: &Connection,
    context: &RoleContext,
    report: &RoleResultReport,
) -> Result<Option<String>> {
    if context.role != RoleKind::Manager || report.outcome != "plan_ready" {
        return Ok(None);
    }
    let plan_text = report
        .metadata
        .get("plan")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("plan_ready requires metadata.plan"))?;
    let structured = report
        .metadata
        .get("structured_plan")
        .filter(|value| value.is_object())
        .ok_or_else(|| anyhow!("plan_ready requires metadata.structured_plan"))?;
    if serde_json::to_vec(structured)?.len() > 256 * 1024 {
        bail!("structured plan exceeds the bounded size")
    }
    if contains_prohibited_key(structured) {
        bail!("structured plan cannot contain credentials, secrets, tokens, or hidden reasoning")
    }
    let required_objects = [
        "outcomes_scope",
        "ownership",
        "test_policy",
        "documentation",
        "explorer_disposition",
        "conformance",
    ];
    for field in required_objects {
        if !structured
            .get(field)
            .is_some_and(serde_json::Value::is_object)
        {
            bail!("structured plan requires object field {field}")
        }
    }
    for field in [
        "acceptance_criteria",
        "verification_matrix",
        "restrictions",
        "unresolved_decisions",
    ] {
        if !structured
            .get(field)
            .is_some_and(serde_json::Value::is_array)
        {
            bail!("structured plan requires array field {field}")
        }
    }
    if !matches!(
        structured
            .get("classification")
            .and_then(|value| value.as_str()),
        Some("bounded" | "broad" | "program_sized")
    ) {
        bail!("structured plan classification must be bounded, broad, or program_sized")
    }
    if !structured["unresolved_decisions"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        bail!("plan_ready cannot advance while unresolved decisions remain")
    }
    if parse_parallel_lane_ownership(&structured["ownership"])?.is_some()
        && gate::inherited::linked(connection, &context.attempt_id)?
    {
        bail!(gate::inherited::SINGLE_WRITER)
    }
    let (criteria_json, config_revision, config_json, selected_revision): (String, String, String, i64) = connection.query_row(
        "SELECT t.acceptance_criteria_json,s.active_config_revision_id,r.config_json,a.selected_checks_revision
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN trip_project_state s ON s.project_id=t.project_id
         JOIN trip_config_revisions r ON r.id=s.active_config_revision_id
         WHERE a.id=?1 AND a.task_id=?2 AND s.readiness='ready' AND r.state='activated'",
        params![context.attempt_id, context.task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    let criteria: serde_json::Value = serde_json::from_str(&criteria_json)?;
    if structured.get("acceptance_criteria") != Some(&criteria) {
        bail!("structured plan acceptance_criteria must exactly match the task acceptance rows")
    }
    let config: serde_json::Value = serde_json::from_str(&config_json)?;
    let selected_coverage = structured
        .pointer("/test_policy/coverage")
        .and_then(|value| value.as_str());
    let configured_coverage = config
        .pointer("/testing/coverage")
        .and_then(|value| value.as_str());
    if selected_coverage.is_none() || selected_coverage != configured_coverage {
        bail!("structured plan test policy must match the activated project coverage policy")
    }
    if structured
        .get("config_revision_id")
        .and_then(|value| value.as_str())
        != Some(config_revision.as_str())
    {
        bail!("structured plan config_revision_id is not the activated project revision")
    }
    let explorer_id = structured
        .pointer("/explorer_disposition/decision_id")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("structured plan must bind the planning Explorer decision"))?;
    let explorer:(bool,Option<String>)=connection.query_row(
        "SELECT activated,outcome_json FROM trip_explorer_decisions WHERE id=?1 AND attempt_id=?2 AND stage='planning'",
        params![explorer_id, context.attempt_id], |row| Ok((row.get(0)?,row.get(1)?))
    ).optional()?.ok_or_else(||anyhow!("structured plan Explorer disposition does not match this attempt"))?;
    if structured
        .pointer("/explorer_disposition/activated")
        .and_then(|value| value.as_bool())
        != Some(explorer.0)
        || (explorer.0
            && explorer.1.is_none()
            && !progression::waived(connection, &context.attempt_id, "exploration", explorer_id)?)
    {
        bail!("structured plan Explorer disposition must match the activation decision and include an outcome or an explicit waiver")
    }
    let matrix_ids = structured["verification_matrix"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            entry
                .get("check_id")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("verification_matrix entries require check_id"))
        })
        .collect::<Result<BTreeSet<_>>>()?;
    let selected_ids = if selected_revision == 0 {
        BTreeSet::new()
    } else {
        let mut statement = connection.prepare(
            "SELECT check_id FROM trip_selected_checks WHERE attempt_id=?1 AND revision=?2 AND required=1"
        )?;
        let rows = statement
            .query_map(params![context.attempt_id, selected_revision], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        rows
    };
    if matrix_ids != selected_ids {
        bail!("structured plan verification_matrix must exactly match the current selected-check revision")
    }
    let plan_hash = sha256(plan_text.as_bytes());
    if let Some(request) = pending_plan_revision(connection, &context.attempt_id)? {
        if report.metadata["supersedes_plan_hash"] != request["plan_hash"]
            || request["plan_hash"] == plan_hash
        {
            bail!("Report a changed plan with metadata.supersedes_plan_hash matching the plan change request")
        }
        if selected_ids.is_empty() {
            bail!("Select an enabled project check before reporting the revised plan")
        }
        // A resumed Manager can answer from the authenticated checkpoint before
        // the queued notice reaches an idle terminal. Don't send it a second time.
        connection.execute(
            "UPDATE guidance_messages SET state='cancelled',reason='plan_revision_received'
             WHERE attempt_id=?1 AND body=?2 AND state='queued'
               AND reason IN ('engine_plan_rejection_notice','engine_plan_rejection_notice_blocked_hold')",
            params![context.attempt_id, plan_revision_notice(&request).to_string()],
        )?;
    }
    let id = uuid::Uuid::new_v4().to_string();
    connection.execute(
        "INSERT INTO trip_structured_plans(id,attempt_id,plan_hash,plan_json,workflow_id,profile_revision_id,criteria_hash,verification_hash,ownership_hash,conformance_hash,explorer_decision_id,created_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![id,context.attempt_id,plan_hash,structured.to_string(),WORKFLOW_ID,config_revision,json_hash(&criteria)?,json_hash(&structured["verification_matrix"])?,json_hash(&structured["ownership"])?,json_hash(&structured["conformance"])?,explorer_id,Utc::now().to_rfc3339()],
    )?;
    connection.execute(
        "UPDATE attempts SET structured_plan_id=?1 WHERE id=?2",
        params![id, context.attempt_id],
    )?;
    Ok(Some(plan_hash))
}
