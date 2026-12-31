//! Admission for new effects. Settling an existing delivery can check the
//! original evidence without granting another admission.
use super::{
    checkpoint::{self, Eligibility, Ready},
    evidence,
    history::{self, Latest, Proof},
    model::{CheckOutcome, Checkpoint, Comparison, Method, Observation, Verdict},
    tree, verify,
    wire::{Decision, Scope},
    OperationState,
};
use crate::{
    config::InstancePaths,
    delivery::{self, oid, regular},
    provider_compatibility::BundleSet,
    store::json_hash,
    workflow::{progression, task_access},
    workspace::{branch, reservation},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::{fs, os::unix::fs::MetadataExt, path::Path, sync::Arc};

pub(crate) mod inherited;
pub(super) mod inspection;

#[cfg(test)]
mod tests;

const REFRESH: &str = "Review target changes before continuing.";
const UNKNOWN: &str = "Check the registered project and both local branches.";

#[derive(Debug, thiserror::Error)]
#[error("Review target changes before starting more work. Pause now to settle an active session.")]
pub(crate) struct Held;

pub(crate) fn held(error: &anyhow::Error) -> bool {
    if let Some(sql) = error.downcast_ref::<rusqlite::Error>() {
        if !matches!(sql, rusqlite::Error::QueryReturnedNoRows) {
            return false;
        }
    }
    error.is::<Held>() || error.chain().any(|cause| cause.is::<Held>())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    InitialWork,
    CodeReview,
    FinalReview,
    FreshWork,
    Accept,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Ordinary,
    FinishRound,
    CheckApproval,
    Changed,
    Unknown,
    Held,
    Pending,
    Diverged,
}

pub(crate) struct Approval {
    pub proposal_id: String,
    pub approval_id: String,
    saved: Box<history::Saved>,
}

impl Approval {
    pub(crate) fn point(&self) -> &Checkpoint {
        self.saved.point()
    }

    pub(crate) fn comparison(&self) -> &Comparison {
        self.saved.comparison()
    }

    pub(crate) fn remote_status(&self, published: bool) -> Status {
        let point = self.point();
        let Some(remote) = &point.target.remote else {
            return Status::Unknown;
        };
        match (&remote.target, &remote.head) {
            (Observation::Unknown, _) | (_, Observation::Unknown) => Status::Unknown,
            (Observation::Commit(target), head) if target == &point.target.local => match head {
                Observation::Commit(id) if id == &point.source.head => Status::CheckApproval,
                Observation::Absent if !published => Status::CheckApproval,
                _ => Status::Diverged,
            },
            _ => Status::Diverged,
        }
    }
}

fn verified(outcome: CheckOutcome, manual: bool, count: Option<usize>) -> bool {
    match (outcome, count) {
        (CheckOutcome::Passed, Some(n)) => n > 0,
        (CheckOutcome::NoChecks, Some(0)) => manual,
        _ => false,
    }
}

// Historical local proof only. Publication must independently check the live
// repository, remote pair and action. Integration must prove the actual result.
pub(crate) fn approval(db: &Connection, scope: &Scope) -> Result<Option<Approval>> {
    let Eligibility::Ready(ready) = checkpoint::read(db, scope, None)? else {
        return Ok(None);
    };
    approved(db, scope, &ready)
}

fn approved(db: &Connection, scope: &Scope, ready: &Ready) -> Result<Option<Approval>> {
    let Some((id, saved)) = history::latest_comparison(db, scope)? else {
        return Ok(None);
    };
    if !matches_ready(ready, saved.point())? {
        return Ok(None);
    }
    let Some(proof) = saved_approval(db, scope, id, saved)? else {
        return Ok(None);
    };
    if proof.point().target.remote.is_some()
        && proof.remote_status(ready.published) != Status::CheckApproval
    {
        return Ok(None);
    }
    Ok(Some(proof))
}

// The journal proves our push changed the absent remote head. The original
// approval must still cover the same checkpoint and planning requirements.
pub(in crate::delivery) fn approved_before_push(
    db: &Connection,
    scope: &Scope,
    point: &Checkpoint,
    approval: &str,
) -> Result<bool> {
    let Some((id, saved)) = history::latest_comparison(db, scope)? else {
        return Ok(false);
    };
    Ok(saved.point() == point
        && saved_approval(db, scope, id, saved)?.is_some_and(|p| p.approval_id == approval))
}

fn saved_approval(
    db: &Connection,
    scope: &Scope,
    id: String,
    saved: Box<history::Saved>,
) -> Result<Option<Approval>> {
    let point = saved.point();
    if point.source.cleared
        || point.method != Method::Squash
        || point.combined_tree.is_none()
        || super::requires_plan(db, &saved)?
        || super::current(db, point)?.as_ref() != Some(&id)
    {
        return Ok(None);
    }
    let Some(decision) = history::latest(db, scope, &id, Latest::Decision)? else {
        return Ok(None);
    };
    let request = decision.receipt.request;
    let Decision::Approve {
        verification_id,
        manual,
    } = request.decision
    else {
        return Ok(None);
    };
    let Some(check) = history::latest(db, scope, &id, Latest::Verification)? else {
        return Ok(None);
    };
    if decision.receipt.state != OperationState::Applied
        || check.receipt.state != OperationState::Applied
        || check.receipt.request.operation_id != verification_id
        || request.target.task_version > scope.task_version
        || check.receipt.request.target.task_version > request.target.task_version
        || check.receipt.request.target.task_version < point.source.task_version
        || !db.query_row(
            "SELECT count(*)=2 FROM target_operations o JOIN target_proposals p
               ON p.proposal_id=o.proposal_id
             WHERE p.proposal_id=?1 AND o.operation_id IN (?2,?3)
               AND o.task_version=p.task_version+(SELECT count(*) FROM target_grants g
                 JOIN target_operations prior ON prior.operation_id=g.operation_id
                 WHERE g.proposal_id=p.proposal_id AND prior.sequence<o.sequence)",
            params![id, verification_id, request.operation_id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    let Proof::Verification(result) = history::evidence(db, scope, &verification_id)? else {
        return Ok(None);
    };
    if result.checkpoint_hash != point.identity()?
        || !verified(
            result.outcome,
            manual,
            saved.commands().map(|commands| commands.len()),
        )
    {
        return Ok(None);
    }
    Ok(Some(Approval {
        proposal_id: id,
        approval_id: request.operation_id,
        saved,
    }))
}

#[derive(PartialEq, serde::Serialize)]
struct Ref {
    oid: String,
    stamp: (u64, i64, i64),
}

fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            ensure!(!m.is_symlink(), UNKNOWN);
            Ok(false)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

// Both names are validated by the caller. Reject symbolic refs and storage
// transitions. Keep the file generation so a move back invalidates a handoff.
fn reference(common: &Path, name: &str) -> Result<Ref> {
    let key = format!("refs/heads/{name}");
    let loose = common.join(&key);
    let packed = common.join("packed-refs");
    ensure!(
        absent(&common.join("reftable"))?
            && absent(&common.join("packed-refs.lock"))?
            && absent(&common.join(format!("{key}.lock")))?,
        UNKNOWN
    );
    let is_packed = absent(&loose)?;
    let path = if is_packed { &packed } else { &loose };
    let stamp = || -> Result<_> {
        let m = fs::symlink_metadata(path)?;
        Ok((m.ino(), m.ctime(), m.ctime_nsec()))
    };
    let before = stamp()?;
    let bytes = regular(path, if is_packed { 512 * 1024 } else { 41 })?;
    let text = std::str::from_utf8(&bytes)?;
    let value = if is_packed {
        let mut found = None;
        for line in text.lines().filter(|l| !l.starts_with(['#', '^'])) {
            let (id, branch) = line.split_once(' ').context(UNKNOWN)?;
            ensure!(oid(id) && branch.starts_with("refs/"), UNKNOWN);
            if branch == key {
                ensure!(found.replace(id).is_none(), UNKNOWN);
            }
        }
        found.context(UNKNOWN)?
    } else {
        text.strip_suffix('\n').unwrap_or(text)
    };
    ensure!(
        oid(value) && stamp()? == before && absent(&loose)? == is_packed,
        UNKNOWN
    );
    Ok(Ref {
        oid: value.into(),
        stamp: before,
    })
}

#[derive(PartialEq, serde::Serialize)]
struct Local {
    scope: Scope,
    registration: String,
    branch: String,
    base: String,
    target: Ref,
    head: Ref,
    candidate: Option<String>,
    round: Option<String>,
    latest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inspection: Option<inspection::Inspection>,
}

fn local(db: &Connection, attempt: &str) -> Result<Option<Local>> {
    if !managed(db, attempt)? {
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT t.id,t.project_id,t.version,p.repository_path,p.repository_identity,
            q.branch,q.reserved_base,json_extract(q.review_json,'$.checkout'),o.head,
            a.candidate_hash,s.snapshot_id,c.operation_id,o.branch,c.state
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
         JOIN task_branch_owners o ON o.attempt_id=a.id AND o.workspace_id=w.id AND o.task_id=t.id
         JOIN task_workspace_plans q ON q.task_id=t.id AND q.reserved_base=a.base_revision
         JOIN project_starting_branches pb ON pb.project_id=p.id
           AND json(pb.checkout_json)=json(json_extract(q.review_json,'$.checkout'))
         LEFT JOIN sealed_local_candidates s ON s.attempt_id=a.id AND s.snapshot_id=(
           SELECT snapshot_id FROM local_review_rounds WHERE attempt_id=a.id ORDER BY rowid DESC LIMIT 1)
         LEFT JOIN target_latest_comparisons c ON c.task_id=t.id AND c.attempt_id=a.id
         WHERE a.id=?1 AND t.archived_at IS NULL AND a.setup_operation_id IS NULL
           AND w.base_revision=a.base_revision AND w.state='ready' AND o.state='owned'
           AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
           AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
           AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=t.id AND n.rowid>a.rowid)",
    )?;
    let mut rows = stmt.query([attempt])?;
    let row = rows.next()?.context(UNKNOWN)?;
    let scope = Scope {
        task_id: row.get(0)?,
        project_id: row.get(1)?,
        task_version: row.get(2)?,
        attempt_id: Some(attempt.into()),
    };
    let path: String = row.get(3)?;
    let identity: String = row.get(4)?;
    let branch: String = row.get(5)?;
    let reserved: String = row.get(6)?;
    let checkout: serde_json::Value = serde_json::from_str(&row.get::<_, String>(7)?)?;
    let root = Path::new(&path);
    let common = Path::new(identity.strip_prefix("git:").context(UNKNOWN)?);
    ensure!(
        branch::valid(&branch)
            && branch::choice(db, &scope.task_id)?.as_ref() == Some(&branch)
            && root.canonicalize()? == root
            && common.canonicalize()? == common,
        UNKNOWN
    );
    for (key, dir) in [("root", root), ("common", common)] {
        let meta = dir.metadata()?;
        ensure!(
            meta.is_dir()
                && checkout[key]["device"] == meta.dev()
                && checkout[key]["inode"] == meta.ino(),
            UNKNOWN
        );
    }
    let target = reference(common, &branch)?;
    let owned = branch::task_name(&scope.task_id);
    ensure!(row.get::<_, String>(12)? == owned, UNKNOWN);
    let head = reference(common, &owned)?;
    ensure!(
        row.get::<_, String>(8)? == head.oid && oid(&reserved),
        UNKNOWN
    );
    let input = reservation::input(db, &scope.task_id)?;
    let base = input.as_ref().map_or(reserved, |i| i.parent.clone());
    let mut local = Local {
        scope,
        registration: json_hash(&(identity, checkout))?,
        branch,
        base,
        target,
        head,
        candidate: row.get(9)?,
        round: row.get(10)?,
        latest: row.get(11)?,
        inspection: None,
    };
    if local.target.oid == local.base
        && row.get::<_, Option<String>>(13)?.as_deref() == Some("applied")
    {
        let selected = input.as_ref().map(json_hash).transpose()?;
        local.inspection = Some(inspection::read(db, &local, selected)?);
    }
    Ok(Some(local))
}

fn reviewed_refs(db: &Connection, local: &Local, id: &str, result: Option<&str>) -> Result<bool> {
    let bound: Option<(String, String, String)> = db
        .query_row(
            "SELECT p.target_oid,p.head,c.created_at FROM target_bound_sources p
             JOIN target_latest_comparisons c ON c.operation_id=p.proposal_id
             WHERE p.proposal_id=?1 AND p.cleared=0 AND p.combined_tree IS NOT NULL",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((target, head, created)) = bound else {
        return Ok(false);
    };
    Ok(head == local.head.oid
        && unchanged_since(&local.head, &created)?
        && ((target == local.target.oid && unchanged_since(&local.target, &created)?)
            || result == Some(local.target.oid.as_str())))
}

fn unchanged_since(reference: &Ref, created: &str) -> Result<bool> {
    let started = chrono::DateTime::parse_from_rfc3339(created)?;
    let start = (
        started.timestamp(),
        i64::from(started.timestamp_subsec_nanos()),
    );
    Ok((reference.stamp.1, reference.stamp.2) <= start)
}

// On the original base an inspection supplies no authority. Keep explicit
// holds and refuse a stale observation without reviving any earlier approval.
fn inspected_base(db: &Connection, local: &Local, id: &str) -> Result<Status> {
    if history::held(db, &local.scope)? {
        return Ok(Status::Held);
    }
    let entry = history::last_comparison(db, &local.scope)?.context(UNKNOWN)?;
    ensure!(entry.receipt.request.operation_id == id, UNKNOWN);
    match entry.receipt.state {
        OperationState::Refused | OperationState::Stopped => return Ok(Status::Ordinary),
        OperationState::Applied => {}
        _ => return Ok(Status::Unknown),
    }
    Ok(local.inspection.as_ref().context(UNKNOWN)?.status())
}

// Pending publication blocks a new checkpoint. Only the proven squash may
// account for movement of the target since the original comparison.
pub(in crate::delivery) fn squash_observation(
    db: &Connection,
    project: &str,
    point: &Checkpoint,
    result: &delivery::merge::Integration,
) -> Result<(Approval, String)> {
    let attempt = &point.source.attempt_id;
    let local = local(db, attempt)?.context(UNKNOWN)?;
    ensure!(
        local.scope.project_id == project
            && local.registration == point.target.registration
            && local.branch == point.target.branch
            && local.head.oid == point.source.head
            && result.method == "squash"
            && result.parent == point.target.local
            && point.combined_tree.as_ref() == Some(&result.tree)
            && checkpoint::seal(db, &point.source)? == Some(checkpoint::Seal::Accepted)
            && delivery::dependencies::current_owner(db, &point.source.task_id, attempt)?
            && !crate::workflow::start::restore_held(db)?
            && history::active(db, &local.scope)?.is_none(),
        REFRESH
    );
    let (id, saved) = history::latest_comparison(db, &local.scope)?.context(REFRESH)?;
    ensure!(
        saved.point() == point && reviewed_refs(db, &local, &id, Some(&result.commit))?,
        "Check the task branch. The registered target must match the approved parent or the exact GitHub squash."
    );
    let approval = saved_approval(db, &local.scope, id, saved)?.context(REFRESH)?;
    Ok((approval, json_hash(&local)?))
}

// A transfer changes the owner, not the reviewed origin of the work.
fn reviewed_lineage(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(inherited::linked(db, attempt)?
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=?1)
                OR EXISTS(SELECT 1 FROM task_branch_owners o JOIN local_review_rounds r
                  ON r.attempt_id=o.parent WHERE o.attempt_id=?1 AND r.snapshot_id IS NOT NULL)",
            [attempt],
            |r| r.get::<_, bool>(0),
        )?)
}

