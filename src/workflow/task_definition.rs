use super::{
    ensure_preset_definition, execution_configuration_hash, insert_task_rows, project_setup,
    require_task_state, result, selection_hash, start, validate_preset_profiles,
    writer_profile_revision, TaskDraft, MAX_EXECUTION_CHECKS,
};
use crate::domain::OperationResult;
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::collections::HashSet;

pub(super) fn create_task_draft(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    operation_id: &str,
    draft: TaskDraft<'_>,
    now: &str,
) -> Result<OperationResult> {
    use crate::domain::WorkflowFamily;

    let (settings, default_family): (String, String) = tx
        .query_row(
            "SELECT p.settings_json,COALESCE(d.family,'trip') FROM projects p
             LEFT JOIN project_workflow_defaults d ON d.project_id=p.id
             WHERE p.id=?1 AND p.internal_purpose IS NULL",
            [draft.project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("unknown project {}", draft.project_id))?;
    let family = match draft.selection {
        Some(selection) => selection.family,
        None => default_family
            .parse()
            .map_err(|error: String| anyhow!(error))?,
    };
    if draft.selection.is_none() && family == WorkflowFamily::SingleAgent {
        bail!("This project creates Single agent tasks by default; choose the execution configuration and agent profile for the new task")
    }
    let criteria = match draft.acceptance_criteria {
        Some(criteria) => criteria,
        None if family == WorkflowFamily::SingleAgent => &[],
        None => bail!("Supply the acceptance criteria for this TRIP task."),
    };
    project_setup::require_selection(tx, draft.project_id, draft.selection, bundles)?;
    // An explicit team owns every role. Avoid installing default revisions first.
    let defaults: serde_json::Value = serde_json::from_str(&settings)?;
    let role_defaults = (family == WorkflowFamily::Trip
        && draft
            .selection
            .and_then(|choice| choice.trip_team.as_ref())
            .is_none())
    .then_some(&defaults);
    let choice =
        crate::workspace::branch::draft_choice(tx, draft.project_id, draft.starting_branch);
    let id = insert_task_rows(
        tx,
        draft.project_id,
        draft.title,
        draft.description,
        criteria,
        draft.priority,
        &serde_json::Value::Null,
        role_defaults,
        false,
        now,
    )?;
    let version = if let Some(selection) = draft.selection {
        set_task_workflow(tx, &id, 1, selection, now)?;
        2
    } else {
        project_setup::pin_default_trip(tx, &id, now)?;
        1
    };
    crate::workspace::branch::bind(tx, &id, draft.starting_branch, choice)?;
    let mut created = result(operation_id, "task", id, Some(version), "created");
    created.detail = serde_json::json!({"family": family});
    if let Some(branch) = draft.starting_branch {
        created.detail["starting_branch"] = branch.into();
    }
    Ok(created)
}

pub(super) fn validate_selection_checks(
    db: &Connection,
    config: &str,
    checks: &[String],
) -> Result<()> {
    if checks.len() > MAX_EXECUTION_CHECKS {
        bail!("At most {MAX_EXECUTION_CHECKS} checks can be selected")
    }
    let mut unique = HashSet::new();
    for check_id in checks {
        let known: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM execution_verification_checks
             WHERE id=?1 AND execution_config_revision_id=?2)",
            params![check_id, config],
            |row| row.get(0),
        )?;
        if !known || !unique.insert(check_id.as_str()) {
            bail!(
                "check {check_id} is not a distinct check of the selected execution configuration"
            )
        }
    }
    Ok(())
}

