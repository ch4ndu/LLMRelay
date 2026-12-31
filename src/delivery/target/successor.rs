use super::{
    capacity::{self, Next},
    checkpoint::{self, Ready, Seal},
    evidence,
    history::{self, Proof, Saved},
    model::{Action, Checkpoint, HoldReason, Observation, Quote, Remote, Replay, Source, Verdict},
    notice, tree,
    wire::{Command, Decision, Reason, ReplayKind, Scope},
    OperationState,
};
use crate::{
    delivery,
    operations::Application,
    provider_compatibility::BundleSet,
    scheduler::run_controls,
    store::json_hash,
    workflow::{self, progression},
    workspace::{self, branch, reservation},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::path::Path;

mod draft;
pub(super) mod grant;
pub(super) mod published;
#[cfg(test)]
pub(in crate::delivery) mod tests;

const STALE: &str = "Refresh the task and review the replacement again.";
const BUSY: &str = "Wait for an active task to finish, then cancel the replacement again.";

pub(super) struct Prepared {
    request: String,
    evidence: String,
    draft: draft::Draft,
    quote: Quote,
    next: Next,
    steps: Vec<Replay>,
}

pub(super) struct Active {
    pub(super) link_id: String,
    pub(super) successor_task_id: String,
    pub(super) replay: Vec<Replay>,
    pub(super) held: bool,
}

pub(super) fn kind(
    db: &Connection,
    point: &Checkpoint,
    published: bool,
    conflict: bool,
) -> Result<ReplayKind, Reason> {
    let s = &point.source;
    if point.target.local == s.base || point.target.local == s.head {
        return Err(Reason::RefreshComparison);
    }
    let sealed = s.accepted_snapshot_id.is_some();
    if sealed
        && (s.cleared
            || s.review
                .as_ref()
                .is_none_or(|r| r.verdict != Verdict::Approved))
    {
        return Err(Reason::ReviewScope);
    }
    let mut replacement = sealed;
    if let Some(remote) = &point.target.remote {
        if !matches!(&remote.target, Observation::Commit(id) if id == &point.target.local) {
            return Err(Reason::CheckRemote);
        }
        match &remote.head {
            Observation::Absent if !published => {}
            Observation::Commit(id) if !published && id == &s.head => replacement = true,
            Observation::Commit(_) if published => {
                if !published::matches_remote(db, point).map_err(|_| Reason::CheckStatus)? {
                    return Err(Reason::CheckRemote);
                }
                replacement = true;
            }
            _ => return Err(Reason::CheckRemote),
        }
    } else if published {
        return Err(Reason::CheckRemote);
    }
    Ok(if conflict {
        ReplayKind::Repair
    } else if replacement {
        ReplayKind::Replacement
    } else {
        ReplayKind::Unpublished
    })
}

pub(super) fn replay(
    db: &Connection,
    ready: &Ready,
    point: &Checkpoint,
) -> Result<ReplayKind, Reason> {
    let mode = source_mode(db, ready, point)?;
    if !ready.trip || !replacement_setup(db, &ready.project, &point.source) {
        return Err(Reason::ReviewSetup);
    }
    Ok(mode)
}

pub(super) fn confirms_replay(
    point: &Checkpoint,
    offered: Result<ReplayKind, Reason>,
    decision: &Decision,
) -> bool {
    let Decision::Link {
        replay,
        changed_scope,
        revisions,
        ..
    } = decision
    else {
        return false;
    };
    offered.is_ok_and(|mode| &mode == replay)
        && published::acknowledged(point, *changed_scope, revisions)
}

pub(super) fn replacement_setup(db: &Connection, project: &str, source: &Source) -> bool {
    workflow::project_setup::require_trip_choice(db, project, &source.task_id).is_ok()
        && matches!(
            workspace::setup::has_private_files(db, &source.attempt_id),
            Ok(false)
        )
}

pub(super) fn can_draft(db: &Connection, ready: &Ready, bundles: &BundleSet) -> bool {
    draft::check_offer(db, &ready.project, &ready.source.task_id, bundles).is_ok()
}

fn source_mode(db: &Connection, ready: &Ready, point: &Checkpoint) -> Result<ReplayKind, Reason> {
    let s = &point.source;
    if ready
        .selected
        .as_ref()
        .is_some_and(|i| i.parent == point.target.local)
    {
        return Err(Reason::RefreshComparison);
    }
    let mode = kind(db, point, ready.published, point.combined_tree.is_none())?;
    if s.accepted_snapshot_id.is_some() {
        if ready.paused || !parked(db, s).map_err(|_| Reason::CheckStatus)? {
            return Err(Reason::ResolveRequest);
        }
        let expected = if ready.accepted {
            Seal::Accepted
        } else {
            Seal::AwaitingReview
        };
        if checkpoint::seal(db, s).map_err(|_| Reason::CheckStatus)? != Some(expected) {
            return Err(Reason::WaitForRound);
        }
    } else if ready.accepted || s.prior_hold == Some(HoldReason::NeedsHumanReview) {
        return Err(Reason::WaitForRound);
    } else if !ready.paused {
        return Err(Reason::PauseNow);
    }
    Ok(mode)
}

fn require_branch_heads(common: &Path, point: &Checkpoint, action: Action) -> Result<()> {
    let s = &point.source;
    let Observation::Commit(target) = notice::observe(common, &point.target.branch)? else {
        anyhow::bail!(STALE);
    };
    // Retirement preserves the original and authorizes no work on the new tip.
    ensure!(
        s.branch == branch::task_name(&s.task_id)
            && (action == Action::CancelLink || target == point.target.local),
        STALE
    );
    branch::require_task_head(common, &s.task_id, &s.head)
}

fn tips(db: &Connection, point: &Checkpoint, action: Action) -> Result<()> {
    let s = &point.source;
    let (identity, root, path): (String, String, String) = db.query_row(
        "SELECT p.repository_identity,p.repository_path,w.path FROM projects p
         JOIN tasks t ON t.project_id=p.id JOIN workspaces w ON w.repository_identity=p.repository_identity
         WHERE t.id=?1 AND w.attempt_id=?2 AND w.id=?3 AND w.state='ready'",
        [&s.task_id, &s.attempt_id, &s.workspace_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let common = Path::new(identity.strip_prefix("git:").context(STALE)?);
    let root = Path::new(&root);
    let repo = workspace::RepositoryInfo {
        root: root.to_owned(),
        common_directory: common.to_owned(),
        identity: identity.clone(),
        branch: None,
        head: point.target.local.clone(),
        dirty: false,
    };
    ensure!(
        root.canonicalize()? == root
            && delivery::generation(db, &s.attempt_id, false)? == s.workspace_generation
            && json_hash(&(&identity, workspace::checkout_identity(&repo)?))?
                == point.target.registration
            && reservation::input(db, &s.task_id)?
                .as_ref()
                .map(json_hash)
                .transpose()?
                == point.selected_input_hash,
        STALE
    );
    let pointer = delivery::regular(&Path::new(&path).join(".git"), 4096)?;
    let admin = Path::new(
        std::str::from_utf8(&pointer)?
            .trim_end()
            .strip_prefix("gitdir: ")
            .context(STALE)?,
    );
    ensure!(
        admin.parent() == Some(common.join("worktrees").as_path())
            && admin.canonicalize()? == admin
            && delivery::regular(&admin.join("HEAD"), 512)?
                == format!("ref: refs/heads/{}\n", s.branch).as_bytes(),
        STALE
    );
    require_branch_heads(common, point, action)?;
    delivery::round::check_marker(db, &s.attempt_id, admin)?;
    Ok(())
}

pub(super) fn prepare(
    app: &Application,
    db: &Connection,
    ready: &Ready,
    command: &Command,
    saved: &Saved,
    remote: Option<&Remote>,
) -> Result<Prepared> {
    let Decision::Link {
        changed_scope,
        revisions,
        quote_version,
        ..
    } = &command.decision
    else {
        anyhow::bail!(STALE);
    };
    let point = saved.point();
    let comparison = saved.comparison();
    ensure!(
        ready.trip
            && revisions
                .iter()
                .eq(comparison.original.iter().map(|r| &r.commit))
            && !revisions.is_empty()
            && (*changed_scope || comparison.affected_inputs.is_empty())
            && *quote_version == Some(command.target.task_version),
        STALE
    );
    let bundles = &app.store.compatibility_bundles;
    let observed = evidence::prepare(
        db,
        bundles,
        &app.paths,
        ready,
        command,
        remote,
        Some(evidence::Saved {
            point,
            comparison,
            commands: saved.commands(),
        }),
    )?;
    let series = tree::replay(&app.paths, point, comparison)?;
    let mode = kind(db, point, ready.published, series.repair.is_some());
    ensure!(
        series.checkpoint_hash == point.identity()?
            && confirms_replay(point, mode, &command.decision)
            && (series.repair.is_some() || point.combined_tree.as_ref() == Some(&series.tree)),
        STALE
    );
    let next = Next::LinkedTask;
    let proposal = command.proposal_id.as_deref().context(STALE)?;
    let quote = capacity::quote(db, proposal, next)?.context(STALE)?;
    ensure!(quote.version == command.target.task_version, STALE);
    let draft = draft::prepare(app, db, &ready.project, point)?;
    verify_pending_seal(app, db, ready)?;
    evidence::recheck(db, bundles, &app.paths, ready, &observed, remote)?;
    Ok(Prepared {
        request: command.request_hash()?,
        evidence: json_hash(saved)?,
        draft,
        quote,
        next,
        steps: series.steps,
    })
}

fn verify_pending_seal(app: &Application, db: &Connection, ready: &Ready) -> Result<()> {
    let (false, Some(id)) = (ready.accepted, &ready.source.accepted_snapshot_id) else {
        return Ok(());
    };
    ensure!(uuid::Uuid::parse_str(id)?.to_string() == *id, STALE);
    let raw: String = db.query_row(
        "SELECT manifest_json FROM snapshots WHERE id=?1",
        [id],
        |row| row.get(0),
    )?;
    crate::snapshot::verify_saved(
        &serde_json::from_str(&raw)?,
        &ready.source.candidate_hash,
        &app.paths.artifacts.join("snapshots").join(id),
        None,
    )
}

fn parked(db: &Connection, s: &Source) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM parked_claims p
         WHERE p.task_id=?1 AND p.attempt_id=?2 AND p.generation=?3
           AND p.proof=json_array(?3,?4,?5,?6,?7)
           AND NOT EXISTS(SELECT 1 FROM occupied_claims WHERE task_id=p.task_id))",
        params![
            s.task_id,
            s.attempt_id,
            s.branch_generation,
            s.workspace_generation,
            s.head,
            s.snapshot_id,
            s.candidate_hash
        ],
        |row| row.get(0),
    )?)
}