fn classify(db: &Connection, local: &Local, step: Step) -> Result<Status> {
    let attempt = local.scope.attempt_id.as_deref().context(UNKNOWN)?;
    if !progression::can_spend(db, attempt)? || crate::workflow::start::restore_held(db)? {
        return Ok(Status::Held);
    }
    if history::active(db, &local.scope)?.is_some() {
        return Ok(Status::Pending);
    }
    if local.target.oid == local.base {
        return match &local.latest {
            Some(id) => inspected_base(db, local, id),
            None => Ok(Status::Ordinary),
        };
    }
    if let Some(id) = &local.latest {
        let Some(entry) = history::latest(db, &local.scope, id, Latest::Decision)? else {
            return Ok(Status::Changed);
        };
        if entry.receipt.state != OperationState::Applied
            || !matches!(entry.receipt.request.decision, Decision::Approve { .. })
        {
            return Ok(Status::Held);
        }
        if !reviewed_refs(db, local, id, None)? {
            return Ok(Status::Changed);
        }
        return Ok(Status::CheckApproval);
    }
    if reviewed_lineage(db, attempt)? {
        return Ok(Status::Changed);
    }
    // No comparison can be made before the first durable review. Do not
    // extend this exception to a second delivery, replacement or paid resume.
    let first: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM target_relevant_requests r WHERE attempt_id=?1
            AND review_kind IN ('code','final')
            AND NOT (
                review_kind='code' AND candidate_hash IS ?3 AND delivery_state='reserved'
                AND replacement_of IS NULL AND session_id IS NULL AND role_generation_id IS NULL
                AND budget_spent_at IS NULL AND verdict IS NULL AND ambiguity_state='none'
                AND r.id=(SELECT id FROM review_requests WHERE attempt_id=?1 ORDER BY rowid DESC LIMIT 1)))
         AND NOT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE attempt_id=?1)
         AND NOT EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=?1
            AND snapshot_id IS NOT NULL AND snapshot_id IS NOT ?2)",
        params![attempt, local.round, local.candidate],
        |r| r.get(0),
    )?;
    let sealed = local.round.is_some()
        && local.candidate.is_some()
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_source_heads WHERE attempt_id=?1 AND cleared=0
         AND candidate_hash=?2 AND snapshot_id=?3 AND head=?4)",
            params![attempt, local.candidate, local.round, local.head.oid],
            |r| r.get::<_, bool>(0),
        )?;
    Ok(before_review(
        step,
        first,
        local.round.is_none() && local.candidate.is_none(),
        sealed,
    ))
}

