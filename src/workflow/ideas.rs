use super::{chat_plans, create_task_draft, project_setup, result, TaskDraft};
use crate::domain::{
    IdeaDto, IdeaInput, OperationResult, RoleKind, WorkflowCommand, WorkflowFamily,
};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::json;
use std::collections::HashSet;
use uuid::Uuid;

pub(super) fn identifier(value: &str) -> Result<Uuid> {
    let id = Uuid::parse_str(value).context("Expected an idea or operation UUID.")?;
    ensure!(
        value.len() == 36 && !id.is_nil(),
        "Invalid idea or operation UUID."
    );
    Ok(id)
}

pub(super) fn validate_request(command: &WorkflowCommand) -> Result<()> {
    identifier(command.operation_id())?;
    if let WorkflowCommand::SaveIdeas { ideas, .. } = command {
        ensure!(
            (1..=100).contains(&ideas.len()),
            "Save 1 to 100 ideas at a time."
        );
        // Leave room for the desktop journal envelope and control frame.
        ensure!(
            serde_json::to_vec(command)?.len() <= crate::control::MAX_CONTROL_REQUEST_BYTES - 4096,
            "This list is too large. Save fewer ideas at a time."
        );
    }
    Ok(())
}

pub(super) fn active(db: &Connection) -> Result<Vec<IdeaDto>> {
    let mut query = db.prepare(
        "SELECT snapshot_json FROM ideas WHERE snapshot_json IS NOT NULL
         ORDER BY updated_at DESC,rowid",
    )?;
    let mut rows = query.query([])?;
    let mut ideas = Vec::new();
    while let Some(row) = rows.next()? {
        ideas.push(
            serde_json::from_str(&row.get::<_, String>(0)?)
                .context("Could not read a saved idea.")?,
        );
    }
    Ok(ideas)
}

fn validate_draft(db: &Connection, idea: &IdeaInput) -> Result<()> {
    super::validate_task(&idea.title, &idea.acceptance_criteria)?;
    super::validate_draft_content(&idea.description, &idea.acceptance_criteria)?;
    if let Some(project) = &idea.project_id {
        let visible: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND internal_purpose IS NULL)",
            [project],
            |row| row.get(0),
        )?;
        ensure!(
            visible,
            "Choose an available project or remove the project from this idea."
        );
    }
    let Some(choice) = &idea.selection else {
        if idea.expected_version > 0 {
            let original: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM ideas WHERE id=?1 AND version=?2
                 AND json_extract(snapshot_json,'$.selection.workspace_mode')='main_checkout')",
                params![idea.id, idea.expected_version],
                |row| row.get(0),
            )?;
            ensure!(!original, crate::domain::ORIGINAL_FOLDER_RETIRED);
        }
        return Ok(());
    };
    choice.workspace_mode.require_isolated()?;
    choice.preset.require_supported()?;
    ensure!(
        choice.reviewer_profile_revision_id.is_none(),
        "Choose a supported writer or TRIP team."
    );
    match choice.family {
        WorkflowFamily::SingleAgent => {
            ensure!(
                choice.trip_team.is_none(),
                "Single agent takes a writer profile."
            );
            if let Some(config) = &choice.execution_config_revision_id {
                let project = idea
                    .project_id
                    .as_deref()
                    .context("Choose the configuration's project.")?;
                super::execution_configuration_hash(db, project, config)?;
                super::validate_selection_checks(db, config, &choice.check_ids)?;
            } else if !choice.check_ids.is_empty() {
                bail!("Choose an execution configuration for the selected checks.")
            }
            if let Some(profile) = &choice.profile_revision_id {
                let project = idea
                    .project_id
                    .as_deref()
                    .context("Choose the writer's project.")?;
                let writer: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agent_profile_revisions r
                     JOIN agent_profiles p ON p.id=r.profile_id
                     WHERE r.id=?1 AND p.project_id=?2 AND r.purpose='workspace_writer')",
                    params![profile, project],
                    |row| row.get(0),
                )?;
                ensure!(writer, "Choose a writer from this project.");
            }
        }
        WorkflowFamily::Trip => {
            ensure!(
                choice.execution_config_revision_id.is_none()
                    && choice.profile_revision_id.is_none()
                    && choice.check_ids.is_empty(),
                "TRIP uses its own role settings and checks."
            );
            if let Some(team) = &choice.trip_team {
                if let Some(preset) = &team.preset {
                    project_setup::validate_preset(preset)?;
                }
                for (name, role) in &team.roles {
                    ensure!(
                        name.parse::<RoleKind>()
                            .is_ok_and(|kind| kind.to_string() == *name)
                            && !role.model.trim().is_empty()
                            && role.model.len() <= 200
                            && !role.effort.trim().is_empty()
                            && role.effort.len() <= 100,
                        "Check the role, model and effort for this team."
                    );
                }
            }
        }
    }
    Ok(())
}

