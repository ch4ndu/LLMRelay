//! Persisted project checks for user task intake. Queueing and launch still
//! validate the current executable, account, task scope and permissions.
use super::{admission_scope_hash, writer_profile_revision};
use crate::domain::{
    ReadyWriter, TaskWorkflowSelectionInput, TeamPresetReference, TripTeamInput, WorkflowFamily,
};
use anyhow::{bail, Result};
use rusqlite::Connection;

pub(super) fn ready_writers(
    db: &Connection,
    project: &str,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<Vec<ReadyWriter>> {
    let mut query = db.prepare(
        "SELECT a.profile_revision_id,a.execution_config_revision_id,a.prepared_scope_hash,c.content_hash,a.id
         FROM profile_admissions a
         JOIN agent_profile_revisions r ON r.id=a.profile_revision_id
         JOIN agent_profiles p ON p.id=r.profile_id AND p.project_id=a.project_id
         JOIN execution_config_revisions c ON c.id=a.execution_config_revision_id AND c.project_id=a.project_id
         WHERE a.project_id=?1 AND a.state='activated' AND r.purpose='workspace_writer'
           AND p.current_revision_id=r.id AND a.policy_hash=r.policy_hash AND a.adapter_hash=r.adapter_hash
           AND a.capability_key IS NOT NULL AND (a.proof_hash IS NOT NULL OR a.first_use_id IS NOT NULL)
         ORDER BY a.activated_at DESC,a.rowid DESC",
    )?;
    let rows = query.query_map([project], |row| {
        Ok((
            ReadyWriter {
                profile_revision_id: row.get(0)?,
                execution_config_revision_id: row.get(1)?,
            },
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    let mut ready = Vec::new();
    for row in rows {
        let (writer, saved_scope, config_hash, admission) = row?;
        if super::activated_writer_identity(db, bundles, &admission)?.is_none() {
            continue;
        }
        let profile = match writer_profile_revision(db, project, &writer.profile_revision_id) {
            Ok(profile) => profile,
            Err(error) if error.is::<rusqlite::Error>() => return Err(error),
            Err(_) => continue,
        };
        let scope = admission_scope_hash(
            db,
            project,
            &writer.profile_revision_id,
            &profile,
            &writer.execution_config_revision_id,
            &config_hash,
        )?;
        if saved_scope == scope {
            ready.push(writer);
        }
    }
    Ok(ready)
}

pub(crate) fn require_selection(
    db: &Connection,
    project: &str,
    selection: Option<&TaskWorkflowSelectionInput>,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<()> {
    if let Some(choice) = selection.filter(|s| s.family == WorkflowFamily::SingleAgent) {
        if !ready_writers(db, project, bundles)?.iter().any(|writer| {
            Some(&writer.profile_revision_id) == choice.profile_revision_id.as_ref()
                && Some(&writer.execution_config_revision_id)
                    == choice.execution_config_revision_id.as_ref()
        }) {
            bail!("Finish Single agent in Project setup before adding a task with this agent.")
        }
    } else {
        let roles = selection
            .and_then(|s| s.trip_team.as_ref())
            .map(|team| serde_json::to_value(&team.roles))
            .transpose()?;
        require_trip_roles(
            db,
            project,
            roles.as_ref().unwrap_or(&serde_json::Value::Null),
            bundles,
        )?;
    }
    Ok(())
}

pub(super) fn active_team(db: &Connection, project: &str) -> Result<TripTeamInput> {
    let raw: String = db.query_row(
        "SELECT json_extract(settings_json,'$.roles') FROM projects WHERE id=?1 AND internal_purpose IS NULL",
        [project], |row| row.get(0),
    )?;
    Ok(TripTeamInput {
        roles: serde_json::from_str(&raw)?,
        preset: None,
    })
}

/// Drafts may omit roles to inherit the project defaults. Any supplied
/// choices, including a saved recipe, must match the checked project team.
pub(crate) fn require_trip_roles(
    db: &Connection,
    project: &str,
    roles: &serde_json::Value,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<()> {
    if !crate::trip::project_team_ready(db, project, bundles)? {
        bail!("Finish TRIP in Project setup before adding a team task.")
    }
    if !roles.is_null() && !matches_team(db, project, roles)? {
        bail!("This team differs from the checked team. Choose the current team or update Project setup.")
    }
    Ok(())
}

pub(crate) fn matches_team(
    db: &Connection,
    project: &str,
    roles: &serde_json::Value,
) -> Result<bool> {
    let active = active_team(db, project)?;
    let Some(choices) = roles.as_object() else {
        return Ok(false);
    };
    for (role, choice) in choices {
        if role == "_preset" {
            // Display provenance never substitutes for a role or a check.
            validate_preset(&serde_json::from_value(choice.clone())?)?;
            continue;
        }
        if active.roles.get(role) != Some(&serde_json::from_value(choice.clone())?) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn validate_preset(preset: &TeamPresetReference) -> Result<()> {
    if uuid::Uuid::parse_str(&preset.id).is_err()
        || preset.name.trim().is_empty()
        || preset.name.chars().count() > 100
        || preset.name.chars().any(char::is_control)
        || preset.revision == 0
    {
        bail!("Choose a saved team revision or update the team in Project setup.")
    }
    Ok(())
}