fn before_review(step: Step, first: bool, no_round: bool, sealed: bool) -> Status {
    match step {
        Step::InitialWork if first && no_round => Status::FinishRound,
        Step::CodeReview if first && sealed => Status::FinishRound,
        _ => Status::Changed,
    }
}

// Released nondeliveries do not replace a verdict. Dispatch still requires
// the latest raw request, including any later release.
pub(crate) fn latest_relevant(
    db: &Connection,
    attempt: &str,
    kind: Option<&str>,
) -> Result<Option<String>> {
    let sql = if super::installed(db)? {
        "SELECT r.id FROM review_requests r JOIN target_relevant_requests v ON v.id=r.id
         WHERE r.attempt_id=?1 AND (?2 IS NULL OR r.review_kind=?2) ORDER BY r.rowid DESC LIMIT 1"
    } else {
        "SELECT id FROM review_requests WHERE attempt_id=?1 AND (?2 IS NULL OR review_kind=?2)
         ORDER BY rowid DESC LIMIT 1"
    };
    Ok(db
        .prepare_cached(sql)?
        .query_row(params![attempt, kind], |r| r.get(0))
        .optional()?)
}

// Advisory only. CheckApproval requests one blocking inspection at admission,
// never a merge or an executable lookup on the polling thread.
pub(crate) fn poll(db: &Connection, attempt: &str, step: Step) -> Status {
    match local(db, attempt) {
        Ok(None) => Status::Ordinary,
        Ok(Some(local)) => classify(db, &local, step).unwrap_or(Status::Unknown),
        Err(_) => Status::Unknown,
    }
}

