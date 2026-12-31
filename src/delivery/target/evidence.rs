use super::{
    checkpoint::{self, Ready},
    model::{Checkpoint, Combination, Comparison, Method, Observation, Remote, Target},
    notice, tree, verify,
    wire::{Command, Decision},
};
use crate::{
    checks::CheckSpec,
    config::InstancePaths,
    delivery::{self, git, journal, round, Scratch},
    provider_compatibility::BundleSet,
    snapshot::comparison::{accepted_manifest, Request},
    store::json_hash,
    workflow::{progression, task_access},
    workspace::{self, reservation, setup},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::json;
use uuid::Uuid;

const REFRESH: &str = "The task, target or check inputs changed. Compare again.";

pub(super) struct Prepared {
    pub checkpoint: Checkpoint,
    pub comparison: Comparison,
    pub plan: Option<verify::Plan>,
    pub checkout: Option<tree::Checkout>,
}

impl Prepared {
    pub(super) fn commands(&self) -> Option<&[CheckSpec]> {
        self.plan.as_ref().map(|p| p.commands.as_slice())
    }

    fn require_saved(&self, saved: Saved<'_>) -> Result<()> {
        ensure!(
            self.checkpoint == *saved.point
                && self.comparison == *saved.comparison
                && json_hash(&self.commands())? == json_hash(&saved.commands)?,
            REFRESH
        );
        Ok(())
    }
}

pub(super) fn history(
    db: &Connection,
    records: &[journal::Record],
    project: &str,
    point: &Checkpoint,
    repository: &str,
) -> Result<()> {
    let s = &point.source;
    let mut records = records
        .iter()
        .filter(|r| r.target.task_id == s.task_id)
        .peekable();
    let mut count = 0;
    while let Some(record) = records.next() {
        let matches = match records.peek() {
            Some(next) => record.precedes(db, next, &s.attempt_id)?,
            None => record.reviewed_source(db, s)?,
        };
        ensure!(
            matches
                && (count > 0 || record.action == "create")
                && (!matches!(record.state.as_str(), "open" | "pushed")
                    || record.published.as_ref() == Some(&record.head))
                && record.registration == point.target.registration
                && record.target_branch == point.target.branch
                && record.target.project_id.as_deref() == Some(project)
                && record.repository_identity.as_deref().is_none_or(|id| id == repository)
                && record.selected_input.as_ref().map(json_hash).transpose()?
                    == point.selected_input_hash
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1 AND actor_key=?2
                     AND operation_kind='pull_request_v5' AND request_hash=?3 AND result_json=?4)",
                    params![record.id, s.task_id, record.request, serde_json::to_string(record)?],
                    |r| r.get::<_, bool>(0),
                )?,
            "Check the publication history before continuing."
        );
        count += 1;
    }
    ensure!(
        db.query_row(
            "SELECT count(*) FROM operation_receipts WHERE actor_key=?1 AND operation_kind='pull_request_v5'",
            [&s.task_id], |r| r.get::<_, usize>(0),
        )? == count,
        "Restore the publication history before continuing."
    );
    Ok(())
}

