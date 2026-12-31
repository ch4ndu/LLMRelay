use super::WorkspaceRecoveryTuple;
use crate::{
    config::InstancePaths,
    delivery::target::{
        integration,
        materialize::{
            self,
            activation::{self, Activation},
            Intent, State,
        },
        model::Remote,
    },
    store::{json_hash, Store},
    workspace::{branch, cleanup},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::{cell::Cell, path::Path, sync::MutexGuard};

#[cfg(test)]
mod tests;

const HOLD: &str =
    "Keep both workspaces. Review the replacement files before retrying preparation.";
const INTENT_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("On the Mac, choose Check and retry workspace setup to recheck GitHub and apply the reviewed changes. The replacement will stay paused.")]
pub(super) struct RemoteRequired;

pub(super) enum Mode<'a> {
    Create,
    Retry {
        operation: &'a str,
        tuple: &'a WorkspaceRecoveryTuple,
        guards: Option<(MutexGuard<'a, ()>, cleanup::RepositoryGuard)>,
    },
    Inspect,
}

fn current_retry(db: &Connection, tuple: &WorkspaceRecoveryTuple, operation: &str) -> Result<()> {
    let current = super::workspace_recovery_tuple_in(
        db,
        &tuple.task_id,
        &tuple.attempt_id,
        &tuple.workspace_id,
        tuple.task_version,
    )?;
    ensure!(
        current.as_ref() == Some(tuple)
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM operation_receipts r
                 WHERE r.operation_id=?1 AND r.actor_key='human_control'
                   AND r.operation_kind='workspace_recovery'
                   AND json_extract(r.result_json,'$.state')='workspace_recovery_reserved'
                   AND json_extract(r.result_json,'$.detail.operation')='retry_workspace_reservation'
                   AND json_extract(r.result_json,'$.entity_id')=?2)",
                params![operation, tuple.workspace_id],
                |r| r.get::<_, bool>(0),
            )?
            && super::latest_recovery(db, &tuple.workspace_id, operation)?,
        "Workspace preparation changed. Check recovery on the Mac."
    );
    Ok(())
}

impl<'a> Mode<'a> {
    fn observe(
        &mut self,
        store: &'a Store,
        reader: &Store,
        paths: &InstancePaths,
        activation: &Activation,
        attempt: &str,
    ) -> Result<Remote> {
        let Self::Retry {
            operation,
            tuple,
            guards,
        } = self
        else {
            return Err(RemoteRequired.into());
        };
        ensure!(tuple.attempt_id == attempt, HOLD);
        let check = |db: &Connection| {
            current_retry(db, tuple, operation)?;
            activation.recheck(db, attempt)
        };
        // The transport checks cancellation on each child wait. Only repeat
        // the full authority check when another connection commits.
        let version = Cell::new(None);
        let allowed = || -> Result<()> {
            store.cleanup.running()?;
            let db = reader.lock()?;
            let now = db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))?;
            if version.get() != Some(now) {
                check(&db)?;
                version.set(Some(now));
            }
            Ok(())
        };
        drop(guards.take());
        let request = activation.request(attempt);
        let observed = integration::replacement(reader, paths, &request, &|| allowed().is_ok());
        *guards = Some((
            store.try_root_preparation_guard()?,
            store
                .cleanup
                .prepare(&tuple.repository_identity)?
                .context(cleanup::WAIT)?,
        ));
        store.cleanup.running()?;
        check(&*reader.lock()?)?;
        observed
    }
}

pub(super) struct Verified {
    activation: Activation,
    owner: branch::Owner,
    digest: String,
    result: String,
}

pub(super) fn publication(replay: Option<&Verified>) -> TransactionBehavior {
    if replay.is_some() {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    }
}

fn paths(db: &Connection) -> Result<InstancePaths> {
    let file = Path::new(db.path().context(HOLD)?);
    let root = file.parent().and_then(Path::parent).context(HOLD)?;
    let paths = InstancePaths::for_workspace_review(root)?;
    ensure!(paths.database == file, HOLD);
    Ok(paths)
}

