use super::{
    checkpoint::{self, Ready},
    evidence, history,
    history::Proof,
    model::{
        CheckOutcome, Checkpoint, Combination, Comparison, Method, Observation, Remote, Verdict,
    },
    wire::{self, Command, Decision, Scope},
    OperationState,
};
use crate::{
    delivery::{
        self, dependencies, git, journal,
        merge::{Effect, Integration},
        oid, pull, round, safe_path,
        transport::Transport,
        Scratch,
    },
    operations::Application,
    store::json_hash,
    workspace::{self, reservation, RepositoryInfo},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};
use uuid::Uuid;

mod remote;
pub(crate) use remote::replacement;

const REFRESH: &str = "The task or target changed. Review the comparison again.";
const HISTORY: &str = "Check the local target history and the exact squash result.";
const STOPPED: &str = "The branch check stopped. Refresh before continuing.";

fn registered(
    db: &Connection,
    ready: &Ready,
    point: &Checkpoint,
) -> Result<delivery::RepositoryChoices> {
    ensure!(
        ready.source.attempt_id == point.source.attempt_id && ready.branch == point.target.branch,
        REFRESH
    );
    let registration = source_registration(db, &ready.project, point)?;
    journal::require_available(db, &registration.repo.identity, &ready.source.task_id)?;
    Ok(registration)
}

fn source_registration(
    db: &Connection,
    project: &str,
    point: &Checkpoint,
) -> Result<delivery::RepositoryChoices> {
    let registration = delivery::repositories(db, project)?;
    let owner = workspace::branch::Owner::for_round(db, &point.source.attempt_id, None)?;
    owner.verify()?;
    round::check_marker(db, &point.source.attempt_id, &owner.admin)?;
    ensure!(
        registration.registration == point.target.registration
            && registration.repo.common_directory == owner.repo.common_directory
            && owner.task == point.source.task_id
            && owner.head == point.source.head
            && owner.name == point.source.branch,
        REFRESH
    );
    Ok(registration)
}

// Explicit Mac action on a blocking worker with a separate autocommit reader.
// A failed read never supplies an absent head or a local-only comparison.
pub(super) fn remote(
    app: &Application,
    db: &Connection,
    ready: &Ready,
    point: &Checkpoint,
    allowed: &dyn Fn() -> bool,
) -> Result<Remote> {
    let live = || {
        app.dispatch_enabled()
            && !app.is_draining()
            && allowed()
            && matches!(crate::workflow::start::restore_held(db), Ok(false))
    };
    ensure!(live(), STOPPED);
    ensure!(
        ready.remote_available,
        "Select the GitHub repository in Project settings."
    );
    app.store.require_execution_unheld("publication")?;
    let bundles = &app.store.compatibility_bundles;
    let local = evidence::observe(db, bundles, &app.paths, ready, None)?;
    let mut source = ready.source.clone();
    source.task_version = point.source.task_version;
    ensure!(
        point.source == source
            && point.target.local == local.target.local
            && point.git_hash == local.git_hash
            && point.selected_input_hash == local.selected_input_hash,
        REFRESH
    );
    let registration = registered(db, ready, point)?;
    let start = ready.selected.as_ref().map_or(&source.base, |i| &i.parent);
    let observed = observe(
        &app.paths,
        &registration,
        point,
        start,
        &reservation::commit_key(db, &source.task_id)?,
        &live,
    )?;
    app.store.require_execution_unheld("publication")?;
    let current = registered(db, ready, point)?;
    ensure!(
        current.settings == registration.settings
            && current.config_hash == registration.config_hash
            && evidence::observe(db, bundles, &app.paths, ready, None)? == local
            && live(),
        REFRESH
    );
    Ok(observed)
}