fn saved_files(db: &Connection, paths: &InstancePaths, ready: &Ready, repo: &str) -> Result<()> {
    let s = &ready.source;
    let subject = json!({
        "task_id":s.task_id, "attempt_id":s.attempt_id, "base_revision":s.base,
        "workspace_mode":"isolated_worktree", "workspace_identity":repo,
        "candidate":{"snapshot_id":s.snapshot_id,"manifest_hash":s.candidate_hash,"candidate_head":s.head}
    });
    let (manifest, _, _) = progression::checked_source(db, &subject, &paths.artifacts, false)?;
    let (parent, tree, proof): (String, String, String) = db.query_row(
        "SELECT parent,tree,proof FROM local_review_rounds WHERE freeze_id=?1
         AND attempt_id=?2 AND commit_oid=?3 AND snapshot_id=?4 AND candidate_hash=?5",
        params![
            s.round_id,
            s.attempt_id,
            s.head,
            s.snapshot_id,
            s.candidate_hash
        ],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    round::published_source(
        db,
        &s.attempt_id,
        &s.round_id,
        &proof,
        (&parent, &s.head, &tree),
        &s.candidate_hash,
    )?;
    if ready.accepted {
        let request = Request {
            project_id: Some(ready.project.clone()),
            task_id: s.task_id.clone(),
            attempt_id: s.attempt_id.clone(),
            snapshot_id: s
                .accepted_snapshot_id
                .clone()
                .context("Check human acceptance.")?,
            candidate_hash: s.candidate_hash.clone(),
            index: None,
        };
        ensure!(
            json_hash(&accepted_manifest(db, &request)?)? == json_hash(&manifest)?,
            REFRESH
        );
        if request.snapshot_id != s.snapshot_id {
            crate::snapshot::verify_saved(
                &manifest,
                &s.candidate_hash,
                &paths.artifacts.join("snapshots").join(&request.snapshot_id),
                None,
            )?;
        }
        delivery::checks::evidence(db, &request)?;
    }
    Ok(())
}

// Explicit actions only. Use a dedicated reader on the blocking worker, never
// the shared store connection or the transaction that will record the effect.
pub(super) fn observe(
    db: &Connection,
    bundles: &BundleSet,
    paths: &InstancePaths,
    ready: &Ready,
    remote: Option<&Remote>,
) -> Result<Checkpoint> {
    ensure!(
        db.is_autocommit() && db.path().map(std::path::Path::new) == Some(paths.database.as_path()),
        "Open the current instance on a separate reader."
    );
    let s = &ready.source;
    let registration = delivery::repositories(db, &ready.project)?;
    if let Some(live) = remote {
        ensure!(
            registration.settings["reason"] == ""
                && registration.settings["selected"] == live.repository
                && matches!(live.target, Observation::Commit(_))
                && !matches!(live.head, Observation::Unknown),
            "Confirm the selected remote and refresh both branches."
        );
    }
    if ready.trip {
        crate::trip::require_attempt_ready(db, &s.attempt_id, None)?;
    }
    if ready.active_access && !ready.paused {
        ensure!(
            task_access::can_advance_in(db, bundles, &s.attempt_id)?,
            REFRESH
        );
    }
    setup::require_pinned_ready(db, &s.attempt_id)?;
    ensure!(
        delivery::generation(db, &s.attempt_id, false)? == s.workspace_generation
            && reservation::input(db, &s.task_id)? == ready.selected,
        REFRESH
    );
    let owner = workspace::branch::Owner::for_round(db, &s.attempt_id, None)?;
    owner.verify()?;
    ensure!(
        owner.head == s.head
            && owner.name == s.branch
            && owner.task == s.task_id
            && owner.repo.identity == registration.repo.identity
            && workspace::index_matches_base(&owner.repo.root, &s.head)?,
        REFRESH
    );
    saved_files(db, paths, ready, &owner.repo.identity)?;
    ensure!(
        paths.artifacts.canonicalize()? == paths.artifacts
            && !paths.artifacts.starts_with(&registration.repo.root)
            && !paths.artifacts.starts_with(&owner.repo.root),
        "Review comparison storage."
    );
    let dir = paths.artifacts.join(format!("target-{}", Uuid::new_v4()));
    journal::directory(&dir)?;
    let scratch = Scratch(dir);
    journal::directory(&scratch.0.join("home"))?;
    let git = git::Git::inspect(&owner.repo, &scratch.0, None)?;
    let policy = reservation::commit_key(db, &s.task_id)?;
    ensure!(round::Policy::inspect(&git)?.key()? == policy, REFRESH);
    let (local, head) = notice::identity(
        &owner.repo,
        &scratch.0,
        &git.fingerprint,
        &ready.branch,
        &s.task_id,
    )?;
    ensure!(head == s.head, REFRESH);
    let target = Target {
        registration: registration.registration,
        branch: ready.branch.clone(),
        local,
        remote: remote.cloned(),
    };
    let point = Checkpoint {
        source: s.clone(),
        target,
        method: Method::Squash,
        git_hash: git.fingerprint,
        selected_input_hash: ready.selected.as_ref().map(json_hash).transpose()?,
        configuration_hash: json_hash(&("unavailable", policy, registration.config_hash))?,
        checks: Vec::new(),
        combined_tree: None,
    };
    ensure!(
        !paths.root.join("delivery").try_exists()?,
        "Check the previous delivery."
    );
    history(
        db,
        &journal::entries(paths)?,
        &ready.project,
        &point,
        &registration.repo.identity,
    )?;
    point.identity()?;
    Ok(point)
}

pub(super) struct Saved<'a> {
    pub point: &'a Checkpoint,
    pub comparison: &'a Comparison,
    pub commands: Option<&'a [CheckSpec]>,
}

