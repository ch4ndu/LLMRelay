use crate::domain::{HumanCommand, OperationResult, WorkspaceMode};
use crate::workspace::{branch, reservation};
use anyhow::{Context, Result};
use rusqlite::Connection;

// Recipe outcomes have null detail on desktop. Only companion receipts need a marker.
pub(super) fn prepare_recipe_receipt(command: &HumanCommand, result: &mut OperationResult) {
    if result.detail.is_null()
        && matches!(
            command,
            HumanCommand::CreateDraftFromRecipe { .. }
                | HumanCommand::UpsertRecipeSchedule { .. }
                | HumanCommand::PauseRecipeSchedule { .. }
                | HumanCommand::ResumeRecipeSchedule { .. }
        )
    {
        result.detail = serde_json::json!({});
    }
}

pub(crate) fn can_request_start(
    db: &Connection,
    project: &str,
    task: &str,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<bool> {
    if super::task_workspace_mode(db, task)? != WorkspaceMode::IsolatedWorktree
        || super::start::restore_held(db)?
        || !db.query_row(
            "SELECT lifecycle IN ('ready','backlog')
             AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
             AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=t.id AND state IN ('queued','active'))
             FROM tasks t WHERE id=?1", [task], |r| r.get::<_,bool>(0))?
    {
        return Ok(false);
    }
    let ready = || -> Result<bool> {
        super::start::require_available(db, bundles, task)?;
        super::validate_ready_scope(db, task)?;
        if super::task_family(db, task)? == crate::domain::WorkflowFamily::SingleAgent {
            let (queued, version): (bool, i64) = db.query_row(
                "SELECT lifecycle='ready',version FROM tasks WHERE id=?1",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if queued {
                super::require_current_single_admission(db, task, version)?;
            }
            return Ok(super::single_agent_selection_problem(db, bundles, task, false)?.is_none());
        }
        super::project_setup::require_trip_choice(db, project, task)?;
        crate::recipes::require_binding_current(db, task)?;
        crate::trip::project_team_ready(db, project, bundles)
    };
    match ready() {
        Ok(available) => Ok(available),
        Err(error) if error.is::<rusqlite::Error>() => Err(error),
        Err(_) => Ok(false),
    }
}

pub(crate) struct StartReview {
    pub(crate) scope: String,
    pub(crate) starting_branch: String,
    pub(crate) starting_commit: String,
    pub(crate) task_branch: String,
}

impl StartReview {
    pub(super) fn bind(
        db: &Connection,
        task: &str,
        queue: &reservation::QueueReview,
        access: &super::task_access::Scope,
    ) -> Result<Self> {
        let starting_branch = queue
            .plain_branch()
            .filter(|name| branch::valid(name))
            .context("Review workspace setup before queuing this task.")?;
        let task_branch = branch::task_name(task);
        // Confirmation requires this exact tip. Dispatch may use a descendant.
        let scope = crate::store::json_hash(&(
            "reviewed_start_v1",
            super::task_access::reviewed_start_hash(db, task, access)?,
            starting_branch,
            &queue.base,
            &task_branch,
        ))?;
        Ok(Self {
            scope,
            starting_branch: starting_branch.into(),
            starting_commit: queue.base.clone(),
            task_branch,
        })
    }
}

pub(crate) fn review_start(db: &Connection, task: &str, version: i64) -> Result<StartReview> {
    let queue = reservation::prepare_reviewed_start(db, task)?;
    let next = version.checked_add(1).context("Task version overflow")?;
    let access = super::task_access::Scope::reviewed(db, task, next, true, Some(&queue))?;
    StartReview::bind(db, task, &queue, &access)
}
