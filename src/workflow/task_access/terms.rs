use super::acceptance::Refusal;
use super::{json_hash, Scope, WorkspaceSource};
pub(super) use crate::domain::TaskAccessChoices as Choices;
use crate::domain::{
    TaskAccessChecks as Checks, TaskAccessCommands as Commands, TaskAccessCompletion as Completion,
    TaskAccessProgression as Progression, TaskAccessStart as Start, WorkflowFamily,
};
use crate::provider_compatibility::BundleSet;
use crate::store::Store;
use crate::workspace::reservation;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

#[cfg(test)]
pub(super) mod tests;

const VERSION: i64 = 3;
const CHANGED: &str = "Task permissions changed. Review the task again.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskKind {
    Ordinary,
    Replacement,
    ReviewRequired,
}

impl TaskKind {
    pub(super) fn read(db: &Connection, task: &str, reserved_attempt: &str) -> Result<Self> {
        if db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_links WHERE successor_task_id=?1)",
            [task],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(Self::Replacement);
        }
        let reviewed_separately = reservation::input(db, task)?.is_some()
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE task_id=?1 AND id!=?2)
                     OR EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=?1)",
                params![task, reserved_attempt],
                |row| row.get::<_, bool>(0),
            )?;
        Ok(if reviewed_separately {
            Self::ReviewRequired
        } else {
            Self::Ordinary
        })
    }
}

impl Choices {
    pub(super) fn validate(self, family: WorkflowFamily, task: TaskKind) -> Result<()> {
        ensure!(
            family == WorkflowFamily::Trip
                || (self.progression == Progression::Manual
                    && self.completion == Completion::Human),
            "Single agent results need your review."
        );
        ensure!(
            task != TaskKind::Replacement || self.start == Start::WhenEligible,
            "Keep the replacement's explicit start decision."
        );
        ensure!(
            self.completion == Completion::Human || task == TaskKind::Ordinary,
            "Review this result yourself."
        );
        ensure!(
            !self.resumes_automatically()
                || self
                    == Self {
                        start: Start::WhenEligible,
                        commands: Commands::Covered,
                        checks: Checks::Reviewed,
                        progression: Progression::ReviewedTrip,
                        completion: self.completion,
                    },
            "Full access with a separate local decision needs every Full access permission."
        );
        Ok(())
    }

    pub(super) fn accepts_locally(self) -> bool {
        match self.completion {
            Completion::Human => false,
            Completion::Local | Completion::LocalWithFullAccess => true,
        }
    }

    // Selecting every limited choice never implies this permission.
    pub(super) fn resumes_automatically(self) -> bool {
        match self.completion {
            Completion::Human | Completion::Local => false,
            Completion::LocalWithFullAccess => true,
        }
    }

    pub(super) fn applicable_to(self, family: WorkflowFamily) -> Self {
        match family {
            WorkflowFamily::Trip => self,
            // One combined decision cannot leave broad single agent choices behind.
            WorkflowFamily::SingleAgent if self.resumes_automatically() => Self::default(),
            WorkflowFamily::SingleAgent => Self {
                progression: Progression::Manual,
                completion: Completion::Human,
                ..self
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    Legacy,
    Limited(Choices),
}

impl Access {
    pub(super) fn bypasses_manual(self) -> bool {
        match self {
            Self::Legacy => true,
            Self::Limited(choices) => choices.start == Start::WhenEligible,
        }
    }

    pub(super) fn covers_commands(self) -> bool {
        match self {
            Self::Legacy => true,
            Self::Limited(choices) => choices.commands == Commands::Covered,
        }
    }

    pub(super) fn covers_checks(self) -> bool {
        match self {
            Self::Legacy => true,
            Self::Limited(choices) => choices.checks == Checks::Reviewed,
        }
    }

    pub(super) fn reviewed_trip(self) -> bool {
        match self {
            Self::Legacy => true,
            Self::Limited(choices) => choices.progression == Progression::ReviewedTrip,
        }
    }

    pub(super) fn reserves_local_review(self) -> bool {
        match self {
            Self::Legacy => false,
            Self::Limited(choices) => choices.accepts_locally(),
        }
    }
}

pub(super) struct Terms {
    choices: Choices,
    restore_id: Option<String>,
    pub(super) scope_hash: String,
}

fn restore_identity(db: &Connection) -> Result<Option<String>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT state,json_extract(detail_json,'$.operation_id')
             FROM recovery_records WHERE id='database-restore-hold'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((state, id)) = row else {
        return Ok(None);
    };
    ensure!(
        state == "resolved_quiescent" && uuid::Uuid::parse_str(&id)?.to_string() == id,
        CHANGED
    );
    Ok(Some(id))
}

impl Terms {
    pub(super) fn review(
        db: &Connection,
        bundles: &BundleSet,
        task: &str,
        scope: &Scope,
        choices: Choices,
    ) -> Result<Self> {
        ensure!(
            reservation::ordinary(db, task)?
                && scope.unsupported().is_none()
                && !scope.needs_preparation(bundles)
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_workflow_selections
                     WHERE task_id=?1 AND workspace_mode='isolated_worktree')",
                    [task],
                    |row| row.get::<_, bool>(0),
                )?,
            CHANGED
        );
        let kind = TaskKind::read(db, task, &scope.attempt)?;
        let family = if scope.single {
            WorkflowFamily::SingleAgent
        } else {
            WorkflowFamily::Trip
        };
        choices.validate(family, kind)?;
        let restore_id = restore_identity(db)?;
        let scope_hash = json_hash(&(
            "task_access_v3",
            VERSION,
            &scope.hash,
            json_hash(&choices)?,
            &restore_id,
        ))?;
        Ok(Self {
            choices,
            restore_id,
            scope_hash,
        })
    }