pub(super) fn prepare(
    db: &Connection,
    bundles: &BundleSet,
    paths: &InstancePaths,
    ready: &Ready,
    command: &Command,
    remote: Option<&Remote>,
    saved: Option<Saved<'_>>,
) -> Result<Prepared> {
    match (&command.decision, &saved) {
        (Decision::Compare { live }, None) => ensure!(*live == remote.is_some(), REFRESH),
        (Decision::Compare { .. }, _) | (_, None) => anyhow::bail!(REFRESH),
        (_, Some(old)) => ensure!(old.point.target.remote.as_ref() == remote, REFRESH),
    }
    let mut point = observe(db, bundles, paths, ready, remote)?;
    let expected = saved.as_ref().map_or(&point, |saved| saved.point);
    let tx = db.unchecked_transaction()?;
    checkpoint::revalidate(&tx, ready, command, expected)?;
    let grant = checkpoint::held_grant(&tx, ready, command)?.then_some(command);
    tx.commit()?;
    let (comparison, checkout) = if let Some(saved) = &saved {
        point.source.task_version = saved.point.source.task_version;
        ensure!(
            point.target == saved.point.target && point.git_hash == saved.point.git_hash,
            REFRESH
        );
        let checkout = tree::reproduce(paths, saved.point, saved.comparison, grant)?;
        point.combined_tree.clone_from(&saved.point.combined_tree);
        (saved.comparison.clone(), checkout)
    } else {
        let comparison = tree::compare(paths, &point)?;
        let checkout = match &comparison.combined {
            Combination::Conflict { .. } => None,
            Combination::Clean { tree, .. } => {
                point.combined_tree = Some(tree.clone());
                Some(tree::checkout(paths, &point, &comparison)?)
            }
        };
        (comparison, checkout)
    };
    let plan = checkout
        .as_ref()
        .and_then(|private| verify::inspect(db, &point.source, private.files()).ok())
        .filter(|plan| super::wire::validate_commands(&plan.commands).is_ok());
    if matches!(
        command.decision,
        Decision::Verify {} | Decision::Approve { .. }
    ) {
        ensure!(plan.is_some(), "Review the unavailable combined checks.");
    }
    if let Some(plan) = &plan {
        point
            .configuration_hash
            .clone_from(&plan.configuration_hash);
        point.checks.clone_from(&plan.checks);
    }
    point.identity()?;
    let prepared = Prepared {
        checkpoint: point,
        comparison,
        plan,
        checkout,
    };
    if let Some(saved) = saved {
        prepared.require_saved(saved)?;
    }
    recheck(db, bundles, paths, ready, &prepared, remote)?;
    let tx = db.unchecked_transaction()?;
    checkpoint::revalidate(&tx, ready, command, &prepared.checkpoint)?;
    tx.commit()?;
    Ok(prepared)
}

pub(super) fn recheck(
    db: &Connection,
    bundles: &BundleSet,
    paths: &InstancePaths,
    ready: &Ready,
    prepared: &Prepared,
    remote: Option<&Remote>,
) -> Result<()> {
    let mut current = observe(db, bundles, paths, ready, remote)?;
    let point = &prepared.checkpoint;
    current.source.task_version = point.source.task_version;
    ensure!(
        current.source == point.source
            && current.target == point.target
            && current.git_hash == point.git_hash
            && current.selected_input_hash == point.selected_input_hash,
        REFRESH
    );
    if let Some(plan) = &prepared.plan {
        let private = prepared.checkout.as_ref().context(REFRESH)?;
        let now = verify::inspect(db, &point.source, private.files())?;
        ensure!(
            now.configuration_hash == point.configuration_hash
                && now.checks == point.checks
                && json_hash(&now.commands)? == json_hash(&plan.commands)?,
            REFRESH
        );
    } else {
        ensure!(
            current.configuration_hash == point.configuration_hash,
            REFRESH
        );
    }
    Ok(())
}
