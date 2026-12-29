use crate::delivery::{
    self,
    github::Remote,
    journal::{self, Record},
    merge::Integration,
    preview::Local,
    target::{
        self, gate,
        model::{Checkpoint, Method, Observation},
        tree, verify,
        wire::Scope,
    },
    transport::Transport,
    Application, Request, Scratch,
};
use crate::{store::json_hash, workspace};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

const REVIEW: &str = "Use Review target changes on the Mac. Compare both branches with GitHub and approve the current result.";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::delivery) struct Proof {
    pub(in crate::delivery) point: Checkpoint,
    proposal: String,
    approval: String,
    comparison: String,
    revision: String,
}

pub(in crate::delivery) fn revision(db: &Connection, task: &str) -> Result<Option<String>> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='target_operations')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    Ok(db.query_row(
        "SELECT operation_id FROM target_operations WHERE task_id=?1 ORDER BY sequence DESC LIMIT 1",
        [task],
        |r| r.get(0),
    ).optional()?)
}

impl Proof {
    pub(in crate::delivery) fn matches(&self, r: &Record) -> bool {
        let p = &self.point;
        let s = &p.source;
        p.identity().is_ok()
            && delivery::operation(&self.proposal)
            && delivery::operation(&self.approval)
            && delivery::operation(&self.revision)
            && s.review
                .as_ref()
                .is_none_or(|r| r.verdict == target::model::Verdict::Approved)
            && p.method == Method::Squash
            && r.method.as_deref() == Some("squash")
            && p.combined_tree.is_some()
            && s.task_id == r.target.task_id
            && s.attempt_id == r.target.attempt_id
            && s.accepted_snapshot_id.as_ref() == Some(&r.target.snapshot_id)
            && s.candidate_hash == r.target.candidate_hash
            && !s.cleared
            && s.branch_generation == r.generation
            && s.branch == r.branch
            && s.head == r.head
            && s.base == r.base
            && p.target.registration == r.registration
            && p.target.branch == r.target_branch
            && p.target.local == r.target_head
            && p.target.remote.as_ref().is_some_and(|remote| {
                remote.repository == r.repository
                    && matches!(&remote.target, Observation::Commit(id) if id == &r.target_head)
                    && match &remote.head {
                        Observation::Absent => true,
                        Observation::Commit(id) => id == &r.head,
                        Observation::Unknown => false,
                    }
            })
            && r.selected_input
                .as_ref()
                .map(json_hash)
                .transpose()
                .is_ok_and(|v| v == p.selected_input_hash)
            && r.integration.as_ref().is_none_or(|i| {
                i.parent == r.target_head && Some(&i.tree) == p.combined_tree.as_ref()
            })
    }

    fn current(&self, db: &Connection) -> Result<()> {
        ensure!(
            revision(db, &self.point.source.task_id)?.as_ref() == Some(&self.revision)
                && target::current(db, &self.point)?.as_ref() == Some(&self.proposal)
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM target_operations WHERE operation_id=?1
                     AND proposal_id=?2 AND action='approve' AND state='applied')",
                    params![self.approval, self.proposal],
                    |r| r.get::<_, bool>(0),
                )?,
            REVIEW
        );
        Ok(())
    }

    pub(in crate::delivery) fn checkout(
        &self,
        app: &Application,
        db: &Connection,
    ) -> Result<tree::Checkout> {
        let comparison = tree::compare(&app.paths, &self.point)?;
        ensure!(json_hash(&comparison)? == self.comparison, REVIEW);
        let checkout = tree::checkout(&app.paths, &self.point, &comparison)?;
        self.check_plan(db, checkout.files())?;
        Ok(checkout)
    }

    fn check_plan(&self, db: &Connection, files: &Path) -> Result<()> {
        let plan = verify::inspect(db, &self.point.source, files)?;
        ensure!(
            plan.configuration_hash == self.point.configuration_hash
                && plan.checks == self.point.checks,
            REVIEW
        );
        Ok(())
    }
}

