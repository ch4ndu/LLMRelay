//! Reuse paid evidence without changing the recorded probe or the requested session.
use super::{
    json_hash, service_manager_adapter, setup_adapter_hash, CapabilityIdentity, Provider, RoleKind,
    RuntimeScopeExpectation,
};
use crate::providers::{at_role_effort, shared_effort};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

// Ultra needs an exact observation even though it never shares a qualification.
pub(super) fn records_effort(identity: &CapabilityIdentity) -> bool {
    use crate::providers::codex::structured_writer;
    shared_effort(identity.provider, &identity.model, &identity.effort)
        || (identity.provider == Provider::Codex
            && identity.model == structured_writer::MODEL
            && identity.effort == "ultra"
            && identity.executable_version == structured_writer::ULTRA_VERSION
            && identity.security_policy["transport"] == structured_writer::TRIP_TRANSPORT)
}

/// A managed hook can corroborate the selected effort or contradict it.
/// It cannot select a profile or authorize reuse on its own.
pub(crate) fn reported_effort(
    db: &Connection,
    session: &str,
    generation: &str,
    identity: &CapabilityIdentity,
) -> Result<Option<String>> {
    if !records_effort(identity) {
        return Ok(None);
    }
    let mut query = db.prepare(
        "SELECT DISTINCT COALESCE(json_extract(h.payload_json,'$.effort.level'),
                                   json_extract(h.payload_json,'$.effort'))
         FROM hook_events h JOIN sessions s ON h.session_id=s.id
         WHERE s.id=?1 AND s.role_generation_id=?2 AND s.provider=?3
           AND h.role_generation_id=s.role_generation_id AND h.provider=s.provider
           AND h.native_session_id=s.native_session_id
           AND json_extract(h.payload_json,'$.effort') IS NOT NULL",
    )?;
    let mut reported = None;
    for value in query.query_map(
        params![session, generation, identity.provider.to_string()],
        |row| row.get::<_, String>(0),
    )? {
        let value = value?;
        anyhow::ensure!(
            value == identity.effort,
            "The provider reported a different effort for this role."
        );
        reported = Some(value);
    }
    Ok(reported)
}

fn built_in_adapter(provider: Provider, name: &str, hash: &str) -> Result<bool> {
    let adapter = if name == "agentpane_service_native_manager" {
        service_manager_adapter(provider)
    } else if name == format!("agentpane_{provider}") {
        json!({"adapter":name,"definition":{"provider":provider,"kind":"native-agent",
            "capabilities":{"read_only":true,"workspace_write":true,"resume":true,"fresh_session":true}}})
    } else {
        return Ok(false);
    };
    Ok(json_hash(&adapter)? == hash)
}

pub(super) fn effort_only(tested: &Value, requested: &Value) -> bool {
    let (Some(name), Some(model), Some(old), Some(new)) = (
        tested["provider"].as_str(),
        tested["model"].as_str(),
        tested["effort"].as_str(),
        requested["effort"].as_str(),
    ) else {
        return false;
    };
    let Ok(provider) = name.parse::<Provider>() else {
        return false;
    };
    if old == new || !shared_effort(provider, model, old) || !shared_effort(provider, model, new) {
        return false;
    }
    let mut changed = tested.clone();
    changed["effort"] = new.into();
    changed == *requested
}

fn only_team_effort_changed(old: &Value, new: &Value) -> bool {
    if old == new || new["workflow_storage"] != "application" {
        return false;
    }
    let mut adjusted = old.clone();
    if effort_only(&old["host_manager"], &new["host_manager"]) {
        adjusted["host_manager"] = new["host_manager"].clone();
    }
    for role in super::APP_ROLES {
        if role != "manager"
            && new["roles"][role]["profile"] == role
            && effort_only(&old["profiles"][role], &new["profiles"][role])
        {
            adjusted["profiles"][role] = new["profiles"][role].clone();
        }
    }
    adjusted == *new
}

