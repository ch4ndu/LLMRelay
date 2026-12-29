use super::{progression, start};
use crate::delivery::target::gate::{self, Step};
use crate::domain::{HumanCommand, KnowledgePreparationAction};
use crate::store::{json_hash, Store};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

#[cfg(test)]
mod tests;

pub(super) const REWORK_CHANGED: &str =
    "The rework reservation changed. Refresh the task and check recovery.";

pub(crate) struct Proof {
    attempt: String,
    boundary: Boundary,
    permit: Option<gate::Permit>,
}

enum Boundary {
    Work(Step),
    Materialization(String),
}

impl Proof {
    pub(crate) fn read(store: &Store, attempt: &str, step: Step) -> Result<Self> {
        Ok(Self {
            attempt: attempt.into(),
            boundary: Boundary::Work(step),
            permit: gate::prepare(store, attempt, step)?,
        })
    }

    pub(crate) fn recheck(&self, db: &Connection, attempt: &str, step: Step) -> Result<()> {
        ensure!(
            self.attempt == attempt
                && matches!(self.boundary, Boundary::Work(expected) if expected == step),
            gate::Held
        );
        if let Some(permit) = &self.permit {
            permit.recheck(db, attempt, step).context(gate::Held)
        } else {
            ensure!(
                gate::pin(db, attempt).context(gate::Held)?.is_none(),
                gate::Held
            );
            current(db, attempt)
        }
    }
}

// The parent still owns the claim. Only the materializer may attach the child
// workspace and transfer it. Pin the reservation across both control commits.
pub(crate) fn materialization_pin(
    db: &Connection,
    task: &str,
    attempt: &str,
) -> Result<Option<String>> {
    let row: Option<(String, String)> = db.query_row(
        "SELECT p.id,json_array(t.id,t.project_id,a.id,a.status,a.phase,a.base_revision,a.plan_hash,
            a.configuration_revision,a.plan_approved_at,a.step_budget,
            i.id,i.operation_id,i.state,i.updated_at,i.result_json,i.scope_hash,i.configuration_hash,
            i.carry_plan_approval,i.feedback,p.id,s.id,s.manifest_hash,s.snapshot_base,
            c.id,c.repository_identity,c.separate_workspace,c.parked_generation,
            w.id,w.path,w.policy_json,o.generation,o.branch,o.head,
            child.id,child.state,child.path,child.policy_json,owner.generation)
         FROM rework_intents i JOIN attempts a ON a.id=i.new_attempt_id
         JOIN attempts p ON p.id=i.parent_attempt_id AND p.id=a.parent_attempt_id
           AND p.task_id=a.task_id AND p.status='rework_staging' AND p.base_revision=a.base_revision
         JOIN tasks t ON t.id=a.task_id JOIN projects project ON project.id=t.project_id
         JOIN claims c ON c.attempt_id=p.id AND c.task_id=t.id AND c.state='running'
           AND c.repository_identity=project.repository_identity
         JOIN workspaces w ON w.attempt_id=p.id AND w.state='ready'
           AND w.repository_identity=c.repository_identity AND w.base_revision=p.base_revision
           AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
         JOIN snapshots s ON s.id=i.snapshot_id AND s.attempt_id=p.id AND s.complete=1
           AND (s.kind='candidate' OR (s.kind='accepted' AND p.accepted_snapshot_id=s.id
             AND p.candidate_hash=s.manifest_hash))
         LEFT JOIN task_branch_owners o ON o.attempt_id=p.id
         LEFT JOIN workspaces child ON child.attempt_id=a.id
         LEFT JOIN task_branch_owners owner ON owner.attempt_id=a.id
         WHERE t.id=?1 AND a.id=?2 AND t.lifecycle='in_progress' AND t.archived_at IS NULL
           AND a.setup_operation_id IS NULL AND ((i.carry_plan_approval=0 AND a.phase='planning'
             AND a.plan_hash IS NULL AND a.plan_approved_at IS NULL)
             OR (i.carry_plan_approval=1 AND a.phase='implementation'
               AND a.plan_hash=p.plan_hash AND a.plan_approved_at IS NOT NULL))
           AND a.scope_hash=i.scope_hash AND a.configuration_hash=i.configuration_hash
           AND EXISTS(SELECT 1 FROM audit_events e WHERE e.operation_id=i.operation_id
             AND e.actor_kind='human' AND e.event_code='rework.lineage.created'
             AND e.entity_kind='attempt' AND e.entity_id=a.id
             AND json_extract(e.detail_json,'$.parent_attempt_id')=p.id
             AND json_extract(e.detail_json,'$.carry_plan_approval')=i.carry_plan_approval
             AND json_extract(e.detail_json,'$.feedback')=i.feedback)
           AND ((i.state='paused' AND ((a.status='held' AND t.attention IN ('paused','none'))
             OR (a.status='restart_parked' AND t.attention='restart_parked')))
             OR (i.state='recovery_required' AND a.status='needs_recovery'
               AND t.attention IN ('paused','needs_recovery','none')))
           AND (t.attention!='none' OR EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id
             AND kind='continue' AND state IN ('requested','draining')))
           AND json_type(i.result_json)='object'
           AND coalesce(json_extract(i.result_json,'$.cancellation_pending'),0)=0
           AND (o.attempt_id IS NULL OR (o.state='owned' AND o.task_id=t.id
             AND o.workspace_id=w.id AND o.head=s.snapshot_base))
           AND (child.id IS NULL OR (child.repository_identity=c.repository_identity
             AND child.base_revision=a.base_revision AND child.worktree_head=s.snapshot_base
             AND json_extract(child.policy_json,'$.lineage_snapshot_id')=s.id
             AND (child.state='reserved' OR (i.state='recovery_required' AND child.state='recovery_required'))))
           AND (owner.attempt_id IS NULL OR (owner.state='reserved' AND owner.parent=p.id
             AND owner.task_id=t.id AND owner.workspace_id=child.id AND owner.branch=o.branch
             AND owner.head=s.snapshot_base))
           AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=t.id AND n.rowid>a.rowid)
           AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=a.id)
           AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id
             AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
           AND NOT EXISTS(SELECT 1 FROM claims WHERE attempt_id=a.id)
           AND NOT EXISTS(SELECT 1 FROM claims WHERE attempt_id=p.id AND id!=c.id
             AND state IN ('reserved','launching','running','unknown','stopping'))
           AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id
             AND kind IN ('cancel','pause_now','pause_after_role')
             AND state IN ('requested','draining','held','recovery_required'))",
        params![task, attempt],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    let Some((parent, facts)) = row else {
        return Ok(None);
    };
    current(db, attempt)?;
    crate::workspace::branch::managed(db, &parent)?;
    Ok(Some(json_hash(&facts)?))
}

