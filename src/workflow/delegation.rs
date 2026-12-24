use crate::domain::{HumanCommand, OperationResult, WorkspaceMode};
use anyhow::Result;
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
    // Preview stored evidence only. StartTask still owns live preparation and launch gates.
    let ready = || -> Result<bool> {
        super::start::require_available(db, task)?;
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
