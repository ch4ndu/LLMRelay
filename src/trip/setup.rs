use super::{
    bounded_inventory, create_empty_fixture, effective_receipt_id, effort,
    inspect_project_repository, lookup_trip_receipt, mark_setup_workspace_recovery,
    operation_result, outcome_unknown, overlay_hash, persist_trip_receipt,
    prepare_setup_workspace_files, project_baseline_problem, project_configuration,
    project_role_settings, proposed_preimages, publish_setup_workspace, read_application_guidance,
    readiness_from_observation, record_trip_progress, require_project_ready,
    require_setup_separation, require_setup_workspace_authority,
    require_setup_workspace_reservation, restore_setup_workspace_state,
    retire_setup_manager_authority, retry_discovery_workspace, runtime_fixture_scope,
    setup_proof_bindings, setup_proposal_preserving_configuration, sha256, source_hash,
    unique_profile_count, validate_agents_preservation, validate_canonical_migration,
    validate_materialized_policy, validate_role_override, validate_setup_proposal,
    verified_policy_paths, CapabilityRuntime, CommandReceipt, ProjectInspection, ProjectReadiness,
    RestoredSetup, SetupActivation, SetupPreparation, SetupProposal, APP_ROLES, DELEGATED_ROLES,
    PACKAGE_VERSION, WORKFLOW_ID,
};
use crate::config::InstancePaths;
use crate::domain::{OperationResult, RoleOverride, TripHumanAction};
use crate::store::{json_hash, Store};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub(super) fn setup_lookup_error(action: &TripHumanAction, error: anyhow::Error) -> anyhow::Error {
    if !matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::QueryReturnedNoRows)
    ) {
        return error;
    }
    use TripHumanAction::*;
    let message = match action {
        InspectProject { .. } | BeginSetup { .. } | AdoptInstallation { .. } => {
            "The project or its setup is unavailable. Refresh Projects and check the project folder."
        }
        CancelSetupPreparation { .. } | ChangeSetupManager { .. } | StopSetupManager { .. } => {
            "The Manager preparation is unavailable. Refresh Project setup and check the current Manager."
        }
        SaveSetupDraft { .. } | ReviseSetupDraft { .. } => {
            "The selected setup is no longer available for editing. Refresh Project setup and open the current draft."
        }
        CheckSetupLocally { .. } | AuthorizeSetupProbes { .. } | FinalizeInstallation { .. } => {
            "The draft or its team checks are unavailable. Refresh Project setup and review the current checks."
        }
        AuthorizeInstallation { .. } | ApplyInstallation { .. } => {
            "The installation or its approval is unavailable. Refresh Project setup and review the installation status."
        }
        RecoverInstallation { .. } => {
            "No matching installation is ready for recovery. Refresh Project setup and check the installation status."
        }
        MigrateAttempt { .. } => {
            "The task attempt or its workspace is unavailable for migration. Refresh the task and check the current attempt."
        }
        CheckRuntimeLocally { .. }
        | PrepareRuntimeAdmission { .. }
        | AuthorizeRuntimeAdmission { .. }
        | PublishRuntimeProof { .. } => {
            "The runtime check or its settings are unavailable. Refresh Project setup and review the current settings."
        }
        _ => return error,
    };
    anyhow!(message)
}

