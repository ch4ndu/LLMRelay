use super::{progression, start};
use crate::delivery::target::gate::{self, Step};
use crate::domain::{HumanCommand, KnowledgePreparationAction};
use crate::provider_compatibility::BundleSet;
use crate::store::{json_hash, Store};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::sync::Arc;

#[cfg(test)]
mod tests;

pub(super) const REWORK_CHANGED: &str =
    "The rework reservation changed. Refresh the task and check recovery.";
pub(crate) const PUBLICATION_CHANGED: &str =
    "The published result or its evidence changed. Review the task, then retry workspace preparation.";

pub(crate) struct Proof {
    attempt: String,
    boundary: Boundary,
    bundles: Arc<BundleSet>,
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
            bundles: Arc::clone(&store.compatibility_bundles),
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
                gate::pin(db, &self.bundles, attempt)
                    .context(gate::Held)?
                    .is_none(),
                gate::Held
            );
            current(db, attempt)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReworkAuthority {
    Ordinary,
    Current,
    Changed,
}

impl ReworkAuthority {
    pub(crate) fn permits(self, published: bool) -> bool {
        matches!(
            (self, published),
            (Self::Current, true) | (Self::Ordinary, false)
        )
    }
}

pub(crate) fn rework_authority(db: &Connection, child: &str) -> Result<ReworkAuthority> {
    if !requires_publication_proof(db, child)? {
        return Ok(ReworkAuthority::Ordinary);
    }
    let saved: Option<String> = db.query_row(
        "SELECT CASE WHEN NOT json_valid(result_json) THEN NULL
           WHEN json_type(result_json,'$.published_rework')='text'
             THEN json_extract(result_json,'$.published_rework') END FROM rework_intents
         WHERE new_attempt_id=?1",
        [child],
        |r| r.get(0),
    )?;
    Ok(
        if saved.is_some() && saved == published_rework(db, child)? {
            ReworkAuthority::Current
        } else {
            ReworkAuthority::Changed
        },
    )
}

fn rework_for_approval(db: &Connection, child: &str) -> Result<Option<String>> {
    if !requires_publication_proof(db, child)? {
        return Ok(None);
    }
    published_rework(db, child)?
        .context(PUBLICATION_CHANGED)
        .map(Some)
}

fn save_rework_authority(db: &Connection, child: &str, proof: &str) -> Result<()> {
    ensure!(
        db.execute(
            "UPDATE rework_intents SET result_json=json_set(result_json,'$.published_rework',?1)
             WHERE new_attempt_id=?2 AND state IN ('paused','reserved')",
            params![proof, child],
        )? == 1,
        REWORK_CHANGED
    );
    Ok(())
}

pub(super) fn reserve_rework_retry(
    db: &Connection,
    task: &str,
    child: &str,
    recovery: &str,
    evidence: &str,
    now: &str,
) -> Result<bool> {
    let proof = rework_for_approval(db, child)?;
    let published = proof.is_some();
    // Read the hold stamp in the update. A later pause and Continue can also produce a reserved row.
    let changed = db.execute(
        "UPDATE rework_intents SET state='reserved',updated_at=?2,
           result_json=CASE WHEN ?5 THEN json_set(?1,'$.published_retry',
             json_object('hold',updated_at,'reserved',?2)) ELSE ?1 END
         WHERE new_attempt_id=?3 AND state='recovery_required' AND (NOT ?5 OR id=?6)
           AND COALESCE(json_extract(result_json,'$.cancellation_pending'),0)=0
           AND EXISTS(SELECT 1 FROM tasks WHERE id=?4 AND lifecycle='in_progress'
             AND attention='needs_recovery')",
        params![
            serde_json::json!({"human_evidence":evidence}).to_string(),
            now,
            child,
            task,
            published,
            recovery
        ],
    )?;
    ensure!(changed == 1, "attempt has no failed rework materialization");
    if let Some(proof) = proof {
        save_rework_authority(db, child, &proof)?;
    }
    Ok(published)
}