fn saved(db: &Connection, request: &materialize::Request<'_>) -> Result<Option<(Intent, String)>> {
    let row: Option<(String, String, bool)> = db
        .query_row(
            "SELECT CASE WHEN length(CAST(intent_json AS BLOB))<=?5 THEN intent_json ELSE '' END,
                intent_hash,
                link_id=?2 AND workspace_id=?3 AND tree_oid=?4 AND result_json IS NULL
         FROM target_materializations WHERE attempt_id=?1",
            params![
                request.attempt_id,
                request.link_id,
                request.workspace_id,
                request.tree,
                INTENT_LIMIT
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    row.map(|(raw, digest, current)| {
        ensure!(current && !raw.is_empty(), HOLD);
        let intent: Intent = serde_json::from_str(&raw).context(HOLD)?;
        intent.require_binding(request, &digest)?;
        Ok((intent, digest))
    })
    .transpose()
}

fn persist(
    store: &Store,
    activation: &Activation,
    attempt: &str,
    intent: &Intent,
    digest: &str,
) -> Result<()> {
    let request = activation.request(attempt);
    let raw = serde_json::to_string(intent)?;
    ensure!(raw.len() <= INTENT_LIMIT, HOLD);
    let mut connection = store.admission_connection()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    activation.recheck(&tx, attempt)?;
    ensure!(tx.execute(
        "INSERT INTO target_materializations(link_id,attempt_id,workspace_id,tree_oid,intent_json,intent_hash)
         VALUES(?1,?2,?3,?4,?5,?6)",
        params![request.link_id,attempt,request.workspace_id,request.tree,raw,digest],
    )? == 1, HOLD);
    tx.commit()?;
    Ok(())
}

// Startup only observes. Explicit retry can publish a proven untouched intent,
// never a partially moved set or a replacement for a missing staged file.
pub(super) fn prepare<'a>(
    store: &'a Store,
    attempt: &str,
    mode: &mut Mode<'a>,
) -> Result<Option<Verified>> {
    if !activation::linked(&*store.lock()?, attempt)? {
        return Ok(None);
    }
    let reader = store.independent_reader()?;
    let (paths, activation, existing, owner) = {
        let db = reader.lock()?;
        let paths = paths(&db)?;
        let activation = Activation::load(&db, &paths, attempt)?;
        let owner = branch::prepare_acceptance(&db, attempt)?.context(HOLD)?;
        let (repo, _) = crate::workspace::reservation::project(&db, &owner.task)?;
        super::Scheduler::validate_dependencies(&db, &owner.task, &repo, &owner.head, false)?;
        ensure!(
            crate::workflow::task_access::dispatch_allowed_in(
                &db,
                &store.compatibility_bundles,
                attempt
            )?,
            HOLD
        );
        let existing = saved(&db, &activation.request(attempt))?;
        (paths, activation, existing, owner)
    };
    let request = activation.request(attempt);
    let remote = request
        .point
        .target
        .remote
        .as_ref()
        .map(|_| mode.observe(store, &reader, &paths, &activation, attempt))
        .transpose()?;
    if remote.is_some() {
        branch::check_attachment(&*reader.lock()?, attempt, &owner)?;
    }
    let (intent, digest) = match existing {
        Some(pair) => pair,
        None => {
            ensure!(!matches!(mode, Mode::Inspect), HOLD);
            let intent = materialize::prepare(&paths, &request, remote.as_ref())?;
            let digest = json_hash(&intent)?;
            persist(store, &activation, attempt, &intent, &digest)?;
            (intent, digest)
        }
    };
    activation.recheck(&*reader.lock()?, attempt)?;
    let state = if matches!(mode, Mode::Inspect) {
        materialize::recover(&paths, &request, None, &intent, &digest)?
    } else {
        materialize::apply(&paths, &request, remote.as_ref(), &intent, &digest)?
    };
    let State::Applied {
        manifest_hash,
        changes,
        conflicts,
        remaining,
    } = state
    else {
        anyhow::bail!(HOLD);
    };
    let result = serde_json::json!({
        "manifest_hash":manifest_hash, "changes":changes, "conflicts":conflicts,
        "remaining":remaining, "checkpoint_hash":request.point.identity()?,
        "selected_input_hash":request.point.selected_input_hash,
        "target":request.point.target, "method":request.point.method,
        "tree":request.tree, "source_round":request.point.source.round_id,
        "source_snapshot":request.point.source.snapshot_id,
    })
    .to_string();
    Ok(Some(Verified {
        activation,
        owner,
        digest,
        result,
    }))
}

pub(super) fn publish(
    tx: &Transaction<'_>,
    attempt: &str,
    workspace: &str,
    verified: Option<Verified>,
) -> Result<()> {
    let Some(verified) = verified else {
        ensure!(!activation::linked(tx, attempt)?, HOLD);
        return Ok(());
    };
    verified.activation.recheck(tx, attempt)?;
    branch::check_attachment(tx, attempt, &verified.owner)?;
    let request = verified.activation.request(attempt);
    ensure!(
        request.workspace_id == workspace
            && tx.execute(
                "UPDATE target_materializations SET result_json=?1
             WHERE attempt_id=?2 AND workspace_id=?3 AND link_id=?4 AND tree_oid=?5
               AND intent_hash=?6 AND result_json IS NULL",
                params![
                    verified.result,
                    attempt,
                    workspace,
                    request.link_id,
                    request.tree,
                    verified.digest
                ],
            )? == 1,
        HOLD
    );
    Ok(())
}
