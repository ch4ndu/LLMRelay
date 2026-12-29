use super::integration::Inspection;
use super::model::{CheckOutcome, Checkpoint, Combination, Comparison, Replay, Verification};
use super::wire::{self, Command, Decision, Reason, Receipt, Scope};
use super::OperationState as State;
use crate::checks::CheckSpec;
use crate::delivery::{oid, safe_path};
use crate::store::json_hash;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

mod retirement;
pub(super) mod settlement;
#[cfg(test)]
mod tests;

pub(super) use retirement::{Retirement, RetirementOrder};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Closure {
    Uninterrupted,
    Manual,
    Coordinator,
    Ambiguous,
}

const INVALID: &str = "Review the original target request and saved evidence.";
const STALE: &str = "Refresh target changes before deciding.";
const LIMIT: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    point: Checkpoint,
    comparison: Comparison,
    commands: Option<Vec<CheckSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retirement: Option<Retirement>,
}

impl Saved {
    pub(super) fn capture(
        point: Checkpoint,
        comparison: Comparison,
        plan: Option<&super::verify::Plan>,
    ) -> Result<Self> {
        if let Some(plan) = plan {
            ensure!(
                point.configuration_hash == plan.configuration_hash && point.checks == plan.checks,
                STALE
            );
        }
        let saved = Self {
            point,
            comparison,
            commands: plan.map(|p| p.commands.clone()),
            retirement: None,
        };
        saved.validate()?;
        Ok(saved)
    }

    pub(super) fn with_review(mut self, ready: &super::checkpoint::Ready) -> Self {
        self.retirement = ready.retirement.clone();
        self
    }

    pub(super) fn matches_review(&self, ready: &super::checkpoint::Ready) -> bool {
        self.retirement == ready.retirement
    }

    pub(super) fn retired_request(&self) -> Option<&str> {
        self.retirement.as_ref().map(|r| r.request.as_str())
    }

    pub(super) fn closure(&self, db: &Connection, descendant: bool) -> Result<Option<Closure>> {
        match &self.retirement {
            Some(r) => r.matches_history(db, &self.point.source, descendant),
            None => Ok(Some(Closure::Uninterrupted)),
        }
    }

    pub(super) fn settlement(&self) -> Option<&Retirement> {
        self.retirement.as_ref()
    }

    pub(super) fn point(&self) -> &Checkpoint {
        &self.point
    }

    pub(super) fn comparison(&self) -> &Comparison {
        &self.comparison
    }

    pub(super) fn commands(&self) -> Option<&[CheckSpec]> {
        self.commands.as_deref()
    }