pub(crate) fn linked_publication_retry(db: &Connection, child: &str, hold: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=?1 AND state='reserved'
           AND json_extract(result_json,'$.published_retry.hold')=?2
           AND json_extract(result_json,'$.published_retry.reserved')=updated_at)",
        params![child, hold],
        |r| r.get(0),
    )?)
}

// Saving the proof changes the reservation, so the control pins the saved row.
pub(super) fn authorize_continue(
    db: &Connection,
    task: &str,
    attempt: &str,
    pin: &str,
) -> Result<String> {
    let Some(proof) = rework_for_approval(db, attempt)? else {
        return Ok(pin.to_owned());
    };
    save_rework_authority(db, attempt, &proof)?;
    materialization_pin(db, task, attempt)?.context(REWORK_CHANGED)
}

// Recovery replaces result_json. Only the original changes-requested decision can establish
// ordinary Single agent rework, even if other publication evidence has since disappeared.
pub(crate) fn requires_publication_proof(db: &Connection, child: &str) -> Result<bool> {
    let facts: Option<(bool, bool, bool, bool)> = db.query_row(
        "SELECT CASE WHEN json_valid(i.result_json) THEN
             json_type(i.result_json,'$.published_rework') IS NOT NULL
             OR json_type(i.result_json,'$.published_retry') IS NOT NULL ELSE 1 END,
           a.phase='agent_execution' OR b.family IS 'single_agent' OR source.family IS 'single_agent'
             OR EXISTS(SELECT 1 FROM workflow_result_bindings r
               WHERE r.attempt_id=p.id AND r.snapshot_id=i.snapshot_id),
           p.human_acceptance_at IS NOT NULL
             OR EXISTS(SELECT 1 FROM operation_receipts pr WHERE pr.operation_id=i.operation_id
               AND pr.actor_key=p.task_id AND pr.operation_kind='pull_request_v5')
             OR EXISTS(SELECT 1 FROM workflow_result_bindings r
               LEFT JOIN workflow_result_acceptances d ON d.result_binding_id=r.id
               WHERE r.attempt_id=p.id AND r.snapshot_id=i.snapshot_id
                 AND (r.state='accepted' OR d.decision='accepted')),
           EXISTS(SELECT 1 FROM workflow_result_bindings r
             JOIN workflow_result_acceptances d ON d.result_binding_id=r.id
             JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=p.id
               AND s.complete=1 AND s.manifest_hash=r.candidate_hash
               AND (s.kind='candidate' OR (s.kind='accepted' AND p.accepted_snapshot_id=s.id))
             WHERE r.attempt_id=p.id AND r.snapshot_id=i.snapshot_id AND r.state='changes_requested'
               AND r.candidate_hash=p.candidate_hash
               AND d.decision='changes_requested' AND d.operation_id=i.operation_id
               AND d.child_attempt_id=a.id AND d.candidate_hash=r.candidate_hash
               AND d.definition_hash=source.definition_hash AND d.criteria_hash=r.criteria_hash
               AND d.profile_binding_hash=r.profile_binding_hash
               AND source.family='single_agent' AND b.family='single_agent'
               AND b.parent_attempt_id=p.id AND b.source_snapshot_id=i.snapshot_id
               AND a.parent_attempt_id=p.id AND a.task_id=p.task_id)
         FROM rework_intents i JOIN attempts p ON p.id=i.parent_attempt_id
         JOIN attempts a ON a.id=i.new_attempt_id
         LEFT JOIN workflow_run_bindings source ON source.attempt_id=p.id
         LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id
         WHERE i.new_attempt_id=?1",
        [child],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    Ok(facts.is_some_and(|(marked, single, published, requested)| {
        marked || (single && (published || !requested))
    }))
}

// Staging copies only the accepted revision, renumbered to the child's first revision.
pub(crate) fn copied_rework_checks(
    db: &Connection,
    parent: &str,
    revision: i64,
    child: &str,
) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "WITH expected AS (
               SELECT 1 AS revision,check_id,selected_by FROM workflow_check_selections
               WHERE attempt_id=?1 AND revision=?2
             ), copied AS (
               SELECT revision,check_id,selected_by FROM workflow_check_selections WHERE attempt_id=?3
             )
             SELECT json_array(?2,1,(SELECT json_group_array(json_array(check_id,selected_by))
               FROM (SELECT check_id,selected_by FROM expected ORDER BY check_id)))
             WHERE NOT EXISTS(SELECT * FROM expected EXCEPT SELECT * FROM copied)
               AND NOT EXISTS(SELECT * FROM copied EXCEPT SELECT * FROM expected)",
            params![parent, revision, child],
            |row| row.get(0),
        )
        .optional()?)
}