/// Keep a reference to the original published project probe, never a copy of
/// its proof. A future withdrawal, replacement or missing scope still wins.
pub(super) fn link_previous_runtime(
    db: &Connection,
    project: &str,
    setup: &str,
    preflight: &str,
) -> Result<String> {
    let pair = db.query_row(
        "SELECT old.id,old.proposal_json,new.proposal_json,r.id,r.configuration_hash,r.preflight_json
         FROM trip_project_state s JOIN trip_setup_operations new ON new.id=s.setup_operation_id
         JOIN trip_setup_operations old ON old.id=new.supersedes_setup_operation_id
         JOIN trip_config_revisions r ON r.id=s.active_config_revision_id
         WHERE s.project_id=?1 AND new.id=?2 AND new.project_id=?1 AND old.project_id=?1 AND r.project_id=?1
           AND old.state='activated' AND r.state='activated' AND old.fixture_project_id=new.fixture_project_id
           AND old.guidance_base_revision IS new.guidance_base_revision AND old.guidance_hash IS new.guidance_hash
           AND r.source_hash=?3 AND r.overlay_hash=?4
           AND (SELECT COUNT(*) FROM trip_setup_proof_reuse WHERE setup_operation_id=new.id)=?5",
        params![project,setup,super::source_hash(),super::overlay_hash(),super::APP_ROLES.len()],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?)),
    ).optional()?;
    let Some((previous, old, new, revision, hash, checks)) = pair else {
        return Ok(preflight.into());
    };
    let old: Value = serde_json::from_str(&old)?;
    let new: Value = serde_json::from_str(&new)?;
    if !only_team_effort_changed(&old, &new) {
        return Ok(preflight.into());
    }
    let mut rows: Vec<Value> = serde_json::from_str(preflight)?;
    let checked: Vec<Value> = serde_json::from_str(&checks)?;
    for row in &mut rows {
        let Some(role) = row["role"].as_str() else {
            continue;
        };
        let adapter_hash = setup_adapter_hash(db, setup, role)?;
        let profile = runtime_profile(&old, role);
        let profile_hash = json_hash(&profile)?;
        let requested = runtime_profile(&new, role);
        if requested != profile && !effort_only(&profile, &requested) {
            continue;
        }
        let binding = db.query_row(
            "SELECT p.capability_id,p.capability_key FROM trip_runtime_probes p
             JOIN trip_runtime_admissions a ON a.id=p.admission_id
             JOIN capabilities c ON c.id=p.capability_id AND c.config_hash=p.capability_key
             WHERE a.project_id=?1 AND a.task_id IS NULL AND p.role=?2 AND p.settings_revision IS NULL
               AND p.state='published' AND p.project_config_revision_id=?3 AND p.project_configuration_hash=?4
               AND p.profile_hash=?5 AND p.adapter_hash=?6 AND c.status='supported' AND c.mode='interactive_pty'
             ORDER BY p.rowid DESC LIMIT 1",
            params![project,role,revision,hash,profile_hash,adapter_hash],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)),
        ).optional()?;
        if let Some((id, key)) = binding {
            row["qualification_source"] = json!({"setup_operation_id":previous,"revision":revision,
                "configuration_hash":hash,"profile_hash":profile_hash,"effort":profile["effort"],
                "capability_id":id,"capability_key":key});
        } else if let Some(source) = checked
            .iter()
            .find(|v| v["role"] == role)
            .and_then(|v| v.get("qualification_source"))
        {
            row["qualification_source"] = source.clone();
        }
        if row.get("qualification_source").is_some() {
            row["requested_profile_hash"] = json_hash(&requested)?.into();
            row["requested_setup"] = setup.into();
        }
    }
    Ok(serde_json::to_string(&rows)?)
}

fn runtime_profile(proposal: &Value, role: &str) -> Value {
    if role == "manager" {
        let manager = &proposal["host_manager"];
        json!({"adapter":"agentpane_service_native_manager","provider":manager["provider"],
            "model":manager["model"],"effort":manager["effort"],"authority":"read-only","session":"retained"})
    } else {
        let name = proposal["roles"][role]["profile"]
            .as_str()
            .unwrap_or_default();
        proposal["profiles"][name].clone()
    }
}