    pub(super) fn save(&self, tx: &Transaction<'_>, grant: &str, request_hash: &str) -> Result<()> {
        let choices = serde_json::to_string(&self.choices)?;
        ensure!(
            tx.execute(
                "INSERT INTO task_access_terms(grant_id,terms_version,choices_json,request_hash,restore_id)
                 SELECT id,?2,?3,?4,?5 FROM task_access_grants
                 WHERE id=?1 AND state='queued' AND attempt_id IS NULL AND scope_hash=?6",
                params![
                    grant,
                    VERSION,
                    choices,
                    request_hash,
                    self.restore_id,
                    self.scope_hash
                ],
            )? == 1,
            CHANGED
        );
        if self.choices.accepts_locally() {
            ensure!(
                tx.execute(
                    "INSERT INTO task_local_acceptance(grant_id,task_id,reserved_attempt,task_version,disposition)
                     SELECT id,task_id,reserved_attempt,ready_version,'reserved' FROM task_access_grants
                     WHERE id=?1 AND state='queued' AND attempt_id IS NULL",
                    [grant],
                )? == 1,
                CHANGED
            );
        }
        Ok(())
    }

    #[cfg(test)]
    fn replay(&self, db: &Connection, store: &Store, id: &str, request_hash: &str) -> Result<()> {
        ensure!(
            queued(db, store, id)? == Access::Limited(self.choices)
                && db.query_row(
                    "SELECT g.scope_hash=?2 AND c.request_hash=?3
                     FROM task_access_grants g JOIN task_access_terms c ON c.grant_id=g.id
                     WHERE g.id=?1",
                    params![id, self.scope_hash, request_hash],
                    |row| row.get::<_, bool>(0),
                )?,
            CHANGED
        );
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Grant {
    pub(super) id: String,
    pub(super) task: String,
    pub(super) version: i64,
    pub(super) attempt: String,
    folder: String,
    pub(super) hash: String,
}

pub(super) fn has_companion(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    // A read-only inspection can precede the first writable schema-6 open.
    let installed = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='task_access_terms')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    Ok(installed
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_access_terms WHERE grant_id=?1)",
            [id],
            |row| row.get::<_, bool>(0),
        )?)
}