fn observe(
    paths: &crate::config::InstancePaths,
    registration: &delivery::RepositoryChoices,
    point: &Checkpoint,
    start: &str,
    policy: &str,
    live: &dyn Fn() -> bool,
) -> Result<Remote> {
    let source = &point.source;
    let branch = &point.target.branch;
    let repository = registration.settings["selected"]
        .as_str()
        .filter(|name| {
            registration.settings["reason"] == ""
                && point
                    .target
                    .remote
                    .as_ref()
                    .is_none_or(|r| r.repository == *name)
        })
        .context("Select the GitHub repository in Project settings.")?;
    let client = Transport::new(&registration.repo, paths, repository)?;
    ensure!(
        client.git.fingerprint == point.git_hash
            && round::Policy::inspect(&client.git)?.key()? == policy,
        REFRESH
    );
    ensure!(live(), STOPPED);
    let observed = client.observe_while(branch, &source.branch, live)?;
    let history = journal::entries(paths)?;
    pull::require_destination(&history, &source.task_id, &observed, &source.branch, branch)?;
    for prior in history
        .iter()
        .filter(|r| r.target.task_id == source.task_id)
    {
        ensure!(
            prior.repository == repository
                && prior.actor_id == observed.actor_id
                && prior.actor == observed.actor
                && prior.repo_id == observed.repo_id
                && prior.repo_node == observed.node
                && prior.visibility == observed.visibility,
            "Check the GitHub account and linked repository."
        );
    }
    ensure!(
        observed.target == point.target.local,
        "The GitHub target differs from the local branch. Update the registered local branch and compare again."
    );
    ensure!(live(), STOPPED);
    client.fetch(branch, &observed.target, start, live)?;
    let (target, head) = client.refs_while(branch, &source.branch, live)?;
    ensure!(target == observed.target && head == observed.head, REFRESH);
    ensure!(live(), STOPPED);
    let current = Remote {
        repository: repository.to_owned(),
        target: Observation::Commit(target),
        head: head.map_or(Observation::Absent, Observation::Commit),
    };
    ensure!(
        point
            .target
            .remote
            .as_ref()
            .is_none_or(|old| old == &current),
        "The GitHub task branch changed. Review the replacement on the Mac."
    );
    Ok(current)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::delivery) struct Inspection {
    operation_id: String,
    proposal_id: String,
    checkpoint_hash: String,
    comparison_hash: String,
    registration: String,
    accepted_snapshot_id: String,
    proof: Integration,
    #[serde(deserialize_with = "Option::deserialize")]
    record_id: Option<String>,
}

impl Inspection {
    pub(super) fn view(&self) -> wire::Inspection<'_> {
        wire::Inspection {
            operation_id: &self.operation_id,
            commit: &self.proof.commit,
            first_parent: &self.proof.parent,
            tree: &self.proof.tree,
            recorded: self.record_id.is_some(),
        }
    }

    pub(in crate::delivery) fn recorded(
        &self,
        record_id: &str,
        inspection_id: &str,
        proposal_id: &str,
        point: &Checkpoint,
        comparison: &Comparison,
    ) -> Result<&Integration> {
        self.validate(
            Some(record_id),
            inspection_id,
            proposal_id,
            point,
            comparison,
        )
    }

    pub(super) fn validate(
        &self,
        record_id: Option<&str>,
        inspection_id: &str,
        proposal_id: &str,
        point: &Checkpoint,
        comparison: &Comparison,
    ) -> Result<&Integration> {
        ensure!(
            self.record_id.as_deref() == record_id
                && self.operation_id == inspection_id
                && self.proposal_id == proposal_id
                && record_id != Some(inspection_id)
                && self.checkpoint_hash == point.identity()?
                && self.comparison_hash == json_hash(comparison)?
                && self.registration == point.target.registration
                && point.source.accepted_snapshot_id.as_ref() == Some(&self.accepted_snapshot_id)
                && !point.source.cleared
                && point
                    .source
                    .review
                    .as_ref()
                    .is_none_or(|r| r.verdict == Verdict::Approved)
                && oid(&self.proof.commit)
                && oid(&self.proof.before_tree)
                && self.proof.commit != self.proof.parent
                && !comparison
                    .original
                    .iter()
                    .any(|r| r.commit == self.proof.commit)
                && self.proof.before_tree != self.proof.tree
                && self.proof.parent == point.target.local
                && point.combined_tree.as_ref() == Some(&self.proof.tree)
                && self.proof.method == "squash"
                && point.method == Method::Squash
                && json_hash(&self.proof.effects)?
                    == json_hash(&effects(&comparison.combined, &self.proof.tree)?)?,
            HISTORY
        );
        Ok(&self.proof)
    }
}