fn matches_ready(ready: &Ready, point: &Checkpoint) -> Result<bool> {
    let mut source = ready.source.clone();
    source.task_version = point.source.task_version;
    Ok(source == point.source
        && point.target.branch == ready.branch
        && ready.selected.as_ref().map(json_hash).transpose()? == point.selected_input_hash
        && match source.review {
            Some(r) => ready.trip && r.verdict == Verdict::Approved,
            None => !ready.trip,
        })
}

fn inspect_approval(
    db: &Connection,
    bundles: &BundleSet,
    paths: &InstancePaths,
    local: &Local,
    step: Step,
) -> Result<Ready> {
    let tx = db.unchecked_transaction()?;
    let Eligibility::Ready(ready) = checkpoint::read(&tx, &local.scope, None)? else {
        anyhow::bail!(REFRESH);
    };
    let approved = approved(&tx, &local.scope, &ready)?.context(REFRESH)?;
    let point = approved.point();
    ensure!(step != Step::CodeReview, REFRESH);
    if ready.trip {
        let review = point.source.review.as_ref().context(REFRESH)?;
        let kind = match step {
            Step::Accept => Some("final"),
            Step::FinalReview => Some("code"),
            _ => None,
        };
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_requests WHERE id=?1
                 AND review_kind IN ('code','final') AND (?2 IS NULL OR review_kind=?2)
                 AND attempt_id=?3 AND candidate_hash=?4 AND verdict='approved'
                 AND delivery_state='finished' AND NOT EXISTS(SELECT 1 FROM trip_repair_cycles
                   WHERE review_request_id=?1))",
                params![
                    review.request_id,
                    kind,
                    point.source.attempt_id,
                    point.source.candidate_hash
                ],
                |r| r.get::<_, bool>(0),
            )?,
            REFRESH
        );
    }
    ensure!(
        local.registration == point.target.registration
            && local.target.oid == point.target.local
            && local.head.oid == point.source.head,
        REFRESH
    );
    tx.commit()?;
    let observed = evidence::observe(db, bundles, paths, &ready, point.target.remote.as_ref())?;
    ensure!(
        observed.target == point.target && observed.git_hash == point.git_hash,
        REFRESH
    );
    let private = tree::checkout(paths, point, approved.comparison())?;
    let plan = verify::inspect(db, &point.source, private.files())?;
    ensure!(
        plan.configuration_hash == point.configuration_hash
            && plan.checks == point.checks
            && json_hash(&Some(plan.commands))? == json_hash(&approved.saved.commands())?,
        REFRESH
    );
    Ok(*ready)
}