pub(super) fn begin_setup(
    store: &Store,
    paths: &InstancePaths,
    receipt: &CommandReceipt<'_>,
    project_id: &str,
    expected_version: i64,
    host_manager: &RoleOverride,
) -> Result<OperationResult> {
    let operation_id = receipt.operation_id;
    validate_role_override(host_manager)?;
    if let Some(recovered) =
        retry_discovery_workspace(store, receipt, project_id, expected_version, host_manager)?
    {
        return Ok(recovered);
    }
    {
        let connection = store.lock()?;
        let project_current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND version=?2 AND internal_purpose IS NULL)",
            params![project_id, expected_version],
            |row| row.get(0),
        )?;
        if !project_current {
            bail!("project version is stale")
        }
        let active: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM trip_setup_operations
             WHERE project_id=?1 AND state NOT IN ('activated','aborted','superseded'))",
            params![project_id],
            |row| row.get(0),
        )?;
        if active {
            bail!("project already has an active setup operation")
        }
    }
    let setup_id = uuid::Uuid::new_v4().to_string();
    let target_inventory = bounded_inventory(store, project_id)?;
    let target_root = target_inventory
        .get("repository_root")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("target repository root is missing from setup inventory"))?;
    let fixture_root = paths.artifacts.join("trip-setup-fixtures").join(&setup_id);
    let fixture_project_id = uuid::Uuid::new_v4().to_string();
    let task_id = format!("TRIP-SETUP-{}", &setup_id[..8].to_ascii_uppercase());
    let attempt_id = uuid::Uuid::new_v4().to_string();
    let workspace_id = uuid::Uuid::new_v4().to_string();
    let workspace_path = paths.artifacts.join("worktrees").join(&attempt_id);
    let now = Utc::now().to_rfc3339();
    let target = crate::workspace::inspect_for_registration(Path::new(target_root))?;
    if !store.lock()?.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND version=?2
         AND repository_path=?3 AND repository_identity=?4)",
        params![project_id, expected_version, target_root, target.identity],
        |row| row.get::<_, bool>(0),
    )? {
        bail!("The project folder changed. Refresh Project setup.")
    }
    require_setup_separation(&target, &fixture_root, &workspace_path)?;
    let owned = create_empty_fixture(&fixture_root, Path::new(target_root))?;
    let mut committing = false;
    let reservation = (|| {
        let fixture = crate::workspace::inspect_for_registration(&fixture_root)?;
        if fixture.common_directory != owned.location.join(".git") {
            bail!("The setup repository moved. Refresh Project setup.")
        }
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND version=?2 AND internal_purpose IS NULL)",
            params![project_id, expected_version],
            |row| row.get(0),
        )?;
        if !exists {
            bail!("project version is stale")
        }
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM trip_setup_operations WHERE project_id=?1 AND state NOT IN ('activated','aborted','superseded'))",
            params![project_id], |row| row.get(0)
        )?;
        if active {
            bail!("project already has an active setup operation")
        }
        tx.execute(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,queue_paused,created_at,updated_at,version,settings_json,internal_purpose)
             VALUES(?1,?2,?3,?4,?5,1,?6,?6,1,'{}','trip_setup_fixture')",
            params![fixture_project_id, format!("TRIP setup {setup_id}"), fixture.root.to_string_lossy(), fixture.identity, fixture.head, now],
        )?;
        tx.execute(
            "INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,priority,manual_order,lifecycle,attention,version,created_at,updated_at,role_overrides_json)
             VALUES(?1,?2,'TRIP Explorer project setup','Internal validation lifecycle','[]',0,0,'validation','paused',1,?3,?3,'{}')",
            params![task_id, fixture_project_id, now],
        )?;
        tx.execute(
            "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,scope_hash,configuration_hash,workflow_version,workflow_hash,setup_operation_id,upstream_source_hash,overlay_hash,legacy_migration_required)
             VALUES(?1,?2,?3,'planning',?4,1,'held',?5,?5,?6,?7,?8,?9,?10,?11,?12,0)",
            params![attempt_id, task_id, uuid::Uuid::new_v4().to_string(), fixture.head, now,
                json_hash(&target_inventory)?, json_hash(host_manager)?, WORKFLOW_ID,
                crate::workflow_resources::workflow_hash(), setup_id, source_hash(), overlay_hash()],
        )?;
        tx.execute(
            "INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at)
             VALUES(?1,?2,'manager',1,?3,?4)",
            params![
                uuid::Uuid::new_v4().to_string(),
                task_id,
                serde_json::to_string(host_manager)?,
                now
            ],
        )?;
        tx.execute(
            "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?5,'{}','reserved',?6,?6)",
            params![workspace_id, attempt_id, fixture.identity, workspace_path.to_string_lossy(), fixture.head, now],
        )?;
        tx.execute(
            "INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,validation_task_id,discovery_attempt_id,state,target_inventory_json,proposal_json,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,'discovery',?6,'{}',?7,?7)",
            params![setup_id, project_id, fixture_project_id, task_id, attempt_id, serde_json::to_string(&target_inventory)?, now],
        )?;
        tx.execute(
            "INSERT INTO trip_setup_profile_selections(setup_operation_id,role,selection_state,profile_json,profile_hash,selected_at)
             VALUES(?1,'manager','selected',?2,?3,?4)",
            params![setup_id, serde_json::to_string(host_manager)?, json_hash(host_manager)?, now],
        )?;
        for role in DELEGATED_ROLES {
            tx.execute(
                "INSERT INTO trip_setup_profile_selections(setup_operation_id,role,selection_state)
                 VALUES(?1,?2,'unselected')",
                params![setup_id, role.to_string()],
            )?;
        }
        tx.execute(
            "INSERT INTO trip_setup_permits(id,setup_operation_id,attempt_id,fixture_project_id,fixture_repository_identity,role,profile_hash,settings_revision,purpose,approved_action,state,created_at)
             VALUES(?1,?2,?3,?4,?5,'manager',?6,1,'setup_discovery','bounded_inventory_and_contained_read','issued',?7)",
            params![uuid::Uuid::new_v4().to_string(), setup_id, attempt_id, fixture_project_id, fixture.identity, json_hash(host_manager)?, now],
        )?;
        let recorded = tx.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             SELECT ?1,?2,'service','trip.setup.prior_binding','trip_setup',?3,
                    json_object('readiness',readiness,'setup_operation_id',setup_operation_id,
                                'active_config_revision_id',active_config_revision_id,'project_version',?4),?5
             FROM trip_project_state WHERE project_id=?6",
            params![
                uuid::Uuid::new_v4().to_string(),
                operation_id,
                setup_id,
                expected_version,
                now,
                project_id
            ],
        )?;
        if recorded != 1 {
            bail!("Team preparation changed. Refresh the project before starting again.")
        }
        tx.execute(
            "UPDATE trip_project_state SET readiness='setup_in_progress',reason='Team check paused. Continue in Project setup.',setup_operation_id=?1,detected_installation='unknown',updated_at=?2 WHERE project_id=?3",
            params![setup_id, now, project_id],
        )?;
        record_trip_progress(&tx, receipt, "trip_setup", &setup_id)?;
        if owned.inventory(&fixture_root)? != owned.snapshot {
            bail!("The setup folder changed. Refresh Project setup.")
        }
        // A failed commit can leave the durable outcome uncertain.
        committing = true;
        tx.commit()?;
        receipt.progressed.set(true);
        Ok::<_, anyhow::Error>(fixture)
    })();
    let fixture = match reservation {
        Ok(fixture) => fixture,
        Err(error) if committing => {
            return Err(error.context(
                "Setup could not confirm the reservation. Refresh Project setup and check its status before retrying. Keep the fixture for recovery",
            ));
        }
        Err(error) => {
            if owned.remove_unchanged(&fixture_root).is_err() {
                return Err(error.context(format!(
                    "Setup stopped. Check Project setup and inspect fixture {setup_id} before removing anything"
                )));
            }
            return Err(error);
        }
    };
    let policy = match prepare_setup_workspace_files(
        store,
        &attempt_id,
        &fixture.root,
        &fixture.identity,
        &fixture.head,
        &workspace_path,
    ) {
        Ok(policy) => policy,
        Err(error) => {
            let detail = format!("setup discovery workspace materialization failed: {error:#}");
            mark_setup_workspace_recovery(store, &setup_id, &attempt_id, &detail)?;
            bail!("{detail}; retry begin_setup with the same project version and host manager")
        }
    };
    let result = operation_result(
        operation_id,
        "trip_setup",
        &setup_id,
        Some(expected_version),
        "discovery_ready",
        serde_json::json!({
            "setup_operation_id":setup_id,"project_id":project_id,"fixture_project_id":fixture_project_id,
            "validation_task_id":task_id,"discovery_attempt_id":attempt_id,"target_inventory":target_inventory,
            "workspace_recovered":false
        }),
    );
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_setup_workspace_reservation(
        &tx,
        &attempt_id,
        &workspace_path,
        &fixture.identity,
        &fixture.head,
    )?;
    require_setup_workspace_authority(&tx, &setup_id, &attempt_id, "discovery")?;
    publish_setup_workspace(&tx, &attempt_id, &policy)?;
    restore_setup_workspace_state(&tx, &setup_id, "discovery")?;
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}

