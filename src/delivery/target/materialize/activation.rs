use super::{
    branch, delivery, json_hash, notice, reservation, tree, Checkpoint, Observation, Request,
    CHANGED,
};
use crate::{
    config::InstancePaths,
    delivery::target::{
        self, capacity, history, model::Replay, successor, wire::Scope, OperationState,
    },
    workflow::{progression, start, task_access},
    workspace::cleanup,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

const CAPACITY: &str =
    "Allow one plan review, one code review and one final review. Check the task limit.";
const REMOTE: &str =
    "Check the selected GitHub repository in Project settings. Review the replacement on the Mac.";

#[derive(PartialEq)]
struct Binding {
    link: String,
    proposal: String,
    scope: Scope,
    identity: String,
    receipts: String,
}

struct Evidence {
    binding: Binding,
    saved: Box<history::Saved>,
    steps: Vec<Replay>,
}

fn binding(db: &Connection, task: &str, base: &str) -> Result<Binding> {
    db.query_row(
        "SELECT l.link_id,l.proposal_id,t.project_id,l.source_task_id,p.attempt_id,
                p.live_version,pr.repository_identity,json_array(c.digest,e.digest,c.restore_id)
         FROM target_links l JOIN target_bound_sources p ON p.proposal_id=l.proposal_id
         JOIN target_evidence c ON c.operation_id=p.proposal_id AND c.checkpoint_hash=p.checkpoint_hash
           AND c.restore_id IS (SELECT json_extract(detail_json,'$.operation_id') FROM recovery_records
               WHERE id='database-restore-hold')
         JOIN target_evidence e ON e.operation_id=l.link_id AND e.proposal_id=p.proposal_id
           AND e.checkpoint_hash=p.checkpoint_hash AND e.restore_id IS c.restore_id
         JOIN tasks t ON t.id=l.successor_task_id JOIN projects pr ON pr.id=t.project_id
         JOIN tasks original ON original.id=l.source_task_id AND original.project_id=t.project_id
           AND original.title=t.title AND original.description=t.description
           AND original.acceptance_criteria_json=t.acceptance_criteria_json
           AND original.role_overrides_json IS t.role_overrides_json
         JOIN task_starting_branches b ON b.task_id=t.id AND b.branch=p.target_branch
           AND b.selected_tip=p.target_oid
         JOIN task_workflow_selections w ON w.task_id=t.id AND w.family='trip'
           AND w.workspace_mode='isolated_worktree' AND w.allow_parallel=0
         WHERE t.id=?1 AND p.target_oid=?2 AND l.disposition!='retired'
           AND NOT EXISTS(SELECT depends_on_task_id FROM task_dependencies WHERE task_id=t.id
               EXCEPT SELECT depends_on_task_id FROM task_dependencies WHERE task_id=original.id)
           AND NOT EXISTS(SELECT depends_on_task_id FROM task_dependencies WHERE task_id=original.id
               EXCEPT SELECT depends_on_task_id FROM task_dependencies WHERE task_id=t.id)
           AND t.knowledge_selection_json IS NULL AND t.knowledge_preparation_json IS NULL",
        params![task, base],
        |r| Ok(Binding {
            link: r.get(0)?,
            proposal: r.get(1)?,
            scope: Scope {
                project_id: r.get(2)?,
                task_id: r.get(3)?,
                attempt_id: r.get(4)?,
                task_version: r.get(5)?,
            },
            identity: r.get(6)?,
            receipts: r.get(7)?,
        }),
    ).context(CHANGED)
}

pub(crate) fn remote_access(db: &Connection, point: &Checkpoint) -> Result<Option<i64>> {
    let Some(remote) = &point.target.remote else {
        if target::installed(db)? {
            successor::grant::retained(db, point)?;
        }
        return Ok(None);
    };
    ensure!(successor::published::matches_remote(db, point)?, REMOTE);
    let version = db
        .query_row(
            "SELECT d.version FROM tasks t
             JOIN delivery_repositories d ON d.project_id=t.project_id
             WHERE t.id=?1 AND d.registration=?2 AND d.repository=?3",
            params![
                point.source.task_id,
                point.target.registration,
                remote.repository
            ],
            |r| r.get(0),
        )
        .context(REMOTE)?;
    successor::grant::retained(db, point)?;
    Ok(Some(version))
}

fn current(db: &Connection, task: &str, proof: &Evidence) -> Result<Option<i64>> {
    let point = proof.saved.point();
    let base = &point.target.local;
    cleanup::require_live(db, &point.source.task_id)?;
    cleanup::require_live(db, task)?;
    let common = Path::new(
        proof
            .binding
            .identity
            .strip_prefix("git:")
            .context(CHANGED)?,
    );
    ensure!(
        target::retained_source(db, point)?
            && !start::restore_held(db)?
            && reservation::input(db, task)?.is_none()
            && reservation::input(db, &point.source.task_id)?
                .as_ref()
                .map(json_hash)
                .transpose()?
                == point.selected_input_hash
            && delivery::generation(db, &point.source.attempt_id, false)?
                == point.source.workspace_generation
            && point.source.branch == branch::task_name(&point.source.task_id),
        CHANGED
    );
    ensure!(
        notice::observe(common, &point.target.branch)? == Observation::Commit(base.to_owned()),
        "The local target moved. Keep both copies and review the target changes on the Mac."
    );
    branch::require_task_head(common, &point.source.task_id, &point.source.head)?;
    remote_access(db, point)
}

fn evidence(db: &Connection, task: &str, base: &str) -> Result<Evidence> {
    let binding = binding(db, task, base)?;
    let scope = &binding.scope;
    let (latest, saved) = history::latest_comparison(db, scope)?.context(CHANGED)?;
    let receipt = history::lookup(db, scope, &binding.link)?
        .context(CHANGED)?
        .receipt;
    let target::wire::Decision::Link {
        changed_scope,
        revisions,
        ..
    } = receipt.request.decision
    else {
        anyhow::bail!(CHANGED);
    };
    ensure!(
        latest == binding.proposal
            && receipt.state == OperationState::Applied
            && receipt.request.proposal_id.as_ref() == Some(&binding.proposal)
            && (changed_scope || saved.comparison().affected_inputs.is_empty())
            && successor::published::acknowledged(saved.point(), changed_scope, &revisions)
            && saved.point().target.local == base,
        CHANGED
    );
    let history::Proof::Replay(steps) = history::evidence(db, scope, &binding.link)? else {
        anyhow::bail!(CHANGED);
    };
    ensure!(!steps.is_empty(), CHANGED);
    Ok(Evidence {
        binding,
        saved,
        steps,
    })
}

pub(crate) fn queue(db: &Connection, task: &str, base: &str) -> Result<()> {
    if !target::installed(db)? {
        return Ok(());
    }
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT disposition,proposal_id FROM target_links WHERE successor_task_id=?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((state, proposal)) = row else {
        return Ok(());
    };
    if state == "consumed" {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM target_materializations m JOIN target_links l
               ON l.link_id=m.link_id AND l.consumed_attempt_id=m.attempt_id
             JOIN workspaces w ON w.id=m.workspace_id AND w.attempt_id=m.attempt_id
             JOIN target_evidence e ON e.operation_id=l.link_id AND e.proposal_id=l.proposal_id
             WHERE l.successor_task_id=?1 AND l.disposition='consumed'
               AND json_extract(m.result_json,'$.checkpoint_hash')=e.checkpoint_hash
               AND json_extract(m.result_json,'$.tree')=m.tree_oid
               AND length(json_extract(m.result_json,'$.manifest_hash'))=64
               AND json_type(m.result_json,'$.changes')='array')",
                [task],
                |r| r.get::<_, bool>(0),
            )?,
            CHANGED
        );
        return Ok(());
    }
    ensure!(state == "held", CHANGED);
    let proof = evidence(db, task, base)?;
    current(db, task, &proof)?;
    // Every linked draft starts in planning, including an unchanged scope.
    let quote = capacity::quote(db, &proposal, capacity::Next::ScopeChange)?.context(CAPACITY)?;
    ensure!(
        quote.reserved == 0 && quote.missing_total == 0 && quote.missing() == Default::default(),
        CAPACITY
    );
    Ok(())
}