pub(super) fn apply_trip_team(
    transaction: &Transaction<'_>,
    task_id: &str,
    team: &crate::domain::TripTeamInput,
    now: &str,
) -> Result<()> {
    let mut overrides = serde_json::to_value(&team.roles)?;
    if let Some(preset) = &team.preset {
        project_setup::validate_preset(preset)?;
        // Display provenance only. Role launch reads role_settings.
        overrides["_preset"] = serde_json::to_value(preset)?;
    }
    if team.roles.len() != 6 {
        bail!("Choose all six roles for this TRIP team")
    }
    for (role, config) in &team.roles {
        let kind = role
            .parse::<crate::domain::RoleKind>()
            .map_err(|error: String| anyhow!(error))?;
        if kind.to_string() != *role
            || config.model.trim().is_empty()
            || config.effort.trim().is_empty()
        {
            bail!("Choose a model and effort for {}", kind.label())
        }
        let previous: Option<(i64, String)> = transaction
            .query_row(
                "SELECT revision,config_json FROM role_settings WHERE task_id=?1 AND role=?2 ORDER BY revision DESC LIMIT 1",
                params![task_id, role],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let revision = if let Some((revision, raw)) = previous {
            if serde_json::from_str::<crate::domain::RoleOverride>(&raw)? == *config {
                continue;
            }
            revision + 1
        } else {
            1
        };
        transaction.execute(
            "INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at) VALUES(?1,?2,?3,?4,?5,?6)",
            params![uuid::Uuid::new_v4().to_string(), task_id, role, revision, serde_json::to_string(config)?, now],
        )?;
    }
    transaction.execute(
        "UPDATE tasks SET role_overrides_json=?1 WHERE id=?2",
        params![serde_json::to_string(&overrides)?, task_id],
    )?;
    Ok(())
}

pub(crate) fn set_task_workflow(
    transaction: &Transaction<'_>,
    task_id: &str,
    expected_version: i64,
    selection: &crate::domain::TaskWorkflowSelectionInput,
    now: &str,
) -> Result<&'static str> {
    require_task_editable(transaction, task_id, expected_version)?;
    let (project_id, was_ready, previous_revision): (String, bool, i64) = transaction.query_row(
        "SELECT t.project_id,t.lifecycle='ready',
                COALESCE((SELECT selection_revision FROM task_workflow_selections WHERE task_id=t.id),0)
         FROM tasks t WHERE t.id=?1",
        params![task_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if selection.allow_parallel && !selection.workspace_mode.is_isolated_worktree() {
        bail!("Parallel tasks require a separate workspace")
    }
    let revision = previous_revision + 1;
    match selection.family {
        crate::domain::WorkflowFamily::Trip => {
            if selection.execution_config_revision_id.is_some()
                || selection.profile_revision_id.is_some()
                || !selection.check_ids.is_empty()
                || !selection.preset.is_legacy()
                || selection.reviewer_profile_revision_id.is_some()
            {
                bail!("TRIP uses its own role settings; it takes no Single agent configuration, profile or checks")
            }
            if let Some(team) = &selection.trip_team {
                apply_trip_team(transaction, task_id, team, now)?;
            }
            let hash = project_setup::trip_selection_hash(
                selection.workspace_mode,
                selection.allow_parallel,
            )?;
            transaction.execute(
                "INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,
                   profile_revision_id,check_ids_json,selection_revision,selection_hash,admission_state,created_at,updated_at,workspace_mode,allow_parallel)
                 VALUES(?1,'trip',NULL,NULL,NULL,'[]',?2,?3,'draft',?4,?4,?5,?6)
                 ON CONFLICT(task_id) DO UPDATE SET family='trip',definition_id=NULL,execution_config_revision_id=NULL,
                   profile_revision_id=NULL,check_ids_json='[]',selection_revision=excluded.selection_revision,
                   selection_hash=excluded.selection_hash,admission_state='draft',admitted_task_version=NULL,
                   admission_reason=NULL,updated_at=excluded.updated_at,workspace_mode=excluded.workspace_mode,allow_parallel=excluded.allow_parallel",
                params![task_id, revision, hash, now, selection.workspace_mode.as_str(), selection.allow_parallel],
            )?;
        }
        crate::domain::WorkflowFamily::SingleAgent => {
            if selection.trip_team.is_some() {
                bail!("Single agent takes a writer profile, not a TRIP team")
            }
            let definition = ensure_preset_definition(transaction, selection.preset, now)?;
            let config_id = selection
                .execution_config_revision_id
                .as_deref()
                .ok_or_else(|| anyhow!("Choose an execution configuration for the Single agent"))?;
            let profile_id = selection
                .profile_revision_id
                .as_deref()
                .ok_or_else(|| anyhow!("Choose an agent profile for the Single agent"))?;
            let config_hash = execution_configuration_hash(transaction, &project_id, config_id)?;
            let profile = writer_profile_revision(transaction, &project_id, profile_id)?;
            validate_preset_profiles(
                transaction,
                &project_id,
                selection.preset,
                &profile,
                selection.reviewer_profile_revision_id.as_deref(),
                config_id,
                &selection.check_ids,
                selection.workspace_mode,
                false,
                false,
            )?;
            let reviewer = selection
                .reviewer_profile_revision_id
                .as_ref()
                .map(|id| {
                    writer_profile_revision(transaction, &project_id, id)
                        .map(|profile| (id.clone(), profile.profile_hash))
                })
                .transpose()?;
            fill_single_finish_line(transaction, task_id)?;
            let hash = selection_hash(
                &definition,
                (config_id, &config_hash),
                (profile_id, &profile.profile_hash),
                &selection.check_ids,
                selection.workspace_mode,
                selection.allow_parallel,
                reviewer.as_ref(),
            )?;
            transaction.execute(
                "INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,
                   profile_revision_id,check_ids_json,selection_revision,selection_hash,admission_state,created_at,updated_at,workspace_mode,allow_parallel)
                 VALUES(?1,'single_agent',?2,?3,?4,?5,?6,?7,'draft',?8,?8,?9,?10)
                 ON CONFLICT(task_id) DO UPDATE SET family='single_agent',definition_id=excluded.definition_id,
                   execution_config_revision_id=excluded.execution_config_revision_id,
                   profile_revision_id=excluded.profile_revision_id,check_ids_json=excluded.check_ids_json,
                   selection_revision=excluded.selection_revision,selection_hash=excluded.selection_hash,
                   admission_state='draft',admitted_task_version=NULL,admission_reason=NULL,
                   updated_at=excluded.updated_at,workspace_mode=excluded.workspace_mode,allow_parallel=excluded.allow_parallel",
                params![
                    task_id,
                    definition.0,
                    config_id,
                    profile_id,
                    serde_json::to_string(&selection.check_ids)?,
                    revision,
                    hash,
                    now,
                    selection.workspace_mode.as_str(),
                    selection.allow_parallel
                ],
            )?;
        }
    }
    transaction.execute("UPDATE task_workflow_selections SET preset=?1,reviewer_profile_revision_id=?2 WHERE task_id=?3",
        params![selection.preset.as_str(),selection.reviewer_profile_revision_id,task_id])?;
    if selection.workspace_mode == crate::domain::WorkspaceMode::MainCheckout {
        transaction.execute(
            "DELETE FROM task_workspace_plans WHERE task_id=?1 AND reserved_base IS NULL",
            [task_id],
        )?;
    } else {
        crate::workspace::reservation::invalidate_default(transaction, task_id)?;
    }
    let changed = transaction.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1,
           attention=CASE WHEN lifecycle='ready' THEN 'none' ELSE attention END,
           ready_at=CASE WHEN lifecycle='ready' THEN NULL ELSE ready_at END,
           lifecycle=CASE WHEN lifecycle='ready' THEN 'backlog' ELSE lifecycle END
         WHERE id=?2 AND version=?3",
        params![now, task_id, expected_version],
    )?;
    if changed != 1 {
        bail!("task version is stale")
    }
    Ok(if was_ready {
        "selection_changed_make_ready_again"
    } else {
        "selected"
    })
}