    fn validate(&self) -> Result<()> {
        let point = &self.point;
        point.identity()?;
        if let Some(retirement) = &self.retirement {
            ensure!(point.source.review.is_none() && retirement.valid(), INVALID);
        }
        match &self.comparison.combined {
            Combination::Clean { tree, .. } => {
                ensure!(point.combined_tree.as_ref() == Some(tree), INVALID)
            }
            Combination::Conflict { paths } => ensure!(
                point.combined_tree.is_none()
                    && self.commands.is_none()
                    && !paths.is_empty()
                    && paths.iter().all(|p| safe_path(p)),
                INVALID
            ),
        }
        if let Some(specs) = self.commands() {
            wire::validate_commands(specs)?;
            ensure!(specs.len() == point.checks.len(), INVALID);
        } else {
            ensure!(point.checks.is_empty(), INVALID);
        }
        ensure!((1..=64).contains(&self.comparison.original.len()), INVALID);
        let mut parent = &point.source.base;
        for revision in &self.comparison.original {
            ensure!(
                &revision.parent == parent && oid(&revision.commit) && oid(&revision.tree),
                INVALID
            );
            parent = &revision.commit;
        }
        ensure!(parent == &point.source.head, INVALID);
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Proof {
    Comparison(Box<Saved>),
    Verification(Verification),
    Replay(Vec<Replay>),
    Inspection(Box<Inspection>),
    Recorded(Box<Inspection>),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Reserved,
    Launching,
    Check { index: usize, session: Option<i32> },
}

pub(super) struct Entry {
    pub receipt: Receipt,
    pub progress: Option<Progress>,
    pub service_boot: Option<String>,
    pub check_boot: Option<String>,
    original: String,
}

pub(super) fn marker(raw: String, state: State) -> Result<Entry> {
    let value: Value = serde_json::from_str(&raw)?;
    let request = wire::command(wire::COMMAND, &value["request"])?;
    let fields = value.as_object().context(INVALID)?;
    // Earlier reservations contain only the request. Never substitute the
    // current service or operating-system boot for a missing launch identity.
    let boot = |name: &str| {
        fields
            .get(name)
            .map(|v| v.as_str().context(INVALID))
            .transpose()
    };
    let service_boot = boot("service_boot")?;
    let system_boot = boot("system_boot")?;
    let observed_boot = boot("observed_boot")?;
    let check_boot = system_boot.or(observed_boot);
    ensure!(
        service_boot.is_none_or(crate::delivery::operation)
            && check_boot.is_none_or(|id| (1..=128).contains(&id.len()))
            && (observed_boot.is_none()
                || (state == State::Uncertain && service_boot.is_none() && system_boot.is_none())),
        INVALID
    );
    let count =
        fields.len() - usize::from(service_boot.is_some()) - usize::from(check_boot.is_some());
    let progress = if count == 1 {
        ensure!(check_boot.is_none(), INVALID);
        Progress::Reserved
    } else {
        ensure!(
            matches!(request.decision, Decision::Verify {})
                && value["launching"] == true
                && (service_boot.is_none() || system_boot.is_some()),
            INVALID
        );
        if count == 2 {
            ensure!(observed_boot.is_none(), INVALID);
            Progress::Launching
        } else {
            ensure!(count == 4, INVALID);
            let index: usize = serde_json::from_value(value["check_index"].clone())?;
            let session: Option<i32> =
                serde_json::from_value(fields.get("session").context(INVALID)?.clone())?;
            ensure!(index < 64 && session.is_none_or(|id| id > 0), INVALID);
            Progress::Check { index, session }
        }
    };
    Ok(Entry {
        receipt: Receipt {
            request,
            state,
            reason: Some(Reason::CheckStatus),
        },
        progress: Some(progress),
        service_boot: service_boot.map(str::to_owned),
        check_boot: check_boot.map(str::to_owned),
        original: raw,
    })
}

fn bindings(command: &Command) -> (Option<&str>, Option<&str>) {
    let proposal = command.proposal_id.as_deref();
    match &command.decision {
        Decision::Compare { .. } => (None, None),
        Decision::Stop { stops_operation_id } => (proposal, Some(stops_operation_id)),
        _ => (proposal, None),
    }
}

pub(super) fn lookup(db: &Connection, scope: &Scope, id: &str) -> Result<Option<Entry>> {
    if !super::installed(db)? {
        return Ok(None);
    }
    let found = load(db, id)?;
    if let Some(entry) = &found {
        let target = &entry.receipt.request.target;
        ensure!(
            target.project_id == scope.project_id
                && target.task_id == scope.task_id
                && target.attempt_id == scope.attempt_id,
            INVALID
        );
    }
    Ok(found)
}

pub(super) fn load(db: &Connection, id: &str) -> Result<Option<Entry>> {
    let mut stmt = db.prepare(
        "SELECT o.*,t.project_id,a.task_id AS attempt_owner FROM target_operations o
         LEFT JOIN tasks t ON t.id=o.task_id LEFT JOIN attempts a ON a.id=o.attempt_id
         WHERE o.operation_id=?1",
    )?;
    let mut rows = stmt.query([id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let state: State = serde_json::from_value(row.get::<_, String>("state")?.into())?;
    ensure!(
        row.get_ref("result_json")?.as_str()?.len() <= 20 * 1024,
        INVALID
    );
    let original: String = row.get("result_json")?;
    let entry = match state {
        State::Pending | State::Uncertain => marker(original, state)?,
        _ => Entry {
            receipt: Receipt::read(&original)?,
            progress: None,
            service_boot: None,
            check_boot: None,
            original,
        },
    };
    let c = &entry.receipt.request;
    let (proposal, stop) = bindings(c);
    ensure!(
        entry.receipt.state == state
            && c.operation_id == id
            && c.target.project_id == row.get::<_, String>("project_id")?
            && c.target.task_id == row.get::<_, String>("task_id")?
            && c.target.task_id == row.get::<_, String>("attempt_owner")?
            && c.target.attempt_id == row.get::<_, Option<String>>("attempt_id")?
            && c.target.task_version == row.get::<_, i64>("task_version")?
            && c.request_hash()? == row.get::<_, String>("request_hash")?
            && serde_json::to_value(c.decision.action())? == row.get::<_, String>("action")?
            && proposal == row.get::<_, Option<String>>("proposal_id")?.as_deref()
            && stop
                == row
                    .get::<_, Option<String>>("stops_operation_id")?
                    .as_deref(),
        INVALID
    );
    Ok(Some(entry))
}

pub(super) fn matching(db: &Connection, command: &Command) -> Result<Option<Entry>> {
    let found = lookup(db, &command.target, &command.operation_id)?;
    ensure!(
        found.as_ref().is_none_or(|e| e.receipt.request == *command),
        INVALID
    );
    Ok(found)
}

pub(super) fn active_id(db: &Connection, task: &str) -> Result<Option<String>> {
    if !super::installed(db)? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT operation_id FROM target_operations WHERE task_id=?1 AND action!='stop'
             AND state IN ('pending','uncertain')",
            [task],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn active(db: &Connection, task: &Scope) -> Result<Option<Entry>> {
    match active_id(db, &task.task_id)? {
        Some(id) => lookup(db, task, &id),
        None => Ok(None),
    }
}

fn restore_id(db: &Connection) -> Result<Option<String>> {
    let record: Option<(String, String)> = db
        .query_row(
            "SELECT state,json_extract(detail_json,'$.operation_id') FROM recovery_records
         WHERE id='database-restore-hold'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match record {
        None => Ok(None),
        Some((state, id)) if state == "resolved_quiescent" => Ok(Some(id)),
        _ => bail!("Resolve the database restore hold first."),
    }
}

pub(super) enum Admission {
    New,
    Existing(Entry),
    StopRecorded(Receipt),
}

// Call in the same transaction as the service's final scope check.
// Only New may be dispatched. A stop is a separate, already settled intent.
pub(super) fn admit(tx: &Transaction<'_>, command: &Command, boot: &str) -> Result<Admission> {
    if let Some(entry) = matching(tx, command)? {
        return Ok(Admission::Existing(entry));
    }
    restore_id(tx)?;
    let scope = &command.target;
    ensure!(
        crate::delivery::operation(boot)
            && wire::command(wire::COMMAND, &serde_json::to_value(command)?)? == *command,
        INVALID
    );
    if let Decision::Grant { quote_version, .. }
    | Decision::SetLimit { quote_version, .. }
    | Decision::Link {
        quote_version: Some(quote_version),
        ..
    } = &command.decision
    {
        ensure!(*quote_version == scope.task_version, STALE);
    }
    let (proposal, stop) = bindings(command);
    let active = active(tx, scope)?;
    if let Some(id) = stop {
        let entry = active.context(STALE)?;
        ensure!(
            entry.receipt.state == State::Pending
                && entry.receipt.request.operation_id == id
                && entry.receipt.request.proposal_id == command.proposal_id
                && matches!(
                    entry.receipt.request.decision,
                    Decision::Compare { .. }
                        | Decision::Verify {}
                        | Decision::InspectIntegration {}
                ),
            STALE
        );
    } else {
        ensure!(
            active.is_none(),
            "Check the outstanding target request first."
        );
        if let Some(id) = &command.proposal_id {
            let (latest, _) = latest_comparison(tx, scope)?.context(STALE)?;
            ensure!(&latest == id, STALE);
        }
    }
    let action = serde_json::to_value(command.decision.action())?;
    ensure!(
        tx.execute(
            "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,action,
           proposal_id,stops_operation_id,request_hash,state,result_json,created_at)
         SELECT ?1,t.id,a.id,t.version,?2,?3,?4,?5,'pending',?6,?7
         FROM tasks t JOIN attempts a ON a.task_id=t.id
         WHERE t.id=?8 AND t.project_id=?9 AND a.id=?10 AND t.version=?11
           AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=t.id AND n.rowid>a.rowid)",
            params![
                command.operation_id,
                action.as_str().context(INVALID)?,
                proposal,
                stop,
                command.request_hash()?,
                json!({"request":command,"service_boot":boot}).to_string(),
                chrono::Utc::now().to_rfc3339(),
                scope.task_id,
                scope.project_id,
                scope.attempt_id,
                scope.task_version
            ],
        )? == 1,
        STALE
    );
    if stop.is_some() {
        return finish(tx, command, State::Applied, None, None).map(Admission::StopRecorded);
    }
    Ok(Admission::New)
}

fn proposal(command: &Command) -> Result<&str> {
    if matches!(command.decision, Decision::Compare { .. }) {
        Ok(&command.operation_id)
    } else {
        command.proposal_id.as_deref().context(INVALID)
    }
}

fn insert_proposal(tx: &Transaction<'_>, id: &str, point: &Checkpoint) -> Result<()> {
    let s = &point.source;
    let verdict = serde_json::to_value(s.review.as_ref().map(|r| r.verdict))?;
    let hold = serde_json::to_value(&s.prior_hold)?;
    ensure!(tx.execute(
        "INSERT INTO target_proposals(proposal_id,task_id,attempt_id,task_version,checkpoint_hash,
            workspace_id,workspace_generation,branch,branch_generation,base_revision,head,round_id,
            snapshot_id,candidate_hash,accepted_snapshot_id,request_id,verdict,cleared,prior_hold,
            target_branch,target_oid,combined_tree)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
        params![id,s.task_id,s.attempt_id,s.task_version,point.identity()?,
            s.workspace_id,s.workspace_generation,s.branch,s.branch_generation,s.base,s.head,
            s.round_id,s.snapshot_id,s.candidate_hash,s.accepted_snapshot_id,
            s.review.as_ref().map(|r| &r.request_id),verdict.as_str(),s.cleared,hold.as_str(),
            point.target.branch,point.target.local,point.combined_tree],
    )? == 1, STALE);
    Ok(())
}

fn store_proof(tx: &Transaction<'_>, command: &Command, proof: &Proof) -> Result<()> {
    let id = proposal(command)?;
    let checkpoint = match proof {
        Proof::Comparison(saved) => {
            saved.validate()?;
            let point = saved.point();
            let s = &point.source;
            ensure!(
                matches!(command.decision, Decision::Compare { live } if live == point.target.remote.is_some())
                    && s.task_id == command.target.task_id
                    && Some(&s.attempt_id) == command.target.attempt_id.as_ref()
                    && s.task_version == command.target.task_version
                    && super::source(tx, &s.attempt_id, s.prior_hold.clone())?.as_ref() == Some(s),
                STALE
            );
            insert_proposal(tx, id, point)?;
            point.identity()?
        }
        _ => {
            let (current, saved) = latest_comparison(tx, &command.target)?.context(STALE)?;
            ensure!(current == id, STALE);
            if let Decision::RecordIntegration { inspection_id } = &command.decision {
                let prior = latest(tx, &command.target, id, Latest::Inspection)?.context(STALE)?;
                ensure!(prior.receipt.request.operation_id == *inspection_id, STALE);
            }
            validate_result(tx, command, &saved, proof)?;
            saved.point.identity()?
        }
    };
    let raw = serde_json::to_string(proof)?;
    ensure!(raw.len() <= LIMIT, "The target evidence is too large.");
    let epoch = restore_id(tx)?;
    let digest = json_hash(&(command.request_hash()?, id, &checkpoint, &epoch, proof))?;
    ensure!(tx.execute(
        "INSERT INTO target_evidence(operation_id,proposal_id,checkpoint_hash,restore_id,digest,proof_json)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![command.operation_id,id,checkpoint,epoch,digest,raw],
    )? == 1, INVALID);
    Ok(())
}

// History may survive a newer comparison, a hold or a restore. Only the
// current selectors below can return evidence for further decisions.
pub(super) fn evidence(db: &Connection, scope: &Scope, id: &str) -> Result<Proof> {
    let entry = lookup(db, scope, id)?.context(INVALID)?;
    let c = &entry.receipt.request;
    let proposal = proposal(c)?;
    let (checkpoint, epoch, digest, raw): (String, Option<String>, String, String) = db.query_row(
        "SELECT e.checkpoint_hash,e.restore_id,e.digest,e.proof_json FROM target_evidence e
         JOIN target_proposals p ON p.proposal_id=e.proposal_id AND p.checkpoint_hash=e.checkpoint_hash
         WHERE e.operation_id=?1 AND e.proposal_id=?2 AND p.task_id=?3 AND p.attempt_id=?4
           AND length(CAST(e.proof_json AS BLOB))<=?5",
        params![id,proposal,scope.task_id,scope.attempt_id,LIMIT as i64],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    )?;
    let proof: Proof = serde_json::from_str(&raw).map_err(|_| anyhow::anyhow!(INVALID))?;
    ensure!(
        entry.progress.is_none()
            && serde_json::to_string(&proof)? == raw
            && digest == json_hash(&(c.request_hash()?, proposal, &checkpoint, &epoch, &proof))?,
        INVALID
    );
    match (&c.decision, &proof) {
        (Decision::Compare { live }, Proof::Comparison(saved)) => {
            saved.validate()?;
            ensure!(
                saved.point.identity()? == checkpoint
                    && saved.point.source.task_version == c.target.task_version
                    && saved.point.source.task_id == c.target.task_id
                    && Some(&saved.point.source.attempt_id) == c.target.attempt_id.as_ref()
                    && saved.point.target.remote.is_some() == *live,
                INVALID
            );
        }
        (Decision::Verify {}, Proof::Verification(v)) => {
            ensure!(
                v.operation_id == id
                    && v.proposal_id == proposal
                    && v.checkpoint_hash == checkpoint,
                INVALID
            );
        }
        (Decision::Link { .. }, Proof::Replay(_)) => {}
        (Decision::InspectIntegration {}, Proof::Inspection(_))
        | (Decision::RecordIntegration { .. }, Proof::Recorded(_)) => {
            ensure!(
                entry.receipt.state == State::Applied
                    && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM target_operations WHERE operation_id=?1
                 AND action='compare' AND state='applied')",
                        [proposal],
                        |r| r.get::<_, bool>(0),
                    )?,
                INVALID
            );
            let Proof::Comparison(saved) = evidence(db, scope, proposal)? else {
                bail!(INVALID)
            };
            validate_result(db, c, &saved, &proof)?;
        }
        _ => bail!(INVALID),
    }
    Ok(proof)
}

pub(super) fn last_comparison(db: &Connection, scope: &Scope) -> Result<Option<Entry>> {
    if !super::installed(db)? {
        return Ok(None);
    }
    let id: Option<String> = db
        .query_row(
            "SELECT operation_id FROM target_latest_comparisons WHERE task_id=?1 AND attempt_id=?2",
            params![scope.task_id, scope.attempt_id],
            |r| r.get(0),
        )
        .optional()?;
    match id {
        Some(id) => lookup(db, scope, &id),
        None => Ok(None),
    }
}

pub(super) fn latest_comparison(
    db: &Connection,
    scope: &Scope,
) -> Result<Option<(String, Box<Saved>)>> {
    let Some(last) = last_comparison(db, scope)? else {
        return Ok(None);
    };
    if last.receipt.state != State::Applied {
        return Ok(None);
    }
    let id = last.receipt.request.operation_id;
    let epoch: Option<String> = db.query_row(
        "SELECT restore_id FROM target_evidence WHERE operation_id=?1",
        [&id],
        |r| r.get(0),
    )?;
    if epoch != restore_id(db)? {
        return Ok(None);
    }
    let Proof::Comparison(saved) = evidence(db, scope, &id)? else {
        bail!(INVALID)
    };
    Ok(Some((id, saved)))
}

#[derive(Clone, Copy)]
pub(super) enum Latest {
    Verification,
    Decision,
    Inspection,
    Recording,
}

// Refreshing a comparison or refusing a later decision does not release an
// explicit hold. Only a confirmed decision for this attempt can replace it.
pub(super) fn held(db: &Connection, scope: &Scope) -> Result<bool> {
    Ok(active_hold(db, scope)?.is_some())
}

pub(super) fn active_hold(db: &Connection, scope: &Scope) -> Result<Option<Command>> {
    let id: Option<String> = db
        .query_row(
            "SELECT operation_id FROM target_operations WHERE task_id=?1 AND attempt_id=?2
           AND state='applied' AND action IN ('hold','cancel_link','approve','release_hold')
         ORDER BY sequence DESC LIMIT 1",
            params![scope.task_id, scope.attempt_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(None) };
    let request = lookup(db, scope, &id)?.context(INVALID)?.receipt.request;
    match request.decision {
        Decision::Hold {} | Decision::CancelLink { .. } => Ok(Some(request)),
        Decision::Approve { .. } | Decision::ReleaseHold {} => Ok(None),
        _ => bail!(INVALID),
    }
}

// Refresh can replace the comparison, but never the inspected round or the
// paid request. A cancelled link has its own hold.
pub(super) fn releasable(
    db: &Connection,
    hold: &Command,
    proposal: &str,
    current: &Saved,
) -> Result<bool> {
    if !matches!(hold.decision, Decision::Hold {}) {
        return Ok(false);
    }
    let original = hold.proposal_id.as_deref().context(INVALID)?;
    let Some(closure) = current.closure(db, false)? else {
        return Ok(false);
    };
    let bound: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_bound_sources p
         JOIN target_bound_sources h ON h.attempt_id=p.attempt_id AND h.target_oid=p.target_oid
         JOIN target_operations o ON o.operation_id=h.proposal_id AND o.action='compare' AND o.state='applied'
         JOIN target_latest_comparisons c ON c.operation_id=p.proposal_id AND c.state='applied'
         JOIN task_workspace_plans q ON q.task_id=p.task_id
         WHERE h.proposal_id=?1 AND p.proposal_id=?2 AND p.task_id=?3 AND p.attempt_id=?4
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings WHERE attempt_id=p.attempt_id
             AND family='single_agent')
           AND ((p.request_id=h.request_id AND p.verdict=h.verdict)
             OR (p.request_id IS NULL AND h.request_id IS NULL AND EXISTS(
               SELECT 1 FROM target_latest_requests r WHERE r.attempt_id=p.attempt_id AND r.id=?5
                 AND r.candidate_hash=p.candidate_hash AND r.budget_spent_at IS NOT NULL
                 AND r.delivery_state='abandoned' AND r.verdict IS NULL
                 AND (r.ambiguity_state='none' OR (?6 AND r.ambiguity_state='human_abandoned_after_verified_quiescence')))))
           AND p.target_oid=coalesce(json_extract(q.review_json,'$.input.parent'),p.base_revision))",
        params![
            original,
            proposal,
            hold.target.task_id,
            hold.target.attempt_id,
            current.retired_request(),
            closure == Closure::Ambiguous
        ],
        |r| r.get(0),
    )?;
    if !bound {
        return Ok(false);
    }
    if original == proposal {
        return Ok(bound);
    }
    let Proof::Comparison(held) = evidence(db, &hold.target, original)? else {
        bail!(INVALID)
    };
    Ok(held.retirement == current.retirement
        && held.point.source.review == current.point.source.review
        && held.point.target.registration == current.point.target.registration
        && held.point.selected_input_hash == current.point.selected_input_hash)
}

