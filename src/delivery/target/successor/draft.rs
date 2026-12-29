use super::{Checkpoint, STALE};
use crate::{
    operations::Application,
    provider_compatibility::BundleSet,
    store::json_hash,
    workflow::{self, project_setup},
    workspace::{branch, reservation, setup},
};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, Transaction};
use serde_json::Value;

pub(super) struct Draft {
    id: String,
    binding: String,
    inspection: reservation::Inspection,
}

// Preserve effective role choices and dependency identities. Integration evidence
// and permissions belong to the original attempt and cannot transfer.
struct Inputs {
    title: String,
    description: String,
    criteria: Vec<String>,
    priority: i64,
    overrides: Value,
    roles: Value,
    binding: String,
}

fn inputs(db: &Connection, project: &str, task: &str) -> Result<Inputs> {
    project_setup::require_trip_choice(db, project, task)?;
    task_inputs(db, project, task)
}

fn task_inputs(db: &Connection, project: &str, task: &str) -> Result<Inputs> {
    ensure!(
        db.query_row(
            "SELECT knowledge_selection_json IS NULL AND knowledge_preparation_json IS NULL
             FROM tasks WHERE id=?1",
            [task],
            |r| r.get::<_, bool>(0),
        )?,
        "Review task knowledge separately before creating a replacement."
    );
    let (title, description, criteria, priority, overrides, roles, settings, dependencies): (
        String,
        String,
        String,
        i64,
        String,
        String,
        String,
        String,
    ) = db.query_row(
        "SELECT t.title,t.description,t.acceptance_criteria_json,t.priority,t.role_overrides_json,
            (SELECT json_group_object(role,json(config_json) ORDER BY role) FROM role_settings r
             WHERE r.task_id=t.id AND revision=(SELECT max(revision) FROM role_settings
                 WHERE task_id=t.id AND role=r.role)),
            json_array(p.settings_json,p.base_revision,p.repository_identity,p.repository_path),
            (SELECT json_group_array(depends_on_task_id ORDER BY depends_on_task_id)
                FROM task_dependencies WHERE task_id=t.id)
         FROM tasks t JOIN projects p ON p.id=t.project_id
         WHERE t.id=?1 AND p.id=?2 AND t.archived_at IS NULL",
        params![task, project],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        },
    )?;
    let binding = json_hash(&(
        &title,
        &description,
        &criteria,
        priority,
        &overrides,
        &roles,
        settings,
        dependencies,
    ))?;
    let criteria: Vec<String> = serde_json::from_str(&criteria)?;
    workflow::validate_draft_content(&description, &criteria)?;
    let roles = serde_json::from_str(&roles)?;
    let overrides: Value = serde_json::from_str(&overrides)?;
    ensure!(
        project_setup::matches_team(db, project, &roles)?
            && (overrides.is_null() || project_setup::matches_team(db, project, &overrides)?),
        "Review the task team in Project setup."
    );
    Ok(Inputs {
        title,
        description,
        criteria,
        priority,
        overrides,
        roles,
        binding,
    })
}

pub(super) fn check_offer(
    db: &Connection,
    project: &str,
    task: &str,
    bundles: &BundleSet,
) -> Result<()> {
    task_inputs(db, project, task)?;
    if let Some(problem) = crate::trip::link_offer_team_problem(db, project, bundles)? {
        anyhow::bail!(problem);
    }
    Ok(())
}

pub(super) fn prepare(
    app: &Application,
    db: &Connection,
    project: &str,
    point: &Checkpoint,
) -> Result<Draft> {
    let source = &point.source;
    ensure!(
        !setup::has_private_files(db, &source.attempt_id)?,
        "Review private workspace setup before creating a replacement."
    );
    let input = inputs(db, project, &source.task_id)?;
    project_setup::require_trip_roles(db, project, &input.roles, &app.store.compatibility_bundles)?;
    let id = workflow::new_task_id();
    let choice = branch::draft_choice(db, project, Some(&point.target.branch))?;
    ensure!(
        choice.0 == point.target.branch && choice.1 == point.target.local,
        STALE
    );
    let inspection = reservation::inspect_new_trip(db, &id, project, &choice)?;
    Ok(Draft {
        id,
        binding: input.binding,
        inspection,
    })
}

impl Draft {
    pub(super) fn insert(
        self,
        tx: &Transaction<'_>,
        project: &str,
        point: &Checkpoint,
    ) -> Result<String> {
        let source = &point.source.task_id;
        let input = inputs(tx, project, source)?;
        ensure!(input.binding == self.binding, STALE);
        let now = chrono::Utc::now().to_rfc3339();
        let defaults = serde_json::json!({"roles": input.roles});
        let id = workflow::insert_task_with_id(
            tx,
            self.id,
            project,
            &input.title,
            &input.description,
            &input.criteria,
            input.priority,
            &input.overrides,
            Some(&defaults),
            false,
            &now,
        )?;
        project_setup::pin_default_trip(tx, &id, &now)?;
        project_setup::require_trip_choice(tx, project, &id)?;
        branch::record(tx, &id, &point.target.branch, &point.target.local)?;
        tx.execute(
            "INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at)
             SELECT ?1,depends_on_task_id,?3 FROM task_dependencies WHERE task_id=?2",
            params![id, source, now],
        )?;
        // This binds only the reviewed workspace plan. Lifecycle stays backlog.
        self.inspection.queue_new_trip(tx, &id)?;
        Ok(id)
    }
}
