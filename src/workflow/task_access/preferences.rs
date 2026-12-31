use super::terms::{Choices, TaskKind};
use crate::domain::WorkflowFamily;
use crate::workflow::task_family;
use crate::workspace::reservation;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub(in crate::workflow) const SETTING: &str = "task_permissions";

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Defaults {
    #[serde(
        deserialize_with = "supplied_choices",
        skip_serializing_if = "Option::is_none"
    )]
    trip: Option<Choices>,
    #[serde(
        deserialize_with = "supplied_choices",
        skip_serializing_if = "Option::is_none"
    )]
    single_agent: Option<Choices>,
}

fn supplied_choices<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Choices>, D::Error> {
    Choices::deserialize(value).map(Some)
}

impl Defaults {
    fn read(db: &Connection, project: &str) -> Result<Self> {
        Ok(project_defaults(db, project)?
            .map(|raw| serde_json::from_str(&raw))
            .transpose()?
            .unwrap_or_default())
    }

    fn for_family(&self, family: WorkflowFamily) -> Option<Choices> {
        match family {
            WorkflowFamily::Trip => self.trip,
            WorkflowFamily::SingleAgent => self.single_agent,
        }
    }
}

// Workspace reviews hash settings_json. A default stored there would invalidate queued grants.
pub(in crate::workflow) fn split_settings(settings: &Value) -> (Value, Option<Value>) {
    let mut settings = settings.clone();
    let defaults = settings
        .as_object_mut()
        .and_then(|fields| fields.remove(SETTING));
    (settings, defaults)
}

pub(in crate::workflow) fn save_defaults(
    tx: &Transaction<'_>,
    project: &str,
    supplied: Value,
) -> Result<()> {
    ensure!(
        supplied.is_object(),
        "Default task permissions must be a JSON object."
    );
    let supplied: Defaults =
        serde_json::from_value(supplied).context("Review the default task permissions.")?;
    for family in [WorkflowFamily::Trip, WorkflowFamily::SingleAgent] {
        if let Some(choices) = supplied.for_family(family) {
            choices.validate(family, TaskKind::Ordinary)?;
            ensure!(
                !choices.resumes_automatically(),
                "Choose Full access with a separate local decision on each task."
            );
        }
    }
    let saved = Defaults::read(tx, project)?;
    let merged = Defaults {
        trip: supplied.trip.or(saved.trip),
        single_agent: supplied.single_agent.or(saved.single_agent),
    };
    tx.execute(
        "INSERT INTO project_task_access_defaults(project_id,choices_json) VALUES(?1,?2)
         ON CONFLICT(project_id) DO UPDATE SET choices_json=excluded.choices_json",
        params![project, serde_json::to_string(&merged)?],
    )?;
    Ok(())
}

pub(in crate::workflow) fn project_defaults(
    db: &Connection,
    project: &str,
) -> rusqlite::Result<Option<String>> {
    saved(
        db,
        "project_task_access_defaults",
        "SELECT choices_json FROM project_task_access_defaults WHERE project_id=?1",
        project,
    )
}

pub(super) fn choices(db: &Connection, task: &str) -> Result<Option<Choices>> {
    saved(
        db,
        "task_access_choices",
        "SELECT choices_json FROM task_access_choices WHERE task_id=?1",
        task,
    )?
    .map(|raw| serde_json::from_str(&raw))
    .transpose()
    .context("Review this task's permission choices.")
}

fn saved(db: &Connection, table: &str, sql: &str, id: &str) -> rusqlite::Result<Option<String>> {
    // A read-only inspection can precede the first writable open that installs the tables.
    let installed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )?;
    if !installed {
        return Ok(None);
    }
    db.query_row(sql, [id], |row| row.get(0)).optional()
}

fn store(tx: &Transaction<'_>, task: &str, choices: Choices) -> Result<()> {
    tx.execute(
        "INSERT INTO task_access_choices(task_id,choices_json) VALUES(?1,?2)
         ON CONFLICT(task_id) DO UPDATE SET choices_json=excluded.choices_json",
        params![task, serde_json::to_string(&choices)?],
    )?;
    Ok(())
}

pub(in crate::workflow) fn copy_defaults(
    tx: &Transaction<'_>,
    project: &str,
    task: &str,
) -> Result<()> {
    if !reservation::ordinary(tx, task)? {
        return Ok(());
    }
    match Defaults::read(tx, project)?.for_family(task_family(tx, task)?) {
        Some(choices) => store(tx, task, choices),
        None => Ok(()),
    }
}

pub(in crate::workflow) fn save_choices(
    tx: &Transaction<'_>,
    task: &str,
    choices: Choices,
) -> Result<()> {
    ensure!(
        reservation::ordinary(tx, task)?,
        "Choose Separate workspace before saving task permissions."
    );
    choices.validate(task_family(tx, task)?, TaskKind::Ordinary)?;
    store(tx, task, choices)
}

pub(in crate::workflow) fn clear_inapplicable(tx: &Transaction<'_>, task: &str) -> Result<()> {
    let Some(current) = choices(tx, task)? else {
        return Ok(());
    };
    if !reservation::ordinary(tx, task)? {
        tx.execute("DELETE FROM task_access_choices WHERE task_id=?1", [task])?;
        return Ok(());
    }
    let applicable = current.applicable_to(task_family(tx, task)?);
    if applicable != current {
        store(tx, task, applicable)?;
    }
    Ok(())
}