// The reservation itself hides the previous verdict from target_source_heads.
// Carry the inspected proof across that single insertion.
pub(crate) struct Permit {
    attempt: String,
    step: Step,
    local: Option<Local>,
    bundles: Arc<BundleSet>,
    binding: Option<Binding>,
    ready: Option<Ready>,
}

// The full command and file contents are verified outside the writer.
// Detect program replacement between inspection and delayed dispatch.
fn programs(db: &Connection, source: &Local) -> Result<Option<String>> {
    if source.target.oid == source.base {
        return Ok(None);
    }
    let Some(id) = &source.latest else {
        return Ok(None);
    };
    let (current, saved) = history::latest_comparison(db, &source.scope)?.context(Held)?;
    ensure!(&current == id, Held);
    let commands = saved.commands().context(Held)?;
    let mut files = Vec::with_capacity(commands.len());
    for command in commands {
        let path = &command.executable;
        ensure!(
            matches!(path.parent(), Some(dir) if dir == Path::new("/bin") || dir == Path::new("/usr/bin")),
            Held
        );
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.is_file() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            Held
        );
        files.push((
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ));
    }
    Ok(Some(json_hash(&(
        saved.point().identity()?,
        commands,
        files,
    ))?))
}

fn access(db: &Connection, attempt: &str) -> Result<Option<String>> {
    let access = task_access::check_access_binding(db, attempt)?;
    ensure!(access.is_some() || !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE attempt_id=?1 AND state='active')",
        [attempt], |r| r.get::<_, bool>(0),
    )?, Held);
    Ok(access)
}

