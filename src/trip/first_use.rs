//! Local checks authorize one exact isolated profile. They never publish a capability.
use super::*;
use crate::provider_compatibility::BundleSet;
use crate::providers;
use serde_json::{json, Value};

pub(crate) struct Scope<'a> {
    pub project: &'a str,
    pub task: Option<&'a str>,
    pub setup: Option<&'a str>,
    pub configuration: Option<&'a str>,
    pub execution: Option<&'a str>,
    pub configuration_hash: &'a str,
    pub profile: &'a str,
    pub adapter: &'a str,
    pub revision: Option<i64>,
}

fn require_not_denied(
    db: &Connection,
    key: &str,
    role: &str,
    provider: &str,
    version: &str,
) -> Result<()> {
    let denied: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM capabilities WHERE config_hash=?1 AND role=?2
           AND provider=?3 AND executable_version=?4 AND status='unsupported'
           AND mode=CASE WHEN ?2='single_agent' THEN 'single_agent_writer' ELSE 'interactive_pty' END)",
        params![key,role,provider,version], |row| row.get(0),
    )?;
    if denied {
        bail!("The exact {role} policy failed validation. Choose another profile or qualify it again.")
    }
    Ok(())
}

pub(crate) fn record(
    db: &Connection,
    scope: &Scope<'_>,
    role: &str,
    key: &str,
    identity: &Value,
    now: &str,
) -> Result<String> {
    let field = |name: &str| identity[name].as_str().context("Incomplete local profile");
    let provider = field("provider")?;
    let version = field("executable_version")?;
    let digest = identity["executable"]["sha256"]
        .as_str()
        .context("Missing executable digest")?;
    let mapping = if role == "single_agent" {
        field("policy_binding_hash")?
    } else {
        identity["compatibility"]["effective_hash"]
            .as_str()
            .context("Missing role policy binding")?
    };
    let policy = if matches!(role, "implementer" | "single_agent") {
        "workspace_write"
    } else {
        "read_only"
    };
    let preflight = json!({
        "authority":"first_use","settings_revision":scope.revision,
        "hook_revision":field("hook_revision")?,"policy_hash":json_hash(&identity["security_policy"])?,
        "repository_identity":db.query_row("SELECT repository_identity FROM projects WHERE id=?1",
            [scope.project], |row| row.get::<_,String>(0))?,
    });
    require_not_denied(db, key, role, provider, version)?;
    let existing: Option<String> = db.query_row(
        "SELECT id FROM first_use_bindings WHERE project_id=?1 AND task_id IS ?2
           AND setup_operation_id IS ?3 AND config_revision_id IS ?4 AND execution_config_revision_id IS ?5
           AND configuration_hash=?6 AND role=?7 AND capability_key=?8 AND profile_hash=?9
           AND adapter_hash=?10 AND preflight_json=?11 AND preflight_revision=1 AND invalidated_at IS NULL",
        params![scope.project,scope.task,scope.setup,scope.configuration,scope.execution,
            scope.configuration_hash,role,key,scope.profile,scope.adapter,preflight.to_string()],
        |row| row.get(0),
    ).optional()?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO first_use_bindings(id,project_id,task_id,setup_operation_id,config_revision_id,
           execution_config_revision_id,configuration_hash,role,provider,executable_version,
           executable_sha256,signed_mapping_hash,capability_key,capability_identity_json,profile_hash,
           adapter_hash,permission_policy,workspace_mode,preflight_revision,preflight_json,observed_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,'isolated_worktree',1,?18,?19)",
        params![id,scope.project,scope.task,scope.setup,scope.configuration,scope.execution,
            scope.configuration_hash,role,provider,version,digest,mapping,key,identity.to_string(),
            scope.profile,scope.adapter,policy,preflight.to_string(),now],
    )?;
    Ok(id)
}

pub(crate) fn identity(db: &Connection, id: &str, key: &str) -> Result<Value> {
    let (role, provider, version, raw, policy): (String,String,String,String,String) = db.query_row(
        "SELECT b.role,b.provider,b.executable_version,b.capability_identity_json,
                json_extract(b.preflight_json,'$.policy_hash')
         FROM first_use_bindings b JOIN projects p ON p.id=b.project_id
         WHERE b.id=?1 AND b.capability_key=?2 AND b.invalidated_at IS NULL
           AND b.preflight_revision=1 AND b.workspace_mode='isolated_worktree'
           AND json_extract(b.preflight_json,'$.authority')='first_use'
           AND json_extract(b.preflight_json,'$.repository_identity')=p.repository_identity
           AND json_extract(b.preflight_json,'$.hook_revision')=json_extract(b.capability_identity_json,'$.hook_revision')
           AND b.provider=json_extract(b.capability_identity_json,'$.provider')
           AND b.executable_version=json_extract(b.capability_identity_json,'$.executable_version')
           AND b.executable_sha256=json_extract(b.capability_identity_json,'$.executable.sha256')
           AND b.signed_mapping_hash=CASE b.role WHEN 'single_agent'
               THEN json_extract(b.capability_identity_json,'$.policy_binding_hash')
               ELSE json_extract(b.capability_identity_json,'$.compatibility.effective_hash') END",
        params![id,key],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
    ).optional()?.context("Local access changed. Check the profile again.")?;
    require_not_denied(db, key, &role, &provider, &version)?;
    let value: Value = serde_json::from_str(&raw)?;
    if json_hash(&value["security_policy"])? != policy
        || value["security_policy"].get("checkout_scope").is_some()
    {
        bail!("The local permission policy changed")
    }
    if role != "single_agent" {
        let frozen: CapabilityIdentity = serde_json::from_value(value.clone())?;
        if frozen.role.to_string() != role || providers::capability_identity_key(&frozen)? != key {
            bail!("The local role identity changed")
        }
    }
    Ok(value)
}