/// Mark the original project probes covered by an activated effort edit.
/// This is a display hint. Runtime admission still checks the full live scope.
pub(super) fn mark_project_reuse(
    db: &Connection,
    project: &str,
    setup: &str,
    admissions: &mut [Value],
) -> Result<()> {
    let active = db.query_row(
        "SELECT r.id,r.configuration_hash,r.preflight_json FROM trip_project_state s
         JOIN trip_config_revisions r ON r.id=s.active_config_revision_id AND r.project_id=s.project_id
         WHERE s.project_id=?1 AND r.state='activated'
           AND EXISTS(SELECT 1 FROM json_each(r.preflight_json)
                      WHERE CASE WHEN type='object' THEN json_extract(value,'$.requested_setup')=?2 ELSE 0 END)",
        params![project,setup],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)),
    ).optional()?;
    let Some((revision, hash, preflight)) = active else {
        return Ok(());
    };
    let checks: Vec<Value> = serde_json::from_str(&preflight)?;
    for admission in admissions {
        if admission["project_id"] != project || !admission["task_id"].is_null() {
            continue;
        }
        let Some(probes) = admission["probes"].as_array_mut() else {
            continue;
        };
        for probe in probes {
            let mut matches = checks.iter().filter(|c| c["role"] == probe["role"]);
            let Some(check) = matches.next() else {
                continue;
            };
            if matches.next().is_some()
                || check["requested_setup"] != setup
                || probe["verified_origin"] != true
                || check["qualification_source"]["setup_operation_id"]
                    != probe["setup_operation_id"]
                || !source_matches_probe(check, probe)?
            {
                continue;
            }
            probe["carried_to"] = json!({"setup_operation_id":setup,"revision":revision,
                "configuration_hash":hash,"profile_hash":check["requested_profile_hash"],
                "effort":check["requested_effort"]});
        }
    }
    Ok(())
}

fn source_matches_probe(check: &Value, probe: &Value) -> Result<bool> {
    let source = &check["qualification_source"];
    let profile = &probe["profile"];
    if !source.is_object()
        || !profile.is_object()
        || !check["requested_effort"].is_string()
        || probe["state"] != "published"
        || probe["qualification_contract"] != "functional-v2"
        || !probe["settings_revision"].is_null()
        || source["revision"] != probe["project_config_revision_id"]
        || source["configuration_hash"] != probe["project_configuration_hash"]
        || source["capability_id"] != probe["capability_id"]
        || source["capability_key"] != probe["capability_key"]
        || source["profile_hash"] != probe["profile_hash"]
        || source["effort"] != profile["effort"]
        || json_hash(profile)? != source["profile_hash"]
    {
        return Ok(false);
    }
    let mut requested = profile.clone();
    requested["effort"] = check["requested_effort"].clone();
    if requested != *profile {
        let Some(provider) = profile["provider"].as_str().and_then(|p| p.parse().ok()) else {
            return Ok(false);
        };
        if !effort_only(profile, &requested)
            || !built_in_adapter(
                provider,
                probe["adapter"].as_str().unwrap_or_default(),
                probe["adapter_hash"].as_str().unwrap_or_default(),
            )?
        {
            return Ok(false);
        }
    }
    Ok(json_hash(&requested)? == check["requested_profile_hash"])
}

pub(super) fn project_source(
    db: &Connection,
    project: &str,
    revision: &str,
    role: RoleKind,
) -> Result<Option<Value>> {
    let raw: Option<String> = db.query_row(
        "SELECT json_set(json_extract(entry.value,'$.qualification_source'),
                '$.requested_setup',json_extract(entry.value,'$.requested_setup'),
                '$.requested_profile_hash',json_extract(entry.value,'$.requested_profile_hash'),
                '$.requested_effort',json_extract(entry.value,'$.requested_effort'),
                '$.requested_configuration_hash',r.configuration_hash) FROM trip_config_revisions r,
         json_each(r.preflight_json) entry WHERE r.project_id=?1 AND r.id=?2 AND r.state='activated'
           AND json_extract(entry.value,'$.role')=?3 AND json_type(entry.value,'$.qualification_source')='object'",
        params![project,revision,role.to_string()],|r| r.get(0),
    ).optional()?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}

