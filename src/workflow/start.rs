use super::{result, task_access, task_execution_retirement_problem};
use crate::domain::OperationResult;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(super) fn pending(db: &Connection, task: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=?1)",
        [task],
        |row| row.get(0),
    )?)
}

fn held_draft(db: &Connection, task: &str) -> Result<bool> {
    if !crate::workspace::cleanup::replacement_protected(db, task)? {
        return Ok(false);
    }
    ensure!(
        crate::delivery::target::materialize::activation::queued(db, task)?,
        "Open the current linked task to make changes."
    );
    Ok(true)
}

pub(crate) fn require_editable(db: &Connection, task: &str) -> Result<()> {
    ensure!(
        !held_draft(db, task)?,
        "Cancel the replacement in Target changes before editing the reviewed draft."
    );
    Ok(())
}

// A missing plan would make prepare_queue create a new review without
// validating the one bound to the link.
pub(super) fn require_queue(db: &Connection, task: &str) -> Result<()> {
    super::require_workspace_execution_supported(db, task)?;
    if !held_draft(db, task)? {
        return Ok(());
    }
    ensure!(
        !restore_held(db)? && crate::workspace::reservation::ordinary(db, task)? && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_links l
             JOIN target_bound_sources p ON p.proposal_id=l.proposal_id
             JOIN task_starting_branches b ON b.task_id=l.successor_task_id
               AND b.branch=p.target_branch AND b.selected_tip=p.target_oid
             JOIN task_workspace_plans q ON q.task_id=b.task_id AND q.branch=b.branch
               AND q.reviewed_base=b.selected_tip AND q.reserved_base IS NULL AND q.explicit_review=0
             JOIN task_workflow_selections w ON w.task_id=b.task_id AND w.family='trip'
               AND w.workspace_mode='isolated_worktree' AND w.allow_parallel=0 AND w.admission_state='draft'
             WHERE l.successor_task_id=?1 AND l.disposition='held' AND l.consumed_attempt_id IS NULL
               AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=?1))",
            [task],
            |r| r.get::<_, bool>(0),
        )?,
        "Open Target changes and review the replacement and its workspace again."
    );
    Ok(())
}

pub(super) fn require_retained_source(db: &Connection, task: &str) -> Result<()> {
    if held_draft(db, task)? {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM target_parking_sources
                 WHERE successor_task_id=?1 AND disposition='held')",
                [task],
                |r| r.get::<_, bool>(0),
            )?,
            "The replacement can’t start from this queue state. Review Target changes."
        );
    }
    Ok(())
}

pub(crate) fn restore_held(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold'
            AND state='attention_required')",
        [],
        |row| row.get(0),
    )?)
}

// Recovering a workspace only resolves that reservation. A later pause,
// restore or independent recovery still prevents automatic dispatch.
pub(crate) fn workspace_held(db: &Connection, attempt: &str, workspace: &str) -> Result<bool> {
    Ok(restore_held(db)?
        || db.query_row(
            "SELECT t.attention IN ('paused','pause_requested','restart_parked','resume_failed')
            OR EXISTS(SELECT 1 FROM recovery_records r
                WHERE r.attempt_id=a.id AND r.state='attention_required'
                AND (json_extract(r.detail_json,'$.kind') IS NOT 'workspace_reservation'
                    OR json_extract(r.detail_json,'$.workspace_id') IS NOT ?2))
         FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1",
            params![attempt, workspace],
            |row| row.get::<_, bool>(0),
        )?)
}