impl Grant {
    pub(super) fn read(db: &Connection, id: &str) -> Result<Self> {
        Ok(db.query_row(
            "SELECT task_id,ready_version,reserved_attempt,folder,scope_hash
             FROM task_access_grants g WHERE id=?1
               AND EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=g.task_id)",
            [id],
            |row| {
                Ok(Self {
                    id: id.to_owned(),
                    task: row.get(0)?,
                    version: row.get(1)?,
                    attempt: row.get(2)?,
                    folder: row.get(3)?,
                    hash: row.get(4)?,
                })
            },
        )?)
    }

    pub(super) fn verify(
        &self,
        db: &Connection,
        bundles: &BundleSet,
        source: WorkspaceSource<'_>,
    ) -> Result<Access> {
        let scope = Scope::build(db, &self.task, self.version, false, source)?;
        self.verify_scope(db, bundles, &scope)
    }

    pub(super) fn verify_scope(
        &self,
        db: &Connection,
        bundles: &BundleSet,
        scope: &Scope,
    ) -> Result<Access> {
        ensure!(
            scope.attempt == self.attempt && scope.folder == self.folder,
            CHANGED
        );
        if !has_companion(db, &self.id)? {
            ensure!(
                scope.hash == self.hash && scope.unsupported().is_none(),
                CHANGED
            );
            return Ok(Access::Legacy);
        }
        let (version, raw, restore_id, request_hash): (i64, String, Option<String>, String) =
            db.query_row(
                "SELECT terms_version,choices_json,restore_id,request_hash FROM task_access_terms WHERE grant_id=?1",
                [&self.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
        ensure!(version == VERSION, CHANGED);
        let choices: Choices = serde_json::from_str(&raw)?;
        let terms = Terms::review(db, bundles, &self.task, scope, choices)?;
        ensure!(
            raw == serde_json::to_string(&choices)?
                && restore_id == terms.restore_id
                && terms.scope_hash == self.hash,
            CHANGED
        );
        // The same audited human decision used by target replacements must still exist.
        ensure!(
            db.query_row(
                "SELECT count(*)=1 AND min(s.action IS 'authorize' AND r.request_hash=?4)
                 FROM target_queue_steps s JOIN operation_receipts r ON r.operation_id=s.operation_id
                   AND r.actor_key='human_control' AND r.operation_kind='human_command'
                 WHERE s.task_id=?1 AND s.version=?2 AND s.operation_id=?3
                   AND (s.grant_attempt IS NULL OR EXISTS(
                       SELECT 1 FROM workspaces w JOIN task_branch_owners o ON o.workspace_id=w.id
                       JOIN attempts a ON a.id=w.attempt_id AND a.task_id=o.task_id
                       WHERE w.attempt_id=s.grant_attempt AND o.attempt_id=w.attempt_id
                         AND o.task_id=s.task_id AND (o.state='owned' OR
                           (o.state='reserved' AND a.status='workspace_reserved' AND w.state='reserved'
                            AND o.head=a.base_revision AND w.worktree_head=a.base_revision
                            AND EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=a.id
                              AND c.task_id=a.task_id AND c.repository_identity=w.repository_identity
                              AND c.state='reserved')))
                         AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'))",
                params![self.task, self.version, self.id, request_hash],
                |row| row.get::<_, bool>(0),
            )?,
            CHANGED
        );
        Ok(Access::Limited(terms.choices))
    }
}

#[cfg(test)]
fn queued(db: &Connection, store: &Store, id: &str) -> Result<Access> {
    let grant = Grant::read(db, id)?;
    let checked = super::checked_grant(db, &store.compatibility_bundles, &grant.task, None)?
        .ok_or_else(|| anyhow::anyhow!(CHANGED))?;
    ensure!(checked.grant == grant, CHANGED);
    Ok(checked.access)
}

fn running(db: &Connection, store: &Store, id: &str, attempt: &str) -> Result<Access> {
    let grant = Grant::read(db, id)?;
    ensure!(
        grant.attempt == attempt
            && super::grant_row(db, attempt, true)?.is_some_and(|row| row.0 == id)
            && reservation::pin_binding(db, attempt)?.is_some()
            && !crate::workflow::end::blocks_attempt(db, attempt)?,
        CHANGED
    );
    grant.verify(
        db,
        &store.compatibility_bundles,
        WorkspaceSource::PendingStart,
    )
}

pub(super) fn has_open_hold(db: &Connection, attempt: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')
           OR EXISTS(SELECT 1 FROM blocked_checkout_actors WHERE attempt_id=?1)
           OR EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
                AND state NOT IN ('rejected','finished','cancelled','superseded'))
           OR EXISTS(SELECT 1 FROM permission_requests WHERE attempt_id=?1
                AND (state='pending' OR delivery_state IN ('not_reserved','reserved','unknown','deny_required')))",
        [attempt],
        |row| row.get(0),
    )
}

pub(super) struct Handoff<'a> {
    pub(super) grant: &'a str,
    pub(super) attempt: &'a str,
    pub(super) review_version: i64,
    pub(super) snapshot: &'a str,
    pub(super) candidate: &'a str,
    pub(super) evidence_hash: &'a str,
}