#[derive(PartialEq)]
struct Binding {
    facts: String,
    workspace: String,
    access: Option<String>,
    generation: String,
    programs: Option<String>,
    inherited: Option<String>,
}

impl Binding {
    fn digest(&self) -> Result<String> {
        let key = json_hash(&(
            &self.facts,
            &self.workspace,
            &self.access,
            &self.generation,
            &self.programs,
        ))?;
        match &self.inherited {
            Some(link) => json_hash(&(key, link)),
            None => Ok(key),
        }
    }
}

fn binding(db: &Connection, bundles: &BundleSet, attempt: &str, source: &Local) -> Result<Binding> {
    let facts: String = db.query_row(
        "SELECT json_array(t.lifecycle,t.attention,t.title,t.description,t.acceptance_criteria_json,
            a.phase,a.configuration_hash,a.configuration_revision,a.plan_hash,a.scope_hash,
            a.selected_checks_revision,a.manager_conformance_revision,a.accepted_snapshot_id,
            (SELECT json_group_array(json_array(check_id,revision,required,selected_by_generation_id)
             ORDER BY rowid) FROM trip_selected_checks WHERE attempt_id=a.id),
            (SELECT json_group_array(json_array(check_id,revision,selected_by) ORDER BY rowid)
             FROM workflow_check_selections WHERE attempt_id=a.id),
            (SELECT json_group_array(json_array(id,check_id,candidate_hash,status,inputs_hash,
               selected_check_revision,check_suite_version,finished_at,freshness_state) ORDER BY id)
             FROM check_runs WHERE attempt_id=a.id),
            (SELECT json_array(delivery_cap,extra_repairs) FROM trip_review_limits WHERE task_id=t.id),
            (SELECT json_group_array(json_array(review_kind,version,initial_allowance,extension_allowance)
               ORDER BY review_kind) FROM review_budgets WHERE attempt_id=a.id),
            (SELECT active_config_revision_id FROM trip_project_state WHERE project_id=t.project_id),
            (SELECT json_array(sequence,state) FROM target_operations WHERE task_id=t.id
             ORDER BY sequence DESC LIMIT 1),
            (SELECT json_array(state,resolved_at) FROM recovery_records WHERE id='database-restore-hold'),
            (SELECT json_array(freeze_id,proof,candidate_hash,commit_oid) FROM local_review_rounds
             WHERE attempt_id=a.id ORDER BY rowid DESC LIMIT 1),
            (SELECT json_array(id,verdict,candidate_hash,role_generation_id,session_id,updated_at)
             FROM review_requests WHERE attempt_id=a.id AND delivery_state='finished' ORDER BY rowid DESC LIMIT 1))
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         WHERE a.id=?1 AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM delivery_blocked_attempts WHERE attempt_id=a.id)",
        [attempt], |r| r.get(0),
    )?;
    let inherited = inherited::binding(db, attempt)?;
    let access = if inherited.is_none() && task_access::LimitedAccess::linked(db, attempt)? {
        task_access::LimitedAccess::target_binding(db, bundles, attempt).context(Held)?
    } else {
        access(db, attempt)?
    };
    Ok(Binding {
        facts,
        workspace: reservation::check_binding(db, attempt)?.context(UNKNOWN)?,
        access,
        generation: delivery::generation(db, attempt, false)?,
        programs: programs(db, source)?,
        inherited,
    })
}

pub(crate) fn inspect(
    db: &Connection,
    bundles: &Arc<BundleSet>,
    paths: &InstancePaths,
    attempt: &str,
    step: Step,
) -> Result<Permit> {
    ensure!(
        db.is_autocommit(),
        "Inspect the target before opening the writer."
    );
    let local = local(db, attempt)?;
    let mut permit = Permit {
        attempt: attempt.into(),
        step,
        local,
        bundles: Arc::clone(bundles),
        binding: None,
        ready: None,
    };
    if let Some(local) = &permit.local {
        permit.binding = Some(binding(db, bundles, attempt, local)?);
        inherited::inspect(db, attempt)?;
        match classify(db, local, step)? {
            Status::Ordinary | Status::FinishRound => inspection::verify(db, local)?,
            Status::CheckApproval => {
                permit.ready = Some(inspect_approval(db, bundles, paths, local, step)?)
            }
            _ => anyhow::bail!(REFRESH),
        }
    }
    Ok(permit)
}