// A launch context reserves a permit before it creates a generation or session.
// A rejected browser request is safe only with explicit proof of nondelivery.
fn discovery_unused(connection: &Connection, attempt: &str) -> Result<bool> {
    let used: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM sessions s JOIN trip_setup_permits sp ON sp.id=s.setup_permit_id
                    WHERE sp.attempt_id=?1)
          OR EXISTS(SELECT 1 FROM launch_permits lp
                    LEFT JOIN trip_setup_permits sp ON sp.id=lp.setup_permit_id
                    WHERE (lp.attempt_id=?1 OR sp.attempt_id=?1)
                      AND (lp.state!='released_nondelivery' OR lp.consumed_at IS NOT NULL
                        OR NOT EXISTS(SELECT 1 FROM audit_events e
                           WHERE e.entity_kind='launch_permit' AND e.entity_id=lp.id
                             AND e.event_code='launch.permit.released_nondelivery'
                             AND json_extract(e.detail_json,'$.attempt_id')=?1)))
          OR EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM permission_requests WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM guidance_messages WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM switch_intents WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=?1)
          OR EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
                    AND NOT (kind='setup_manager_change' AND state='superseded'))
          OR EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1
                    OR (id='database-restore-hold' AND state='attention_required'))
          OR EXISTS(SELECT 1 FROM operation_receipts WHERE operation_kind='trip_setup_dispatch'
                    AND (json_extract(result_json,'$.entity_id')=?1 OR json_extract(result_json,'$.attempt_id')=?1))
          OR EXISTS(SELECT 1 FROM audit_events e
                    LEFT JOIN operation_receipts r ON r.operation_id=e.operation_id
                      AND r.actor_key='human_control' AND r.operation_kind='trip_setup_dispatch'
                    WHERE e.event_code='browser.launch.reserved' AND e.entity_id=?1
                      AND (json_extract(r.result_json,'$.state') IS NOT 'rejected'
                        OR (json_extract(e.detail_json,'$.authority.preflight_rejected') IS NOT 1
                          AND json_extract(r.result_json,'$.proven_nondelivery') IS NOT 1)))",
        [attempt],
        |row| row.get(0),
    )?;
    Ok(!used && crate::store::provider_failure_hold_in_attempt(connection, attempt)?.is_none())
}