// Select by sequence before looking at state. A later verification invalidates
// an approval, but cannot release a hold.
pub(super) fn latest(
    db: &Connection,
    scope: &Scope,
    proposal: &str,
    which: Latest,
) -> Result<Option<Entry>> {
    if !super::installed(db)? {
        return Ok(None);
    }
    if last_comparison(db, scope)?.is_none_or(|entry| {
        entry.receipt.state != State::Applied || entry.receipt.request.operation_id != proposal
    }) {
        return Ok(None);
    }
    let group = match which {
        Latest::Verification => "verify",
        Latest::Decision => "decision",
        Latest::Inspection => "inspect_integration",
        Latest::Recording => "record_integration",
    };
    let id: Option<String> = db.query_row(
        "SELECT CASE WHEN o.action='approve' AND EXISTS(
             SELECT 1 FROM target_operations v WHERE v.proposal_id=o.proposal_id
               AND v.action='verify' AND v.sequence>o.sequence)
           THEN NULL ELSE o.operation_id END FROM target_operations o JOIN target_latest_comparisons c
           ON c.operation_id=o.proposal_id AND c.state='applied' AND o.task_id=c.task_id
         JOIN target_evidence e ON e.operation_id=c.operation_id AND e.restore_id IS ?3
         WHERE o.proposal_id=?1 AND o.sequence>c.sequence AND (o.action=?2 OR
           (?2='decision' AND o.action IN ('approve','hold','release_hold','link','cancel_link')))
         ORDER BY o.sequence DESC LIMIT 1",
        params![proposal, group, restore_id(db)?], |r| r.get::<_, Option<String>>(0),
    ).optional()?.flatten();
    match id {
        Some(id) => lookup(db, scope, &id),
        None => Ok(None),
    }
}

