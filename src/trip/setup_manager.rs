use super::setup::setup_lookup_error;
use super::{
    mark_setup_workspace_recovery, operation_result, overlay_hash, persist_trip_receipt,
    prepare_setup_workspace_files, publish_setup_workspace, record_trip_progress,
    require_setup_workspace_authority, require_setup_workspace_reservation,
    restore_setup_workspace_state, retire_setup_manager_authority, setup_attempt_quiescent,
    source_hash, validate_role_override, CommandReceipt, SetupManagerSignalDelivery,
    SetupManagerStopPreparation, DELEGATED_ROLES, WORKFLOW_ID,
};
use crate::config::InstancePaths;
use crate::domain::{OperationResult, RoleOverride, TripHumanAction};
use crate::store::{json_hash, Store};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use std::path::Path;

pub(crate) fn prepare_setup_manager_stop(
    store: &Store,
    operation_id: &str,
    setup_id: &str,
    expected_project_version: i64,
) -> Result<SetupManagerStopPreparation> {
    let action = TripHumanAction::StopSetupManager {
        setup_operation_id: setup_id.to_owned(),
        expected_project_version,
    };
    let request_hash = json_hash(&action)?;
    if let Some(result) =
        store.operation_receipt(operation_id, "human_control", "trip_command", &request_hash)?
    {
        return Ok(SetupManagerStopPreparation {
            completed: Some(serde_json::from_value(result)?),
            control_id: String::new(),
            session_id: None,
            retry_signal_delivery: false,
            operation_id: operation_id.to_owned(),
            request_hash,
            setup_id: setup_id.to_owned(),
            result_project_version: expected_project_version,
            session_process_identity: None,
        });
    }
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (project_id, project_version, attempt_id, manager_hash): (String, i64, String, String) = tx
        .query_row(
            "SELECT so.project_id,p.version,so.discovery_attempt_id,selection.profile_hash
             FROM trip_setup_operations so
             JOIN projects p ON p.id=so.project_id
             JOIN trip_project_state state ON state.project_id=so.project_id
               AND state.setup_operation_id=so.id
             JOIN trip_setup_profile_selections selection
               ON selection.setup_operation_id=so.id AND selection.role='manager'
             WHERE so.id=?1 AND so.state='discovery'",
            params![setup_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|error| setup_lookup_error(&action, error.into()))?;
    if project_version != expected_project_version {
        bail!("project version is stale; keep the entered manager profile and refresh setup state before stopping")
    }
    let existing: Option<(String, Option<String>, String)> = tx
        .query_row(
            "SELECT id,requested_operation_id,payload_json FROM controls
             WHERE attempt_id=?1 AND kind='setup_manager_change' AND state='held'
             ORDER BY created_at DESC LIMIT 1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (control_id, retry_signal_delivery, failed_delivery) = if let Some((
        id,
        requested_operation_id,
        payload,
    )) = existing
    {
        if requested_operation_id.as_deref() == Some(operation_id) {
            (id, false, None)
        } else {
            let payload: serde_json::Value = serde_json::from_str(&payload)
                .context("parse durable setup manager change hold")?;
            let delivery = payload.get("signal_delivery").cloned();
            if delivery
                .as_ref()
                .and_then(|value| value.get("state"))
                .and_then(serde_json::Value::as_str)
                != Some("failed")
            {
                bail!("setup manager replacement is already held; wait for verified quiescence or complete the existing change")
            }
            (id, true, delivery)
        }
    } else {
        let id = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
             VALUES(?1,?2,'setup_manager_change','held',?3,?4,?5,?5,?6)",
            params![
                id,
                attempt_id,
                expected_project_version,
                serde_json::json!({
                    "setup_operation_id":setup_id,
                    "project_id":project_id,
                    "manager_profile_hash":manager_hash,
                    "reason":"manager replacement requested; discovery dispatch is held before any interrupt signal"
                })
                .to_string(),
                now,
                operation_id
            ],
        )?;
        retire_setup_manager_authority(&tx, setup_id, &attempt_id, &now)?;
        let version_changed = tx.execute(
            "UPDATE projects SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
            params![now, project_id, expected_project_version],
        )?;
        if version_changed != 1 {
            bail!("project version is stale; keep the entered manager profile and refresh setup state before stopping")
        }
        tx.execute(
            "UPDATE trip_project_state
             SET reason='Discovery manager replacement is held; old manager authority is revoked before signal and verified quiescence',updated_at=?1
             WHERE project_id=?2 AND setup_operation_id=?3",
            params![now, project_id, setup_id],
        )?;
        (id, false, None)
    };
    // A reserved session may already own a process group while launch handoff is
    // still completing, so it must be interrupted too. A hold never treats that
    // signal as exit evidence; reconciliation must prove the whole group exited.
    let session: Option<(String, String)> = tx
        .query_row(
            "SELECT s.id,s.process_identity_json FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id=?1 AND rg.role='manager'
               AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
             ORDER BY s.created_at DESC,s.rowid DESC LIMIT 1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (session_id, session_process_identity) = match session {
        Some((session_id, process_identity)) => (
            Some(session_id),
            Some(
                serde_json::from_str::<serde_json::Value>(&process_identity)
                    .context("parse setup manager process identity")?,
            ),
        ),
        None => (None, None),
    };
    if retry_signal_delivery {
        let delivery = failed_delivery.expect("failed delivery is required for an explicit retry");
        if delivery
            .get("session_id")
            .and_then(serde_json::Value::as_str)
            != session_id.as_deref()
            || delivery.get("process_identity") != session_process_identity.as_ref()
        {
            bail!("the recorded failed manager signal no longer binds the current exact process; use quiescence reconciliation before changing the manager")
        }
        let changed = tx.execute(
            "UPDATE controls SET requested_operation_id=?1,expected_version=?2,
                    payload_json=json_set(payload_json,'$.next_action',?3),updated_at=?4
             WHERE id=?5 AND kind='setup_manager_change' AND state='held'",
            params![
                operation_id,
                expected_project_version,
                "Rechecking the exact recorded manager identity before one explicit signal-delivery retry.",
                now,
                control_id
            ],
        )?;
        if changed != 1 {
            bail!("setup manager hold changed before the explicit signal retry")
        }
    }
    record_trip_progress(
        &tx,
        &CommandReceipt::new(operation_id, &request_hash),
        "control",
        &control_id,
    )?;
    tx.commit()?;
    Ok(SetupManagerStopPreparation {
        completed: None,
        control_id,
        session_id,
        retry_signal_delivery,
        operation_id: operation_id.to_owned(),
        request_hash,
        setup_id: setup_id.to_owned(),
        result_project_version: if retry_signal_delivery {
            expected_project_version
        } else {
            expected_project_version + 1
        },
        session_process_identity,
    })
}

pub(crate) fn finish_setup_manager_stop(
    store: &Store,
    preparation: &SetupManagerStopPreparation,
    signal_delivery: SetupManagerSignalDelivery,
) -> Result<OperationResult> {
    let (state, delivery_state, interrupt_requested, delivery_error, next_action) = match signal_delivery {
        SetupManagerSignalDelivery::Requested => (
            "manager_interrupt_requested",
            "requested",
            true,
            None,
            "Wait for a positively verified quiescent manager process before changing the exact manager profile.",
        ),
        SetupManagerSignalDelivery::AlreadyRequested => (
            "manager_interrupt_requested",
            "already_requested",
            true,
            None,
            "A prior successful manager interrupt is recorded; wait for positively verified quiescence before changing the exact manager profile.",
        ),
        SetupManagerSignalDelivery::AlreadyQuiescent => (
            "manager_quiescent",
            "already_quiescent",
            false,
            None,
            "Use the existing quiescence reconciliation before changing the exact manager profile.",
        ),
        SetupManagerSignalDelivery::NotRunning => (
            "manager_stop_held",
            "not_running",
            false,
            None,
            "No current manager process was eligible for a signal. Use the existing quiescence reconciliation before changing the exact manager profile.",
        ),
        SetupManagerSignalDelivery::Failed(error) => (
            "manager_signal_delivery_failed",
            "failed",
            false,
            Some(error),
            "Retry Stop manager with a fresh operation only while the exact recorded manager identity remains current; otherwise use quiescence reconciliation before changing the manager. No automatic signal retry or replacement is scheduled.",
        ),
    };
    let delivery = serde_json::json!({
        "state":delivery_state,
        "session_id":preparation.session_id,
        "process_identity":preparation.session_process_identity,
        "error":delivery_error,
        "retry_requires_exact_identity":delivery_state == "failed"
    });
    let result = operation_result(
        &preparation.operation_id,
        "trip_setup",
        &preparation.setup_id,
        Some(preparation.result_project_version),
        state,
        serde_json::json!({
            "control_id":preparation.control_id,
            "signal_outcome":delivery_state,
            "session_id":preparation.session_id,
            "interrupt_requested":interrupt_requested,
            "completion_inferred":false,
            "next_action":next_action
        }),
    );
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let control_changed = tx.execute(
        "UPDATE controls SET payload_json=json_set(payload_json,'$.signal_delivery',json(?1),'$.next_action',?2),updated_at=?3
         WHERE id=?4 AND kind='setup_manager_change' AND state='held' AND requested_operation_id=?5",
        params![
            serde_json::to_string(&delivery)?,
            next_action,
            now,
            preparation.control_id,
            preparation.operation_id
        ],
    )?;
    if control_changed != 1 {
        bail!("setup manager hold changed before its signal delivery receipt could be persisted")
    }
    if delivery_state == "failed" {
        // interrupt_once marks the session before a kernel signal so its
        // durable authority is revoked before delivery. A failed delivery is
        // not an interrupt receipt, however. Keep the session in a durable
        // recovery state so a later, explicitly authorized retry must bind
        // the same exact process identity rather than treating this as a
        // completed stop request.
        if let Some(session_id) = preparation.session_id.as_deref() {
            tx.execute(
                "UPDATE sessions SET status='recovery_required',updated_at=?1
                 WHERE id=?2 AND status IN ('launch_reserved','running','interrupt_requested')",
                params![now, session_id],
            )?;
        }
    }
    tx.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,new_version,detail_json,created_at) VALUES(?1,?2,'human','trip.command.applied',?3,?4,?5,?6,?7)",params![uuid::Uuid::new_v4().to_string(),preparation.operation_id,result.entity_kind,result.entity_id,result.version,serde_json::to_string(&result)?,now])?;
    tx.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at) VALUES(?1,'human_control','trip_command',?2,?3,?4)",params![preparation.operation_id,preparation.request_hash,serde_json::to_string(&result)?,now])?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn change_setup_manager(
    store: &Store,
    paths: &InstancePaths,
    receipt: &CommandReceipt<'_>,
    source_setup_id: &str,
    expected_project_version: i64,
    host_manager: &RoleOverride,
) -> Result<OperationResult> {
    let operation_id = receipt.operation_id;
    validate_role_override(host_manager)?;
    let new_setup_id = uuid::Uuid::new_v4().to_string();
    let new_attempt_id = uuid::Uuid::new_v4().to_string();
    let workspace_id = uuid::Uuid::new_v4().to_string();
    let workspace_path = paths.artifacts.join("worktrees").join(&new_attempt_id);
    let now = Utc::now().to_rfc3339();
    let (
        project_id,
        fixture_project_id,
        validation_task_id,
        fixture_root,
        fixture_identity,
        fixture_head,
        inventory_json,
        source_manager_json,
        source_attempt_id,
        settings_revision,
    ) = {
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: (
            String,
            i64,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
        ) = tx.query_row(
            "SELECT so.project_id,p.version,so.fixture_project_id,so.validation_task_id,
                    fixture.repository_path,fixture.repository_identity,fixture.base_revision,
                    so.target_inventory_json,selection.profile_json,so.discovery_attempt_id,
                    selection.profile_hash
             FROM trip_setup_operations so
             JOIN projects p ON p.id=so.project_id
             JOIN trip_project_state state ON state.project_id=so.project_id
               AND state.setup_operation_id=so.id
             JOIN projects fixture ON fixture.id=so.fixture_project_id
             JOIN trip_setup_profile_selections selection
               ON selection.setup_operation_id=so.id AND selection.role='manager'
             WHERE so.id=?1 AND so.state='discovery'",
            params![source_setup_id],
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
                    row.get(10)?,
                ))
            },
        )?;
        let (
            project_id,
            project_version,
            fixture_project_id,
            validation_task_id,
            fixture_root,
            fixture_identity,
            fixture_head,
            inventory_json,
            source_manager_json,
            source_attempt_id,
            source_manager_hash,
        ) = row;
        if project_version != expected_project_version {
            bail!("project version is stale; preserve the edited manager profile and refresh before changing")
        }
        if !setup_attempt_quiescent(&tx, &source_attempt_id)? {
            bail!("setup manager change requires positively verified whole-process quiescence; stop the live manager and wait for its exit")
        }
        let held: Option<String> = tx
            .query_row(
                "SELECT id FROM controls WHERE attempt_id=?1 AND kind='setup_manager_change'
                 AND state='held' ORDER BY created_at DESC LIMIT 1",
                params![source_attempt_id],
                |row| row.get(0),
            )
            .optional()?;
        if source_manager_hash == json_hash(host_manager)? && held.is_none() {
            bail!("Stop the discovery manager before restarting with the same agent settings")
        }
        if held.is_none() {
            let control_id = uuid::Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                 VALUES(?1,?2,'setup_manager_change','held',?3,?4,?5,?5,?6)",
                params![
                    control_id,
                    source_attempt_id,
                    expected_project_version,
                    serde_json::json!({
                        "setup_operation_id":source_setup_id,
                        "reason":"manager changed after quiescent discovery; old authority retired before replacement"
                    })
                    .to_string(),
                    now,
                    operation_id
                ],
            )?;
        }
        retire_setup_manager_authority(&tx, source_setup_id, &source_attempt_id, &now)?;
        let version_changed = tx.execute(
            "UPDATE projects SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
            params![now, project_id, expected_project_version],
        )?;
        if version_changed != 1 {
            bail!("project version is stale; preserve the edited manager profile and refresh before changing")
        }
        let settings_revision: i64 = tx.query_row(
            "SELECT COALESCE(MAX(revision),0)+1 FROM role_settings
             WHERE task_id=?1 AND role='manager'",
            params![validation_task_id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at)
             VALUES(?1,?2,'manager',?3,?4,?5)",
            params![
                uuid::Uuid::new_v4().to_string(),
                validation_task_id,
                settings_revision,
                serde_json::to_string(host_manager)?,
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,scope_hash,configuration_hash,workflow_version,workflow_hash,setup_operation_id,upstream_source_hash,overlay_hash,legacy_migration_required)
             VALUES(?1,?2,?3,'planning',?4,1,'held',?5,?5,?6,?7,?8,?9,?10,?11,?12,0)",
            params![
                new_attempt_id,
                validation_task_id,
                uuid::Uuid::new_v4().to_string(),
                fixture_head,
                now,
                json_hash(&serde_json::from_str::<serde_json::Value>(&inventory_json)?)?,
                json_hash(host_manager)?,
                WORKFLOW_ID,
                crate::workflow_resources::workflow_hash(),
                new_setup_id,
                source_hash(),
                overlay_hash(),
            ],
        )?;
        tx.execute(
            "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?5,'{}','reserved',?6,?6)",
            params![
                workspace_id,
                new_attempt_id,
                fixture_identity,
                workspace_path.to_string_lossy(),
                fixture_head,
                now
            ],
        )?;
        tx.execute(
            "UPDATE trip_setup_operations SET state='superseded',updated_at=?1
             WHERE id=?2 AND state='discovery'",
            params![now, source_setup_id],
        )?;
        tx.execute(
            "INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,validation_task_id,discovery_attempt_id,state,target_inventory_json,proposal_json,supersedes_setup_operation_id,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,'discovery',?6,'{}',?7,?8,?8)",
            params![
                new_setup_id,
                project_id,
                fixture_project_id,
                validation_task_id,
                new_attempt_id,
                inventory_json,
                source_setup_id,
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO trip_setup_profile_selections(setup_operation_id,role,selection_state,profile_json,profile_hash,selected_at)
             VALUES(?1,'manager','selected',?2,?3,?4)",
            params![
                new_setup_id,
                serde_json::to_string(host_manager)?,
                json_hash(host_manager)?,
                now
            ],
        )?;
        for role in DELEGATED_ROLES {
            tx.execute(
                "INSERT INTO trip_setup_profile_selections(setup_operation_id,role,selection_state)
                 VALUES(?1,?2,'unselected')",
                params![new_setup_id, role.to_string()],
            )?;
        }
        tx.execute(
            "INSERT INTO trip_setup_permits(id,setup_operation_id,attempt_id,fixture_project_id,fixture_repository_identity,role,profile_hash,settings_revision,purpose,approved_action,state,created_at)
             VALUES(?1,?2,?3,?4,?5,'manager',?6,?7,'setup_discovery','bounded_inventory_and_contained_read','issued',?8)",
            params![
                uuid::Uuid::new_v4().to_string(),
                new_setup_id,
                new_attempt_id,
                fixture_project_id,
                fixture_identity,
                json_hash(host_manager)?,
                settings_revision,
                now
            ],
        )?;
        tx.execute(
            "UPDATE controls SET state='superseded',updated_at=?1
             WHERE attempt_id=?2 AND kind='setup_manager_change' AND state='held'",
            params![now, source_attempt_id],
        )?;
        tx.execute(
            "UPDATE trip_project_state
             SET readiness='setup_in_progress',setup_operation_id=?1,
                 reason='Replacement discovery manager is ready for an explicit fresh launch',updated_at=?2
             WHERE project_id=?3 AND setup_operation_id=?4",
            params![new_setup_id, now, project_id, source_setup_id],
        )?;
        record_trip_progress(&tx, receipt, "trip_setup", &new_setup_id)?;
        tx.commit()?;
        receipt.progressed.set(true);
        (
            project_id,
            fixture_project_id,
            validation_task_id,
            fixture_root,
            fixture_identity,
            fixture_head,
            inventory_json,
            source_manager_json,
            source_attempt_id,
            settings_revision,
        )
    };
    let policy = match prepare_setup_workspace_files(
        store,
        &new_attempt_id,
        Path::new(&fixture_root),
        &fixture_identity,
        &fixture_head,
        &workspace_path,
    ) {
        Ok(policy) => policy,
        Err(error) => {
            let detail =
                format!("replacement discovery workspace materialization failed: {error:#}");
            mark_setup_workspace_recovery(store, &new_setup_id, &new_attempt_id, &detail)?;
            bail!("{detail}; retry begin_setup only with the newly selected manager after the setup state refreshes")
        }
    };
    let result = operation_result(
        operation_id,
        "trip_setup",
        &new_setup_id,
        Some(expected_project_version + 1),
        "manager_replacement_ready",
        serde_json::json!({
            "source_setup_operation_id":source_setup_id,
            "project_id":project_id,
            "fixture_project_id":fixture_project_id,
            "validation_task_id":validation_task_id,
            "prior_discovery_attempt_id":source_attempt_id,
            "discovery_attempt_id":new_attempt_id,
            "manager_settings_revision":settings_revision,
            "old_manager_profile":serde_json::from_str::<serde_json::Value>(&source_manager_json)?,
            "requested_manager_profile":host_manager,
            "target_inventory":serde_json::from_str::<serde_json::Value>(&inventory_json)?,
            "fresh_launch_required":true,
            "resume_allowed":false
        }),
    );
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_setup_workspace_reservation(
        &tx,
        &new_attempt_id,
        &workspace_path,
        &fixture_identity,
        &fixture_head,
    )?;
    require_setup_workspace_authority(&tx, &new_setup_id, &new_attempt_id, "discovery")?;
    publish_setup_workspace(&tx, &new_attempt_id, &policy)?;
    restore_setup_workspace_state(&tx, &new_setup_id, "discovery")?;
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}