// A readback of an outstanding merge is never a permit to dispatch work.
pub(in crate::delivery) struct Confirmation {
    pub(in crate::delivery) prior: Record,
    pub(in crate::delivery) pin: String,
}

impl Confirmation {
    pub(in crate::delivery) fn observe(
        db: &Connection,
        prior: &Record,
        result: &Integration,
    ) -> Result<Self> {
        let pin = Self::binding(db, prior, result)?;
        Ok(Self {
            prior: prior.clone(),
            pin,
        })
    }

    fn binding(db: &Connection, prior: &Record, result: &Integration) -> Result<String> {
        let proof = prior.combined.as_ref().context(REVIEW)?;
        let task = &prior.target.task_id;
        ensure!(
            prior.action == "merge"
                && matches!(prior.state.as_str(), "merging" | "queued")
                && proof.matches(prior)
                && result.valid(prior)
                && revision(db, task)?.as_ref() == Some(&proof.revision)
                && journal::matches_saved(db, prior)?
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM operation_receipts r
                     WHERE r.actor_key=?1 AND r.operation_kind='pull_request_v5'
                       AND r.operation_id=?2 AND r.request_hash=?3 AND r.result_json=?4
                       AND NOT EXISTS(SELECT 1 FROM operation_receipts n WHERE n.actor_key=?1
                         AND n.operation_kind=r.operation_kind AND n.operation_id!=r.operation_id
                         AND json_extract(n.result_json,'$.sequence')>=?5))",
                    params![
                        task,
                        prior.id,
                        prior.request,
                        serde_json::to_string(prior)?,
                        prior.sequence
                    ],
                    |r| r.get::<_, bool>(0),
                )?,
            REVIEW
        );
        let (approval, refs) = gate::squash_observation(
            db,
            prior.target.project_id.as_deref().context(REVIEW)?,
            &proof.point,
            result,
        )?;
        ensure!(
            approval.proposal_id == proof.proposal
                && approval.approval_id == proof.approval
                && json_hash(approval.comparison())? == proof.comparison
                && !approval
                    .comparison()
                    .original
                    .iter()
                    .any(|r| r.commit == result.commit),
            REVIEW
        );
        json_hash(&(prior, result, refs))
    }

    pub(in crate::delivery) fn recheck(&self, db: &Connection, result: &Integration) -> Result<()> {
        ensure!(Self::binding(db, &self.prior, result)? == self.pin, REVIEW);
        Ok(())
    }

    pub(in crate::delivery) fn inspect(
        &self,
        app: &Application,
        db: &Connection,
        local: &Local,
        client: &Transport,
        result: &Integration,
    ) -> Result<()> {
        let proof = self.prior.combined.as_ref().context(REVIEW)?;
        let point = &proof.point;
        let (target, head) = target::notice::identity(
            &local.repo,
            &client._scratch.0,
            &point.git_hash,
            &local.target,
            &point.source.task_id,
        )?;
        ensure!(
            head == point.source.head
                && point.git_hash == client.git.fingerprint
                && self.prior.repository_identity.as_ref() == Some(&local.repo.identity),
            REVIEW
        );
        if target == point.target.local {
            proof.checkout(app, db)?;
        } else {
            let source = &point.source;
            let (repo, _) = workspace::reservation::project(db, &source.task_id)?;
            ensure!(
                target == result.commit
                    && repo.common_directory == local.repo.common_directory
                    && delivery::generation(db, &source.attempt_id, false)?
                        == source.workspace_generation,
                REVIEW
            );
            workspace::setup::require_pinned_ready(db, &source.attempt_id)?;
            target::integration::verify_effects(&repo, point, result, local.input.as_ref(), None)?;
            // The original refs no longer exist as a pair. Export only the exact
            // approved tree already proved against the fetched squash and parent.
            let files = client._scratch.0.join("confirmed");
            journal::directory(&files)?;
            let files = Scratch(files);
            let prefix = files.0.to_str().context(REVIEW)?;
            client.git.run(&client.root, &["read-tree", &result.tree])?;
            client.git.run(
                &client.root,
                &["checkout-index", "--all", &format!("--prefix={prefix}/")],
            )?;
            proof.check_plan(db, &files.0)?;
        }
        self.recheck(db, result)
    }
}