pub(super) fn setup_preparation(
    connection: &Connection,
    project: &str,
    setup: &str,
    attempt: &str,
) -> Result<Option<SetupPreparation>> {
    let row = connection.query_row(
        "SELECT p.version,s.active_config_revision_id,t.id,w.path,w.repository_identity,
                w.base_revision,w.policy_json,sp.id,p.repository_path,p.repository_identity,
                so.target_inventory_json,a.scope_hash,profile.profile_json,sp.profile_hash,
                so.supersedes_setup_operation_id,t.version,w.id
         FROM trip_setup_operations so
         JOIN trip_project_state s ON s.project_id=so.project_id AND s.setup_operation_id=so.id
         JOIN projects p ON p.id=s.project_id AND p.internal_purpose IS NULL
         JOIN projects f ON f.id=so.fixture_project_id AND f.internal_purpose='trip_setup_fixture'
         JOIN tasks t ON t.id=so.validation_task_id AND t.project_id=f.id
         JOIN attempts a ON a.id=so.discovery_attempt_id AND a.task_id=t.id AND a.setup_operation_id=so.id
         JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=f.repository_identity
         JOIN trip_setup_permits sp ON sp.setup_operation_id=so.id AND sp.attempt_id=a.id
           AND sp.fixture_project_id=f.id AND sp.fixture_repository_identity=f.repository_identity
         JOIN trip_setup_profile_selections profile ON profile.setup_operation_id=so.id
           AND profile.role=sp.role AND profile.selection_state='selected' AND profile.profile_hash=sp.profile_hash
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role=sp.role AND rs.revision=sp.settings_revision
           AND rs.effective_generation_id IS NULL AND rs.config_json=profile.profile_json
         WHERE p.id=?1 AND so.id=?2 AND a.id=?3 AND s.readiness='setup_in_progress'
           AND (s.active_config_revision_id IS NOT NULL OR (
             s.activated_at IS NULL AND s.manifest_hash IS NULL
             AND json_extract(p.settings_json,'$.trip_config_revision_id') IS NULL
             AND NOT EXISTS(SELECT 1 FROM trip_config_revisions WHERE project_id=p.id AND state='activated')
             AND NOT EXISTS(SELECT 1 FROM trip_setup_operations WHERE project_id=p.id AND state='activated')))
           AND so.state='discovery' AND so.error IS NULL AND so.proposal_json='{}'
           AND so.proposal_hash IS NULL AND so.selected_profiles_hash IS NULL
           AND so.probe_attempt_id IS NULL AND so.probe_authorized_at IS NULL
           AND so.install_authorized_at IS NULL AND so.approved_preimages_hash IS NULL
           AND so.final_source_set_hash IS NULL AND so.approved_source_set_hash IS NULL AND so.finalized_at IS NULL
           AND t.lifecycle='validation' AND t.attention='paused' AND t.archived_at IS NULL
           AND a.phase='planning' AND a.status='held' AND a.base_revision=f.base_revision
           AND a.workflow_version=?4 AND a.workflow_hash=?5 AND a.upstream_source_hash=?6 AND a.overlay_hash=?7
           AND w.state='ready' AND w.base_revision=f.base_revision AND w.worktree_head=f.base_revision
           AND sp.state='issued' AND sp.consumed_at IS NULL AND sp.role='manager' AND sp.nonce IS NULL
           AND sp.purpose='setup_discovery' AND sp.approved_action='bounded_inventory_and_contained_read'
           AND sp.profile_hash=a.configuration_hash
           AND rs.revision=(SELECT MAX(revision) FROM role_settings WHERE task_id=t.id AND role='manager')
           AND NOT EXISTS(SELECT 1 FROM trip_setup_permits other
               WHERE (other.setup_operation_id=so.id OR other.attempt_id=a.id) AND other.id!=sp.id)
           AND NOT EXISTS(SELECT 1 FROM attempts other WHERE other.setup_operation_id=so.id AND other.id!=a.id)
           AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id)
           AND NOT EXISTS(SELECT 1 FROM trip_setup_reads WHERE setup_operation_id=so.id)
           AND NOT EXISTS(SELECT 1 FROM trip_preflight_receipts WHERE setup_operation_id=so.id)
           AND NOT EXISTS(SELECT 1 FROM trip_setup_proof_reuse WHERE setup_operation_id=so.id)
           AND NOT EXISTS(SELECT 1 FROM trip_apply_journal WHERE setup_operation_id=so.id)
           AND NOT EXISTS(SELECT 1 FROM trip_frozen_install_files WHERE setup_operation_id=so.id)
           AND EXISTS(SELECT 1 FROM audit_events e JOIN operation_receipts r ON r.operation_id=e.operation_id
               AND r.actor_key='human_control' AND r.operation_kind='trip_command' AND r.result_json=e.detail_json
               WHERE e.entity_kind='trip_setup' AND e.entity_id=so.id AND e.event_code='trip.command.applied'
                 AND json_extract(e.detail_json,'$.state') IN ('discovery_ready','manager_replacement_ready')
                 AND json_extract(e.detail_json,'$.detail.discovery_attempt_id')=a.id
                 AND json_extract(e.detail_json,'$.detail.validation_task_id')=t.id
                 AND json_extract(e.detail_json,'$.detail.fixture_project_id')=f.id
                 AND json_extract(e.detail_json,'$.detail.project_id')=p.id)",
        params![
            project,
            setup,
            attempt,
            WORKFLOW_ID,
            crate::workflow_resources::workflow_hash(),
            source_hash(),
            overlay_hash()
        ],
        |row| {
            let version = row.get(0)?;
            let preparation = SetupPreparation {
                version,
                activation: None,
                task: row.get(2)?,
                task_version: row.get(15)?,
                workspace_id: row.get(16)?,
                workspace: PathBuf::from(row.get::<_, String>(3)?),
                fixture_identity: row.get(4)?,
                base: row.get(5)?,
                policy: row.get(6)?,
                permit: row.get(7)?,
                profile_hash: row.get(13)?,
                repository: row.get(8)?,
                identity: row.get(9)?,
                original_setup: setup.to_owned(),
                original_version: version,
            };
            Ok((
                preparation,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(10)?,
                row.get::<_, String>(11)?,
                row.get::<_, String>(12)?,
                row.get::<_, Option<String>>(14)?,
            ))
        },
    ).optional()?;
    let Some((preparation, revision, inventory, scope, profile, previous)) = row else {
        return Ok(None);
    };
    let Ok(target) = serde_json::from_str::<serde_json::Value>(&inventory) else {
        return Ok(None);
    };
    if target["repository_root"] != preparation.repository
        || target["repository_identity"] != preparation.identity
        || sha256(inventory.as_bytes()) != scope
        || sha256(profile.as_bytes()) != preparation.profile_hash
        || !validate_materialized_policy(&preparation.policy)
            .is_ok_and(|policy| policy["kind"] == "setup_fixture")
        || !discovery_unused(connection, attempt)?
    {
        return Ok(None);
    }

    let Some(mut preparation) = original_setup_preparation(connection, preparation, previous)?
    else {
        return Ok(None);
    };
    if let Some(revision) = revision {
        preparation.activation =
            setup_activation(connection, project, &revision, &preparation.original_setup)?;
        if preparation.activation.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(preparation))
}

// Manager replacement keeps the same fixture and validation task. Only
// follow a retired discovery link with the corresponding version change.
fn original_setup_preparation(
    connection: &Connection,
    mut preparation: SetupPreparation,
    mut previous: Option<String>,
) -> Result<Option<SetupPreparation>> {
    let mut seen = BTreeSet::new();
    while let Some(parent) = previous {
        if !seen.insert(parent.clone()) {
            return Ok(None);
        }
        let link = connection.query_row(
            "SELECT prior.discovery_attempt_id,prior.supersedes_setup_operation_id,c.expected_version
             FROM trip_setup_operations prior
             JOIN trip_setup_operations next ON next.supersedes_setup_operation_id=prior.id
               AND next.project_id=prior.project_id AND next.fixture_project_id=prior.fixture_project_id
               AND next.validation_task_id=prior.validation_task_id AND next.target_inventory_json=prior.target_inventory_json
             JOIN attempts a ON a.id=prior.discovery_attempt_id AND a.setup_operation_id=prior.id
               AND a.task_id=prior.validation_task_id
             JOIN controls c ON c.attempt_id=a.id AND c.kind='setup_manager_change' AND c.state='superseded'
             JOIN trip_setup_permits sp ON sp.setup_operation_id=prior.id AND sp.attempt_id=a.id
               AND sp.purpose='setup_discovery' AND sp.state='revoked' AND sp.consumed_at=c.created_at
             WHERE prior.id=?1 AND prior.state='superseded' AND next.id=?2
               AND prior.probe_attempt_id IS NULL AND prior.proposal_hash IS NULL
               AND c.updated_at=prior.updated_at AND prior.updated_at=next.created_at
               AND json_extract(c.payload_json,'$.setup_operation_id')=prior.id
               AND NOT EXISTS(SELECT 1 FROM trip_setup_operations sibling
                 WHERE sibling.supersedes_setup_operation_id=prior.id AND sibling.id!=next.id)
               AND NOT EXISTS(SELECT 1 FROM trip_setup_permits other
                 WHERE (other.setup_operation_id=prior.id OR other.attempt_id=a.id) AND other.id!=sp.id)
               AND c.expected_version+CASE WHEN json_extract(c.payload_json,'$.signal_delivery.state')='not_running'
                 THEN 2 ELSE 1 END=?3
               AND NOT EXISTS(SELECT 1 FROM trip_preflight_receipts WHERE setup_operation_id=prior.id)",
            params![
                parent,
                preparation.original_setup,
                preparation.original_version
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get(2)?,
                ))
            },
        ).optional()?;
        let Some((prior_attempt, ancestor, version)) = link else {
            return Ok(None);
        };
        if !discovery_unused(connection, &prior_attempt)? {
            return Ok(None);
        }
        preparation.original_setup = parent;
        preparation.original_version = version;
        previous = ancestor;
    }
    let attempts: usize = connection.query_row(
        "SELECT COUNT(*) FROM attempts WHERE task_id=?1",
        [&preparation.task],
        |row| row.get(0),
    )?;
    Ok((attempts == seen.len() + 1).then_some(preparation))
}