pub(crate) fn invalidate_restored(tx: &Transaction<'_>, now: &str) -> Result<()> {
    tx.execute("UPDATE task_workflow_selections SET admission_state='draft',admitted_task_version=NULL,
        updated_at=?1 WHERE family='single_agent' AND task_id IN (SELECT task_id FROM task_start_requests)",[now])?;
    tx.execute(
        "UPDATE tasks SET lifecycle='backlog',attention='needs_input',ready_at=NULL,
        version=version+1,updated_at=?1 WHERE id IN (SELECT task_id FROM task_start_requests)",
        [now],
    )?;
    Ok(())
}

pub(super) fn require_available(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    task: &str,
) -> Result<()> {
    if restore_held(db)? {
        bail!("Start is disabled by the database restore hold.")
    }
    if pending(db, task)? {
        bail!(
            "Start is already pending for this task. Withdraw it before requesting another start."
        )
    }
    if task_access::requires_grant(db, task)? {
        task_access::require_explicit_start(db, bundles, task)?;
    }
    if let Some(reason) = task_execution_retirement_problem(db, task)? {
        bail!("{reason}")
    }
    let (attention, attempted, probe): (String, bool, bool) = db.query_row(
        "SELECT attention,EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id),
            EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=t.id)
         FROM tasks t WHERE id=?1",
        [task],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if probe {
        bail!("Use Project setup to run this agent check.")
    }
    if attention == "run_next_requested"
        || (attempted && crate::workspace::branch::returned_parent(db, task)?.is_none())
    {
        bail!("This task already has a preparation or attempt. Open the task to review it.")
    }
    if !matches!(
        attention.as_str(),
        "none" | "queued_capacity" | "needs_input" | "blocked"
    ) {
        bail!("This task is on hold. Review it before using Start.")
    }
    Ok(())
}

pub(crate) fn reviewed_branch(
    db: &Connection,
    project_id: &str,
    task: &str,
) -> Result<Option<String>> {
    let (repository, _) = crate::workspace::reservation::starting_project(db, project_id, task)?;
    if crate::workspace::reservation::ordinary(db, task)? {
        return Ok(Some(
            crate::workspace::branch::selected(db, task, &repository, None, false)?.0,
        ));
    }
    if repository.branch.is_none() {
        bail!("Select the registered checkout branch.");
    }
    Ok(repository.branch)
}

pub(super) fn record(
    tx: &Transaction<'_>,
    bundles: &crate::provider_compatibility::BundleSet,
    reviewed: task_access::Scope,
    task: &str,
    version: i64,
    operation_id: &str,
    branch: Option<&str>,
) -> Result<()> {
    let scope = task_access::start_request_hash(
        tx,
        bundles,
        task,
        version,
        operation_id,
        branch,
        &reviewed,
    )?;
    tx.execute(
        "INSERT INTO task_start_requests(task_id,start_id,version,scope_hash,branch) VALUES(?1,?2,?3,?4,?5)",
        params![task, operation_id, version, scope, branch],
    )?;
    Ok(())
}

pub(super) fn withdraw(
    tx: &Transaction<'_>,
    operation_id: &str,
    task: &str,
    version: i64,
    now: &str,
) -> Result<OperationResult> {
    let start_id: String = tx
        .query_row(
            "DELETE FROM task_start_requests WHERE task_id=?1 AND version=?2 RETURNING start_id",
            params![task, version],
            |row| row.get(0),
        )
        .optional()?
        .context("Start is no longer pending at this version. Refresh the task.")?;
    let changed = tx.execute(
        "UPDATE tasks SET lifecycle='backlog',attention='none',ready_at=NULL,updated_at=?3,version=version+1
         WHERE id=?1 AND version=?2 AND lifecycle='ready' AND archived_at IS NULL",
        params![task, version, now],
    )?;
    if changed != 1 {
        bail!("The task changed before Start could be withdrawn. Refresh the task.")
    }
    tx.execute(
        "UPDATE task_workflow_selections SET admission_state='draft',admitted_task_version=NULL,
             updated_at=?2 WHERE task_id=?1 AND family='single_agent'",
        params![task, now],
    )?;
    // A stale preview needs a new decision but must never prevent withdrawal.
    let preview_required =
        crate::knowledge::advance_task_knowledge_version_in(tx, task, version).is_err();
    let mut withdrawn = result(
        operation_id,
        "task",
        task.to_owned(),
        Some(version + 1),
        "start_withdrawn",
    );
    withdrawn.detail = serde_json::json!({"start_id":start_id});
    if preview_required {
        withdrawn.detail["knowledge_preview_required"] = true.into();
    }
    Ok(withdrawn)
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub id: String,
    pub version: i64,
    pub scope_hash: String,
    pub branch: Option<String>,
}

impl Request {
    pub(crate) fn read(db: &Connection, task: &str) -> Result<Option<Self>> {
        Ok(db
            .query_row(
                "SELECT start_id,version,scope_hash,branch FROM task_start_requests WHERE task_id=?1",
                [task],
                |row| {
                    Ok(Self {
                        id: row.get(0)?,
                        version: row.get(1)?,
                        scope_hash: row.get(2)?,
                        branch: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn current(&self, db: &Connection, task: &str, version: i64) -> Result<bool> {
        if self.version != version || super::uses_original_folder(db, task)? {
            return Ok(false);
        }
        let (available, unreserved): (bool, bool) = db.query_row(
            "SELECT attention IN ('none','queued_capacity','needs_input','blocked')
             AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=t.id AND state IN ('queued','active')),
             EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=t.id AND reserved_base IS NULL)
             AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id)
             FROM tasks t WHERE id=?1",
            [task],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if !available
            || (!unreserved && crate::workspace::branch::returned_parent(db, task)?.is_none())
        {
            return Ok(false);
        }
        match task_access::start_scope_hash(db, task, version) {
            Ok(hash) => Ok(hash == self.scope_hash),
            Err(error) => match error.downcast_ref::<rusqlite::Error>() {
                None | Some(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
                Some(_) => Err(error),
            },
        }
    }
}