pub(in crate::delivery) fn current(
    db: &Connection,
    attempt: &str,
    proof: Option<&Proof>,
) -> Result<()> {
    match (gate::poll(db, attempt, gate::Step::FreshWork), proof) {
        (gate::Status::Ordinary, None) => Ok(()),
        (gate::Status::CheckApproval, Some(saved)) => saved.current(db),
        _ => anyhow::bail!(REVIEW),
    }
}

pub(in crate::delivery) fn inspect(
    db: &Connection,
    request: &Request,
    local: &Local,
    client: &Transport,
    remote: &Remote,
    previous: Option<&Record>,
    mobile: bool,
) -> Result<Option<Proof>> {
    let (target, head) = target::notice::identity(
        &local.repo,
        &client._scratch.0,
        &client.git.fingerprint,
        &local.target,
        &request.task_id,
    )?;
    ensure!(head == local.head, REVIEW);
    let tx = db.unchecked_transaction()?;
    if target == local.source() {
        current(&tx, &request.attempt_id, None)?;
        tx.commit()?;
        return Ok(None);
    }
    ensure!(!mobile && target == remote.target, REVIEW);
    let scope = Scope {
        project_id: request.project_id.clone().context(REVIEW)?,
        task_id: request.task_id.clone(),
        task_version: local.version,
        attempt_id: Some(request.attempt_id.clone()),
    };
    let pushed = previous.filter(|r| {
        r.target == *request
            && r.published.as_ref() == Some(&local.head)
            && remote.head.as_ref() == Some(&local.head)
            && !r.pending()
    });
    let proof = if let Some(approval) = gate::approval(&tx, &scope)? {
        Proof {
            point: approval.point().clone(),
            comparison: json_hash(approval.comparison())?,
            proposal: approval.proposal_id,
            approval: approval.approval_id,
            revision: revision(&tx, &request.task_id)?.context(REVIEW)?,
        }
    } else {
        // The original absent-head approval stops matching after our confirmed push.
        let prior = pushed.and_then(|r| r.combined.as_ref()).context(REVIEW)?;
        ensure!(
            matches!(
                prior.point.target.remote.as_ref().map(|r| &r.head),
                Some(Observation::Absent)
            ) && gate::approved_before_push(&tx, &scope, &prior.point, &prior.approval)?,
            REVIEW
        );
        prior.clone()
    };
    current(&tx, &request.attempt_id, Some(&proof))?;
    tx.commit()?;
    let point = &proof.point;
    let observed = point.target.remote.as_ref().context(REVIEW)?;
    ensure!(
        point.target.local == target
            && point.target.registration == local.registration
            && point.target.branch == local.target
            && point.git_hash == client.git.fingerprint
            && point.source.head == head
            && point.source.base == local.base
            && point.source.branch == local.branch
            && point.source.attempt_id == request.attempt_id
            && point.source.task_id == request.task_id
            && point.source.branch_generation == local.generation
            && point.source.accepted_snapshot_id.as_ref() == Some(&request.snapshot_id)
            && point.source.candidate_hash == request.candidate_hash
            && point.selected_input_hash == local.input.as_ref().map(json_hash).transpose()?
            && observed.repository == local.repository
            && matches!(&observed.target, Observation::Commit(id) if id == &target)
            && match &observed.head {
                Observation::Absent =>
                    remote.head.is_none()
                        || pushed.is_some_and(|r| r.combined.as_ref() == Some(&proof)),
                Observation::Commit(id) => remote.head.as_ref() == Some(id) && id == &head,
                Observation::Unknown => false,
            },
        REVIEW
    );
    Ok(Some(proof))
}