pub(super) fn require_role_selection(
    identity: &CapabilityIdentity,
    bundles: &BundleSet,
) -> Result<()> {
    providers::require_first_use_mapping(
        bundles,
        identity.provider,
        &identity.executable_version,
        identity.profile_version(),
        &identity.executable,
        &format!("trip:{}", identity.role),
    )?;
    providers::require_observation_selection(&identity.model, &identity.effort)?;
    if identity.provider == Provider::Codex {
        if let Some(reason) = providers::codex::task_writer_blocker(
            identity.profile_version(),
            crate::domain::ExecutionActor::TripRole(identity.role),
        ) {
            bail!(reason)
        }
    }
    providers::require_installed_trip_selection(
        identity.provider,
        &identity.executable_version,
        identity.profile_version(),
        &identity.model,
        &identity.effort,
    )?;
    if identity.security_policy.get("checkout_scope").is_some()
        || identity.hook_revision.is_empty()
        || !setup_read_denials(identity)?.is_empty()
    {
        bail!("First use requires an ordinary isolated role with its enforced hook policy")
    }
    Ok(())
}

pub(super) fn find(
    db: &Connection,
    project: &str,
    task: Option<&str>,
    revision: Option<i64>,
    role: RoleKind,
    configuration: &str,
    profile: &str,
    adapter: &str,
    key: &str,
) -> Result<Option<String>> {
    let id: Option<String> = db.query_row(
        "SELECT b.id FROM first_use_bindings b JOIN trip_project_state s ON s.project_id=b.project_id
         JOIN trip_config_revisions c ON c.id=s.active_config_revision_id AND c.project_id=s.project_id
         WHERE b.project_id=?1 AND b.task_id IS ?2 AND json_extract(b.preflight_json,'$.settings_revision') IS ?3
           AND b.role=?4 AND b.config_revision_id=?5 AND b.profile_hash=?6 AND b.adapter_hash=?7
           AND b.capability_key=?8 AND b.invalidated_at IS NULL AND c.id=b.config_revision_id
           AND c.configuration_hash=b.configuration_hash AND c.state='activated' AND s.readiness='ready'",
        params![project,task,revision,role.to_string(),configuration,profile,adapter,key],
        |row| row.get(0),
    ).optional()?;
    if let Some(id) = &id {
        identity(db, id, key)?;
    }
    Ok(id)
}

fn setup_role(
    runtime: &CapabilityRuntime,
    proposal: &SetupProposal,
    role: RoleKind,
    root: &Path,
) -> Result<(CapabilityIdentity, String)> {
    let manager = proposal.host_manager.as_ref().context("Missing Manager")?;
    let config: RoleOverride = serde_json::from_value(
        project_role_settings(proposal, manager)?[role.to_string()].clone(),
    )?;
    let profile = if role == RoleKind::Manager {
        json!({"adapter":"agentpane_service_native_manager","provider":config.provider,"model":config.model,
            "effort":config.effort,"authority":"read-only","session":"retained"})
    } else {
        let selection = proposal
            .roles
            .get(&role.to_string())
            .context("Missing team role")?;
        serde_json::to_value(
            proposal
                .profiles
                .get(&selection.profile)
                .context("Missing role profile")?,
        )?
    };
    let prepared = providers::prepare_role_launch_with_bundles(
        config.provider,
        role,
        &config.model,
        &config.effort,
        root,
        "capability admission only",
        &runtime.role_socket,
        "normalized-admission-token",
        "normalized-admission-generation",
        "normalized-admission-session",
        None,
        &runtime.hooks,
        &runtime.executable,
        &runtime.compatibility_bundles,
    )?;
    let identity = providers::capability_identity(&prepared.config)?;
    if identity.role != role
        || identity.provider != config.provider
        || identity.model != config.model
        || identity.effort != config.effort
    {
        bail!("The prepared {role} does not match the selected profile")
    }
    providers::require_current_capability_identity_with_bundles(
        &identity,
        root,
        &runtime.compatibility_bundles,
    )?;
    require_role_selection(&identity, &runtime.compatibility_bundles)?;
    Ok((identity, json_hash(&profile)?))
}