// Caller revalidates the checkpoint and finishes the applied replay receipt
// in this same immediate transaction. No child claim is made here.
pub(super) fn link(
    tx: &Transaction<'_>,
    ready: &Ready,
    command: &Command,
    saved: &Saved,
    prepared: Prepared,
) -> Result<Vec<Replay>> {
    let point = saved.point();
    let s = &point.source;
    ensure!(
        prepared.request == command.request_hash()?
            && prepared.evidence == json_hash(saved)?
            && ready.project == command.target.project_id
            && ready.trip
            && progression::can_spend(tx, &s.attempt_id)?
            && super::current(tx, point)? == command.proposal_id,
        STALE
    );
    tips(tx, point, Action::Link)?;
    let child = prepared.draft.insert(tx, &ready.project, point)?;
    capacity::link(
        tx,
        &command.operation_id,
        &prepared.quote,
        prepared.next,
        &child,
        1,
    )?;
    run_controls::settle_places(tx)?;
    ensure!(
        parked(tx, s)? && !progression::can_spend(tx, &s.attempt_id)?,
        "Wait for the original task and all its checks to stop before linking."
    );
    tips(tx, point, Action::Link)?;
    Ok(prepared.steps)
}

pub(super) fn active(db: &Connection, scope: &Scope) -> Result<Option<Active>> {
    read_link(db, scope, None)
}