impl Handoff<'_> {
    // Binding records the coordinator's evidence identity. It does not decide
    // whether that evidence is sufficient to accept a result.
    pub(super) fn bind(&self, tx: &Transaction<'_>, store: &Store) -> Result<()> {
        self.ready(tx, store)?;
        ensure!(
            tx.execute(
                "UPDATE task_local_acceptance SET disposition='pending',task_version=?3,
                    snapshot_id=?4,candidate_hash=?5,evidence_hash=?6
                 WHERE grant_id=?1 AND reserved_attempt=?2 AND disposition='reserved'
                   AND task_version=?3-1 AND EXISTS(SELECT 1 FROM tasks WHERE id=task_local_acceptance.task_id
                     AND version=?3-1 AND lifecycle IN ('in_progress','validation') AND attention='none')",
                params![
                    self.grant,
                    self.attempt,
                    self.review_version,
                    self.snapshot,
                    self.candidate,
                    self.evidence_hash
                ],
            )? == 1,
            Refusal::Task
        );
        Ok(())
    }

    pub(super) fn ready(&self, db: &Connection, store: &Store) -> Result<()> {
        self.current(db)?;
        ensure!(
            running(db, store, self.grant, self.attempt)
                .context(Refusal::Permission)?
                .reserves_local_review(),
            Refusal::Permission
        );
        Ok(())
    }

    pub(super) fn pending(&self, db: &Connection, store: &Store) -> Result<bool> {
        ensure!(
            Grant::read(db, self.grant)
                .and_then(|grant| {
                    grant.verify(
                        db,
                        &store.compatibility_bundles,
                        WorkspaceSource::PendingStart,
                    )
                })
                .context(Refusal::Permission)?
                .reserves_local_review(),
            Refusal::Permission
        );
        self.current(db)?;
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_local_acceptance l JOIN tasks t ON t.id=l.task_id
             JOIN task_access_grants g ON g.id=l.grant_id AND g.task_id=t.id AND g.state='expired'
             WHERE l.grant_id=?1 AND l.reserved_attempt=?2 AND l.disposition='pending'
               AND l.task_version=?3 AND l.snapshot_id=?4 AND l.candidate_hash=?5 AND l.evidence_hash=?6
               AND t.version=?3 AND t.lifecycle='awaiting_review' AND t.attention='needs_human_review')",
            params![
                self.grant,
                self.attempt,
                self.review_version,
                self.snapshot,
                self.candidate,
                self.evidence_hash
            ],
            |row| row.get(0),
        )?)
    }

    fn current(&self, db: &Connection) -> Result<()> {
        ensure!(
            reservation::pin_binding(db, self.attempt)
                .context(Refusal::Workspace)?
                .is_some(),
            Refusal::Workspace
        );
        ensure!(
            !crate::workflow::end::blocks_attempt(db, self.attempt)?
                && crate::workflow::unsettled_effects(db, self.attempt)?.is_empty(),
            Refusal::Hold
        );
        // The owner token and the checkout identity are separate values.
        let saved: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_access_grants g
             JOIN attempts a ON a.task_id=g.task_id AND a.id=g.attempt_id AND a.id=g.reserved_attempt
             JOIN workspaces w ON w.attempt_id=a.id AND w.path=g.folder AND w.state='ready'
             JOIN snapshots s ON s.attempt_id=a.id AND s.workspace_id=w.id AND s.id=a.accepted_snapshot_id
             JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=a.task_id AND o.workspace_id=w.id
             JOIN delivery_workspaces d ON d.workspace_id=w.id
             WHERE g.id=?1 AND a.id=?2 AND a.phase='awaiting_human_review' AND a.status='running'
               AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings b WHERE b.attempt_id=a.id AND b.family!='trip')
               AND a.human_acceptance_at IS NULL AND a.candidate_hash=?3 AND s.manifest_hash=?3
               AND s.id=?4 AND s.kind='accepted' AND s.complete=1 AND o.head=s.candidate_head AND o.state='owned')",
            params![self.grant, self.attempt, self.candidate, self.snapshot],
            |row| row.get(0),
        )?;
        ensure!(saved, Refusal::Workspace);
        ensure!(!has_open_hold(db, self.attempt)?, Refusal::Hold);
        Ok(())
    }
}
