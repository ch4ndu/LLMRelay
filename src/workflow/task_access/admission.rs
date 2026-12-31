use super::terms::{Access, Grant};
use super::{json_hash, reviewed_start_hash, Scope, WorkspaceSource};
use crate::domain::DecisionOwner;
use crate::provider_compatibility::BundleSet;
use crate::workflow::start::{self, Request};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

const CHANGED: &str = "The authorized task changed. Revoke access and review the task.";

// Restore can expire a queued grant without changing the Ready version.
// Never reclassify that same queue entry as an ordinary automatic start.
pub(crate) fn requires_grant(db: &Connection, task: &str) -> rusqlite::Result<bool> {
    let row: Option<(String, bool)> = db
        .prepare_cached(
            "SELECT g.id,g.state IN ('queued','active') AS live
             FROM task_access_grants g JOIN tasks t ON t.id=g.task_id
             WHERE g.task_id=?1 AND (g.state IN ('queued','active') OR
                (t.lifecycle='ready' AND g.attempt_id IS NULL AND g.ready_version IN (t.version,t.version-1)))
             ORDER BY live DESC,g.rowid DESC LIMIT 1",
        )?
        .query_row([task], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    match row {
        Some((_, true)) => Ok(true),
        Some((id, false)) => super::terms::has_companion(db, &id),
        None => Ok(false),
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CheckedGrant {
    pub(super) grant: Grant,
    pub(super) access: Access,
    task_version: i64,
    request: Option<Request>,
}

impl CheckedGrant {
    fn read(
        db: &Connection,
        bundles: &BundleSet,
        task: &str,
        source: WorkspaceSource<'_>,
    ) -> Result<Self> {
        let (id, task_version, attention): (String, i64, String) = db.query_row(
            "SELECT g.id,t.version,t.attention FROM task_access_grants g JOIN tasks t ON t.id=g.task_id
             WHERE g.task_id=?1 AND g.state='queued' AND g.attempt_id IS NULL
               AND t.lifecycle='ready' AND t.archived_at IS NULL
               AND t.attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')",
            [task],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let grant = Grant::read(db, &id)?;
        let access = grant.verify(db, bundles, source)?;
        if let Access::Limited(_) = access {
            ensure!(
                matches!(attention.as_str(), "none" | "queued_capacity")
                    && crate::workflow::task_execution_retirement_problem(db, task)?.is_none()
                    && !start::restore_held(db)?,
                CHANGED
            );
            if access.reserves_local_review() {
                ensure!(
                    db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM task_local_acceptance WHERE grant_id=?1
                         AND task_id=?2 AND reserved_attempt=?3 AND task_version=?4 AND disposition='reserved')",
                        params![grant.id, task, grant.attempt, task_version],
                        |row| row.get::<_, bool>(0),
                    )?,
                    CHANGED
                );
            }
        }
        Ok(Self {
            grant,
            access,
            task_version,
            request: Request::read(db, task)?,
        })
    }

    pub(crate) fn bypasses_manual(&self) -> bool {
        self.access.bypasses_manual()
    }

    pub(crate) fn attempt(&self) -> &str {
        &self.grant.attempt
    }

    pub(super) fn projection(&self) -> Value {
        match self.access {
            Access::Legacy => json!({"state":"active","grant_id":self.grant.id}),
            Access::Limited(choices) => json!({
                "state":"active","grant_id":self.grant.id,"choices":choices,
                "starts_in_manual":self.bypasses_manual()
            }),
        }
    }

    fn require_follow_queue(&self) -> Result<()> {
        ensure!(
            !self.bypasses_manual(),
            match self.access {
                Access::Legacy => {
                    "This task already has a Full access authorization. Revoke it before using Start."
                }
                Access::Limited(_) => {
                    "This task already has its own start authorization. Revoke it before using Start."
                }
            }
        );
        Ok(())
    }

    fn require_unreserved(&self, db: &Connection) -> Result<()> {
        if let Access::Limited(_) = self.access {
            ensure!(
                db.query_row(
                    "SELECT reserved_base IS NULL
                       AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=?1)
                       AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?1)
                     FROM task_workspace_plans WHERE task_id=?1",
                    [&self.grant.task],
                    |row| row.get::<_, bool>(0),
                )?,
                CHANGED
            );
        }
        Ok(())
    }

    fn start_scope(&self, db: &Connection) -> Result<Scope> {
        self.require_follow_queue()?;
        ensure!(
            self.grant.version.checked_add(1) == Some(self.task_version),
            CHANGED
        );
        // Start has its own revision. Use saved inputs even after reservation,
        // when a fresh branch inspection would run Git under the writer.
        Scope::build(
            db,
            &self.grant.task,
            self.task_version,
            false,
            WorkspaceSource::PendingStart,
        )
    }

    fn request_hash(&self, start: &str, branch: Option<&str>, reviewed: &str) -> Result<String> {
        json_hash(&(
            "task_access_start_v3",
            &self.grant.id,
            &self.grant.hash,
            self.grant.version,
            self.task_version,
            start,
            branch,
            reviewed,
        ))
    }

    fn require_current(&self, db: &Connection) -> Result<()> {
        let Some(request) = &self.request else {
            ensure!(self.grant.version == self.task_version, CHANGED);
            return Ok(());
        };
        let task = &self.grant.task;
        let scope = self.start_scope(db)?;
        let reviewed = reviewed_start_hash(db, task, &scope)?;
        let hash = self.request_hash(&request.id, request.branch.as_deref(), &reviewed)?;
        ensure!(
            request.version == self.task_version
                && request.scope_hash == hash
                && db.query_row(
                    "SELECT count(*)=1 AND min(s.action IS 'start' AND e.actor_id IS NULL AND s.operation_id=?3)
                     FROM target_queue_steps s JOIN audit_events e ON e.rowid=s.sequence
                     WHERE s.task_id=?1 AND s.version=?2",
                    params![task, request.version, request.id],
                    |row| row.get::<_, bool>(0),
                )?,
            CHANGED
        );
        Ok(())
    }

    fn advance_reservation(&self, tx: &Transaction<'_>) -> Result<()> {
        if self.access.reserves_local_review() {
            ensure!(
                tx.execute(
                    "UPDATE task_local_acceptance SET task_version=task_version+1
                     WHERE grant_id=?1 AND task_id=?2 AND reserved_attempt=?3
                       AND disposition='reserved' AND task_version=?4",
                    params![
                        self.grant.id,
                        self.grant.task,
                        self.grant.attempt,
                        self.task_version
                    ],
                )? == 1,
                CHANGED
            );
        }
        Ok(())
    }
}