/// An explicit per-task selection still needs its own activation. It may
/// refer to the project's qualification only if effort is the sole change.
pub(super) fn reused_scope<'a>(
    db: &Connection,
    expected: &RuntimeScopeExpectation<'_>,
    id: &str,
    scopes: &'a [Value],
) -> Result<Option<&'a Value>> {
    let identity: CapabilityIdentity =
        serde_json::from_value(expected.capability_identity.clone())?;
    let mut project = *expected;
    let base;
    let selected;
    if expected.task_id.is_some() {
        if expected.source != "task_override"
            || expected.settings_revision.is_none()
            || !shared_effort(identity.provider, &identity.model, &identity.effort)
            || !built_in_adapter(
                identity.provider,
                expected.adapter_name,
                expected.adapter_hash,
            )?
        {
            return Ok(None);
        }
        base = super::project_runtime_profile(db, expected.project_id, expected.role)?.0;
        let mut requested = base.profile_json.clone();
        requested["effort"] = identity.effort.clone().into();
        if base.adapter_hash != expected.adapter_hash
            || base.project_config_revision_id != expected.project_config_revision_id
            || base.project_configuration_hash != expected.project_configuration_hash
            || !effort_only(&base.profile_json, &requested)
            || json_hash(&requested)? != expected.profile_hash
        {
            return Ok(None);
        }
        let Some(previous) = at_role_effort(&identity, &base.config.effort) else {
            return Ok(None);
        };
        selected = serde_json::to_value(previous)?;
        project = RuntimeScopeExpectation {
            source: "project_default",
            task_id: None,
            settings_revision: None,
            profile_hash: &base.profile_hash,
            capability_identity: &selected,
            ..project
        };
        if let Some(scope) = find_scope(scopes, &project) {
            return Ok(Some(scope));
        }
    }
    let Some(source) = project_source(
        db,
        project.project_id,
        project.project_config_revision_id,
        project.role,
    )?
    else {
        return Ok(None);
    };
    if project.source != "project_default"
        || source["capability_id"] != id
        || source["capability_key"] != project.capability_key
        || source["requested_setup"] != project.setup_operation_id
        || source["requested_profile_hash"] != project.profile_hash
        || source["requested_configuration_hash"] != project.project_configuration_hash
        || source["requested_effort"] != project.capability_identity["effort"]
    {
        return Ok(None);
    }
    let tested = if source["effort"] == identity.effort {
        expected.capability_identity.clone()
    } else {
        if !built_in_adapter(
            identity.provider,
            project.adapter_name,
            project.adapter_hash,
        )? {
            return Ok(None);
        }
        let Some(previous) =
            at_role_effort(&identity, source["effort"].as_str().unwrap_or_default())
        else {
            return Ok(None);
        };
        serde_json::to_value(previous)?
    };
    let previous = RuntimeScopeExpectation {
        setup_operation_id: source["setup_operation_id"].as_str().unwrap_or_default(),
        project_config_revision_id: source["revision"].as_str().unwrap_or_default(),
        project_configuration_hash: source["configuration_hash"].as_str().unwrap_or_default(),
        profile_hash: source["profile_hash"].as_str().unwrap_or_default(),
        capability_identity: &tested,
        ..project
    };
    Ok(find_scope(scopes, &previous))
}

pub(super) fn find_scope<'a>(
    scopes: &'a [Value],
    expected: &RuntimeScopeExpectation<'_>,
) -> Option<&'a Value> {
    scopes
        .iter()
        .find(|scope| super::runtime_scope_matches(scope, expected))
}

/// Both selection rows are immutable. Check the original receipt directly even
/// when the user has gone through several revisions of the team.
pub(super) fn receipt_covers(
    db: &Connection,
    setup: &str,
    role: &str,
    hash: &str,
    receipt: &str,
) -> Result<bool> {
    let row = db.query_row(
        "SELECT s.profile_json,t.profile_json,r.profile_hash,r.capability_identity_json,r.adapter_hash
         FROM trip_preflight_receipts r
         JOIN trip_setup_operations old ON old.id=r.setup_operation_id AND old.project_id=r.project_id
         JOIN trip_setup_operations new ON new.id=?1 AND new.project_id=r.project_id
           AND new.fixture_project_id=old.fixture_project_id
         JOIN trip_setup_profile_selections s ON s.setup_operation_id=old.id AND s.role=r.role
           AND s.selection_state='selected' AND s.profile_hash=r.profile_hash
         JOIN trip_setup_profile_selections t ON t.setup_operation_id=new.id AND t.role=r.role
           AND t.selection_state='selected' AND t.profile_hash=?3
         WHERE r.id=?4 AND r.role=?2 AND r.result='success'
           AND r.capability_identity_json IS NOT NULL AND r.adapter_hash IS NOT NULL",
        params![setup,role,hash,receipt], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,
            r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?)),
    ).optional()?;
    let Some((tested, requested, previous, raw, adapter)) = row else {
        return Ok(false);
    };
    if setup_adapter_hash(db, setup, role)? != adapter {
        return Ok(false);
    }
    if previous == hash {
        return Ok(tested == requested);
    }
    if super::sha256(tested.as_bytes()) != previous || super::sha256(requested.as_bytes()) != hash {
        return Ok(false);
    }
    let tested: Value = serde_json::from_str(&tested)?;
    let requested: Value = serde_json::from_str(&requested)?;
    let identity: CapabilityIdentity = serde_json::from_str(&raw)?;
    let name = if role == "manager" {
        "agentpane_service_native_manager"
    } else {
        tested["adapter"].as_str().unwrap_or_default()
    };
    Ok(effort_only(&tested, &requested)
        && tested["provider"] == identity.provider.to_string()
        && tested["model"] == identity.model
        && tested["effort"] == identity.effort
        && identity.role.to_string() == role
        && built_in_adapter(identity.provider, name, &adapter)?
        && at_role_effort(&identity, requested["effort"].as_str().unwrap_or_default()).is_some())
}