impl Permit {
    pub(crate) fn materialize_reviewer(
        &mut self,
        tx: &rusqlite::Transaction<'_>,
        bundles: &BundleSet,
        inspected: Option<crate::trip::ReviewerInspection>,
        now: &str,
    ) -> Result<crate::trip::ReadOnlyProfileBoundary> {
        use crate::domain::RoleKind;
        let role = match self.step {
            Step::InitialWork => RoleKind::PlanReviewer,
            Step::CodeReview => RoleKind::CodeReviewer,
            Step::FinalReview => RoleKind::FinalReviewer,
            _ => anyhow::bail!(Held),
        };
        if inspected.is_some() {
            let source = self.local.as_ref().context(Held)?;
            ensure!(classify(tx, source, self.step)? == Status::Ordinary, Held);
        }
        let boundary = crate::trip::materialize_inspected_reviewer(
            tx,
            bundles,
            &self.attempt,
            role,
            now,
            inspected,
        )?;
        if matches!(boundary, crate::trip::ReadOnlyProfileBoundary::Ready { .. }) {
            // The checked activation rewrites the workspace's task_profiles in
            // this transaction. Keep every other part of the pre-insert proof.
            self.binding.as_mut().context(Held)?.workspace =
                reservation::check_binding(tx, &self.attempt)?.context(Held)?;
        }
        Ok(boundary)
    }

    pub(crate) fn single_reserved(mut self, db: &Connection, released: bool) -> Result<()> {
        if !released {
            return self.recheck_binding(db, &self.attempt, self.step);
        }
        // Explicit resume can clear a hold inside the reservation transaction.
        // The pre-insert inspection covered the prior status and task version.
        let source = self.local.as_mut().context(Held)?;
        source.scope.task_version = source.scope.task_version.checked_add(1).context(Held)?;
        ensure!(local(db, &self.attempt)? == self.local, Held);
        Ok(())
    }

    pub(crate) fn recheck_binding(&self, db: &Connection, attempt: &str, step: Step) -> Result<()> {
        ensure!(
            !db.is_autocommit()
                && self.attempt == attempt
                && self.step == step
                && local(db, attempt)? == self.local,
            REFRESH
        );
        if let Some(local) = &self.local {
            ensure!(
                self.binding.as_ref() == Some(&binding(db, &self.bundles, attempt, local)?)
                    && progression::can_spend(db, attempt)?
                    && history::active(db, &local.scope)?.is_none(),
                REFRESH
            );
        }
        Ok(())
    }

    pub(crate) fn recheck(&self, db: &Connection, attempt: &str, step: Step) -> Result<()> {
        self.recheck_binding(db, attempt, step)?;
        if let Some(local) = &self.local {
            match (&self.ready, classify(db, local, step)?) {
                (None, Status::Ordinary | Status::FinishRound) => {}
                (Some(expected), Status::CheckApproval) => {
                    let Eligibility::Ready(now) = checkpoint::read(db, &local.scope, None)? else {
                        anyhow::bail!(REFRESH);
                    };
                    ensure!(*now == *expected, REFRESH);
                }
                _ => anyhow::bail!(REFRESH),
            }
        }
        Ok(())
    }
}

pub(crate) struct Reservation {
    permit: Permit,
    request: String,
    fingerprint: String,
}

fn request_key(db: &Connection, attempt: &str, request: &str) -> Result<String> {
    let (raw, prompt, handoff): (String, String, String) = db.query_row(
        "SELECT json_array(r.id,r.review_kind,r.candidate_hash,r.prompt_hash,r.handoff_hash,r.review_scope_hash,
            r.replacement_of,r.replacement_operation,r.created_at),r.prompt_text,r.handoff_json
         FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
         WHERE r.id=?1 AND r.attempt_id=?2
           AND r.candidate_hash=CASE r.review_kind WHEN 'plan' THEN a.plan_hash ELSE a.candidate_hash END
           AND r.budget_spent_at IS NULL AND r.verdict IS NULL
           AND r.prompt_text IS NOT NULL AND r.handoff_json IS NOT NULL
           AND ((r.delivery_state IN ('reserved','launching') AND r.ambiguity_state='none')
             OR (r.delivery_state='nondelivered' AND r.ambiguity_state='proven_nondelivery'
               AND (r.replacement_of IS NOT NULL OR EXISTS(SELECT 1 FROM final_repair_rechecks f
                 WHERE f.attempt_id=r.attempt_id AND f.review_request_id=r.id AND f.state='reserved'))))
           AND r.rowid=(SELECT max(rowid) FROM review_requests WHERE attempt_id=a.id)",
        params![request, attempt],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?.context(Held)?;
    json_hash(&(raw, prompt, handoff))
}

