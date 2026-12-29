//! Native desktop dispatch already owns the service blocking permit. Keep the
//! independent WAL connection and any private checkout on that worker.
use super::{
    capacity, checkpoint, evidence, history,
    history::{Admission, Proof, Saved},
    integration, model, successor, verify, wire,
    wire::{Command, Decision, Query, Reason, Receipt, Scope},
    OperationState as State,
};
use crate::{operations::Application, provider_compatibility::BundleSet};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{json, Value};

mod decision;
mod recovery;
mod report;
#[cfg(test)]
mod tests;

pub(crate) use recovery::{recover, require_quiet};

const REFRESH: &str = "Refresh target changes and review the current task.";

pub(in crate::delivery) fn query(app: &Application, query: Query) -> Result<Value> {
    let reader = app.store.independent_reader()?;
    let db = reader.lock()?;
    if let Some(id) = query.lookup_id.as_deref().filter(|_| enabled(app)) {
        if let Some(entry) = history::lookup(&db, &query.target, id)? {
            recovery::check_status(app, &db, &entry)?;
        }
    }
    readback(&db, &query, live_bundles(app))
}

fn enabled(app: &Application) -> bool {
    app.dispatch_enabled() && !app.is_draining()
}

fn live_bundles(app: &Application) -> Option<&BundleSet> {
    enabled(app).then_some(app.store.compatibility_bundles.as_ref())
}

fn result_version(receipt: &Receipt) -> Result<i64> {
    let version = receipt.request.target.task_version;
    if receipt.state == State::Applied
        && matches!(
            receipt.request.decision,
            Decision::Grant { .. } | Decision::SetLimit { .. }
        )
    {
        version.checked_add(1).context(REFRESH)
    } else {
        Ok(version)
    }
}

fn view(
    db: &Connection,
    query: &Query,
    live: Option<&BundleSet>,
    receipt: Option<Receipt>,
) -> Result<Value> {
    if super::installed(db)? && crate::workflow::start::restore_held(db)? {
        return report::Snapshot::blocked(Reason::CheckStatus).view(query, receipt);
    }
    if query.lookup_id.is_some() && receipt.is_none() {
        return report::Snapshot::blocked(Reason::CheckStatus).view(query, None);
    }
    if let Some(saved) = &receipt {
        if result_version(saved)? != query.target.task_version {
            return report::Snapshot::blocked(Reason::RefreshComparison).view(query, receipt);
        }
    }
    // Dispatch can close while the desktop is reading a completed comparison.
    // Keep the saved files visible without offering a new decision or approval.
    if live.is_none() && history::active(db, &query.target)?.is_none() {
        if let Some((id, saved)) = report::visible_comparison(db, &query.target)? {
            let point = saved.point();
            ensure!(
                point.source.task_version <= query.target.task_version,
                REFRESH
            );
            let report = wire::Report {
                target: &query.target,
                stage: wire::Stage::Unavailable,
                reason: Some(Reason::CheckStatus),
                actions: &[],
                live_blocked: Some(Reason::CheckStatus),
                active_operation_id: None,
                proposal_id: Some(&id),
                hold_id: None,
                approval_id: None,
                observed: None,
                checkpoint: Some(point),
                commands: wire::Commands::restored(&saved),
                selected_input: None,
                comparison: Some(saved.comparison()),
                evidence: None,
                quote: None,
                changed_scope: point.source.cleared
                    || point.combined_tree.is_none()
                    || !saved.comparison().affected_inputs.is_empty(),
                replay_options: &[],
                replacement: None,
                inspection: None,
            };
            return Ok(serde_json::to_value(report.view(query, receipt)?)?);
        }
    }
    report::read(db, &query.target, live)?.view(query, receipt)
}

fn readback(db: &Connection, query: &Query, live: Option<&BundleSet>) -> Result<Value> {
    let tx = db.unchecked_transaction()?;
    let lookup = || -> Result<Option<Receipt>> {
        match &query.lookup_id {
            Some(id) => Ok(history::lookup(&tx, &query.target, id)?.map(|e| e.receipt)),
            None => Ok(None),
        }
    };
    let receipt = lookup()?;
    let view = match view(&tx, query, live, receipt) {
        Ok(view) => view,
        Err(error) if recovery::invalid_record(&error) => {
            report::Snapshot::blocked(Reason::CheckStatus).view(query, lookup()?)?
        }
        Err(error) => return Err(error),
    };
    tx.commit()?;
    Ok(view)
}

fn response(db: &Connection, receipt: Receipt, live: Option<&BundleSet>) -> Result<Value> {
    let request = &receipt.request;
    let mut query = wire::query(
        wire::QUERY,
        &json!({
            "kind":"target_review", "target":request.target, "lookup_id":request.operation_id,
        }),
    )?;
    query.target.task_version = result_version(&receipt)?;
    readback(db, &query, live)
}

enum Reservation {
    Existing(Receipt),
    New(Box<report::Work>),
}

fn reserve(
    db: &Connection,
    command: &Command,
    live: Option<&BundleSet>,
    boot: &str,
) -> Result<Reservation> {
    // Keep report decoding and hashing off the writer. A concurrent WAL
    // commit invalidates the upgrade before any reservation can take effect.
    let tx = if matches!(command.decision, Decision::Stop { .. }) {
        Transaction::new_unchecked(db, TransactionBehavior::Immediate)?
    } else {
        db.unchecked_transaction()?
    };
    if let Some(entry) = history::matching(&tx, command)? {
        return Ok(Reservation::Existing(entry.receipt));
    }
    let snapshot = report::read(&tx, &command.target, live)?;
    let work = snapshot.authorize(command)?;
    let result = match history::admit(&tx, command, boot)? {
        Admission::New => Reservation::New(Box::new(work)),
        Admission::Existing(entry) => Reservation::Existing(entry.receipt),
        Admission::StopRecorded(receipt) => Reservation::Existing(receipt),
    };
    tx.commit()?;
    Ok(result)
}

pub(in crate::delivery) fn command(app: &Application, command: Command) -> Result<Value> {
    let db = app.store.admission_connection()?;
    // The native worker already has a permit. Leave room for Stop and lookup
    // even when several tasks request long-running comparisons at once.
    let live = live_bundles(app).filter(|_| app.blocking_operations.available_permits() > 0);
    let receipt = match reserve(&db, &command, live, app.service_boot_id())? {
        Reservation::Existing(receipt) => receipt,
        Reservation::New(work) => match decision::apply(app, &db, &command, *work) {
            Ok(receipt) => receipt,
            Err(error) => settle_failure(&db, &command, error)?,
        },
    };
    response(&db, receipt, live_bundles(app))
}

fn settle_failure(db: &Connection, command: &Command, error: anyhow::Error) -> Result<Receipt> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let entry = history::matching(&tx, command)?.context(REFRESH)?;
    if entry.receipt.state != State::Pending {
        return Ok(entry.receipt);
    }
    let receipt = if entry.progress == Some(history::Progress::Launching) {
        history::interrupt(&tx, &entry)?
    } else if entry.progress != Some(history::Progress::Reserved) {
        history::mark_uncertain(&tx, &entry, None)?;
        history::matching(&tx, command)?.context(REFRESH)?.receipt
    } else if history::stopped(&tx, command)? {
        history::finish(
            &tx,
            command,
            State::Stopped,
            Some(Reason::CheckStatus),
            None,
        )?
    } else {
        let reason = decision::failure(command, &error);
        history::finish(&tx, command, State::Refused, Some(reason), None)?
    };
    tx.commit()?;
    Ok(receipt)
}