fn latest_proof(db: &Connection, c: &Command, which: Latest, expected: &str) -> Result<Proof> {
    let entry = latest(db, &c.target, proposal(c)?, which)?.context(STALE)?;
    ensure!(
        entry.receipt.request.operation_id == expected && entry.receipt.state == State::Applied,
        STALE
    );
    evidence(db, &c.target, expected)
}

fn validate_result(db: &Connection, c: &Command, saved: &Saved, proof: &Proof) -> Result<()> {
    let point = saved.point();
    match (&c.decision, proof) {
        (Decision::Verify {}, Proof::Verification(v)) => {
            ensure!(
                v.operation_id == c.operation_id
                    && v.proposal_id == proposal(c)?
                    && v.checkpoint_hash == point.identity()?
                    && v.reason.len() <= 256
                    && crate::workspace::setup::safe_label(&v.reason)
                    && match v.outcome {
                        CheckOutcome::Passed => saved.commands().is_some_and(|s| !s.is_empty()),
                        CheckOutcome::NoChecks => saved.commands().is_some_and(|s| s.is_empty()),
                        _ => true,
                    },
                INVALID
            );
        }
        (Decision::Link { revisions, .. }, Proof::Replay(steps)) => {
            ensure!(
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM target_links WHERE link_id=?1 AND proposal_id=?2
                   AND source_task_id=?3 AND disposition='held')",
                    params![c.operation_id, proposal(c)?, c.target.task_id],
                    |r| r.get::<_, bool>(0),
                )?,
                INVALID
            );
            let original = &saved.comparison.original;
            ensure!(
                !steps.is_empty()
                    && steps.len() <= original.len()
                    && original.iter().map(|r| &r.commit).eq(revisions),
                INVALID
            );
            let mut parent = &point.target.local;
            for (i, step) in steps.iter().enumerate() {
                ensure!(step.original == original[i], INVALID);
                if let Some(next) = &step.replacement {
                    ensure!(
                        &next.parent == parent
                            && oid(&next.commit)
                            && oid(&next.tree)
                            && step.conflicts.is_empty(),
                        INVALID
                    );
                    parent = &next.commit;
                } else {
                    ensure!(
                        i + 1 == steps.len()
                            && !step.conflicts.is_empty()
                            && step.conflicts.iter().all(|path| safe_path(path)),
                        INVALID
                    );
                    return Ok(());
                }
            }
            ensure!(
                steps.len() == original.len()
                    && steps
                        .last()
                        .and_then(|s| s.replacement.as_ref())
                        .map(|r| &r.tree)
                        == point.combined_tree.as_ref(),
                INVALID
            );
        }
        (Decision::InspectIntegration {}, Proof::Inspection(inspection))
        | (Decision::RecordIntegration { .. }, Proof::Recorded(inspection)) => {
            let local = match &c.decision {
                Decision::RecordIntegration { inspection_id } => inspection.recorded(
                    &c.operation_id,
                    inspection_id,
                    proposal(c)?,
                    point,
                    saved.comparison(),
                )?,
                _ => inspection.validate(
                    None,
                    &c.operation_id,
                    proposal(c)?,
                    point,
                    saved.comparison(),
                )?,
            };
            ensure!(
                !point.source.cleared
                    && point.source.accepted_snapshot_id.is_some()
                    && local.parent == point.target.local
                    && point.combined_tree.as_ref() == Some(&local.tree)
                    && serde_json::to_value(point.method)? == local.method
                    && oid(&local.commit)
                    && local.commit != local.parent
                    && oid(&local.before_tree)
                    && local.before_tree != local.tree
                    && (1..=256).contains(&local.effects.len())
                    && local.effects.iter().all(|e| {
                        safe_path(&e.path)
                            && e.before != e.after
                            && e.before.iter().chain(&e.after).all(|value| {
                                value.split_once(" blob ").is_some_and(|(mode, id)| {
                                    matches!(mode, "100644" | "100755") && oid(id)
                                })
                            })
                    }),
                INVALID
            );
            if let Decision::RecordIntegration { inspection_id } = &c.decision {
                let original = lookup(db, &c.target, inspection_id)?.context(INVALID)?;
                ensure!(
                    matches!(
                        original.receipt.request.decision,
                        Decision::InspectIntegration {}
                    ) && original.receipt.request.proposal_id == c.proposal_id,
                    INVALID
                );
                let Proof::Inspection(prior) = evidence(db, &c.target, inspection_id)? else {
                    bail!(STALE)
                };
                let inspected =
                    prior.validate(None, inspection_id, proposal(c)?, point, saved.comparison())?;
                ensure!(json_hash(inspected)? == json_hash(local)?, STALE);
            }
        }
        _ => bail!(INVALID),
    }
    Ok(())
}