pub(crate) fn current(db: &Connection, attempt: &str) -> Result<()> {
    ensure!(
        !start::restore_held(db)?
            && (!progression::installed(db)? || progression::can_spend(db, attempt)?),
        gate::Held
    );
    Ok(())
}

pub(crate) fn same_base(db: &Connection, attempt: &str) -> Result<()> {
    current(db, attempt)?;
    gate::ordinary(db, attempt, Step::FreshWork)
}

pub(super) fn resumes_work(action: &str) -> bool {
    matches!(
        action,
        "continue"
            | "continue_manager"
            | "run_next"
            | "retry"
            | "change_manager_safe_boundary"
            | "change_manager_interrupt"
            | "checkpoint_switch"
    )
}

pub(super) fn human(store: &Store, command: &HumanCommand) -> Result<Option<Proof>> {
    let (attempt, step) = match command {
        HumanCommand::HumanReview {
            attempt_id,
            decision,
            ..
        } => match decision.as_str() {
            "accept" => (attempt_id, Step::Accept),
            "request_changes" => (attempt_id, Step::FreshWork),
            _ => return Ok(None),
        },
        HumanCommand::Progression {
            attempt_id,
            action,
            gate,
            ..
        } => {
            let Some(step) = progression_step(action, gate) else {
                return Ok(None);
            };
            (attempt_id, step)
        }
        HumanCommand::ReplanMissingChecks { attempt_id, .. }
        | HumanCommand::ReplanAfterTerminalReview { attempt_id, .. }
        | HumanCommand::RequestPlanChanges { attempt_id, .. } => (attempt_id, Step::FreshWork),
        HumanCommand::PrepareNextRunKnowledge { request }
            if matches!(
                request.action,
                KnowledgePreparationAction::SaveAndContinueRework
            ) =>
        {
            (&request.parent_attempt_id, Step::FreshWork)
        }
        HumanCommand::ApprovePlan { attempt_id, .. } => (attempt_id, Step::InitialWork),
        HumanCommand::ApplyTransition { proposal_id, .. } => {
            let proposal: Option<(String, String)> = store
                .lock()?
                .query_row(
                    "SELECT attempt_id,json_extract(payload_json,'$.phase') FROM controls
                 WHERE id=?1 AND kind='transition_proposal' AND state='proposed'",
                    [proposal_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((attempt, phase)) = proposal else {
                return Ok(None);
            };
            return transition(&phase)
                .map(|step| Proof::read(store, &attempt, step))
                .transpose();
        }
        HumanCommand::Control {
            task_id, action, ..
        } if resumes_work(action) => {
            let db = store.lock()?;
            let attempt: Option<(String, bool)> = db.query_row(
                "SELECT a.id,EXISTS(SELECT 1 FROM attempts p WHERE p.id=a.parent_attempt_id
                    AND p.status='rework_staging') OR EXISTS(SELECT 1 FROM rework_intents i
                    WHERE i.new_attempt_id=a.id AND i.state NOT IN ('completed','cancelled'))
                 FROM attempts a JOIN tasks t ON t.id=a.task_id
                 WHERE a.task_id=?1 AND t.lifecycle!='ready' ORDER BY a.created_at DESC,a.rowid DESC LIMIT 1",
                [task_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?;
            let Some((attempt, pending)) = attempt else {
                return Ok(None);
            };
            if action == "continue" && pending {
                let pin = materialization_pin(&db, task_id, &attempt)?.context(REWORK_CHANGED)?;
                return Ok(Some(Proof {
                    attempt,
                    boundary: Boundary::Materialization(pin),
                    permit: None,
                }));
            }
            drop(db);
            return Proof::read(store, &attempt, Step::FreshWork).map(Some);
        }
        _ => return Ok(None),
    };
    Proof::read(store, attempt, step).map(Some)
}

pub(super) fn control<'a>(
    proof: Option<&'a Proof>,
    db: &Connection,
    task: &str,
    attempt: &str,
    action: &str,
) -> Result<Option<&'a str>> {
    if !resumes_work(action) {
        return Ok(None);
    }
    let proof = proof.context(gate::Held)?;
    if let Boundary::Materialization(pin) = &proof.boundary {
        ensure!(
            action == "continue"
                && proof.attempt == attempt
                && materialization_pin(db, task, attempt)?.as_ref() == Some(pin),
            REWORK_CHANGED
        );
        return Ok(Some(pin));
    }
    proof.recheck(db, attempt, Step::FreshWork)?;
    Ok(None)
}

pub(super) fn progression_step(action: &str, gate: &str) -> Option<Step> {
    match action {
        "accept" => Some(Step::Accept),
        "review" => transition(gate),
        "repair" | "waive" | "replan" | "fresh_plan" => Some(Step::FreshWork),
        _ => None,
    }
}

pub(super) fn transition(phase: &str) -> Option<Step> {
    match phase {
        "plan_review" => Some(Step::InitialWork),
        "code_review" => Some(Step::CodeReview),
        "final_review" => Some(Step::FinalReview),
        _ => None,
    }
}

pub(super) fn review(
    proof: Option<&Proof>,
    db: &Connection,
    attempt: &str,
    step: Step,
) -> Result<()> {
    recheck(proof, db, attempt, step)?;
    if step == Step::InitialWork && gate::latest_relevant(db, attempt, Some("plan"))?.is_some() {
        gate::ordinary(db, attempt, Step::FreshWork)?;
    }
    Ok(())
}

pub(super) fn recheck(
    proof: Option<&Proof>,
    db: &Connection,
    attempt: &str,
    step: Step,
) -> Result<()> {
    proof.context(gate::Held)?.recheck(db, attempt, step)
}