pub(super) fn save(
    tx: &Transaction<'_>,
    operation: &str,
    ideas: &[IdeaInput],
    now: &str,
) -> Result<OperationResult> {
    let mut seen = HashSet::new();
    let mut saved = Vec::with_capacity(ideas.len());
    for idea in ideas {
        ensure!(
            seen.insert(identifier(&idea.id)?),
            "The same idea appears twice in this list."
        );
        ensure!(idea.expected_version >= 0, "Invalid idea version.");
        if idea.expected_version > 0 {
            chat_plans::check_edit(tx, idea)?;
        }
        validate_draft(tx, idea)?;
        let version = idea
            .expected_version
            .checked_add(1)
            .context("Idea version exhausted.")?;
        let mut snapshot = IdeaDto {
            id: idea.id.clone(),
            version,
            title: idea.title.trim().to_owned(),
            description: idea.description.clone(),
            acceptance_criteria: idea.acceptance_criteria.clone(),
            priority: idea.priority,
            project_id: idea.project_id.clone(),
            selection: idea.selection.clone(),
        };
        if snapshot.acceptance_criteria.is_empty()
            && snapshot
                .selection
                .as_ref()
                .is_some_and(|s| s.family == WorkflowFamily::SingleAgent)
        {
            snapshot
                .acceptance_criteria
                .push(super::single_finish_line(&snapshot.title, &snapshot.description).to_owned());
        }
        let content = serde_json::to_string(&snapshot)?;
        let changed = if idea.expected_version == 0 {
            tx.execute(
                "INSERT INTO ideas(id,version,snapshot_json,updated_at) VALUES(?1,1,?2,?3)
                 ON CONFLICT(id) DO NOTHING",
                params![idea.id, content, now],
            )?
        } else {
            tx.execute(
                "UPDATE ideas SET version=version+1,snapshot_json=?3,updated_at=?4
                 WHERE id=?1 AND version=?2 AND snapshot_json IS NOT NULL",
                params![idea.id, idea.expected_version, content, now],
            )?
        };
        ensure!(
            changed == 1,
            "An idea changed or was already used. Refresh the list before saving."
        );
        saved.push(json!({"id":idea.id,"version":version}));
    }
    // The desktop refresh includes every active snapshot. Reserve three quarters for other state.
    let bytes: i64 = tx.query_row(
        "SELECT 2 + coalesce(sum(length(CAST(snapshot_json AS BLOB)) + 1),0)
         FROM ideas WHERE snapshot_json IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    ensure!(
        bytes <= (crate::control::MAX_CONTROL_RESPONSE_BYTES / 4) as i64,
        "Saved Ideas have reached the 4 MiB limit. Shorten, convert or delete an idea before saving."
    );
    let mut receipt = result(operation, "ideas", operation.to_owned(), Some(1), "saved");
    receipt.detail = json!({"ideas":saved});
    Ok(receipt)
}

fn consume(
    tx: &Transaction<'_>,
    id: &str,
    version: i64,
    task: Option<&str>,
    now: &str,
) -> Result<i64> {
    let next = version.checked_add(1).context("Idea version exhausted.")?;
    let changed = tx.execute(
        "UPDATE ideas SET version=version+1,snapshot_json=NULL,converted_task_id=?3,updated_at=?4
         WHERE id=?1 AND version=?2 AND snapshot_json IS NOT NULL",
        params![id, version, task, now],
    )?;
    ensure!(
        changed == 1,
        "This idea changed or was already used. Refresh the list."
    );
    Ok(next)
}

pub(super) fn delete(
    tx: &Transaction<'_>,
    operation: &str,
    id: &str,
    version: i64,
    now: &str,
) -> Result<OperationResult> {
    identifier(id)?;
    let next = consume(tx, id, version, None, now)?;
    Ok(result(
        operation,
        "idea",
        id.to_owned(),
        Some(next),
        "deleted",
    ))
}

pub(super) fn convert(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    command: &WorkflowCommand,
    now: &str,
) -> Result<OperationResult> {
    let (id, version, starting_branch) = match command {
        WorkflowCommand::ConvertIdea {
            idea_id,
            expected_version,
            starting_branch,
            ..
        }
        | WorkflowCommand::ConvertChatIdea {
            idea_id,
            expected_version,
            starting_branch,
            ..
        } => (
            idea_id.as_str(),
            *expected_version,
            starting_branch.as_deref(),
        ),
        _ => bail!("Choose an idea to convert."),
    };
    identifier(id)?;
    let raw: String = tx.query_row(
        "SELECT snapshot_json FROM ideas WHERE id=?1 AND version=?2 AND snapshot_json IS NOT NULL",
        params![id, version],
        |row| row.get(0),
    ).optional()?.context("This idea changed or was already used. Refresh the list.")?;
    let idea: IdeaDto = serde_json::from_str(&raw)?;
    let project_id = idea
        .project_id
        .as_deref()
        .context("Choose a project for this idea.")?;
    let source = chat_plans::check_conversion(tx, command, id, project_id)?;
    let choice = idea
        .selection
        .as_ref()
        .context("Choose an agent or TRIP team for this idea.")?;
    choice.workspace_mode.require_isolated()?;
    match choice.family {
        WorkflowFamily::SingleAgent => ensure!(
            choice.profile_revision_id.is_some() && choice.execution_config_revision_id.is_some(),
            "Choose a writer and execution configuration before creating a task."
        ),
        WorkflowFamily::Trip => ensure!(
            choice
                .trip_team
                .as_ref()
                .is_some_and(|team| team.roles.len() == 6),
            "Choose all six roles before creating a TRIP task."
        ),
    }
    let mut created = create_task_draft(
        tx,
        bundles,
        command.operation_id(),
        TaskDraft {
            project_id,
            starting_branch,
            title: &idea.title,
            description: &idea.description,
            acceptance_criteria: Some(&idea.acceptance_criteria),
            priority: idea.priority,
            selection: Some(choice),
        },
        now,
    )?;
    created.detail = json!({"idea_id":id,"idea_version":version});
    if let Some(source) = source {
        chat_plans::bind_task(tx, id, source, &mut created, now)?;
    }
    consume(tx, id, version, Some(&created.entity_id), now)?;
    created.state = "converted".into();
    if let Some(branch) = starting_branch {
        created.detail["starting_branch"] = branch.into();
    }
    Ok(created)
}