pub(super) fn stop_id(db: &Connection, operation: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT operation_id FROM target_operations WHERE stops_operation_id=?1
             AND sequence>(SELECT sequence FROM target_operations WHERE operation_id=?1)
             AND action='stop' AND state!='refused' ORDER BY sequence DESC LIMIT 1",
            [operation],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn stopped(db: &Connection, c: &Command) -> Result<bool> {
    if let Some(id) = stop_id(db, &c.operation_id)? {
        let stop = lookup(db, &c.target, &id)?.context(INVALID)?;
        ensure!(
            stop.receipt.state == State::Applied
                && stop.receipt.request.proposal_id == c.proposal_id,
            INVALID
        );
        return Ok(true);
    }
    Ok(false)
}

fn transition(
    tx: &Transaction<'_>,
    entry: &Entry,
    prior: State,
    state: State,
    raw: &str,
) -> Result<()> {
    let c = &entry.receipt.request;
    let name = serde_json::to_value(state)?;
    ensure!(
        tx.execute(
            "UPDATE target_operations SET state=?1,result_json=?2
         WHERE operation_id=?3 AND request_hash=?4 AND state=?5 AND result_json=?6",
            params![
                name.as_str().context(INVALID)?,
                raw,
                c.operation_id,
                c.request_hash()?,
                serde_json::to_value(prior)?.as_str().context(INVALID)?,
                entry.original
            ],
        )? == 1,
        "Check the saved operation before continuing."
    );
    Ok(())
}

// Callers roll back the whole transaction on error, including any grant,
// link or recording written in it. A result never starts another operation.
pub(super) fn finish(
    tx: &Transaction<'_>,
    command: &Command,
    state: State,
    reason: Option<Reason>,
    proof: Option<&Proof>,
) -> Result<Receipt> {
    let entry = matching(tx, command)?.context(INVALID)?;
    ensure!(
        entry.receipt.state == State::Pending
            && !matches!(state, State::Pending | State::Uncertain),
        STALE
    );
    let applied = state == State::Applied;
    if applied {
        restore_id(tx)?;
        ensure!(!stopped(tx, command)?, STALE);
        ensure!(
            tx.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM recovery_records h JOIN target_operations o
               ON o.operation_id=?1 WHERE h.id='database-restore-hold'
               AND julianday(o.created_at)<=julianday(h.resolved_at))",
                [&command.operation_id],
                |r| r.get::<_, bool>(0),
            )?,
            STALE
        );
    }
    match (&command.decision, proof) {
        (Decision::Verify {}, Some(Proof::Verification(v))) => {
            let expected = match v.outcome {
                CheckOutcome::Stopped => State::Stopped,
                CheckOutcome::Interrupted => State::Interrupted,
                _ => State::Applied,
            };
            ensure!(
                state == expected
                    && match (&entry.progress, v.outcome) {
                        (
                            Some(Progress::Check {
                                index,
                                session: Some(_),
                            }),
                            CheckOutcome::Passed,
                        ) => {
                            let (_, saved) =
                                latest_comparison(tx, &command.target)?.context(STALE)?;
                            *index + 1 == saved.point.checks.len()
                        }
                        (Some(Progress::Launching), CheckOutcome::NoChecks) => true,
                        (_, CheckOutcome::Passed | CheckOutcome::NoChecks) => false,
                        (Some(Progress::Launching | Progress::Check { .. }), _) => true,
                        _ => false,
                    },
                INVALID
            );
        }
        (Decision::Compare { .. }, Some(Proof::Comparison(_)))
        | (Decision::Link { .. }, Some(Proof::Replay(_)))
        | (Decision::InspectIntegration {}, Some(Proof::Inspection(_)))
        | (Decision::RecordIntegration { .. }, Some(Proof::Recorded(_)))
            if applied => {}
        (_, None) if !applied && entry.progress == Some(Progress::Reserved) => {}
        (
            Decision::Approve {
                verification_id,
                manual,
            },
            None,
        ) if applied => {
            let Proof::Verification(v) =
                latest_proof(tx, command, Latest::Verification, verification_id)?
            else {
                bail!(STALE)
            };
            let (_, saved) = latest_comparison(tx, &command.target)?.context(STALE)?;
            ensure!(
                !saved.point.source.cleared
                    && v.checkpoint_hash == saved.point.identity()?
                    && ((!*manual && v.outcome == CheckOutcome::Passed)
                        || (*manual && v.outcome == CheckOutcome::NoChecks)),
                STALE
            );
        }
        (Decision::Grant { .. } | Decision::SetLimit { .. }, None) if applied => {
            let (rounds, limit) = match &command.decision {
                Decision::Grant { rounds, .. } => (*rounds, None),
                Decision::SetLimit { delivery_cap, .. } => {
                    (Default::default(), Some(*delivery_cap))
                }
                _ => bail!(INVALID),
            };
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM target_grants g JOIN tasks t ON t.id=?1
                   WHERE g.operation_id=?2 AND g.proposal_id=?3 AND g.quote_version=?4
                   AND t.version=g.quote_version+1 AND g.disposition IN ('proposed','linked')
                   AND g.plan=?5 AND g.code=?6 AND g.final_review=?7 AND g.delivery_cap IS ?8)",
                    params![
                        command.target.task_id,
                        command.operation_id,
                        proposal(command)?,
                        command.target.task_version,
                        rounds.plan,
                        rounds.code,
                        rounds.final_review,
                        limit
                    ],
                    |r| r.get::<_, bool>(0),
                )?,
                INVALID
            );
        }
        (Decision::CancelLink { link_id }, None) if applied => {
            ensure!(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM target_links WHERE link_id=?1 AND proposal_id=?2
                   AND source_task_id=?3 AND disposition='retired' AND consumed_attempt_id IS NULL)",
                params![link_id, proposal(command)?, command.target.task_id],
                |r| r.get::<_, bool>(0),
            )?, INVALID);
        }
        (Decision::ReleaseHold {}, None) if applied => {
            let hold = active_hold(tx, &command.target)?.context(STALE)?;
            let (id, saved) = latest_comparison(tx, &command.target)?.context(STALE)?;
            ensure!(
                id == proposal(command)? && releasable(tx, &hold, &id, &saved)?,
                STALE
            );
        }
        (Decision::Hold {} | Decision::Stop { .. }, None) if applied => {}
        _ => bail!(INVALID),
    }
    if let Some(proof) = proof {
        store_proof(tx, command, proof)?;
    }
    settle(tx, entry, state, reason)
}