fn setup_before_preparation(
    connection: &Connection,
    preparation: &SetupPreparation,
    inspection: &ProjectInspection,
    activation_current: bool,
) -> Result<RestoredSetup> {
    let recorded: Option<String> = connection.query_row(
        "SELECT CASE WHEN COUNT(*)=1 AND EXISTS(
           SELECT 1 FROM audit_events progress WHERE progress.operation_id=e.operation_id
             AND progress.event_code='trip.command.progress' AND progress.entity_kind='trip_setup'
             AND progress.entity_id=e.entity_id) THEN e.detail_json END
         FROM audit_events e WHERE e.entity_kind='trip_setup' AND e.entity_id=?1
           AND e.event_code='trip.setup.prior_binding' AND e.actor_kind='service'",
        [&preparation.original_setup],
        |row| row.get(0),
    )?;
    let prior = recorded
        .and_then(|detail| serde_json::from_str::<serde_json::Value>(&detail).ok())
        .filter(|prior| prior["project_version"] == preparation.original_version);
    let review = |setup| RestoredSetup {
        setup,
        readiness: ProjectReadiness::NeedsUpgradeReview,
        reason: "Check the team again in Project setup.".into(),
    };
    let Some(activation) = &preparation.activation else {
        if !prior.is_some_and(|prior| {
            prior.get("setup_operation_id") == Some(&serde_json::Value::Null)
                && prior.get("active_config_revision_id") == Some(&serde_json::Value::Null)
                && matches!(
                    prior["readiness"].as_str(),
                    Some("not_initialized" | "invalid" | "needs_upgrade_review")
                )
        }) {
            return Ok(review(None));
        }
        let (readiness, reason) = readiness_from_observation(&inspection.observation);
        return Ok(RestoredSetup {
            setup: None,
            readiness,
            reason,
        });
    };
    let prior_ready = prior.is_some_and(|prior| {
        prior["readiness"] == "ready"
            && prior["setup_operation_id"] == activation.setup
            && prior["active_config_revision_id"] == activation.revision
    });
    let setup = Some(activation.setup.clone());
    if !prior_ready || !activation_current {
        return Ok(review(setup));
    }
    Ok(RestoredSetup {
        setup,
        readiness: ProjectReadiness::Ready,
        reason: "The previous setup is ready.".into(),
    })
}

// Adoption receipts identify the project and revision. The activation
// transaction gives that revision and its exact setup the same timestamp.
fn setup_activation(
    connection: &Connection,
    project: &str,
    revision: &str,
    original_setup: &str,
) -> Result<Option<SetupActivation>> {
    Ok(connection.query_row(
        "SELECT so.id,so.proposal_json,so.proposal_hash,r.config_json,r.configuration_hash,
                r.adapters_json,p.settings_json,s.manifest_hash,
                s.workflow_id=?3 AND s.package_version=?4 AND s.upstream_source_hash=?5 AND s.overlay_hash=?6
                  AND r.source_hash=?5 AND r.overlay_hash=?6,p.base_revision
         FROM trip_project_state s JOIN projects p ON p.id=s.project_id
         JOIN trip_config_revisions r ON r.id=s.active_config_revision_id AND r.project_id=p.id
           AND r.state='activated' AND r.activated_at=s.activated_at
         JOIN trip_setup_operations so ON so.project_id=p.id AND so.state='activated'
           AND so.updated_at=r.activated_at
         WHERE p.id=?1 AND r.id=?2 AND json_extract(p.settings_json,'$.trip_config_revision_id')=r.id
           AND r.activated_at<=(SELECT created_at FROM trip_setup_operations WHERE id=?7 AND project_id=p.id)
           AND json_extract(so.target_inventory_json,'$.repository_identity')=p.repository_identity
           AND json_extract(so.target_inventory_json,'$.repository_root')=p.repository_path
           AND NOT EXISTS(SELECT 1 FROM trip_config_revisions other
             WHERE other.project_id=p.id AND other.state='activated' AND other.id!=r.id)
           AND NOT EXISTS(SELECT 1 FROM trip_setup_operations other
             WHERE other.project_id=p.id AND other.state='activated' AND other.updated_at=r.activated_at
               AND other.id!=so.id)
           AND (SELECT COUNT(*) FROM audit_events e JOIN operation_receipts receipt
             ON receipt.operation_id=e.operation_id AND receipt.actor_key='human_control'
               AND receipt.operation_kind='trip_command' AND receipt.result_json=e.detail_json
             WHERE e.event_code='trip.command.applied'
               AND e.actor_kind='human' AND json_extract(e.detail_json,'$.entity_id')=e.entity_id
               AND json_extract(e.detail_json,'$.operation_id')=e.operation_id
               AND json_extract(e.detail_json,'$.detail.config_revision_id')=r.id
               AND ((e.entity_kind='trip_setup' AND e.entity_id=so.id
                     AND json_extract(e.detail_json,'$.state')='activated'
                     AND json_extract(e.detail_json,'$.detail.project_id')=p.id)
                 OR (e.entity_kind='project' AND e.entity_id=p.id
                     AND json_extract(e.detail_json,'$.state')='trip_adopted')))=1",
        params![
            project,
            revision,
            WORKFLOW_ID,
            PACKAGE_VERSION,
            source_hash(),
            overlay_hash(),
            original_setup
        ],
        |row| {
            Ok(SetupActivation {
                setup: row.get(0)?,
                revision: revision.to_owned(),
                proposal: row.get(1)?,
                proposal_hash: row.get(2)?,
                config: row.get(3)?,
                config_hash: row.get(4)?,
                adapters: row.get(5)?,
                settings: row.get(6)?,
                manifest: row.get(7)?,
                pins_current: row.get::<_, Option<bool>>(8)? == Some(true),
                project_base: row.get(9)?,
            })
        },
    ).optional()?)
}