pub(crate) fn validate_draft_content(description: &str, criteria: &[String]) -> Result<()> {
    let request_is_criterion = matches!(criteria, [only] if only.as_str() == description);
    if description.len() > 16_384
        || criteria.len() > 32
        || criteria
            .iter()
            .any(|item| item.trim().is_empty() || (!request_is_criterion && item.len() > 2_000))
    {
        bail!("Shorten the request or its acceptance criteria and remove blank items.")
    }
    Ok(())
}

pub(crate) fn single_finish_line<'a>(title: &'a str, description: &'a str) -> &'a str {
    if description.trim().is_empty() {
        title.trim()
    } else {
        description
    }
}

// Apply the default on an explicit selection or edit, never during admission.
pub(super) fn fill_single_finish_line(tx: &Transaction<'_>, task: &str) -> Result<()> {
    let request: Option<(String, String)> = tx.query_row(
        "SELECT title,description FROM tasks WHERE id=?1 AND json_array_length(acceptance_criteria_json)=0",
        [task],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    if let Some((title, description)) = request {
        tx.execute(
            "UPDATE tasks SET acceptance_criteria_json=json_array(?2) WHERE id=?1",
            params![task, single_finish_line(&title, &description)],
        )?;
    }
    Ok(())
}

pub(super) fn validate_task(title: &str, criteria: &[String]) -> Result<()> {
    if title.trim().is_empty() {
        bail!("task title is required")
    }
    if title.chars().count() > 200 {
        bail!("task title is limited to 200 characters")
    }
    if criteria.iter().any(|criterion| criterion.trim().is_empty()) {
        bail!("acceptance criteria cannot contain blank items")
    }
    Ok(())
}

// An interrupted retirement can already have a published plan even if
// SQLite did not confirm its key. Fence its reviewed edges until reconciliation.
pub(super) fn allow_dependent_change(db: &Connection, task: &str) -> Result<()> {
    let mut parents =
        db.prepare("SELECT depends_on_task_id FROM task_dependencies WHERE task_id=?1")?;
    for parent in parents.query_map([task], |row| row.get::<_, String>(0))? {
        crate::workspace::cleanup::allow_version_change(db, &parent?)?;
    }
    Ok(())
}

pub(super) fn draft_deletion_blocker(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<String>> {
    let (draft, archived, attempted, depended_on, history): (bool, bool, bool, bool, bool) =
        connection.query_row(
            "SELECT lifecycle='backlog', archived_at IS NOT NULL,
         EXISTS(SELECT 1 FROM attempts WHERE task_id=?1),
         EXISTS(SELECT 1 FROM task_dependencies WHERE depends_on_task_id=?1),
         (EXISTS(SELECT 1 FROM trip_runtime_admissions WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM trip_setup_operations WHERE validation_task_id=?1)
          OR EXISTS(SELECT 1 FROM claims WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM restart_candidates WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM permission_requests WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM final_repair_rechecks WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM codex_usage_observations WHERE task_id=?1)
          OR EXISTS(SELECT 1 FROM task_comments WHERE task_id=?1))
         FROM tasks WHERE id=?1",
            params![task_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
    Ok(if !draft || attempted {
        Some("Only a draft that has never started can be deleted. Keep started work in its task history.".into())
    } else if archived {
        Some("Restore this archived draft before deleting it.".into())
    } else if depended_on {
        Some("Other tasks depend on this draft. Remove those dependencies in each task's Changes tab before deleting it.".into())
    } else if history {
        Some("This draft has saved comments, verification or scheduling history and cannot be deleted. Keep it in task history, or use Archive when available to remove it from the board.".into())
    } else {
        None
    })
}

pub(super) fn insert_dependency(
    transaction: &Transaction<'_>,
    task_id: &str,
    depends_on_task_id: &str,
    now: &str,
) -> Result<()> {
    let same_project: bool = transaction.query_row(
        "SELECT a.project_id=b.project_id AND b.archived_at IS NULL AND b.lifecycle!='cancelled'
            AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=b.id)
         FROM tasks a JOIN tasks b ON b.id=?2 WHERE a.id=?1",
        params![task_id, depends_on_task_id],
        |row| row.get(0),
    )?;
    if !same_project {
        bail!("Choose a task in this project that has not been ended, cancelled or archived.")
    }
    let cycle: bool = transaction.query_row(
        "WITH RECURSIVE downstream(id) AS (SELECT task_id FROM task_dependencies WHERE depends_on_task_id=?1
         UNION SELECT d.task_id FROM task_dependencies d JOIN downstream x ON d.depends_on_task_id=x.id)
         SELECT EXISTS(SELECT 1 FROM downstream WHERE id=?2)",
        params![task_id, depends_on_task_id],
        |row| row.get(0),
    )?;
    if cycle || task_id == depends_on_task_id {
        bail!("dependency would create a cycle")
    }
    crate::workspace::cleanup::allow_version_change(transaction, depends_on_task_id)?;
    transaction.execute(
        "INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at) VALUES(?1,?2,?3)",
        params![task_id, depends_on_task_id, now],
    )?;
    Ok(())
}

pub(super) fn require_task_editable(
    transaction: &Transaction<'_>,
    task_id: &str,
    version: i64,
) -> Result<()> {
    require_task_state(transaction, task_id, version, &["backlog", "ready"])?;
    start::require_editable(transaction, task_id)?;
    let editable: bool = transaction.query_row(
        "SELECT archived_at IS NULL AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=?1) FROM tasks WHERE id=?1",
        params![task_id], |row| row.get(0),
    )?;
    if !editable {
        bail!("Only unstarted tasks can be edited. Restore an archived draft before editing it.")
    }
    Ok(())
}