fn settle(
    tx: &Transaction<'_>,
    mut entry: Entry,
    state: State,
    reason: Option<Reason>,
) -> Result<Receipt> {
    let prior = entry.receipt.state;
    entry.receipt.state = state;
    entry.receipt.reason = reason;
    let raw = serde_json::to_string(&entry.receipt)?;
    transition(tx, &entry, prior, state, &raw)?;
    Ok(entry.receipt)
}

pub(super) fn record_verification(
    tx: &Transaction<'_>,
    command: &Command,
    result: &Verification,
) -> Result<()> {
    let (state, reason) = match result.outcome {
        CheckOutcome::Passed => (State::Applied, None),
        CheckOutcome::Failed => (State::Applied, Some(Reason::ChecksFailed)),
        CheckOutcome::Unsupported => (State::Applied, Some(Reason::UnsupportedInputs)),
        CheckOutcome::NoChecks => (State::Applied, Some(Reason::VerifyManually)),
        CheckOutcome::Stopped => (State::Stopped, Some(Reason::RunChecks)),
        CheckOutcome::Interrupted => (State::Interrupted, Some(Reason::CheckStatus)),
    };
    finish(
        tx,
        command,
        state,
        reason,
        Some(&Proof::Verification(result.clone())),
    )?;
    Ok(())
}