fn published_rework(db: &Connection, child: &str) -> Result<Option<String>> {
    let lineage: Option<(String, String, String, String, String, String, String)> = db
        .query_row(
            "SELECT a.task_id,i.operation_id,p.id,s.manifest_hash,s.id,r.id,
                json_array(p.id,p.human_acceptance_at,a.id,i.id,
                i.operation_id,i.feedback,s.id,s.manifest_hash,o.generation,o.branch,o.head,
                r.id,r.criteria_hash,r.evidence_hash,r.profile_binding_hash,d.id,d.operation_id,d.request_hash,
                d.check_receipts_json,a.configuration_revision,a.configuration_hash,
                b.definition_id,b.definition_hash,b.evaluator_revision,b.execution_config_revision_id,
                b.execution_config_hash,b.selection_hash,b.scope_hash,
                writer.profile_revision_id,writer.admission_id,writer.policy_hash,
                writer.session_contract,writer.profile_hash)
             FROM rework_intents i JOIN attempts a ON a.id=i.new_attempt_id
               AND a.scope_hash=i.scope_hash AND a.configuration_hash=i.configuration_hash
             JOIN attempts p ON p.id=i.parent_attempt_id AND p.id=a.parent_attempt_id AND p.task_id=a.task_id
               AND p.status='rework_staging' AND p.configuration_revision=a.configuration_revision
               AND p.configuration_hash=a.configuration_hash
             JOIN workflow_run_bindings source ON source.attempt_id=p.id AND source.family='single_agent'
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
               AND b.parent_attempt_id=p.id AND b.source_snapshot_id=i.snapshot_id
               AND b.scope_hash=a.scope_hash AND b.definition_hash=source.definition_hash
               AND b.definition_id=source.definition_id AND b.definition_state=source.definition_state
               AND b.evaluator_revision=source.evaluator_revision
               AND b.execution_config_revision_id=source.execution_config_revision_id
               AND b.execution_config_hash IS source.execution_config_hash
               AND b.selection_hash=source.selection_hash
             JOIN workflow_run_profiles accepted ON accepted.attempt_id=p.id AND accepted.slot_key=?2
             JOIN workflow_run_profiles writer ON writer.attempt_id=a.id
               AND writer.slot_key=accepted.slot_key
               AND writer.profile_revision_id=accepted.profile_revision_id
               AND writer.admission_id=accepted.admission_id
               AND writer.policy_hash=accepted.policy_hash
               AND writer.session_contract=accepted.session_contract
               AND writer.profile_hash=accepted.profile_hash
             JOIN profile_admissions pa ON pa.id=writer.admission_id AND pa.state='activated'
               AND pa.profile_revision_id=writer.profile_revision_id
               AND pa.execution_config_revision_id=b.execution_config_revision_id
               AND pa.policy_hash=writer.policy_hash AND pa.session_contract=writer.session_contract
             JOIN snapshots s ON s.id=i.snapshot_id AND s.id=p.accepted_snapshot_id
               AND s.attempt_id=p.id AND s.kind='candidate' AND s.complete=1
             JOIN sealed_local_candidates c ON c.attempt_id=p.id AND c.snapshot_id=s.id
               AND c.candidate_hash=p.candidate_hash
             JOIN task_branch_owners o ON o.attempt_id=p.id AND o.state='owned' AND o.head=s.snapshot_base
             JOIN workflow_result_bindings r ON r.attempt_id=p.id AND r.snapshot_id=s.id
               AND r.candidate_hash=s.manifest_hash AND r.state='accepted'
             JOIN workflow_result_acceptances d ON d.result_binding_id=r.id AND d.decision='accepted'
               AND d.child_attempt_id IS NULL AND d.candidate_hash=r.candidate_hash
               AND d.definition_hash=source.definition_hash AND d.criteria_hash=r.criteria_hash
               AND d.profile_binding_hash=r.profile_binding_hash
             WHERE a.id=?1 AND a.phase='agent_execution' AND a.candidate_hash IS NULL
               AND a.accepted_snapshot_id IS NULL AND p.human_acceptance_at IS NOT NULL
               AND i.state NOT IN ('completed','cancelled') AND i.carry_plan_approval=0
               AND NOT EXISTS(SELECT 1 FROM workflow_result_acceptances request
                 WHERE request.operation_id=i.operation_id AND request.child_attempt_id=a.id
                   AND request.decision='changes_requested')
               AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.parent_attempt_id=p.id AND n.id!=a.id)",
            params![child, super::SINGLE_AGENT_SLOT],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((task, operation, parent, candidate, snapshot, binding, facts)) = lineage else {
        return Ok(None);
    };
    let Some(evidence) = super::accepted_writer_evidence(
        db,
        &parent,
        &candidate,
        &snapshot,
        super::AcceptedPhase::ReworkStaging,
        Some(&binding),
    )?
    else {
        return Ok(None);
    };
    let Some(selection) =
        copied_rework_checks(db, &parent, evidence.selected_check_revision, child)?
    else {
        return Ok(None);
    };
    let Some(receipt) = crate::delivery::settled_rework(db, &task, &operation)? else {
        return Ok(None);
    };
    Ok(Some(json_hash(&(facts, selection, evidence, receipt))?))
}