#[cfg(test)]
pub(super) fn test_reviewed_change(
    db: &Connection,
    plan: &super::RuntimeProbePlan,
    identity: &CapabilityIdentity,
    scope: &Value,
    key: &str,
) -> Result<()> {
    let raw: String = db.query_row(
        "SELECT proposal_json FROM trip_setup_operations WHERE id='setup'",
        [],
        |r| r.get(0),
    )?;
    let mut old: Value = serde_json::from_str(&raw)?;
    old["workflow_storage"] = "application".into();
    let mut new = old.clone();
    new["host_manager"]["effort"] = "medium".into();
    assert!(only_team_effort_changed(&old, &new));
    for path in [
        "/host_manager/model",
        "/profiles/writer/authority",
        "/profiles/reader/session",
        "/profiles/reader/service_tier",
        "/adapters/adapters/claude/kind",
        "/verification/focused",
    ] {
        let mut changed = new.clone();
        *changed.pointer_mut(path).unwrap() = "different".into();
        assert!(!only_team_effort_changed(&old, &changed), "{path}");
    }
    db.execute(
        "UPDATE trip_setup_operations SET proposal_json=?1 WHERE id='setup'",
        [old.to_string()],
    )?;
    db.execute("INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,state,target_inventory_json,
         proposal_json,created_at,updated_at,supersedes_setup_operation_id)
         SELECT 'next',project_id,fixture_project_id,'applying',target_inventory_json,?1,created_at,updated_at,id
         FROM trip_setup_operations WHERE id='setup'",[new.to_string()])?;
    db.execute(
        "UPDATE trip_project_state SET setup_operation_id='next' WHERE project_id='p'",
        [],
    )?;
    let mut manager = plan.config.clone();
    manager.effort = "medium".into();
    let next_hash = json_hash(&manager)?;
    db.execute(
        "INSERT INTO trip_setup_profile_selections SELECT 'next',role,selection_state,
        CASE WHEN role='manager' THEN ?1 ELSE profile_json END,
        CASE WHEN role='manager' THEN ?2 ELSE profile_hash END,selected_at
        FROM trip_setup_profile_selections WHERE setup_operation_id='setup'",
        params![serde_json::to_string(&manager)?, next_hash],
    )?;
    db.execute("INSERT INTO trip_preflight_receipts(id,project_id,setup_operation_id,profile_id,profile_hash,provider,
        role,authority,session_mode,generation_id,result,model_evidence,evidence_json,created_at,
        capability_key,capability_identity_json,adapter_hash)
        SELECT role,'p','setup',role,profile_hash,'claude',role,'read-only','retained',role,'success','test','{}','now',?1,?2,?3
        FROM trip_setup_profile_selections WHERE setup_operation_id='setup'",params![key,serde_json::to_string(identity)?,plan.adapter_hash])?;
    assert!(receipt_covers(
        db, "next", "manager", &next_hash, "manager"
    )?);
    assert!(!receipt_covers(
        db, "next", "manager", &next_hash, "explorer"
    )?);
    db.execute(
        "INSERT INTO trip_setup_proof_reuse SELECT 'next',role,profile_hash,role,'now'
        FROM trip_setup_profile_selections WHERE setup_operation_id='next'",
        [],
    )?;
    let revision = super::insert_config_revision(
        db,
        "p",
        "next",
        &serde_json::from_value(new)?,
        "now",
        r#"[{"role":"manager","requested_effort":"medium","tested_effort":"high"}]"#,
    )?;
    let receipts: String = db.query_row(
        "SELECT preflight_json FROM trip_config_revisions WHERE id=?1",
        [&revision],
        |row| row.get(0),
    )?;
    let saved: Value = serde_json::from_str(&receipts)?;
    assert_eq!(
        saved[0]["qualification_source"]["capability_id"],
        "ordinary-proof"
    );
    let projected = at_role_effort(identity, "medium").unwrap();
    let selected = serde_json::to_value(&projected)?;
    let mut profile = plan.profile_json.clone();
    profile["effort"] = "medium".into();
    let medium_hash = json_hash(&profile)?;
    let current_hash: String = db.query_row(
        "SELECT configuration_hash FROM trip_config_revisions WHERE id=?1",
        [&revision],
        |r| r.get(0),
    )?;
    let mut expected = RuntimeScopeExpectation {
        project_id: "p",
        task_id: None,
        role: RoleKind::Manager,
        settings_revision: None,
        source: "project_default",
        profile_hash: &medium_hash,
        project_config_revision_id: &revision,
        project_configuration_hash: &current_hash,
        adapter_name: &plan.adapter_name,
        adapter_hash: &plan.adapter_hash,
        capability_key: key,
        capability_identity: &selected,
        setup_operation_id: "next",
        fixture_project_id: "runtime-fixture",
        fixture_repository_identity: "fixture-identity",
        fixture_root_hash: scope["fixture_root_hash"].as_str().unwrap(),
    };
    let scopes = std::slice::from_ref(scope);
    assert!(find_scope(scopes, &expected).is_none());
    let task = RuntimeScopeExpectation {
        task_id: Some("t"),
        settings_revision: Some(2),
        source: "task_override",
        setup_operation_id: "setup",
        project_config_revision_id: &plan.project_config_revision_id,
        project_configuration_hash: &plan.project_configuration_hash,
        ..expected
    };
    assert_eq!(
        reused_scope(db, &task, "ordinary-proof", scopes)?,
        Some(scope)
    );
    assert_eq!(
        reused_scope(db, &expected, "ordinary-proof", scopes)?,
        Some(scope)
    );
    let changed = RuntimeScopeExpectation {
        profile_hash: "wrong",
        ..expected
    };
    assert!(reused_scope(db, &changed, "ordinary-proof", scopes)?.is_none());
    assert!(reused_scope(db, &expected, "another-proof", scopes)?.is_none());
    expected.fixture_project_id = "unrelated";
    assert!(reused_scope(db, &expected, "ordinary-proof", scopes)?.is_none());
    expected.fixture_project_id = "runtime-fixture";
    expected.adapter_hash = "changed";
    assert!(reused_scope(db, &expected, "ordinary-proof", scopes)?.is_none());

    db.execute(
        "UPDATE trip_project_state SET active_config_revision_id=?1 WHERE project_id='p'",
        [&revision],
    )?;
    let mut admissions = super::runtime_admission_rows(db, "p", None)?;
    let original = admissions[0]["probes"][0].clone();
    assert!(source_matches_probe(&saved[0], &original)?);
    mark_project_reuse(db, "p", "setup", &mut admissions)?;
    assert!(admissions[0]["probes"][0]["carried_to"].is_null());
    mark_project_reuse(db, "p", "next", &mut admissions)?;
    let probe = &admissions[0]["probes"][0];
    assert_eq!(probe["profile"], original["profile"]);
    assert_eq!(probe["profile"]["effort"], "high");
    assert_eq!(probe["carried_to"]["effort"], "medium");
    assert_eq!(probe["carried_to"]["revision"], revision);
    assert_eq!(probe["carried_to"]["profile_hash"], medium_hash);
    for field in [
        "profile_hash",
        "capability_key",
        "capability_id",
        "settings_revision",
        "adapter_hash",
        "qualification_contract",
        "state",
    ] {
        let mut changed = original.clone();
        changed[field] = "different".into();
        assert!(!source_matches_probe(&saved[0], &changed)?, "{field}");
    }
    Ok(())
}