// The owner has returned, or the prior service is gone and any independent
// check has been proved absent. Neither case supplies a verification result.
pub(super) fn interrupt(tx: &Transaction<'_>, observed: &Entry) -> Result<Receipt> {
    let entry = matching(tx, &observed.receipt.request)?.context(INVALID)?;
    if entry.progress.is_none() {
        return Ok(entry.receipt);
    }
    ensure!(
        entry.receipt.state == observed.receipt.state
            && entry.original == observed.original
            && !matches!(entry.receipt.request.decision, Decision::Stop { .. }),
        STALE
    );
    // Effects and the terminal receipt share a transaction. A contradictory
    // row is damaged evidence, never a reason to free another attempt.
    ensure!(
        tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM target_grants WHERE operation_id=?1)
             AND NOT EXISTS(SELECT 1 FROM target_links WHERE link_id=?1)
             AND NOT EXISTS(SELECT 1 FROM target_proposals WHERE proposal_id=?1)
             AND NOT EXISTS(SELECT 1 FROM target_evidence WHERE operation_id=?1)",
            [&entry.receipt.request.operation_id],
            |row| row.get::<_, bool>(0),
        )?,
        INVALID
    );
    let state = if stopped(tx, &entry.receipt.request)? {
        State::Stopped
    } else {
        State::Interrupted
    };
    settle(tx, entry, state, Some(Reason::CheckStatus))
}

// Retain the raw launch/session evidence. Losing a waiter cannot establish exit.
pub(super) fn mark_uncertain(
    tx: &Transaction<'_>,
    observed: &Entry,
    observed_boot: Option<&str>,
) -> Result<()> {
    let entry = matching(tx, &observed.receipt.request)?.context(INVALID)?;
    ensure!(
        entry.original == observed.original && entry.receipt.state == observed.receipt.state,
        STALE
    );
    let prior = entry.receipt.state;
    if let Some(boot) = observed_boot {
        ensure!(
            matches!(entry.progress, Some(Progress::Check { .. }))
                && entry.check_boot.is_none()
                && entry.service_boot.is_none(),
            INVALID
        );
        let mut raw: Value = serde_json::from_str(&entry.original)?;
        raw["observed_boot"] = boot.into();
        transition(tx, &entry, prior, State::Uncertain, &raw.to_string())
    } else {
        ensure!(prior == State::Pending, STALE);
        transition(tx, &entry, prior, State::Uncertain, &entry.original)
    }
}