// Callers select agent_execution, a phase the pin accepts only with publication proof.
pub(super) fn published_continue_allowed(
    db: &Connection,
    task: &str,
    attempt: &str,
) -> Result<bool> {
    if super::pending_continue(db, attempt, None)? {
        return Ok(false);
    }
    match materialization_pin(db, task, attempt) {
        Ok(pin) => Ok(pin.is_some()),
        Err(error) if error.is::<gate::Held>() => Ok(false),
        Err(error) => Err(error),
    }
}

// The parent still owns the claim. Only the materializer may attach the child
// workspace and transfer it. Pin the reservation across both control commits.
pub(crate) fn materialization_pin(
    db: &Connection,
    task: &str,
    attempt: &str,
) -> Result<Option<String>> {
    let published = if requires_publication_proof(db, attempt)? {
        let Some(proof) = published_rework(db, attempt)? else {
            return Ok(None);
        };
        Some(proof)
    } else {
        None
    };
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
           AND a.setup_operation_id IS NULL AND ((i.carry_plan_approval=0
             AND a.phase=CASE WHEN ?3 THEN 'agent_execution' ELSE 'planning' END
             AND a.plan_hash IS NULL AND a.plan_approved_at IS NULL)
             OR (i.carry_plan_approval=1 AND a.phase='implementation'
               AND a.plan_hash=p.plan_hash AND a.plan_approved_at IS NOT NULL))
           AND a.scope_hash=i.scope_hash AND a.configuration_hash=i.configuration_hash
           AND (NOT ?3 OR (i.state='paused' AND a.status='held'))
           AND (?3 OR EXISTS(SELECT 1 FROM audit_events e WHERE e.operation_id=i.operation_id
             AND e.actor_kind='human' AND e.event_code='rework.lineage.created'
             AND e.entity_kind='attempt' AND e.entity_id=a.id
             AND json_extract(e.detail_json,'$.parent_attempt_id')=p.id
             AND json_extract(e.detail_json,'$.carry_plan_approval')=i.carry_plan_approval
             AND json_extract(e.detail_json,'$.feedback')=i.feedback))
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
        params![task, attempt, published.is_some()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    let Some((parent, facts)) = row else {
        return Ok(None);
    };
    current(db, attempt)?;
    crate::workspace::branch::managed(db, &parent)?;
    Ok(Some(match published {
        Some(proof) => json_hash(&(facts, proof))?,
        None => json_hash(&facts)?,
    }))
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
                    bundles: Arc::clone(&store.compatibility_bundles),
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