pub(crate) fn linked(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(target::installed(db)?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_links WHERE consumed_attempt_id=?1)",
            [attempt],
            |r| r.get::<_, bool>(0),
        )?)
}

pub(crate) fn queued(db: &Connection, task: &str) -> Result<bool> {
    Ok(target::installed(db)? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_links WHERE successor_task_id=?1 AND disposition='held')",
        [task], |r| r.get::<_, bool>(0),
    )?)
}

pub(super) fn permission(db: &Connection, attempt: &str) -> Result<()> {
    delivery::require_local_write(db, attempt)?;
    let grant: Option<String> = db
        .query_row(
            "SELECT state FROM task_access_grants WHERE attempt_id=?1",
            [attempt],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(state) = grant {
        ensure!(
            state == "active" && task_access::check_access_binding(db, attempt)?.is_some(),
            "Review task access before applying the replacement."
        );
    }
    ensure!(
        !crate::workflow::end::blocks_attempt(db, attempt)?
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
                 AND kind IN ('pause_now','cancel') AND state NOT IN ('rejected','finished','cancelled','superseded'))",
                [attempt], |r| r.get::<_, bool>(0),
            )?,
        CHANGED
    );
    Ok(())
}

fn planning(db: &Connection, attempt: &str) -> Result<(String, String)> {
    Ok(db.query_row(
        "SELECT a.task_id,a.base_revision FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
         WHERE a.id=?1 AND a.phase='planning' AND a.plan_hash IS NULL AND a.plan_approved_at IS NULL",
        [attempt], |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

pub(super) fn allowance(db: &Connection, attempt: &str) -> Result<()> {
    ensure!(
        progression::has_capacity(db, attempt, 3)?
            && db.query_row(
                "SELECT count(*)=3
                 FROM target_links l JOIN target_residuals r ON r.link_id=l.link_id
                 JOIN trip_review_balances b ON b.attempt_id=l.consumed_attempt_id
                   AND b.review_kind=r.review_kind
                 JOIN trip_review_limits lim ON lim.task_id=l.successor_task_id
                 WHERE l.consumed_attempt_id=?1 AND r.reserved=0 AND b.committed=0
                   AND b.initial_left+b.extension_left>0
                   AND lim.extra_repairs=l.extra_repairs AND lim.delivery_cap IS coalesce(
                       (SELECT g.delivery_cap FROM target_grants g JOIN target_operations o
                        ON o.operation_id=g.operation_id WHERE g.link_id=l.link_id
                          AND g.delivery_cap IS NOT NULL ORDER BY o.sequence DESC LIMIT 1),l.delivery_cap)
                   AND b.initial_left=r.initial_left AND b.extension_left=r.extension_left+
                     coalesce((SELECT sum(CASE r.review_kind WHEN 'code' THEN g.code
                       WHEN 'plan' THEN g.plan ELSE g.final_review END)
                       FROM target_grants g WHERE g.link_id=l.link_id AND g.consumed_attempt_id=?1),0)",
                [attempt], |r| r.get::<_, bool>(0),
            )?,
        CAPACITY
    );
    Ok(())
}

fn claimed(db: &Connection, attempt: &str) -> Result<(String, Evidence, Option<i64>)> {
    let (task, base) = planning(db, attempt)?;
    let proof = evidence(db, &task, &base)?;
    let selection = current(db, &task, &proof)?;
    allowance(db, attempt)?;
    Ok((task, proof, selection))
}

pub(crate) fn reserved(db: &Connection, attempt: &str) -> Result<()> {
    if linked(db, attempt)? {
        claimed(db, attempt)?;
    }
    Ok(())
}

pub(crate) struct Activation {
    task: String,
    proof: Evidence,
    tree: String,
    workspace: String,
    generation: String,
    branch: String,
    setup: String,
    selection: Option<i64>,
}

impl Activation {
    pub(crate) fn load(db: &Connection, paths: &InstancePaths, attempt: &str) -> Result<Self> {
        permission(db, attempt)?;
        let (task, proof, selection) = claimed(db, attempt)?;
        let (workspace, branch) = db.query_row(
            "SELECT workspace_id,generation FROM task_branch_owners
             WHERE attempt_id=?1 AND state='owned'",
            [attempt],
            |r| Ok((r.get::<_, String>(0)?, r.get(1)?)),
        )?;
        ensure!(!start::workspace_held(db, attempt, &workspace)?, CHANGED);
        let generation = delivery::generation(db, attempt, false)?;
        let setup = reservation::replay_binding(db, attempt)?.context(CHANGED)?;
        let tree = match proof
            .steps
            .iter()
            .rev()
            .find_map(|step| step.replacement.as_ref())
        {
            Some(revision) => revision.tree.clone(),
            // A first-step conflict has an empty prefix and no replacement revision.
            None => tree::replay(paths, proof.saved.point(), proof.saved.comparison())?.tree,
        };
        Ok(Self {
            task,
            proof,
            tree,
            workspace,
            generation,
            branch,
            setup,
            selection,
        })
    }

    pub(crate) fn request<'a>(&'a self, attempt: &'a str) -> Request<'a> {
        Request {
            link_id: &self.proof.binding.link,
            point: self.proof.saved.point(),
            comparison: self.proof.saved.comparison(),
            steps: &self.proof.steps,
            tree: &self.tree,
            task_id: &self.task,
            attempt_id: attempt,
            workspace_id: &self.workspace,
            workspace_generation: &self.generation,
            branch_generation: &self.branch,
            setup_binding: &self.setup,
        }
    }

    pub(crate) fn recheck(&self, db: &Connection, attempt: &str) -> Result<()> {
        permission(db, attempt)?;
        let (task, base) = planning(db, attempt)?;
        // Evidence rows are immutable. Compare their digests without decoding
        // the full comparison and replay again under the publication lock.
        ensure!(current(db, &task, &self.proof)? == self.selection, REMOTE);
        allowance(db, attempt)?;
        ensure!(
            task == self.task
                && self.proof.binding == binding(db, &task, &base)?
                && !start::workspace_held(db, attempt, &self.workspace)?
                && reservation::replay_binding(db, attempt)?.as_ref() == Some(&self.setup)
                && delivery::generation(db, attempt, false)? == self.generation
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=?1
                     AND workspace_id=?2 AND generation=?3 AND state='owned' AND branch=?4)",
                    params![
                        attempt,
                        self.workspace,
                        self.branch,
                        branch::task_name(&task)
                    ],
                    |r| r.get::<_, bool>(0),
                )?,
            CHANGED
        );
        Ok(())
    }
}