pub(crate) fn checked_grant(
    db: &Connection,
    bundles: &BundleSet,
    task: &str,
    request: Option<&Request>,
) -> Result<Option<CheckedGrant>> {
    match current_grant(db, bundles, task, request, WorkspaceSource::Review(None)) {
        Ok(checked) => Ok(Some(checked)),
        Err(error) => match error.downcast_ref::<rusqlite::Error>() {
            None | Some(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Some(_) => Err(error),
        },
    }
}

fn current_grant(
    db: &Connection,
    bundles: &BundleSet,
    task: &str,
    request: Option<&Request>,
    source: WorkspaceSource<'_>,
) -> Result<CheckedGrant> {
    let checked = CheckedGrant::read(db, bundles, task, source)?;
    ensure!(checked.request.as_ref() == request, CHANGED);
    checked.require_unreserved(db)?;
    checked.require_current(db)?;
    Ok(checked)
}

/// How saved permission bears on a ready task's start. It describes the start and permits nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SavedStart {
    NoGrant,
    Stale,
    FollowsQueue,
    WhenEligible,
}

/// Checks saved evidence without Git. It returns no grant, so nothing can start from it.
pub(super) fn confirm_saved_grant(
    db: &Connection,
    bundles: &BundleSet,
    task: &str,
) -> Result<SavedStart> {
    let request = Request::read(db, task)?;
    let checked = current_grant(
        db,
        bundles,
        task,
        request.as_ref(),
        WorkspaceSource::PendingStart,
    )?;
    Ok(if checked.bypasses_manual() {
        SavedStart::WhenEligible
    } else {
        SavedStart::FollowsQueue
    })
}