pub(in crate::delivery) struct Recorded {
    pub(super) saved: Box<history::Saved>,
    pub(super) inspection: Box<Inspection>,
    pub(super) proposal_id: String,
    pub(super) approval_id: String,
    pub(super) verification: super::model::Verification,
    pub(in crate::delivery) record_id: String,
}

impl Recorded {
    pub(in crate::delivery) fn point(&self) -> &Checkpoint {
        self.saved.point()
    }

    pub(in crate::delivery) fn proof(&self) -> &Integration {
        &self.inspection.proof
    }

    fn binding(&self) -> Result<String> {
        json_hash(&(
            &self.record_id,
            &self.proposal_id,
            &self.approval_id,
            &self.verification,
            &self.inspection,
        ))
    }
}

pub(in crate::delivery) fn verified_recording(
    db: &Connection,
    scope: &Scope,
) -> Result<Option<Recorded>> {
    let Some(record) = recorded(db, scope)? else {
        return Ok(None);
    };
    workspace::cleanup::require_merge_history(
        db,
        &scope.task_id,
        &record.point().source.branch_generation,
    )?;
    Ok(Some(record))
}

// Cleanup verifies its own journal against this identity, without recursively
// asking for the same cleanup journal while reading the recording.
pub(in crate::delivery) fn cleanup_binding(
    db: &Connection,
    scope: &Scope,
) -> Result<Option<String>> {
    recorded(db, scope)?
        .map(|record| record.binding())
        .transpose()
}