impl Permit {
    // Call after insertion in the same transaction as the pre-insert recheck.
    pub(crate) fn bind(self, db: &Connection, request: &str) -> Result<Reservation> {
        self.recheck_binding(db, &self.attempt, self.step)?;
        let kind = match self.step {
            Step::InitialWork => "plan",
            Step::CodeReview => "code",
            Step::FinalReview => "final",
            _ => anyhow::bail!(Held),
        };
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_requests WHERE id=?1 AND review_kind=?2)",
                params![request, kind],
                |r| r.get::<_, bool>(0),
            )?,
            Held
        );
        let fingerprint = request_key(db, &self.attempt, request)?;
        Ok(Reservation {
            permit: self,
            request: request.into(),
            fingerprint,
        })
    }
}

impl Reservation {
    pub(crate) fn recheck(&self, db: &Connection, attempt: &str, request: &str) -> Result<()> {
        self.permit.recheck_binding(db, attempt, self.permit.step)?;
        ensure!(
            self.request == request && self.fingerprint == request_key(db, attempt, request)?,
            REFRESH
        );
        Ok(())
    }
}

// The launch owner carries only a digest. A target decision, profile change,
// task edit or ref rewrite invalidates it even if the commit later returns.
pub(crate) fn pin(db: &Connection, bundles: &BundleSet, attempt: &str) -> Result<Option<String>> {
    let Some(source) = local(db, attempt)? else {
        return Ok(None);
    };
    ensure!(
        progression::can_spend(db, attempt)?
            && !crate::workflow::start::restore_held(db)?
            && history::active(db, &source.scope)?.is_none(),
        Held
    );
    match (&source.latest, source.target.oid == source.base) {
        (None, false) => ensure!(!reviewed_lineage(db, attempt)?, Held),
        (Some(id), true) => ensure!(inspected_base(db, &source, id)? == Status::Ordinary, Held),
        _ => {}
    }
    let key = binding(db, bundles, attempt, &source)?.digest()?;
    Ok(Some(json_hash(&(&source, key))?))
}

pub(crate) fn review_pin(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    request: &str,
) -> Result<Option<String>> {
    let Some(pin) = pin(db, bundles, attempt)? else {
        return Ok(None);
    };
    ensure!(progression::has_capacity(db, attempt, 0)?, Held);
    Ok(Some(json_hash(&(pin, request_key(db, attempt, request)?))?))
}

// The replacement owner bumps the task version once after reserving. Its
// existing consent receipt independently requires exactly that increment.
pub(crate) fn replacement_pin(
    db: &Connection,
    attempt: &str,
    request: &str,
) -> Result<Option<String>> {
    let Some(mut source) = local(db, attempt)? else {
        return Ok(None);
    };
    ensure!(
        classify(db, &source, Step::FreshWork)? == Status::Ordinary,
        Held
    );
    source.scope.task_version = 0;
    let key = json_hash(&(source, request_key(db, attempt, request)?))?;
    Ok(Some(match inherited::binding(db, attempt)? {
        Some(link) => json_hash(&(key, link, access(db, attempt)?))?,
        None => key,
    }))
}

fn managed(db: &Connection, attempt: &str) -> Result<bool> {
    if !super::installed(db)? {
        return Ok(false);
    }
    let managed = branch::managed(db, attempt)?;
    ensure!(managed || !inherited::linked(db, attempt)?, Held);
    Ok(managed)
}

pub(crate) fn prepare(
    store: &crate::store::Store,
    attempt: &str,
    step: Step,
) -> Result<Option<Permit>> {
    {
        let db = store.lock()?;
        if !managed(&db, attempt).context(Held)? {
            return Ok(None);
        }
    }
    let db = store.admission_connection()?;
    let root = db
        .path()
        .map(Path::new)
        .and_then(Path::parent)
        .and_then(Path::parent)
        .context(Held)?;
    let paths = InstancePaths::for_workspace_review(root)?;
    inspect(&db, &store.compatibility_bundles, &paths, attempt, step)
        .map(Some)
        .context(Held)
}

pub(crate) fn ordinary(db: &Connection, attempt: &str, step: Step) -> Result<()> {
    if let Some(source) = local(db, attempt).context(Held)? {
        if inherited::binding(db, attempt).context(Held)?.is_some() {
            access(db, attempt).context(Held)?;
        }
        ensure!(
            matches!(
                classify(db, &source, step).context(Held)?,
                Status::Ordinary | Status::FinishRound
            ),
            Held
        );
    }
    Ok(())
}