pub(super) fn check_setup(
    store: &Store,
    runtime: &CapabilityRuntime,
    receipt: &CommandReceipt<'_>,
    setup: &str,
    hash: &str,
) -> Result<OperationResult> {
    let (project, root, repository, raw, bindings) = {
        let db = store.lock()?;
        let (project, root, repository, raw): (String,String,String,String) = db.query_row(
            "SELECT p.id,p.repository_path,p.repository_identity,so.proposal_json FROM trip_setup_operations so
             JOIN projects p ON p.id=so.project_id JOIN trip_project_state s ON s.project_id=p.id
             WHERE so.id=?1 AND so.proposal_hash=?2 AND so.state='draft' AND s.setup_operation_id=so.id
               AND so.probe_attempt_id IS NULL AND p.internal_purpose IS NULL",
            params![setup,hash],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        ).optional()?.context("The setup draft changed. Refresh Project setup.")?;
        require_setup_guidance(&db, setup, None)?;
        (
            project,
            root,
            repository,
            raw,
            setup_proof_bindings(&db, setup)?,
        )
    };
    if crate::workspace::inspect(Path::new(&root))?.identity != repository {
        bail!("The registered project folder changed.")
    }
    let proposal: SetupProposal = serde_json::from_str(&raw)?;
    validate_setup_proposal(&proposal)?;
    let configuration_hash = json_hash(&project_configuration(&proposal)?)?;
    let mut checks = Vec::new();
    for role in crate::provider_compatibility::TRIP_ROLES {
        let (identity, profile) = setup_role(runtime, &proposal, role, Path::new(&root))
            .map_err(|error| anyhow!("Cannot check {role} locally. {error}"))?;
        checks.push((role, identity, profile));
    }
    let now = Utc::now().to_rfc3339();
    let mut db = store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    require_setup_proof_bindings(&tx, setup, &bindings)?;
    let mut roles = Vec::new();
    for (role, identity, profile) in checks {
        let key = providers::capability_identity_key(&identity)?;
        let name = role.to_string();
        let id = record(
            &tx,
            &Scope {
                project: &project,
                task: None,
                setup: Some(setup),
                configuration: None,
                execution: None,
                configuration_hash: &configuration_hash,
                profile: &profile,
                adapter: &setup_adapter_hash(&tx, setup, &name)?,
                revision: None,
            },
            &name,
            &key,
            &json!(identity),
            &now,
        )?;
        roles.push(
            json!({"role":role,"authority":"first_use","first_use_id":id,"capability_key":key}),
        );
    }
    if tx.execute(
        "UPDATE trip_setup_operations SET state='preflight_complete',selected_profiles_hash=?1,updated_at=?2
         WHERE id=?3 AND state='draft' AND proposal_hash=?4 AND probe_attempt_id IS NULL",
        params![selected_profiles_hash(&proposal)?,now,setup,hash],
    )? != 1 {
        bail!("The setup draft changed during the local check")
    }
    tx.execute("UPDATE trip_project_state SET reason='Six local checks complete. Each role is verified on first use.',updated_at=?1
                WHERE setup_operation_id=?2",params![now,setup])?;
    let result = operation_result(
        receipt.operation_id,
        "trip_setup",
        setup,
        None,
        "preflight_complete",
        json!({"authority":"first_use","roles":roles,"fresh_call_count":0}),
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn setup_checks(
    db: &Connection,
    setup: &str,
    runtime: &CapabilityRuntime,
) -> Result<Option<Value>> {
    let row: Option<(String, String, String)> = db
        .query_row(
            "SELECT p.repository_path,p.repository_identity,s.proposal_json
         FROM trip_setup_operations s JOIN projects p ON p.id=s.project_id
         WHERE s.id=?1 AND EXISTS(SELECT 1 FROM first_use_bindings WHERE setup_operation_id=s.id
             AND task_id IS NULL AND config_revision_id IS NULL)",
            [setup],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((root, repository, raw)) = row else {
        return Ok(None);
    };
    if crate::workspace::inspect(Path::new(&root))?.identity != repository {
        bail!("The registered project folder changed.")
    }
    let proposal: SetupProposal = serde_json::from_str(&raw)?;
    let hash = json_hash(&project_configuration(&proposal)?)?;
    let mut checks = Vec::new();
    for role in crate::provider_compatibility::TRIP_ROLES {
        let name = role.to_string();
        let (current, profile) = setup_role(runtime, &proposal, role, Path::new(&root))?;
        let key = providers::capability_identity_key(&current)?;
        let selected_hash = if role == RoleKind::Manager {
            json_hash(proposal.host_manager.as_ref().context("Missing Manager")?)?
        } else {
            let selection = proposal.roles.get(&name).context("Missing selected role")?;
            json_hash(
                proposal
                    .profiles
                    .get(&selection.profile)
                    .context("Missing selected profile")?,
            )?
        };
        let id: String = db.query_row(
            "SELECT b.id FROM first_use_bindings b JOIN trip_setup_operations s ON s.id=b.setup_operation_id
             JOIN trip_setup_profile_selections r ON r.setup_operation_id=s.id AND r.role=b.role
             WHERE b.project_id=s.project_id AND s.id=?1 AND b.role=?2 AND b.capability_key=?3
               AND b.profile_hash=?4 AND b.adapter_hash=?5 AND b.configuration_hash=?6
               AND b.config_revision_id IS NULL AND b.task_id IS NULL AND b.invalidated_at IS NULL
               AND r.selection_state='selected' AND r.profile_hash=?7",
            params![setup,name,key,profile,setup_adapter_hash(db,setup,&name)?,hash,selected_hash],
            |row| row.get(0),
        ).optional()?.with_context(||format!("The {role} local check changed. Check the team again."))?;
        if identity(db, &id, &key)? != json!(current) {
            bail!("The {role} local identity changed")
        }
        let profile_id = proposal
            .roles
            .get(&name)
            .map_or("host_manager", |selection| selection.profile.as_str());
        checks.push(
            json!({"role":role,"profile_ids":[profile_id],"provider":current.provider,
            "model":current.model,"effort":current.effort,"result":"first_use","first_use_id":id,
            "capability_key":key}),
        );
    }
    Ok(Some(json!({"receipts":checks})))
}

pub(crate) fn setup_selection(
    db: &Connection,
    bundles: &BundleSet,
    setup: &str,
    selection: &Value,
) -> Result<Option<(String, Value)>> {
    let row: Option<(String,String)> = db.query_row(
        "SELECT b.id,b.capability_key FROM first_use_bindings b
         JOIN trip_project_state s ON s.project_id=b.project_id AND s.setup_operation_id=b.setup_operation_id
         JOIN trip_setup_profile_selections p ON p.setup_operation_id=b.setup_operation_id AND p.role=b.role
         WHERE b.setup_operation_id=?1 AND b.role=?2 AND b.task_id IS NULL AND b.adapter_hash=?3
           AND b.invalidated_at IS NULL AND p.selection_state='selected' AND p.profile_hash=?4
           AND (b.config_revision_id IS NULL OR EXISTS (
             SELECT 1 FROM trip_config_revisions c, json_each(c.preflight_json) checked
             WHERE c.id=s.active_config_revision_id AND c.id=b.config_revision_id
               AND c.configuration_hash=b.configuration_hash
               AND json_extract(checked.value,'$.first_use_id')=b.id))
           AND json_extract(b.capability_identity_json,'$.model')=json_extract(p.profile_json,'$.model')
           AND json_extract(b.capability_identity_json,'$.effort')=json_extract(p.profile_json,'$.effort')
           AND b.provider=json_extract(p.profile_json,'$.provider')",
        params![setup,selection["role"].as_str(),selection["current_adapter_hash"].as_str(),
            selection["profile_hash"].as_str()], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional()?;
    let Some((id, key)) = row else {
        return Ok(None);
    };
    let raw = match identity(db, &id, &key) {
        Ok(value) => value,
        Err(error) if error.is::<rusqlite::Error>() => return Err(error),
        Err(_) => return Ok(None),
    };
    let role: CapabilityIdentity = serde_json::from_value(raw.clone())?;
    if providers::require_unchanged_artifact(
        bundles,
        role.provider,
        &role.executable_version,
        &role.executable,
        &format!("trip:{}", role.role),
    )
    .is_err()
        || require_role_selection(&role, bundles).is_err()
    {
        return Ok(None);
    }
    let Ok(binding) = bundles.resolve(role.provider, &role.executable_version, role.role) else {
        return Ok(None);
    };
    if role.compatibility.as_ref() != Some(&(&binding).into()) {
        return Ok(None);
    }
    let mut explanation = crate::provider_compatibility::matched_explanation(&binding, false);
    explanation.message =
        "Local checks complete. The first task verifies this role during real work.".into();
    Ok(Some((id, json!(explanation))))
}

pub(super) fn activate(db: &Connection, setup: &str, revision: &str) -> Result<()> {
    let count = db.execute(
        "UPDATE first_use_bindings SET config_revision_id=?1 WHERE setup_operation_id=?2
           AND task_id IS NULL AND config_revision_id IS NULL AND invalidated_at IS NULL
           AND EXISTS(SELECT 1 FROM trip_config_revisions c WHERE c.id=?1
               AND c.project_id=first_use_bindings.project_id AND c.configuration_hash=first_use_bindings.configuration_hash)",
        params![revision,setup],
    )?;
    if count != 0 && count != APP_ROLES.len() {
        bail!("The local team changed before activation")
    }
    Ok(())
}

pub(crate) fn session_binding(db: &Connection, session: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT first_use_id FROM sessions WHERE id=?1",
            [session],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

// The first delivered result remains evidence even if a later report fails in this invocation.
pub(crate) fn session_outcome(db: &Connection, session: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT COALESCE((SELECT json_extract(e.detail_json,'$.outcome') FROM audit_events e
             WHERE o.outcome='observed' AND e.entity_kind='attempt' AND e.entity_id=g.attempt_id
               AND e.actor_kind='service' AND e.event_code IN ('single_agent.attempt.held','attempt.attention.changed')
               AND json_extract(e.detail_json,'$.first_use_id')=o.binding_id
               AND json_extract(e.detail_json,'$.session_id')=s.id
               AND json_extract(e.detail_json,'$.role_generation_id')=g.id
               AND json_extract(e.detail_json,'$.transcript_epoch')=s.transcript_epoch
               AND json_extract(e.detail_json,'$.outcome') IN ('inconclusive','unsupported')
             LIMIT 1),o.outcome)
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN first_use_observations o ON o.session_id=s.id AND o.binding_id=s.first_use_id
           AND o.transcript_epoch=s.transcript_epoch WHERE s.id=?1",
        [session], |row| row.get(0),
    ).optional()?)
}

pub(crate) fn require_session(db: &Connection, session: &str, bundles: &BundleSet) -> Result<bool> {
    let Some(id) = session_binding(db, session)? else {
        return Ok(false);
    };
    if session_outcome(db, session)?.is_some_and(|outcome| outcome != "observed") {
        bail!("This invocation could not be confirmed. Review the task before starting again.")
    }
    require_bound_session(db, session, &id, bundles)?;
    Ok(true)
}

// A replacement can recheck the old profile without resuming the failed invocation.
pub(crate) fn require_bound_session(
    db: &Connection,
    session: &str,
    id: &str,
    bundles: &BundleSet,
) -> Result<()> {
    let (attempt, role, revision, key, raw, launch): (String,String,i64,String,String,String) = db.query_row(
        "SELECT g.attempt_id,g.role,g.config_revision,s.capability_key,s.capability_identity_json,s.launch_config_json
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN first_use_bindings b ON b.project_id=t.project_id AND b.role=g.role
           AND b.capability_key=s.capability_key AND b.provider=s.provider AND b.executable_version=s.executable_version
         WHERE s.id=?1 AND s.first_use_id=b.id AND b.id=?2 AND s.provider=g.provider
           AND (b.task_id IS NULL OR b.task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM task_workflow_selections w WHERE w.task_id=t.id AND w.workspace_mode!='isolated_worktree')
           AND json_extract(s.launch_config_json,'$.provider')=s.provider
           AND json_extract(s.launch_config_json,'$.executable_version')=s.executable_version",
        params![session,id],|row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
    ).optional()?.context("First use needs a current isolated session. Review the task before continuing.")?;
    let recorded = identity(db, id, &key)?;
    if recorded != serde_json::from_str::<Value>(&raw)? {
        bail!("First use differs from the reserved native identity")
    }
    if role == "single_agent" {
        let admission: String = db.query_row(
            "SELECT pa.id FROM workflow_run_profiles rp JOIN profile_admissions pa ON pa.id=rp.admission_id
             JOIN agent_profile_revisions r ON r.id=rp.profile_revision_id AND r.id=pa.profile_revision_id
             WHERE rp.attempt_id=?1 AND pa.first_use_id=?2 AND rp.policy_hash=pa.policy_hash AND rp.profile_hash=r.profile_hash
               AND r.model=json_extract(?3,'$.model') AND r.effort=json_extract(?3,'$.effort')
               AND rp.slot_key='single_agent' AND json_extract(?3,'$.actor')=rp.slot_key
               AND json_extract(?3,'$.execution_policy_hash')=rp.policy_hash
               AND json_type(?3,'$.checkout_scope') IS NULL",
            params![attempt,id,launch],|row| row.get(0),
        )?;
        crate::workflow::activated_writer_identity(db, bundles, &admission)?
            .context("The writer's local check changed")?;
    } else {
        let pending_switch: Option<String> = db.query_row(
            "SELECT a.task_id FROM sessions s JOIN switch_intents i ON i.new_generation_id=s.role_generation_id
             JOIN attempts a ON a.id=i.attempt_id WHERE s.id=?1 AND s.status='launch_reserved'
               AND i.state='dispatched' AND i.attempt_id=?2 AND i.role=?3 AND i.requested_settings_revision=?4",
            params![session,attempt,role,revision], |row| row.get(0),
        ).optional()?;
        let role = role.parse().map_err(anyhow::Error::msg)?;
        let launch = serde_json::from_str(&launch)?;
        // The outgoing attempt profile remains in force until the replacement starts.
        let current = if let Some(task) = pending_switch {
            current_task_profile_authority_with_bundles(
                db, &task, role, revision, &launch, bundles,
            )?
            .first_use_id
        } else {
            require_attempt_profile_launch_with_bundles(
                db, &attempt, role, revision, &launch, bundles,
            )?
        };
        if current.as_deref() != Some(id) {
            bail!("The local check for this role generation changed")
        }
    }
    Ok(())
}

pub(crate) fn observe_report(
    db: &Connection,
    bundles: &BundleSet,
    session: &str,
    epoch: &str,
    credential: &str,
    result: &str,
    now: &str,
) -> Result<bool> {
    let Some(id) = session_binding(db, session)? else {
        return Ok(true);
    };
    let current = match require_session(db, session, bundles) {
        Ok(current) => current,
        Err(error) if error.is::<rusqlite::Error>() => return Err(error),
        Err(_) => false,
    };
    if current {
        if let Some(evidence) = delivery_evidence(db, session, epoch, credential, result)? {
            db.execute(
                "INSERT INTO first_use_observations(binding_id,session_id,transcript_epoch,outcome,observation_json,observed_at)
                 VALUES(?1,?2,?3,'observed',?4,?5) ON CONFLICT(binding_id,session_id,transcript_epoch) DO NOTHING",
                params![id,session,epoch,evidence,now],
            )?;
            return Ok(true);
        }
    }
    hold(db, session, epoch, "inconclusive", now)?;
    Ok(false)
}

fn claude_workspace_binding(
    root: &Path,
    epoch: &str,
    credential: &str,
    process: &str,
) -> Result<Option<String>> {
    use std::os::unix::fs::MetadataExt;

    let Ok(metadata) = fs::symlink_metadata(root) else {
        return Ok(None);
    };
    if !metadata.is_dir() {
        return Ok(None);
    }
    Ok(Some(json_hash(&(
        root,
        metadata.dev(),
        metadata.ino(),
        epoch,
        credential,
        process,
    ))?))
}

// Capture physical containment now. A tool may remove or redirect its cwd before reporting.
pub(crate) fn claude_hook_binding(
    context: &crate::domain::HookInvocation,
    peer: &crate::domain::RolePeerProvenance,
    process_json: &str,
    root: &Path,
    reported: Option<&Path>,
    physical: Option<&Path>,
) -> Result<Option<String>> {
    let (Ok(process), Some(cwd)) = (
        serde_json::from_str::<crate::domain::ProcessIdentity>(process_json),
        physical,
    ) else {
        return Ok(None);
    };
    if reported != Some(cwd)
        || !cwd.starts_with(root)
        || !cwd.is_dir()
        || process.pid == 0
        || peer.managed_root_pid != process.pid
        || peer.peer_process_group_id != process.process_group_id
        || !crate::domain::same_process_start(
            &peer.managed_root_start_marker,
            &process.native_start_marker,
        )
    {
        return Ok(None);
    }
    claude_workspace_binding(
        root,
        &context.transcript_epoch,
        &context.credential_id,
        process_json,
    )
}

// AGY starts a conversation once, then releases and accepts each invocation separately.
pub(crate) fn delivery_evidence(
    db: &Connection,
    session: &str,
    epoch: &str,
    credential: &str,
    result: &str,
) -> Result<Option<String>> {
    // Both Claude launchers pin --session-id on the initial invocation.
    let claude: Option<(String, String)> = db
        .query_row(
            "SELECT w.path,s.process_identity_json FROM sessions s
             JOIN role_generations g ON g.id=s.role_generation_id
             JOIN workspaces w ON w.attempt_id=g.attempt_id AND w.state='ready'
             WHERE s.id=?1 AND s.provider='claude' AND s.first_use_id IS NOT NULL
               AND s.native_session_id=s.id AND s.process_identity_json IS NOT NULL
               AND w.path=json_extract(s.launch_config_json,'$.cwd')
               AND NOT EXISTS(SELECT 1 FROM audit_events conflict
                 WHERE conflict.entity_kind='session' AND conflict.entity_id=s.id
                   AND conflict.actor_kind='service' AND conflict.actor_id=g.id
                   AND conflict.event_code='first_use.native_session_mismatch'
                   AND json_extract(conflict.detail_json,'$.transcript_epoch')=s.transcript_epoch)",
            [session],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let claude_binding = match claude {
        Some((root, process)) => {
            claude_workspace_binding(Path::new(&root), epoch, credential, &process)?
        }
        None => None,
    };
    Ok(db.query_row(
        "SELECT json_object('generation_id',g.id,'native_session_id',s.native_session_id,
             'resume_count',s.resume_count,'prior_epoch',ri.prior_transcript_epoch,
             'capability_key',s.capability_key,'start_event',start.id,'submit_event',submit.id,
             'release_event',released.id,'result_id',?3,'role',g.role,'provider',s.provider,'resume_invocation_id',ri.id)
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN role_credentials rc ON rc.role_generation_id=g.id AND rc.id=?4 AND rc.revoked_at IS NULL
         LEFT JOIN resume_invocations ri ON ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
         JOIN hook_events start ON start.session_id=s.id AND start.role_generation_id=g.id
           AND start.provider=s.provider AND start.native_session_id=s.native_session_id
           AND start.event_name='SessionStart' AND start.provenance_state='managed_process_group_untrusted_payload'
         JOIN hook_events submit ON submit.session_id=s.id AND submit.role_generation_id=g.id
           AND submit.provider=s.provider AND submit.native_session_id=s.native_session_id
           AND submit.provenance_state=start.provenance_state AND submit.rowid>start.rowid
           AND submit.event_name=CASE s.provider WHEN 'agy' THEN 'PreInvocation' ELSE 'UserPromptSubmit' END
         LEFT JOIN hook_events released ON s.provider='agy' AND released.provider=s.provider
           AND released.session_id=s.id AND released.role_generation_id=g.id
           AND released.native_session_id=s.native_session_id AND released.event_name='PreInvocation'
           AND released.provenance_state=submit.provenance_state AND released.peer_process_group_id=submit.peer_process_group_id
           AND released.rowid>COALESCE(ri.hook_event_boundary_rowid,s.initial_hook_event_boundary_rowid)
           AND released.rowid>start.rowid AND released.rowid<submit.rowid
           AND json_extract(released.payload_json,'$.epoch')=s.transcript_epoch
           AND json_extract(released.payload_json,'$.matched')=1
           AND released.peer_pid>0 AND TRIM(released.peer_start_marker)!=''
           AND json_extract(released.payload_json,'$.task_release')=1
           AND json_extract(released.payload_json,'$.invocationNum')=0
           AND json_extract(released.payload_json,'$.released_input_hash')=json_extract(submit.payload_json,'$.input_hash')
         WHERE s.id=?1 AND s.transcript_epoch=?2 AND s.status='running' AND g.status='running'
           AND s.launch_state='started' AND s.process_identity_json IS NOT NULL AND s.native_session_id!=''
           AND s.native_identity_source='managed_descendant_hook_unverified'
           AND submit.peer_process_group_id=json_extract(s.process_identity_json,'$.process_group_id')
           AND start.rowid>s.initial_hook_event_boundary_rowid
           AND ((s.provider!='agy' AND start.peer_process_group_id=submit.peer_process_group_id
                AND start.rowid>COALESCE(ri.hook_event_boundary_rowid,s.initial_hook_event_boundary_rowid))
             OR (s.provider='agy' AND released.id IS NOT NULL
               AND start.peer_pid>0 AND start.peer_process_group_id>0 AND TRIM(start.peer_start_marker)!=''
               AND submit.peer_pid>0 AND submit.peer_process_group_id>0 AND TRIM(submit.peer_start_marker)!=''
               AND json_extract(submit.payload_json,'$.matched')=1
               AND json_extract(submit.payload_json,'$.active_turn')=1
               AND json_extract(submit.payload_json,'$.epoch')=s.transcript_epoch
               AND json_extract(submit.payload_json,'$.task_accepted')=1
               AND json_extract(start.payload_json,'$.matched')=1
               AND ((s.resume_count=0 AND start.peer_process_group_id=submit.peer_process_group_id
                      AND json_extract(start.payload_json,'$.epoch')=s.transcript_epoch)
                 OR (s.resume_count>0 AND json_extract(ri.prior_exit_json,'$.process_group_quiescent')=1
                   AND EXISTS(SELECT 1 FROM resume_invocations first
                     JOIN workflow_execution_boundaries origin ON origin.session_id=first.session_id
                       AND origin.role_generation_id=g.id AND origin.kind='started'
                       AND origin.transcript_epoch=first.prior_transcript_epoch
                     WHERE first.session_id=s.id AND first.resume_ordinal=1
                       AND first.capability_key=s.capability_key AND start.rowid<=first.hook_event_boundary_rowid
                       AND json_extract(start.payload_json,'$.epoch')=first.prior_transcript_epoch
                       AND start.peer_process_group_id=json_extract(origin.process_identity_json,'$.process_group_id')
                       AND NOT EXISTS(SELECT 1 FROM workflow_execution_boundary_conflicts c WHERE c.boundary_id=origin.id))
                   AND (ri.resume_ordinal=1 OR EXISTS(SELECT 1 FROM resume_invocations prior
                     WHERE prior.session_id=s.id AND prior.resume_ordinal=ri.resume_ordinal-1
                       AND prior.transcript_epoch=ri.prior_transcript_epoch AND prior.capability_key=s.capability_key))))))
           AND ((s.resume_count=0 AND ri.id IS NULL) OR (ri.resume_ordinal=s.resume_count AND ri.state='running'
             AND ri.capability_key=s.capability_key AND ri.prior_transcript_epoch!=s.transcript_epoch
             AND ri.hook_event_boundary_rowid IS NOT NULL AND ri.process_identity_json=s.process_identity_json))
           AND NOT EXISTS(SELECT 1 FROM hook_events h WHERE h.session_id=s.id
             AND h.rowid>COALESCE(ri.hook_event_boundary_rowid,s.initial_hook_event_boundary_rowid)
             AND CASE WHEN s.provider='claude' THEN
               NOT EXISTS(SELECT 1 FROM audit_events receipt
                 WHERE receipt.entity_kind='session' AND receipt.entity_id=s.id AND receipt.created_at=h.received_at
                   AND receipt.actor_kind='hook' AND receipt.actor_id=g.id AND receipt.event_code='provider.hook.received'
                   AND json_extract(receipt.detail_json,'$.hook_event_id')=h.id
                   AND json_extract(receipt.detail_json,'$.event_name')=json_extract(h.payload_json,'$.hook_event_name')
                   AND (h.event_name='UntrustedNativeEvent' OR h.event_name=json_extract(receipt.detail_json,'$.event_name'))
                   AND json_extract(receipt.detail_json,'$.first_use_binding')=?5
                   AND (h.event_name!='UserPromptSubmit' OR CASE WHEN h.id=submit.id
                     THEN json_type(receipt.detail_json,'$.first_use_followup') IS NULL
                     ELSE json_type(receipt.detail_json,'$.first_use_followup.guidance_id')='text'
                       OR EXISTS(SELECT 1 FROM audit_events keyboard
                         WHERE keyboard.id='first-use-keyboard:'||json_extract(receipt.detail_json,'$.first_use_followup.keyboard_after')
                           AND keyboard.event_code='first_use.keyboard_submitted'
                           AND keyboard.actor_kind='service' AND keyboard.actor_id=g.id
                           AND keyboard.entity_kind='session' AND keyboard.entity_id=s.id
                           AND json_extract(keyboard.detail_json,'$.transcript_epoch')=s.transcript_epoch
                           AND json_extract(keyboard.detail_json,'$.first_use_binding')=?5) END))
               OR h.provider!=s.provider OR h.role_generation_id!=g.id
               OR h.provenance_state!=start.provenance_state OR h.peer_pid<=0 OR TRIM(h.peer_start_marker)=''
               OR h.peer_process_group_id<=0 OR h.peer_process_group_id!=submit.peer_process_group_id
               OR h.native_session_id IS NOT s.native_session_id
               OR json_extract(h.payload_json,'$.session_id') IS NOT s.native_session_id
               OR json_type(h.payload_json,'$.agent_id') IS NOT NULL
               OR (json_type(h.payload_json,'$.model') IS NOT NULL
                 AND json_extract(h.payload_json,'$.model') IS NOT json_extract(s.launch_config_json,'$.model'))
               OR (json_type(h.payload_json,'$.effort') IS NOT NULL AND
                 CASE json_type(h.payload_json,'$.effort')
                   WHEN 'object' THEN json_extract(h.payload_json,'$.effort.level')
                   ELSE json_extract(h.payload_json,'$.effort')
                 END IS NOT json_extract(s.launch_config_json,'$.effort'))
               OR CASE
                 WHEN h.id=start.id THEN json_extract(h.payload_json,'$.source') IS NOT
                   CASE WHEN s.resume_count=0 THEN 'startup' ELSE 'resume' END
                 WHEN h.rowid<submit.rowid THEN 1
                 WHEN h.event_name='UserPromptSubmit' THEN h.id!=submit.id
                   AND json_type(h.payload_json,'$.prompt_id') IS NOT NULL
                   AND (json_type(h.payload_json,'$.prompt_id')!='text'
                     OR TRIM(json_extract(h.payload_json,'$.prompt_id'))=''
                     OR EXISTS(SELECT 1 FROM hook_events prior
                       WHERE prior.session_id=s.id AND prior.event_name='UserPromptSubmit'
                         AND prior.rowid>=submit.rowid AND prior.rowid<h.rowid
                         AND json_extract(prior.payload_json,'$.prompt_id')=json_extract(h.payload_json,'$.prompt_id')))
                 WHEN json_extract(h.payload_json,'$.hook_event_name')='SessionStart'
                   THEN json_extract(h.payload_json,'$.source') IS NOT 'compact'
                 ELSE COALESCE(json_extract(h.payload_json,'$.hook_event_name'),'') NOT IN
                   ('PreToolUse','PostToolUse','PostToolUseFailure','PermissionRequest','PermissionDenied',
                    'Stop','StopFailure','Notification','SessionEnd')
               END
             ELSE h.event_name='UntrustedNativeEvent' OR h.native_session_id!=s.native_session_id
               OR (h.event_name='SessionStart' AND h.id!=start.id)
               OR json_extract(h.payload_json,'$.model')!=json_extract(s.launch_config_json,'$.model')
               OR json_extract(h.payload_json,'$.effort')!=json_extract(s.launch_config_json,'$.effort')
             END)
         ORDER BY submit.rowid LIMIT 1",
        params![session,epoch,result,credential,claude_binding],|row| row.get(0),
    ).optional()?)
}

// Keep automatic review retirement and interrupted-run recovery in the coordinator.
pub(crate) fn record_unanswered(
    db: &Connection,
    session: &str,
    epoch: &str,
    now: &str,
) -> Result<()> {
    record_failure(db, session, epoch, "inconclusive", now)?;
    Ok(())
}

fn record_failure(
    db: &Connection,
    session: &str,
    epoch: &str,
    outcome: &str,
    now: &str,
) -> Result<bool> {
    let Some(id) = session_binding(db, session)? else {
        return Ok(false);
    };
    let changed = db.execute(
        "INSERT INTO first_use_observations(binding_id,session_id,transcript_epoch,outcome,observation_json,observed_at)
         SELECT ?1,s.id,s.transcript_epoch,?4,json_object('generation_id',g.id,'resume_count',s.resume_count,
             'capability_key',s.capability_key,'native_session_id',s.native_session_id),?5
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id WHERE s.id=?2 AND s.transcript_epoch=?3
         ON CONFLICT(binding_id,session_id,transcript_epoch) DO NOTHING",
        params![id,session,epoch,outcome,now],
    )?;
    Ok(changed == 1)
}

pub(crate) fn hold(
    db: &Connection,
    session: &str,
    epoch: &str,
    outcome: &str,
    now: &str,
) -> Result<()> {
    let Some((binding, attempt, task)) = db.query_row(
        "SELECT s.first_use_id,a.id,t.id FROM sessions s
         JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE s.id=?1 AND s.transcript_epoch=?2 AND s.first_use_id IS NOT NULL
           AND s.status='running' AND g.status='running' AND a.status IN ('running','needs_input','held')
           AND t.lifecycle IN ('in_progress','validation','awaiting_review') AND t.archived_at IS NULL
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)",
        params![session,epoch],
        |row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, String>(2)?)),
    ).optional()? else {
        return Ok(());
    };
    let inserted = record_failure(db, session, epoch, outcome, now)?;
    if !inserted && session_outcome(db, session)?.as_deref() != Some("observed") {
        return Ok(());
    }
    let held = db.execute(
        "UPDATE attempts SET status='needs_input',updated_at=?2 WHERE status='running' AND id=?1",
        params![attempt, now],
    )?;
    let attention = db.execute(
        "UPDATE tasks SET attention='needs_input',version=version+1,updated_at=?2
         WHERE id=?1 AND attention='none'
           AND EXISTS(SELECT 1 FROM attempts WHERE id=?3 AND status='needs_input')",
        params![task, now, attempt],
    )?;
    // After a successful report the hold itself records the change in session eligibility.
    if inserted && held == 0 && attention == 0 {
        return Ok(());
    }
    db.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         SELECT ?1,?1,'service',CASE g.role WHEN 'single_agent' THEN 'single_agent.attempt.held'
             ELSE 'attempt.attention.changed' END,'attempt',g.attempt_id,
           json_object('session_id',s.id,'role',g.role,'transcript_epoch',s.transcript_epoch,'outcome',?3,
             'attention','needs_input','role_generation_id',g.id,'first_use_id',?5,
             'reason',CASE g.role WHEN 'single_agent' THEN ?6 ELSE 'first_use_unconfirmed' END,'message',?6),?4
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id WHERE s.id=?2",
        params![uuid::Uuid::new_v4().to_string(),session,outcome,now,binding,
            "First use could not be confirmed. Review the agent settings and saved work before continuing."],
    )?;
    Ok(())
}

