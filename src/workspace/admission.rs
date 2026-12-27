//! Check the worktree while other sessions can still write. Acquiring the
//! writer starts a new snapshot, so validate the inputs of that check again.
use super::{branch, reservation};
use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

pub(crate) struct Inspected {
    attempt: String,
    binding: String,
    owner: Option<branch::Owner>,
}

fn task_facts(db: &Connection, attempt: &str) -> Result<String> {
    let facts: String = db.query_row(
        "SELECT json_array(a.task_id,a.status,a.phase,a.base_revision,a.parent_attempt_id,
            a.configuration_revision,a.configuration_hash,a.plan_hash,a.candidate_hash,
            a.selected_checks_revision,a.setup_operation_id,t.version,t.lifecycle,t.attention,
            t.archived_at,t.title,t.description,t.acceptance_criteria_json,
            p.id,p.repository_path,p.repository_identity,p.base_revision,
            w.id,w.path,w.state,w.policy_json,w.repository_identity,w.base_revision,w.worktree_head,
            o.task_id,o.workspace_id,o.branch,o.generation,o.head,o.state,o.parent,
            s.active_config_revision_id,s.readiness,s.setup_operation_id,s.manifest_hash,
            q.state,q.supersedes_setup_operation_id,r.id,r.state,r.proposal_json,r.proposal_hash,
            r.guidance_base_revision,r.guidance_hash,
            (SELECT json_group_array(json_array(id,state,ready_version,folder,scope_hash,attempt_id)
                ORDER BY id) FROM task_access_grants WHERE task_id=t.id),
            (SELECT json_group_array(json_array(id,kind,state) ORDER BY id) FROM controls
                WHERE attempt_id=a.id AND kind IN ('pause_now','cancel','pause_after_role')))
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         LEFT JOIN workspaces w ON w.attempt_id=a.id
         LEFT JOIN task_branch_owners o ON o.attempt_id=a.id
         LEFT JOIN trip_project_state s ON s.project_id=p.id
         LEFT JOIN trip_setup_operations q ON q.id=s.setup_operation_id
         LEFT JOIN trip_setup_operations r ON r.id=coalesce(a.setup_operation_id,
              CASE WHEN q.state='activated' THEN q.id ELSE q.supersedes_setup_operation_id END)
         WHERE a.id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    Ok(facts)
}

fn binding(db: &Connection, attempt: &str) -> Result<String> {
    let facts = task_facts(db, attempt)?;
    crate::store::json_hash(&(facts, reservation::setup_binding(db, attempt)?))
}

impl Inspected {
    pub(crate) fn read(tx: &Transaction<'_>, attempt: &str) -> Result<Self> {
        Ok(Self {
            attempt: attempt.to_owned(),
            binding: binding(tx, attempt)?,
            owner: branch::inspect_active(tx, attempt)?,
        })
    }

    pub(crate) fn recheck(&self, tx: &Transaction<'_>) -> Result<()> {
        ensure!(
            self.still_current(tx)?,
            "The task or its workspace changed during verification. Refresh the task."
        );
        Ok(())
    }

    fn still_current(&self, tx: &Transaction<'_>) -> Result<bool> {
        if self.binding != binding(tx, &self.attempt)? {
            return Ok(false);
        }
        branch::recheck_active(tx, &self.attempt, self.owner.as_ref())?;
        Ok(true)
    }

    pub(crate) fn write(self, db: &mut Connection) -> Result<Transaction<'_>> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.recheck(&tx)?;
        Ok(tx)
    }
}

pub(crate) enum KeyboardWorkspace {
    Managed(Box<Inspected>),
    Unmanaged { attempt: String, facts: String },
}

impl KeyboardWorkspace {
    pub(crate) fn read(tx: &Transaction<'_>, attempt: String) -> Result<Self> {
        if branch::managed(tx, &attempt)? {
            let inspected = Inspected::read(tx, &attempt)?;
            ensure!(
                inspected.owner.is_some(),
                "The task branch is no longer active."
            );
            Ok(Self::Managed(Box::new(inspected)))
        } else {
            // Original folders have no isolated-worktree pin to validate.
            let facts = task_facts(tx, &attempt)?;
            Ok(Self::Unmanaged { attempt, facts })
        }
    }

    pub(crate) fn recheck(self, tx: &Transaction<'_>) -> Result<()> {
        ensure!(
            self.still_current(tx)?,
            "The task or its workspace changed during verification. Refresh the task."
        );
        Ok(())
    }

    pub(crate) fn still_current(self, tx: &Transaction<'_>) -> Result<bool> {
        match self {
            Self::Managed(inspected) => inspected.still_current(tx),
            Self::Unmanaged { attempt, facts } => {
                Ok(!branch::managed(tx, &attempt)? && facts == task_facts(tx, &attempt)?)
            }
        }
    }
}

/// Ordinary TRIP sessions in reserved worktrees do several Git reads before
/// spawn or exact resume. Keep setup, original-folder and direct writer
/// admissions on their existing paths.
pub(crate) struct Session {
    pub(crate) attempt: String,
    key: String,
    inspected: Inspected,
}

fn session_binding(db: &Connection, session: &str) -> Result<Option<(String, String)>> {
    Ok(db.query_row(
        "SELECT a.id,json_array(s.role_generation_id,s.transcript_epoch,s.status,s.launch_state,
          s.capability_key,s.launch_config_json,s.capability_identity_json,s.setup_permit_id,
          s.native_session_id,g.status,g.role,g.authority_generation,g.config_revision,g.lane_id)
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN task_workspace_plans q ON q.task_id=a.task_id
         JOIN workspaces w ON w.attempt_id=a.id
         WHERE s.id=?1 AND a.setup_operation_id IS NULL AND q.reserved_base IS NOT NULL
           AND g.role NOT IN ('single_agent','single_agent_reviewer')
           AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
           AND coalesce(json_extract(w.policy_json,'$.validation'),0)=0",
        [session], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?)
}

impl Session {
    pub(crate) fn read(tx: &Transaction<'_>, session: &str) -> Result<Option<Self>> {
        let Some((attempt, key)) = session_binding(tx, session)? else {
            return Ok(None);
        };
        let inspected = Inspected::read(tx, &attempt)?;
        Ok(Some(Self {
            attempt,
            key,
            inspected,
        }))
    }

    pub(crate) fn write<'a>(
        self,
        db: &'a mut Connection,
        session: &str,
    ) -> Result<Transaction<'a>> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.recheck(&tx, session)?;
        Ok(tx)
    }

    pub(crate) fn recheck(self, tx: &Transaction<'_>, session: &str) -> Result<()> {
        self.inspected.recheck(tx)?;
        ensure!(
            session_binding(tx, session)? == Some((self.attempt, self.key)),
            "The session changed during workspace verification. Refresh the task."
        );
        Ok(())
    }
}