fn activation_is_current(
    connection: &Connection,
    activation: &SetupActivation,
    inspection: &ProjectInspection,
) -> Result<bool> {
    let Some(manifest) = activation.manifest.as_deref() else {
        return Ok(false);
    };
    let proposal: SetupProposal = serde_json::from_str(&activation.proposal)?;
    let config: serde_json::Value = serde_json::from_str(&activation.config)?;
    let settings: serde_json::Value = serde_json::from_str(&activation.settings)?;
    let manifest_current = if proposal.application_owned() {
        manifest == crate::workflow_resources::workflow_hash()
    } else {
        inspection.observation.kind == "compatible"
            && inspection.observed_manifest.as_deref() == Some(manifest)
    };
    if !manifest_current
        || !activation.pins_current
        || activation.proposal_hash != Some(json_hash(&serde_json::to_value(&proposal)?)?)
        || json_hash(&config)? != activation.config_hash
        || config != project_configuration(&proposal)?
        || serde_json::from_str::<serde_json::Value>(&activation.adapters)? != proposal.adapters
        || !proposal.host_manager.as_ref().is_some_and(|manager| {
            project_role_settings(&proposal, manager).is_ok_and(|roles| roles == settings["roles"])
        })
    {
        return Ok(false);
    }
    Ok(project_baseline_problem(
        connection,
        Path::new(&inspection.path),
        &activation.project_base,
        manifest,
        proposal.guidance,
        Some(&activation.setup),
        true,
        false,
    )?
    .is_none())
}

