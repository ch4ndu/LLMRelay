use super::{
    configured_inputs, observe, ordinary, require_available, scope, starting_project, Candidate,
    ConfiguredInputs, Inspection, Observed,
};
use crate::store::json_hash;
use crate::workspace::{branch, RepositoryInfo};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::path::PathBuf;

const SHARED_CHECKOUTS: usize = 8;

/// Checkout evidence shared by the drafts in one displayed state. It never authorizes an action.
#[derive(Default)]
pub(crate) struct DisplayInspections {
    shared: Vec<(Key, Observed)>,
    #[cfg(test)]
    pub(crate) observed: usize,
}

struct Draft {
    project: String,
    configuration: Option<String>,
    checks: Option<String>,
}

#[derive(PartialEq)]
struct Key {
    project: String,
    root: PathBuf,
    common_directory: PathBuf,
    identity: String,
    checkout: Value,
    checked_out: (String, Option<String>),
    reference: String,
    selected: (String, String),
    configuration: Option<String>,
    checks: Option<String>,
    inputs: ConfiguredInputs,
}

impl Draft {
    fn untouched(db: &Connection, task: &str) -> Result<Option<Self>> {
        if crate::workflow::start::restore_held(db)? || !ordinary(db, task)? {
            return Ok(None);
        }
        Ok(db
            .query_row(
                "SELECT t.project_id,s.execution_config_revision_id,s.check_ids_json
                 FROM tasks t JOIN task_workflow_selections s ON s.task_id=t.id
                 WHERE t.id=?1 AND t.archived_at IS NULL AND t.lifecycle='backlog'
                   AND t.attention='none' AND t.ready_at IS NULL
                   AND s.family='single_agent' AND s.workspace_mode='isolated_worktree'
                   AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM task_branch_owners WHERE task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM task_dependencies WHERE task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM target_links WHERE successor_task_id=t.id)
                   AND NOT EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=t.id)",
                [task],
                |row| {
                    Ok(Self {
                        project: row.get(0)?,
                        configuration: row.get(1)?,
                        checks: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    fn key(
        &self,
        db: &Connection,
        task: &str,
        repo: &RepositoryInfo,
        checkout: &Value,
        reference: &str,
        selected: &(String, String),
    ) -> Result<Key> {
        Ok(Key {
            project: self.project.clone(),
            root: repo.root.clone(),
            common_directory: repo.common_directory.clone(),
            identity: repo.identity.clone(),
            checkout: checkout.clone(),
            checked_out: (repo.head.clone(), repo.branch.clone()),
            reference: reference.to_owned(),
            selected: selected.clone(),
            configuration: self.configuration.clone(),
            checks: self.checks.clone(),
            inputs: configured_inputs(db, task, &self.project)?,
        })
    }
}

impl Observed {
    // An untracked AGENTS.md is checked against each task, so its evidence stays with that task.
    fn shareable(&self) -> bool {
        !self.inputs_changed
            && self.copies.is_empty()
            && self.commands.is_empty()
            && !self.inputs.contains_key("working/AGENTS.md")
    }

    fn share(&self) -> Self {
        Self {
            project: self.project.clone(),
            branch: self.branch.clone(),
            head: self.head.clone(),
            checkout: self.checkout.clone(),
            inputs: self.inputs.clone(),
            inputs_changed: self.inputs_changed,
            copies: Vec::new(),
            commands: Vec::new(),
            free: self.free,
            required: self.required,
        }
    }
}

impl DisplayInspections {
    pub(crate) fn scope(
        &mut self,
        db: &Connection,
        task: &str,
    ) -> Result<(String, Option<String>)> {
        // The full path reports any error met while looking for a shareable draft.
        let Ok(Some(draft)) = Draft::untouched(db, task) else {
            return scope(db, task, false);
        };
        let selected = self.candidate(db, task, &draft)?;
        Ok((json_hash(&selected.review)?, Some(selected.review.base)))
    }

    fn candidate(&mut self, db: &Connection, task: &str, draft: &Draft) -> Result<Candidate> {
        let (repo, reference) = starting_project(db, &draft.project, task)?;
        let selected = branch::selected(db, task, &repo, None, false)?;
        let checkout = require_available(db, task, &repo, &reference, &selected.1, false)?;
        let key = draft
            .key(db, task, &repo, &checkout, &reference, &selected)
            .ok();
        let shared = key
            .as_ref()
            .and_then(|key| self.shared.iter().find(|(seen, _)| seen == key));
        let observed = if let Some((_, observed)) = shared {
            observed.share()
        } else {
            #[cfg(test)]
            {
                self.observed += 1;
            }
            let observed = observe(
                db,
                task,
                &draft.project,
                &repo,
                checkout,
                &reference,
                selected,
                &[],
                &[],
                false,
            )?;
            if let Some(key) = key {
                if self.shared.len() < SHARED_CHECKOUTS && observed.shareable() {
                    self.shared.push((key, observed.share()));
                }
            }
            observed
        };
        Inspection {
            task: task.to_owned(),
            observed,
        }
        .bind_unchanged(db, task)
    }
}