// Database history for display, including the original comparison epoch after
// restore. Consumers granting credit must also verify retained cleanup history.
pub(in crate::delivery) fn recorded(db: &Connection, scope: &Scope) -> Result<Option<Recorded>> {
    if !super::installed(db)? {
        return Ok(None);
    }
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    let record_id: Option<String> = db
        .query_row(
            &format!(
                "SELECT r.operation_id FROM target_operations r JOIN tasks t ON t.id=r.task_id
         JOIN attempts a ON a.id=r.attempt_id AND a.task_id=t.id
         JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='complete'
         WHERE r.task_id=?1 AND r.attempt_id=?2 AND t.project_id=?3 AND t.version=?4
           AND r.action='record_integration' AND r.state='applied' AND r.task_version<=t.version
           AND t.lifecycle='done' AND a.status='done' AND {accepted}
           AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM pending_publications WHERE task_id=t.id)
         ORDER BY r.sequence DESC LIMIT 1"
            ),
            params![
                scope.task_id,
                scope.attempt_id,
                scope.project_id,
                scope.task_version
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(record_id) = record_id else {
        return Ok(None);
    };
    let Proof::Recorded(inspection) = history::evidence(db, scope, &record_id)? else {
        anyhow::bail!(HISTORY)
    };
    let proposal_id = inspection.proposal_id.clone();
    let Proof::Comparison(saved) = history::evidence(db, scope, &proposal_id)? else {
        anyhow::bail!(HISTORY)
    };
    let point = saved.point();
    let approval_id = approval_at_recording(db, &record_id, &inspection, point, &scope.project_id)?;
    let approval = history::lookup(db, scope, &approval_id)?
        .context(HISTORY)?
        .receipt;
    let Decision::Approve {
        verification_id,
        manual,
    } = approval.request.decision
    else {
        anyhow::bail!(HISTORY)
    };
    let Proof::Verification(verification) = history::evidence(db, scope, &verification_id)? else {
        anyhow::bail!(HISTORY)
    };
    ensure!(
        approval.state == OperationState::Applied
            && verification.proposal_id == proposal_id
            && verification.checkpoint_hash == point.identity()?
            && matches!(
                (
                    verification.outcome,
                    manual,
                    saved.commands().map(|s| s.len())
                ),
                (CheckOutcome::Passed, false, Some(1..)) | (CheckOutcome::NoChecks, true, Some(0))
            )
            && dependencies::current_owner(db, &scope.task_id, &point.source.attempt_id)?
            && qualified(db, point)?,
        HISTORY
    );
    Ok(Some(Recorded {
        saved,
        inspection,
        proposal_id,
        approval_id,
        verification,
        record_id,
    }))
}

fn approval_at_recording(
    db: &Connection,
    record: &str,
    inspection: &Inspection,
    point: &Checkpoint,
    project: &str,
) -> Result<String> {
    let (approval, version): (String, i64) = db.query_row(
        "SELECT d.operation_id,r.task_version
         FROM target_operations r JOIN target_bound_sources b ON b.proposal_id=r.proposal_id
         JOIN target_operations i ON i.operation_id=?2 AND i.proposal_id=b.proposal_id
         JOIN target_operations d ON d.proposal_id=b.proposal_id AND d.sequence=(
           SELECT max(sequence) FROM target_operations WHERE proposal_id=b.proposal_id
             AND action IN ('approve','hold','link','cancel_link','verify') AND sequence<r.sequence)
         JOIN target_operations v ON v.proposal_id=b.proposal_id AND v.sequence=(
           SELECT max(sequence) FROM target_operations WHERE proposal_id=b.proposal_id
             AND action='verify' AND sequence<d.sequence)
         JOIN target_evidence e ON e.operation_id=r.operation_id
         WHERE r.operation_id=?1 AND b.target_oid=?3 AND b.combined_tree=?4
           AND d.action='approve' AND d.sequence<i.sequence AND i.sequence<r.sequence
           AND v.state='applied' AND v.operation_id=json_extract(d.result_json,'$.request.decision.verification_id')
           AND (SELECT count(*) FROM target_evidence x WHERE x.operation_id IN (b.proposal_id,i.operation_id,v.operation_id)
             AND x.restore_id IS e.restore_id AND x.checkpoint_hash=e.checkpoint_hash)=3",
        params![record, inspection.operation_id, point.target.local, point.combined_tree],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).context(HISTORY)?;
    ensure!(
        super::grant_chain(db, &inspection.proposal_id, project, &point.source, version)?,
        HISTORY
    );
    Ok(approval)
}

pub(in crate::delivery) fn qualified(db: &Connection, point: &Checkpoint) -> Result<bool> {
    let s = &point.source;
    let Some(mut source) = super::source(db, &s.attempt_id, s.prior_hold.clone())? else {
        return Ok(false);
    };
    if source.task_version < s.task_version {
        return Ok(false);
    }
    // Cleanup advances the task version without replacing the accepted result.
    source.task_version = s.task_version;
    let row: Option<(String, String)> = db.query_row(
        "SELECT p.repository_identity,pb.checkout_json
         FROM tasks t JOIN projects p ON p.id=t.project_id
         JOIN project_starting_branches pb ON pb.project_id=p.id
         JOIN task_starting_branches tb ON tb.task_id=t.id AND tb.branch=?2
         JOIN task_workspace_plans q ON q.task_id=t.id AND q.branch=tb.branch AND q.reviewed_base=tb.selected_tip
         JOIN claims c ON c.task_id=t.id AND c.attempt_id=?3 AND c.state='complete'
           AND c.repository_identity=p.repository_identity AND (c.separate_workspace IS NULL OR c.separate_workspace=?4)
         JOIN snapshots s ON s.id=?5 AND s.attempt_id=c.attempt_id AND s.workspace_id=?4
           AND s.complete=1 AND s.candidate_head=?6 AND s.manifest_hash=?7 AND s.workspace_hash=?7
           AND s.original_base=q.reserved_base AND s.snapshot_base=s.candidate_head
         JOIN snapshots original ON original.id=?8 AND original.manifest_json=s.manifest_json
         WHERE t.id=?1 AND p.internal_purpose IS NULL",
        params![s.task_id, point.target.branch, s.attempt_id, s.workspace_id,
            s.accepted_snapshot_id, s.head, s.candidate_hash, s.snapshot_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    let Some((identity, checkout)) = row else {
        return Ok(false);
    };
    let checkout: serde_json::Value = serde_json::from_str(&checkout)?;
    let selected = reservation::input(db, &s.task_id)?;
    Ok(source == *s
        && json_hash(&(identity, checkout))? == point.target.registration
        && selected.as_ref().map(json_hash).transpose()? == point.selected_input_hash)
}

fn tip(repo: &RepositoryInfo, point: &Checkpoint) -> Result<String> {
    let common = &repo.common_directory;
    workspace::branch::require_task_head(common, &point.source.task_id, &point.source.head)?;
    let Observation::Commit(tip) = super::notice::observe(common, &point.target.branch)? else {
        anyhow::bail!(HISTORY)
    };
    Ok(tip)
}

pub(in crate::delivery) fn verify_effects(
    repo: &RepositoryInfo,
    point: &Checkpoint,
    proof: &Integration,
    selected: Option<&workspace::overlay::Input>,
    base: Option<&str>,
) -> Result<()> {
    ensure!(
        point.target.registration
            == json_hash(&(&repo.identity, workspace::checkout_identity(repo)?))?
            && selected.map(json_hash).transpose()? == point.selected_input_hash,
        REFRESH
    );
    let current = tip(repo, point)?;
    let check = |commit: &str| -> Result<()> {
        dependencies::integrated(repo, proof, commit)?;
        // A selected file can be unchanged by the squash and absent from its delta.
        if let Some(input) = selected {
            for file in &input.files {
                let path = &file.edit.path;
                ensure!(
                    workspace::tree_entry(repo, &point.source.head, path)?
                        == workspace::tree_entry(repo, commit, path)?,
                    "Review the selected edits on the target branch."
                );
            }
        }
        Ok(())
    };
    check(&current)?;
    if let Some(base) = base.filter(|base| *base != current) {
        check(base)?;
    }
    ensure!(tip(repo, point)? == current, REFRESH);
    Ok(())
}

// The service supplies the immutable saved comparison and verifies its approval,
// operation receipts and link state. Revalidate again in the decision transaction.
pub(super) fn inspect(
    app: &Application,
    db: &Connection,
    ready: &Ready,
    command: &Command,
    saved: evidence::Saved<'_>,
    previous: Option<&Inspection>,
) -> Result<Inspection> {
    let point = saved.point;
    let (operation_id, record_id) = match (&command.decision, previous) {
        (Decision::InspectIntegration {}, None) => (&command.operation_id, None),
        (Decision::RecordIntegration { inspection_id }, Some(_)) => {
            (inspection_id, Some(command.operation_id.clone()))
        }
        _ => anyhow::bail!("Inspect the local result before recording it."),
    };
    ensure!(
        ready.accepted
            && !point.source.cleared
            && match &point.source.review {
                Some(review) => ready.trip && review.verdict == Verdict::Approved,
                None => !ready.trip,
            },
        "Accept the reviewed task result before inspecting local integration."
    );
    let accepted = point
        .source
        .accepted_snapshot_id
        .as_ref()
        .context(REFRESH)?;
    let check = || -> Result<Checkpoint> {
        ensure!(app.dispatch_enabled() && !app.is_draining(), STOPPED);
        app.store.require_execution_unheld("publication")?;
        round::live(&app.store, &ready.source.attempt_id)?;
        let current = evidence::observe(
            db,
            &app.store.compatibility_bundles,
            &app.paths,
            ready,
            None,
        )?;
        let tx = db.unchecked_transaction()?;
        checkpoint::revalidate(&tx, ready, command, point)?;
        tx.commit()?;
        ensure!(
            current.target.registration == point.target.registration
                && current.git_hash == point.git_hash
                && current.target.local != point.target.local,
            HISTORY
        );
        Ok(current)
    };
    let current = check()?;
    let registration = registered(db, ready, point)?;
    let proof = prove(
        &app.paths.artifacts,
        &registration.repo,
        ready,
        point,
        saved.comparison,
        &current.target.local,
    )?;
    verify_effects(
        &registration.repo,
        point,
        &proof,
        ready.selected.as_ref(),
        Some(&current.target.local),
    )?;
    ensure!(check()? == current, REFRESH);
    let mut inspection = Inspection {
        operation_id: operation_id.clone(),
        proposal_id: command.proposal_id.clone().context(REFRESH)?,
        checkpoint_hash: point.identity()?,
        comparison_hash: json_hash(saved.comparison)?,
        registration: registration.registration,
        accepted_snapshot_id: accepted.clone(),
        proof,
        record_id: None,
    };
    if let Some(prior) = previous {
        ensure!(json_hash(prior)? == json_hash(&inspection)?, REFRESH);
        inspection.record_id = record_id;
    }
    Ok(inspection)
}

fn prove(
    storage: &Path,
    repo: &RepositoryInfo,
    ready: &Ready,
    point: &Checkpoint,
    comparison: &Comparison,
    tip: &str,
) -> Result<Integration> {
    let parent = &point.target.local;
    let tree = point.combined_tree.as_deref().context(HISTORY)?;
    let source = &point.source;
    ensure!(
        point.method == Method::Squash
            && comparison
                .original
                .first()
                .is_some_and(|r| r.parent == source.base)
            && comparison
                .original
                .last()
                .is_some_and(|r| r.commit == source.head)
            && !comparison.task_changes.is_empty(),
        HISTORY
    );
    let objects = repo.common_directory.join("objects");
    ensure!(
        objects.canonicalize()? == objects
            && !objects.as_os_str().as_encoded_bytes().contains(&b':')
            && !objects.join("info/alternates").try_exists()?
            && !repo.common_directory.join("info/grafts").try_exists()?
            && !repo.common_directory.join("shallow").try_exists()?,
        "Restore complete local history before inspecting this result."
    );
    let dir = storage.join(format!("integration-{}", Uuid::new_v4()));
    journal::directory(&dir)?;
    let scratch = Scratch(dir);
    let root = scratch.0.join("tree");
    journal::directory(&root)?;
    journal::directory(&scratch.0.join("home"))?;
    let git = git::Git::inspect(repo, &scratch.0, Some(&point.git_hash))?;
    git.run(
        &root,
        &["init", "-q", "--template=", "--initial-branch=inspection"],
    )?;
    let read = |args: &[&str]| {
        git::output(
            git.private_git(&root)?
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &objects)
                .env("GIT_NO_LAZY_FETCH", "1")
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args),
            &scratch.0,
            &[],
            git::INVENTORY,
        )
    };
    let base = read(&["merge-base", "--all", &source.head, parent])?;
    let start = ready.selected.as_ref().map_or(&source.base, |i| &i.parent);
    ensure!(
        base == format!("{start}\n").as_bytes() || base == format!("{}\n", source.base).as_bytes(),
        HISTORY
    );
    if let Some(input) = &ready.selected {
        for file in &input.files {
            let entry = |id: &str| read(&["ls-tree", "-z", id, "--", &file.edit.path]);
            ensure!(
                entry(&input.commit)? == entry(parent)? && entry(&source.head)? == entry(tree)?,
                "Review the selected edits and their versions on the local target."
            );
        }
    }
    let history = read(&[
        "log",
        "--first-parent",
        "--format=%H %T %P",
        &format!("{parent}..{tip}"),
        "--",
    ])?;
    let commit = squash(std::str::from_utf8(&history)?, parent, tree)?;
    ensure!(
        !comparison.original.iter().any(|r| r.commit == commit),
        "The target points through a task commit. Inspect a separate squash result."
    );
    let before_tree = String::from_utf8(read(&["rev-parse", &format!("{parent}^{{tree}}")])?)?;
    let before_tree = before_tree.trim_end();
    ensure!(oid(before_tree) && before_tree != tree, HISTORY);
    let delta = read(&[
        "diff-tree",
        "--raw",
        "--no-abbrev",
        "--no-commit-id",
        "-r",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        parent,
        commit,
        "--",
    ])?;
    let effects = effects(&comparison.combined, tree)?;
    verify_delta(&effects, std::str::from_utf8(&delta)?)?;
    Ok(Integration {
        commit: commit.into(),
        parent: parent.clone(),
        tree: tree.into(),
        before_tree: before_tree.into(),
        method: "squash".into(),
        effects,
    })
}

fn squash<'a>(history: &'a str, parent: &str, tree: &str) -> Result<&'a str> {
    for line in history.lines() {
        let mut ids = line.split_ascii_whitespace();
        let commit = ids.next().filter(|id| oid(id)).context(HISTORY)?;
        let actual = ids.next().context(HISTORY)?;
        if ids.next() == Some(parent) {
            ensure!(
                ids.next().is_none() && actual == tree && commit != parent,
                HISTORY
            );
            return Ok(commit);
        }
    }
    anyhow::bail!("No matching squash was found on the local target branch.")
}