fn read_link(db: &Connection, scope: &Scope, own: Option<&Command>) -> Result<Option<Active>> {
    if !super::installed(db)? {
        return Ok(None);
    }
    let row: Option<(String, String, String, bool)> = db
        .query_row(
            "SELECT l.link_id,l.successor_task_id,l.proposal_id,
            l.disposition='held' AND l.consumed_attempt_id IS NULL
            AND EXISTS(SELECT 1 FROM target_link_versions v WHERE v.link_id=l.link_id AND v.unused)
            AND EXISTS(SELECT 1 FROM task_workflow_selections w WHERE w.task_id=child.id
              AND w.family='trip' AND w.workspace_mode='isolated_worktree'
              AND w.admission_state='draft' AND w.allow_parallel=0)
            AND EXISTS(SELECT 1 FROM task_workspace_plans q
              JOIN task_starting_branches b ON b.task_id=q.task_id AND b.branch=q.branch
                 AND b.selected_tip=q.reviewed_base
              WHERE q.task_id=child.id AND q.reserved_base IS NULL
                AND q.branch=p.target_branch AND q.reviewed_base=p.target_oid)
         FROM target_links l JOIN target_bound_sources p ON p.proposal_id=l.proposal_id
         JOIN tasks t ON t.id=l.source_task_id
         JOIN tasks child ON child.id=l.successor_task_id AND child.project_id=t.project_id
         WHERE t.id=?1 AND t.project_id=?2 AND t.version=?3 AND p.attempt_id=?4
           AND t.archived_at IS NULL AND l.disposition!='retired'",
            params![
                scope.task_id,
                scope.project_id,
                scope.task_version,
                scope.attempt_id
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((link_id, successor_task_id, proposal, unused)) = row else {
        return Ok(None);
    };
    let Some((latest, saved)) = history::latest_comparison(db, scope)? else {
        return Ok(None);
    };
    let receipt = history::lookup(db, scope, &link_id)?
        .context(STALE)?
        .receipt;
    if latest != proposal
        || receipt.state != OperationState::Applied
        || receipt.request.proposal_id.as_ref() != Some(&proposal)
    {
        return Ok(None);
    }
    let Proof::Replay(replay) = history::evidence(db, scope, &link_id)? else {
        anyhow::bail!(STALE);
    };
    let Decision::Link {
        revisions,
        quote_version,
        ..
    } = &receipt.request.decision
    else {
        anyhow::bail!(STALE);
    };
    ensure!(
        *quote_version == Some(receipt.request.target.task_version)
            && revisions
                .iter()
                .eq(saved.comparison().original.iter().map(|r| &r.commit))
            && !replay.is_empty()
            && saved
                .comparison()
                .original
                .iter()
                .take(replay.len())
                .eq(replay.iter().map(|s| &s.original)),
        STALE
    );
    let source = &saved.point().source;
    let held = unused
        && checkpoint::pending(db, scope, own)?
        && parked(db, source)?
        && match checkpoint::seal(db, source)? {
            Some(Seal::AwaitingReview) => {
                checkpoint::retained_review(db, &scope.project_id, &proposal, saved.point())?
            }
            Some(Seal::Accepted) => true,
            None => source.accepted_snapshot_id.is_none(),
        }
        && reservation::input(db, &successor_task_id)?.is_none()
        && super::current(db, saved.point())?.as_ref() == Some(&proposal);
    Ok(Some(Active {
        link_id,
        successor_task_id,
        replay,
        held,
    }))
}

pub(super) fn check_held(db: &Connection, command: &Command, saved: &Saved) -> Result<()> {
    ensure!(
        matches!(
            command.decision,
            Decision::Grant { .. } | Decision::SetLimit { .. }
        ),
        STALE
    );
    confirmed_draft(db, command, saved).map(drop)
}

fn confirmed_draft(db: &Connection, command: &Command, saved: &Saved) -> Result<Active> {
    let scope = &command.target;
    let point = saved.point();
    let s = &point.source;
    let child = read_link(db, scope, Some(command))?.context(STALE)?;
    let (proposal, latest) = history::latest_comparison(db, scope)?.context(STALE)?;
    ensure!(
        child.held
            && Some(&proposal) == command.proposal_id.as_ref()
            && json_hash(&*latest)? == json_hash(saved)?
            && checkpoint::busy(db, &scope.task_id, &s.attempt_id)?.is_none()
            && !progression::can_spend(db, &s.attempt_id)?
            && !workflow::start::restore_held(db)?,
        STALE
    );
    grant::retained(db, point)?;
    Application::require_mobile_settled(db, Some(&s.task_id))?;
    Application::require_mobile_settled(db, Some(&child.successor_task_id))?;
    workflow::project_setup::require_trip_choice(db, &scope.project_id, &child.successor_task_id)?;
    crate::trip::require_attempt_ready_state(db, &s.attempt_id, None)?;
    tips(db, point, command.decision.action())?;
    Ok(child)
}

pub(super) fn cancel(tx: &Transaction<'_>, command: &Command, saved: &Saved) -> Result<()> {
    let Decision::CancelLink { link_id } = &command.decision else {
        anyhow::bail!(STALE);
    };
    let child = confirmed_draft(tx, command, saved)?;
    let s = &saved.point().source;
    ensure!(child.link_id == *link_id, STALE);
    // Readmission triggers inspect the old parked proof. Retiring first would
    // invalidate that proof and allow the parent to bypass the slot limit.
    if s.accepted_snapshot_id.is_none() {
        ensure!(run_controls::wait_reason(tx, &s.task_id)?.is_none(), BUSY);
        run_controls::reacquire(tx, &s.attempt_id).context(BUSY)?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM occupied_claims WHERE task_id=?1 AND attempt_id=?2
                     AND state='running' AND parked_generation IS NULL)",
                params![s.task_id, s.attempt_id],
                |r| r.get::<_, bool>(0),
            )?,
            STALE
        );
    }
    tx.execute(
        "UPDATE target_grants SET disposition='retired' WHERE link_id=?1 AND disposition='linked'",
        [link_id],
    )?;
    ensure!(
        tx.execute(
            "UPDATE target_links SET disposition='retired' WHERE link_id=?1 AND disposition='held'
           AND consumed_attempt_id IS NULL AND successor_task_id=?2",
            params![link_id, child.successor_task_id],
        )? == 1,
        STALE
    );
    let now = chrono::Utc::now().to_rfc3339();
    ensure!(
        tx.execute(
            "UPDATE tasks SET archived_at=?2,updated_at=?2,version=version+1
         WHERE id=?1 AND lifecycle='backlog' AND archived_at IS NULL",
            params![child.successor_task_id, now],
        )? == 1,
        STALE
    );
    if s.accepted_snapshot_id.is_some() {
        ensure!(parked(tx, s)?, STALE);
    } else {
        ensure!(tx.execute(
            "UPDATE tasks SET attention=CASE WHEN attention='paused' THEN attention ELSE 'needs_input' END,
             version=version+1,updated_at=?3 WHERE id=?1 AND version=?2",
            params![s.task_id,command.target.task_version,now],
        )? == 1, STALE);
    }
    Ok(())
}