/// Whether a ready task's start waits for a person, by the owner of the scheduler's first saved gate.
pub(super) fn start_needs_person(db: &Connection, task: &str, saved: SavedStart) -> Result<bool> {
    // A restore hold refuses every claim, including a queue step that survived the restore.
    if crate::workflow::checkout_authorization_problem(db, task)?.is_some()
        || start::restore_held(db)?
    {
        return Ok(true);
    }
    let (project, repository, version, single_step, queue_paused): (
        String,
        String,
        i64,
        bool,
        bool,
    ) = db.query_row(
        "SELECT p.id,p.repository_identity,t.version,t.attention='run_next_requested',p.queue_paused
         FROM tasks t JOIN projects p ON p.id=t.project_id WHERE t.id=?1",
        [task],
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
    // The scheduler never spends a task's grant on a single queue step.
    if saved == SavedStart::Stale || (single_step && saved != SavedStart::NoGrant) {
        return Ok(true);
    }
    let request = Request::read(db, task)?;
    if let (SavedStart::NoGrant, Some(request)) = (saved, &request) {
        if !request.current(db, task, version)? {
            return Ok(true);
        }
    }
    let requested = request.is_some() || single_step;
    let automatic = !requested && (!queue_paused || saved == SavedStart::WhenEligible);
    let owner =
        crate::scheduler::saved_queue_owner(db, &project, &repository, automatic, requested)?;
    Ok(owner == Some(DecisionOwner::Human))
}

pub(in crate::workflow) fn require_explicit_start(
    db: &Connection,
    bundles: &BundleSet,
    task: &str,
) -> Result<CheckedGrant> {
    let checked =
        CheckedGrant::read(db, bundles, task, WorkspaceSource::PendingStart).context(CHANGED)?;
    checked.require_follow_queue()?;
    checked.require_unreserved(db)?;
    ensure!(checked.request.is_none(), CHANGED);
    checked.require_current(db)?;
    Ok(checked)
}

// Queue persistence is the last step before Start changes the task version.
pub(crate) fn advance_start_in(
    tx: &Transaction<'_>,
    bundles: &BundleSet,
    task: &str,
) -> Result<()> {
    if super::has_grant(tx, task)? {
        require_explicit_start(tx, bundles, task)?.advance_reservation(tx)?;
    }
    Ok(())
}

pub(in crate::workflow) fn start_request_hash(
    db: &Connection,
    bundles: &BundleSet,
    task: &str,
    version: i64,
    operation: &str,
    branch: Option<&str>,
    reviewed: &Scope,
) -> Result<String> {
    let hash = reviewed_start_hash(db, task, reviewed)?;
    if !super::has_grant(db, task)? {
        return Ok(hash);
    }
    let checked = CheckedGrant::read(db, bundles, task, WorkspaceSource::PendingStart)?;
    checked.require_unreserved(db)?;
    ensure!(
        checked.task_version == version
            && checked.request.is_none()
            && checked.start_scope(db)?.hash == reviewed.hash,
        CHANGED
    );
    checked.request_hash(operation, branch, &hash)
}

pub(crate) fn bind_attempt_in(
    db: &Transaction<'_>,
    bundles: &BundleSet,
    task: &str,
    attempt: &str,
    checked: &CheckedGrant,
) -> Result<()> {
    let current = CheckedGrant::read(db, bundles, task, WorkspaceSource::PendingStart)?;
    ensure!(&current == checked && current.attempt() == attempt, CHANGED);
    current.require_current(db)?;
    let manual = db.query_row(
        "SELECT p.queue_paused FROM projects p JOIN tasks t ON t.project_id=p.id WHERE t.id=?1",
        [task],
        |row| row.get::<_, bool>(0),
    )?;
    ensure!(
        !manual || current.bypasses_manual() || current.request.is_some(),
        CHANGED
    );
    let changed = db.execute(
        "UPDATE task_access_grants SET state='active',attempt_id=?2 WHERE task_id=?1 AND reserved_attempt=?2 AND state='queued'
           AND scope_hash=?3 AND attempt_id IS NULL AND id=?4 AND ready_version=?5
           AND EXISTS (SELECT 1 FROM workspaces w JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id WHERE a.task_id=?1 AND a.id=?2 AND w.path=task_access_grants.folder
             AND t.lifecycle='ready' AND t.archived_at IS NULL AND t.version=?6
             AND t.attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')
             AND w.repository_identity=p.repository_identity AND w.base_revision=a.base_revision
             AND w.base_revision=(SELECT reserved_base FROM task_workspace_plans WHERE task_id=t.id)
             AND (?7 OR (a.status='workspace_reserved' AND a.setup_operation_id IS NULL
               AND w.state='reserved' AND w.worktree_head=a.base_revision
               AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
               AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
               AND EXISTS(SELECT 1 FROM task_branch_owners o WHERE o.attempt_id=a.id AND o.task_id=t.id
                 AND o.workspace_id=w.id AND o.state='reserved' AND o.head=a.base_revision))))",
        params![
            task,
            attempt,
            current.grant.hash,
            current.grant.id,
            current.grant.version,
            current.task_version,
            current.access == Access::Legacy
        ],
    ).context("Could not bind the authorized workspace.")?;
    ensure!(
        changed == 1,
        "The authorized workspace changed. Revoke access and review the task."
    );
    current.advance_reservation(db)
}