pub(super) fn cancel_setup_preparation(
    store: &Store,
    paths: &InstancePaths,
    receipt: &CommandReceipt<'_>,
    project: &str,
    version: i64,
    setup: &str,
    attempt: &str,
) -> Result<OperationResult> {
    const CHANGED: &str =
        "Preparation can no longer be cancelled. Refresh Project settings and check the Manager.";
    let preparation = {
        let connection = store.lock()?;
        if let Some(result) = lookup_trip_receipt(&connection, receipt)? {
            return Ok(result);
        }
        setup_preparation(&connection, project, setup, attempt)?
            .filter(|target| target.version == version)
            .ok_or_else(|| anyhow!(CHANGED))?
    };
    let inspection = inspect_project_repository(store, project)
        .context("Check the project folder and refresh Project settings.")?;
    if inspection.path != preparation.repository
        || inspection.root != Path::new(&preparation.repository)
        || inspection.expected_identity != preparation.identity
        || preparation.workspace != paths.artifacts.join("worktrees").join(attempt)
    {
        bail!(CHANGED)
    }
    let workspace = crate::workspace::inspect(&preparation.workspace)
        .context("The test folder is unavailable. Refresh Project settings.")?;
    if workspace.identity != preparation.fixture_identity
        || workspace.head != preparation.base
        || workspace.root != preparation.workspace
    {
        bail!(CHANGED)
    }
    verified_policy_paths(&workspace.root, &serde_json::from_str(&preparation.policy)?)
        .context("The test folder changed. Refresh Project settings.")?;
    // Dispatch acquires this same store lock and immediate transaction both
    // when issuing a launch permit and when reserving the actual session.
    let mut connection = store.lock()?;
    let activation_current = match &preparation.activation {
        Some(activation) => activation_is_current(&connection, activation, &inspection)?,
        None => false,
    };
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    if setup_preparation(&tx, project, setup, attempt)?.as_ref() != Some(&preparation) {
        bail!(CHANGED)
    }
    let restored = setup_before_preparation(&tx, &preparation, &inspection, activation_current)?;
    let next_version = version.checked_add(1).ok_or_else(|| anyhow!(CHANGED))?;
    let now = Utc::now().to_rfc3339();
    retire_setup_manager_authority(&tx, setup, attempt, &now)?;
    let retired: bool = tx.query_row(
        "SELECT state='revoked' FROM trip_setup_permits WHERE id=?1",
        [&preparation.permit],
        |row| row.get(0),
    )?;
    let ended_attempt = tx.execute(
        "UPDATE attempts SET status='cancelled',updated_at=?1 WHERE id=?2 AND task_id=?3
           AND setup_operation_id=?4 AND status='held'",
        params![now, attempt, preparation.task, setup],
    )?;
    let ended_task = tx.execute(
        "UPDATE tasks SET lifecycle='cancelled',attention='none',version=version+1,updated_at=?1
         WHERE id=?2 AND version=?3 AND lifecycle='validation' AND attention='paused'",
        params![now, preparation.task, preparation.task_version],
    )?;
    let aborted = tx.execute(
        "UPDATE trip_setup_operations SET state='aborted',updated_at=?1
         WHERE id=?2 AND project_id=?3 AND discovery_attempt_id=?4 AND state='discovery'",
        params![now, setup, project, attempt],
    )?;
    if !retired || ended_attempt != 1 || ended_task != 1 || aborted != 1 {
        bail!(CHANGED)
    }
    let updated_state = tx.execute(
        "UPDATE trip_project_state SET readiness=?1,reason=?2,setup_operation_id=?3,
                detected_installation=?4,detected_json=?5,updated_at=?6
         WHERE project_id=?7 AND setup_operation_id=?8 AND active_config_revision_id IS ?9",
        params![
            restored.readiness.as_str(),
            restored.reason,
            restored.setup,
            inspection.observation.kind,
            inspection.detected.to_string(),
            now,
            project,
            setup,
            preparation
                .activation
                .as_ref()
                .map(|active| &active.revision)
        ],
    )?;
    let updated_project = tx.execute(
        "UPDATE projects SET version=?1,updated_at=?2 WHERE id=?3 AND version=?4",
        params![next_version, now, project, version],
    )?;
    if updated_state != 1 || updated_project != 1 {
        bail!(CHANGED)
    }
    if matches!(restored.readiness, ProjectReadiness::Ready) {
        require_project_ready(&tx, project)?;
    }
    let result = operation_result(
        receipt.operation_id,
        "trip_setup",
        setup,
        Some(next_version),
        "aborted",
        serde_json::json!({
            "project_id":project,"setup_operation_id":setup,"discovery_attempt_id":attempt,
            "restored_setup_operation_id":restored.setup,"readiness":restored.readiness.as_str(),
            "reason":restored.reason
        }),
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit().map_err(|error| outcome_unknown(error.into()))?;
    Ok(result)
}

pub(super) fn save_setup_draft(
    store: &Store,
    receipt: &CommandReceipt<'_>,
    setup_id: &str,
    expected_project_version: i64,
    proposal_value: &serde_json::Value,
) -> Result<OperationResult> {
    let operation_id = receipt.operation_id;
    let proposal = setup_proposal_preserving_configuration(store, setup_id, proposal_value)?;
    validate_setup_proposal(&proposal)?;
    validate_agents_preservation(store, setup_id, &proposal)?;
    validate_canonical_migration(store, setup_id, &proposal)?;
    let proposal_json = serde_json::to_value(&proposal)?;
    let proposal_hash = json_hash(&proposal_json)?;
    let preimages = proposed_preimages(store, setup_id, &proposal)?;
    let preimage_bindings = preimages
        .iter()
        .map(|value| {
            serde_json::json!({
                "relative_path":value["relative_path"],
                "preimage_sha256":value["preimage_sha256"]
            })
        })
        .collect::<Vec<_>>();
    let preimages_hash = json_hash(&preimage_bindings)?;
    let now = Utc::now().to_rfc3339();
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    let (project_id, project_version): (String, i64) = tx.query_row(
        "SELECT so.project_id,p.version FROM trip_setup_operations so JOIN projects p ON p.id=so.project_id
         WHERE so.id=?1 AND so.state IN ('discovery','draft')",
        params![setup_id], |row| Ok((row.get(0)?, row.get(1)?))
    )?;
    if project_version != expected_project_version {
        bail!("project version is stale")
    }
    let manager_replacement_held: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM controls c JOIN trip_setup_operations so
             ON so.discovery_attempt_id=c.attempt_id
           WHERE so.id=?1 AND c.kind='setup_manager_change' AND c.state='held'
         )",
        params![setup_id],
        |row| row.get(0),
    )?;
    if manager_replacement_held {
        bail!("setup manager replacement is held; change the manager in a fresh discovery revision before saving a proposal")
    }
    let selected_manager:String=tx.query_row(
        "SELECT profile_json FROM trip_setup_profile_selections WHERE setup_operation_id=?1 AND role='manager' AND selection_state='selected'",
        params![setup_id],|row|row.get(0)
    )?;
    let proposed_manager = proposal
        .host_manager
        .as_ref()
        .ok_or_else(|| anyhow!("setup proposal must preserve the selected host_manager"))?;
    if serde_json::to_value(proposed_manager)?
        != serde_json::from_str::<serde_json::Value>(&selected_manager)?
    {
        bail!(
            "setup proposal host_manager differs from the manager profile selected at setup start"
        )
    }
    for role in DELEGATED_ROLES {
        let key = role.to_string();
        let role_config = proposal
            .roles
            .get(&key)
            .ok_or_else(|| anyhow!("missing role {key}"))?;
        let profile = proposal
            .profiles
            .get(&role_config.profile)
            .ok_or_else(|| anyhow!("role {key} references a missing profile"))?;
        tx.execute(
            "UPDATE trip_setup_profile_selections SET selection_state='selected',profile_json=?1,profile_hash=?2,selected_at=?3
             WHERE setup_operation_id=?4 AND role=?5",
            params![serde_json::to_string(profile)?, json_hash(profile)?, now, setup_id, key],
        )?;
    }
    let guidance = read_application_guidance(&tx, &project_id, &proposal)?;
    tx.execute(
        "UPDATE trip_setup_operations SET state='draft',proposal_json=?1,proposal_hash=?2,approved_preimages_hash=?3,
             updated_at=?4,guidance_base_revision=?6,guidance_hash=?7 WHERE id=?5",
        params![proposal_json.to_string(), proposal_hash, preimages_hash, now, setup_id,
            guidance.base_revision, guidance.binding_hash],
    )?;
    tx.execute(
        "UPDATE trip_project_state SET reason='Review the team checks in Project setup before starting.',updated_at=?1 WHERE project_id=?2",
        params![now, project_id],
    )?;
    let result = operation_result(
        operation_id,
        "trip_setup",
        setup_id,
        Some(expected_project_version),
        "draft_saved",
        serde_json::json!({
            "proposal_hash":proposal_hash,"approved_preimages_hash":preimages_hash,"preimages":preimages,
            "selected_profile_tuple_count":unique_profile_count(&proposal),"delegated_role_probe_count":DELEGATED_ROLES.len(),"total_role_preflight_count":1+DELEGATED_ROLES.len()
        }),
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn revise_setup_draft(
    store: &Store,
    runtime: &CapabilityRuntime,
    receipt: &CommandReceipt<'_>,
    source_setup_id: &str,
    expected_project_version: i64,
    proposal_value: &serde_json::Value,
) -> Result<OperationResult> {
    let operation_id = receipt.operation_id;
    let proposal = setup_proposal_preserving_configuration(store, source_setup_id, proposal_value)?;
    validate_setup_proposal(&proposal)?;
    let manager = proposal
        .host_manager
        .as_ref()
        .ok_or_else(|| anyhow!("configuration revision requires an explicit host manager"))?;
    validate_role_override(manager)?;
    validate_agents_preservation(store, source_setup_id, &proposal)?;
    validate_canonical_migration(store, source_setup_id, &proposal)?;
    let proposal_json = serde_json::to_value(&proposal)?;
    let proposal_hash = json_hash(&proposal_json)?;
    let preimages = proposed_preimages(store, source_setup_id, &proposal)?;
    let preimages_hash = json_hash(
        &preimages
            .iter()
            .map(|value| {
                serde_json::json!({
                    "relative_path":value["relative_path"],
                    "preimage_sha256":value["preimage_sha256"]
                })
            })
            .collect::<Vec<_>>(),
    )?;
    let new_setup_id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let (proof_bindings, reusable) = {
        let connection = store.lock()?;
        let mut reusable = BTreeMap::new();
        for role in APP_ROLES {
            let hash: Option<String> = connection.query_row("SELECT profile_hash FROM trip_setup_profile_selections WHERE setup_operation_id=?1 AND role=?2 AND selection_state='selected'", params![source_setup_id,role], |row| row.get(0)).optional()?;
            if let Some(hash) = hash {
                if let Some(receipt_id) =
                    effective_receipt_id(&connection, source_setup_id, role, &hash, runtime)?
                {
                    reusable.insert(role.to_owned(), receipt_id);
                }
            }
        }
        (
            setup_proof_bindings(&connection, source_setup_id)?,
            reusable,
        )
    };
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    // A new review may replace guides whose original commit is no longer current.
    if setup_proof_bindings(&tx, source_setup_id)? != proof_bindings {
        bail!("setup proof or profile bindings changed during preparation")
    }
    let (project_id,project_version,source_state,fixture_project,validation_task,discovery_attempt,inventory):(String,i64,String,String,String,String,String)=tx.query_row(
        "SELECT so.project_id,p.version,so.state,so.fixture_project_id,so.validation_task_id,so.discovery_attempt_id,so.target_inventory_json
         FROM trip_setup_operations so JOIN projects p ON p.id=so.project_id
         WHERE so.id=?1 AND so.state IN ('probing','preflight_complete','finalized','install_authorized','activated')",
        params![source_setup_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?))
    )?;
    if project_version != expected_project_version {
        bail!("project version is stale")
    }
    let another_active:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_setup_operations WHERE project_id=?1 AND id!=?2 AND state NOT IN ('activated','aborted','superseded'))",
        params![project_id,source_setup_id],|row|row.get(0)
    )?;
    if another_active {
        bail!("project already has another pending configuration revision")
    }
    let active_sessions:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
         JOIN attempts a ON a.id=rg.attempt_id WHERE a.setup_operation_id=?1 AND s.status NOT IN ('exited','launch_failed'))",
        params![source_setup_id],|row|row.get(0)
    )?;
    if active_sessions {
        bail!("configuration revision requires the prior setup sessions to be quiescent")
    }
    // A retry revises the pending draft, but the new draft still replaces
    // the live team. Keep that direct link for dispatch, recovery and
    // activation. The receipt records which draft was actually edited.
    let active_revision: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_project_state
            WHERE project_id=?1 AND setup_operation_id=?2 AND readiness='ready')",
        params![project_id, source_setup_id],
        |row| row.get(0),
    )?;
    let supersedes = if source_state != "activated" && active_revision {
        runtime_fixture_scope(&tx, &project_id)?.0
    } else {
        source_setup_id.to_owned()
    };
    if source_state != "activated" {
        tx.execute(
            "UPDATE trip_setup_operations SET state='superseded',updated_at=?1 WHERE id=?2",
            params![now, source_setup_id],
        )?;
    }
    let guidance = read_application_guidance(&tx, &project_id, &proposal)?;
    tx.execute(
        "INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,validation_task_id,discovery_attempt_id,state,target_inventory_json,proposal_json,proposal_hash,approved_preimages_hash,supersedes_setup_operation_id,created_at,updated_at,guidance_base_revision,guidance_hash)
         VALUES(?1,?2,?3,?4,?5,'draft',?6,?7,?8,?9,?10,?11,?11,?12,?13)",
        params![new_setup_id,project_id,fixture_project,validation_task,discovery_attempt,inventory,proposal_json.to_string(),proposal_hash,preimages_hash,supersedes,now,guidance.base_revision,guidance.binding_hash],
    )?;
    let mut changed_roles = Vec::new();
    let mut selections = vec![(
        "manager".to_owned(),
        serde_json::to_string(manager)?,
        json_hash(manager)?,
    )];
    for role in DELEGATED_ROLES {
        let name = role.to_string();
        let selected = &proposal.roles[&name];
        let profile = &proposal.profiles[&selected.profile];
        selections.push((name, serde_json::to_string(profile)?, json_hash(profile)?));
    }
    for (role, profile_json, profile_hash) in selections {
        tx.execute(
            "INSERT INTO trip_setup_profile_selections(setup_operation_id,role,selection_state,profile_json,profile_hash,selected_at)
             VALUES(?1,?2,'selected',?3,?4,?5)",
            params![new_setup_id,role,profile_json,profile_hash,now],
        )?;
        if let Some(receipt) = reusable.get(&role) {
            if !effort::receipt_covers(&tx, &new_setup_id, &role, &profile_hash, receipt)? {
                changed_roles.push(role);
                continue;
            }
            tx.execute(
                "INSERT INTO trip_setup_proof_reuse(setup_operation_id,role,profile_hash,source_receipt_id,approved_at) VALUES(?1,?2,?3,?4,?5)",
                params![new_setup_id,role,profile_hash,receipt,now],
            )?;
        } else {
            changed_roles.push(role);
        }
    }
    tx.execute(
        "UPDATE trip_project_state SET setup_operation_id=?1,
         readiness=CASE WHEN readiness='ready' THEN readiness ELSE 'setup_in_progress' END,
         reason='Pending reviewed configuration revision requires affected-profile preflight and separate activation',updated_at=?2 WHERE project_id=?3",
        params![new_setup_id,now,project_id],
    )?;
    let result = operation_result(
        operation_id,
        "trip_setup",
        &new_setup_id,
        Some(expected_project_version),
        "revision_draft_saved",
        serde_json::json!({"supersedes_setup_operation_id":supersedes,"revised_setup_operation_id":source_setup_id,"proposal_hash":proposal_hash,
            "approved_preimages_hash":preimages_hash,"preimages":preimages,"affected_proof_roles":changed_roles}),
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}