pub(super) fn check_runtime(
    store: &Store,
    runtime: &CapabilityRuntime,
    receipt: &CommandReceipt<'_>,
    project: &str,
    version: i64,
    role: RoleKind,
    task: Option<&str>,
    revision: Option<i64>,
) -> Result<OperationResult> {
    if task.is_some() != revision.is_some() {
        bail!("Choose the exact task and settings revision together")
    }
    let mut db = store.lock()?;
    let current: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects p WHERE p.id=?1 AND p.internal_purpose IS NULL
           AND ((?2 IS NULL AND p.version=?3) OR EXISTS(SELECT 1 FROM tasks t WHERE t.id=?2
             AND t.project_id=p.id AND t.version=?3 AND t.archived_at IS NULL AND t.lifecycle NOT IN ('done','cancelled'))))",
        params![project,task,version],|row| row.get(0),
    )?;
    if !current {
        bail!("Project or task version changed")
    }
    if let Some(task) = task {
        if crate::workflow::task_workspace_mode(&db, task)?
            != crate::domain::WorkspaceMode::IsolatedWorktree
        {
            bail!("First use cannot authorize Original folder work")
        }
    }
    let (setup, _, fixture, _, _) = runtime_fixture_scope(&db, project)?;
    let expected = runtime_source_bindings(&db, project, task)?;
    let plan =
        current_runtime_probe_plan(&db, runtime, project, task, role, revision, &fixture, None)?;
    let identity: CapabilityIdentity = serde_json::from_str(&plan.capability_identity_json)?;
    require_role_selection(&identity, &runtime.compatibility_bundles)?;
    let now = Utc::now().to_rfc3339();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(result) = lookup_trip_receipt(&tx, receipt)? {
        return Ok(result);
    }
    if runtime_source_bindings(&tx, project, task)? != expected {
        bail!("The role changed during its local check")
    }
    let id = record(
        &tx,
        &Scope {
            project,
            task,
            setup: Some(&setup),
            configuration: Some(&plan.project_config_revision_id),
            execution: None,
            configuration_hash: &plan.project_configuration_hash,
            profile: &plan.profile_hash,
            adapter: &plan.adapter_hash,
            revision,
        },
        &role.to_string(),
        &plan.capability_key,
        &json!(identity),
        &now,
    )?;
    let result = operation_result(
        receipt.operation_id,
        "first_use",
        &id,
        None,
        "first_use",
        json!({"role":role,"authority":"first_use","first_use_id":id,
            "capability_key":plan.capability_key,"fresh_call_count":0}),
    );
    persist_trip_receipt(&tx, receipt, &result)?;
    tx.commit()?;
    Ok(result)
}
