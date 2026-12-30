//! Persisted project checks for user task intake. Queueing and launch still
//! validate the current executable, account, task scope and permissions.
use super::{admission_scope_hash, json_hash, writer_profile_revision};
use crate::domain::{
    ReadyWriter, TaskWorkflowSelectionInput, TeamPresetReference, TripTeamInput, WorkflowFamily,
};
use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

struct SavedWriters {
    ready: Vec<ReadyWriter>,
    held: Vec<(ReadyWriter, anyhow::Error)>,
}

pub(super) fn ready_writers(
    db: &Connection,
    project: &str,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<Vec<ReadyWriter>> {
    Ok(saved_writers(db, project, bundles)?.ready)
}

fn saved_writers(
    db: &Connection,
    project: &str,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<SavedWriters> {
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
    let mut writers = SavedWriters {
        ready: Vec::new(),
        held: Vec::new(),
    };
    for row in rows {
        let (writer, saved_scope, config_hash, admission) = row?;
        match super::activated_writer_identity(db, bundles, &admission) {
            Ok(Some(_)) => {}
            Ok(None) => continue,
            Err(error) if error.is::<super::WriterProfileHeld>() => {
                writers.held.push((writer, error));
                continue;
            }
            Err(error) => return Err(error),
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
            writers.ready.push(writer);
        }
    }
    Ok(writers)
}

pub(crate) fn require_selection(
    db: &Connection,
    project: &str,
    selection: Option<&TaskWorkflowSelectionInput>,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<()> {
    if let Some(choice) = selection.filter(|s| s.family == WorkflowFamily::SingleAgent) {
        let selected = |writer: &ReadyWriter| {
            Some(&writer.profile_revision_id) == choice.profile_revision_id.as_ref()
                && Some(&writer.execution_config_revision_id)
                    == choice.execution_config_revision_id.as_ref()
        };
        let writers = saved_writers(db, project, bundles)?;
        if !writers.ready.iter().any(selected) {
            if let Some((_, reason)) = writers
                .held
                .into_iter()
                .find(|(writer, _)| selected(writer))
            {
                return Err(reason);
            }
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

pub(super) fn trip_selection_hash(
    mode: crate::domain::WorkspaceMode,
    parallel: bool,
) -> Result<String> {
    let mut selected = serde_json::json!({"family": WorkflowFamily::Trip});
    if !mode.is_isolated_worktree() {
        selected["workspace_mode"] = serde_json::to_value(mode)?;
    }
    if parallel {
        selected["allow_parallel"] = true.into();
    }
    json_hash(&selected)
}

// Capture the checked TRIP default at creation. A missing selection on an
// imported or edited task must never silently resolve to today's default.
pub(crate) fn pin_default_trip(tx: &Transaction<'_>, task: &str, now: &str) -> Result<()> {
    let hash = trip_selection_hash(crate::domain::WorkspaceMode::IsolatedWorktree, false)?;
    tx.execute(
        "INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,
             admission_state,created_at,updated_at) VALUES(?1,'trip',1,?2,'draft',?3,?3)",
        params![task, hash, now],
    )?;
    Ok(())
}

pub(crate) fn require_trip_choice(db: &Connection, project: &str, task: &str) -> Result<()> {
    let selection: Option<String> = db
        .query_row(
            "SELECT selection_hash FROM task_workflow_selections WHERE task_id=?1
          AND family='trip' AND preset='single_agent' AND reviewer_profile_revision_id IS NULL",
            [task],
            |row| row.get(0),
        )
        .optional()?;
    let expected = trip_selection_hash(
        super::task_workspace_mode(db, task)?,
        super::task_allows_parallel(db, task)?,
    )?;
    if selection.as_ref() != Some(&expected) {
        bail!("Choose an agent or TRIP team and review the work location before queuing this task.")
    }
    if !crate::trip::active_team_checks(db, project)? {
        bail!("Review the active team and its checks in Project setup before queuing this task.")
    }
    if let Some(reason) = super::task_execution_retirement_problem(db, task)? {
        bail!("{reason}")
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