fn entry(mode: &str, id: Option<&str>) -> Result<Option<String>> {
    match (mode, id) {
        ("000000", None) => Ok(None),
        ("100644" | "100755", Some(id)) if oid(id) => Ok(Some(format!("{mode} blob {id}"))),
        _ => anyhow::bail!(HISTORY),
    }
}

fn effects(combined: &Combination, expected: &str) -> Result<Vec<Effect>> {
    let Combination::Clean { tree, changes } = combined else {
        anyhow::bail!(HISTORY);
    };
    ensure!(tree == expected && !changes.is_empty(), HISTORY);
    let mut paths = BTreeMap::new();
    let mut add = |path: &str, before: Option<String>, after: Option<String>| -> Result<()> {
        ensure!(safe_path(path) && before != after, HISTORY);
        let effect = Effect {
            path: path.into(),
            before,
            after,
        };
        ensure!(paths.insert(path.to_owned(), effect).is_none(), HISTORY);
        Ok(())
    };
    for change in changes {
        let old = entry(&change.old_mode, change.before.as_deref())?;
        let new = entry(&change.new_mode, change.after.as_deref())?;
        if let Some(previous) = &change.previous_path {
            add(previous, old, None)?;
            add(&change.path, None, new)?;
        } else {
            add(&change.path, old, new)?;
        }
    }
    ensure!(paths.len() <= crate::snapshot::REVIEW_PATH_LIMIT, HISTORY);
    Ok(paths.into_values().collect())
}

fn verify_delta(effects: &[Effect], raw: &str) -> Result<()> {
    let mut expected: BTreeMap<_, _> = effects.iter().map(|e| (e.path.as_str(), e)).collect();
    let mut fields = raw.split_terminator('\0');
    while let Some(header) = fields.next() {
        let path = fields.next().context(HISTORY)?;
        let effect = expected.remove(path).context(HISTORY)?;
        let parts: Vec<_> = header
            .strip_prefix(':')
            .context(HISTORY)?
            .split_ascii_whitespace()
            .collect();
        let [old, new, before, after, status] = parts.as_slice() else {
            anyhow::bail!(HISTORY);
        };
        ensure!(
            matches!(*status, "A" | "D" | "M")
                && entry(old, (*old != "000000").then_some(*before))? == effect.before
                && entry(new, (*new != "000000").then_some(*after))? == effect.after,
            HISTORY
        );
    }
    ensure!(expected.is_empty(), HISTORY);
    Ok(())
}

#[cfg(test)]
mod tests;
