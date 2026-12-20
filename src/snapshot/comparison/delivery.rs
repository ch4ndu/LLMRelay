//! Delivery is independent of acceptance. Only a frozen, accepted result from
//! an isolated workspace can be applied, and only after a whole-set preview.
use super::{isolated_changes, manifest, patch, valid_saved_path, Content, Request, CURRENT};
use crate::{
    store::{json_hash, Store},
    workspace,
};
use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

mod files;
pub(crate) use files::{lesson_file_matches, lesson_root_id};

// None withholds delivery. Original-folder results need no Apply ID.
pub(crate) fn lesson_delivery(
    db: &Connection,
    target: &crate::ledger::LessonTarget,
) -> Result<Option<Option<String>>> {
    let Some((repository, original)) = super::lesson_row(db, target, true, |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?.is_some(),
        ))
    })?
    else {
        return Ok(None);
    };
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_receipts
          WHERE actor_key=?1 AND operation_kind='taskdeck_delivery_pending')",
        [&repository],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    if original {
        return Ok(Some(None));
    }
    let request = Request {
        project_id: Some(target.source.project_id.clone()),
        task_id: target.source.task_id.clone(),
        attempt_id: target.source.attempt_id.clone(),
        snapshot_id: target.snapshot_id.clone(),
        candidate_hash: target.candidate_hash.clone(),
        index: None,
    };
    let Some((operation, raw)) = latest_receipt(db, &repository, &request)? else {
        return Ok(None);
    };
    let last: Value = serde_json::from_str(&raw)?;
    if last["state"] != "applied"
        || last["action"] != "apply"
        || last["operation_id"] != operation
        || last["target"] != serde_json::to_value(&request)?
    {
        return Ok(None);
    }
    Ok(Some(Some(operation)))
}

#[derive(Debug, thiserror::Error)]
#[error("The project or saved result changed. Review the project again.")]
pub(crate) struct PreflightRefused;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    kind: String,
    operation_id: String,
    target: Request,
    action: String,
    preview: String,
}

struct Edit {
    path: String,
    original: Option<Vec<u8>>,
    applied: Option<Vec<u8>>,
}

struct Plan {
    repository: String,
    root: PathBuf,
    base: String,
    edits: Vec<Edit>,
}

fn accepted(
    connection: &Connection,
    target: &Request,
) -> Result<(String, String, String, PathBuf)> {
    let project = target.project_id.as_deref().context("Missing project")?;
    ensure!(target.index.is_none(), "Delivery requires the whole result");
    let root: String = connection.query_row(
        "SELECT p.repository_path FROM projects p JOIN tasks t ON p.id=t.project_id
         WHERE p.id=?1 AND t.id=?2 AND p.internal_purpose IS NULL AND t.archived_at IS NULL",
        params![project, target.task_id],
        |row| row.get(0),
    )?;
    Ok(connection.query_row(
        CURRENT,
        params![
            target.task_id,
            target.attempt_id,
            target.snapshot_id,
            target.candidate_hash,
            true,
            project
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, PathBuf::from(root))),
    )?)
}

fn exclusive(connection: &Connection, repository: &str) -> Result<()> {
    let blocked:bool=connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE repository_identity=?1
               AND state IN ('reserved','launching','running','unknown','stopping'))
         OR EXISTS(SELECT 1 FROM conversation_reservations WHERE repository_identity=?1 AND state!='released')
         OR EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')
         OR EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
            JOIN attempts a ON a.task_id=t.id WHERE p.repository_identity=?1 AND (
                EXISTS(SELECT 1 FROM check_runs c WHERE c.attempt_id=a.id AND c.status IN ('launch_reserved','running','recovery_required'))
                OR EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                  WHERE g.attempt_id=a.id AND (s.status NOT IN ('exited','launch_failed')
                    OR (s.process_identity_json IS NOT NULL AND
                      CASE WHEN json_valid(s.exit_json) THEN json_extract(s.exit_json,'$.process_group_quiescent') IS NOT 1 ELSE 1 END)
                    OR EXISTS(SELECT 1 FROM resume_invocations r WHERE r.session_id=s.id AND r.state NOT IN ('exited','proven_nondelivery'))))
                OR EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id AND r.state='attention_required')))",
        [repository], |r|r.get(0))?;
    ensure!(
        !blocked,
        "Finish active work or recovery in this project first."
    );
    Ok(())
}

impl Plan {
    fn load(store: &Store, artifacts: &Path, target: &Request) -> Result<Self> {
        let (raw, repository, base, root) = accepted(&*store.lock()?, target)?;
        let snapshot = manifest(
            &target.snapshot_id,
            &raw,
            &target.candidate_hash,
            &repository,
        )?;
        ensure!(
            snapshot.baseline_snapshot_id.is_none() && snapshot.original_base == base,
            "The saved result doesn't match the starting revision."
        );
        let mut edits = Vec::new();
        let mut paths = BTreeSet::new();
        let mut bytes = 0;
        isolated_changes(&snapshot, None, 8 * 1024 * 1024, |changes| {
            for change in changes {
                ensure!(edits.len()<256 && change.path.len()<=1024 &&
                    valid_saved_path(change.path) && patch::safe_path(change.path) &&
                    change.path.is_ascii() && paths.insert(change.path.to_ascii_lowercase()) &&
                    [change.before_mode,change.after_mode].iter().all(|mode| mode.unwrap_or(0o100644)==0o100644),
                    "There are unsupported paths, links, file modes or too many files. Save a separate copy.");
                let content = change.content(artifacts, &target.snapshot_id)?;
                ensure!(
                    content.preview_kind() == "text",
                    "Review every file before applying. Save a copy for binary or large files."
                );
                let Content::Text { before, after } = content else {
                    anyhow::bail!("Unsupported content")
                };
                bytes += before.len() + after.len();
                ensure!(
                    bytes <= 8 * 1024 * 1024,
                    "The result is too large for automatic delivery. Save a separate copy."
                );
                edits.push(Edit {
                    path: change.path.to_owned(),
                    original: change.before_mode.map(|_| before.into_bytes()),
                    applied: change.after_mode.map(|_| after.into_bytes()),
                });
            }
            Ok(())
        })?;
        ensure!(!edits.is_empty(), "There are no changes to apply.");
        Ok(Self {
            repository,
            root,
            base,
            edits,
        })
    }

    fn checkout(&self, artifacts: &Path, allow_changes: bool) -> Result<Value> {
        let repo = workspace::inspect_for_registration(&self.root)
            .context("Open the original project and try again.")?;
        ensure!(
            repo.identity == self.repository
                && repo.root == self.root
                && repo.head == self.base
                && !repo.root.starts_with(artifacts)
                && !artifacts.starts_with(&repo.root),
            "The original folder or starting commit changed. Compare the result before proceeding."
        );
        workspace::require_no_gitlinks(&repo.root, &[&repo.head])?;
        let status = crate::server::desktop::working_changes(&repo.root)?;
        for change in status.split(|b| *b == 0).filter(|c| !c.is_empty()) {
            ensure!(
                allow_changes
                    && change.len() > 3
                    && matches!(&change[..3], b" M " | b" D " | b"?? ")
                    && self
                        .edits
                        .iter()
                        .any(|edit| edit.path.as_bytes() == &change[3..]),
                "The original folder has other changes. Keep them safe before continuing."
            );
        }
        Ok(json!([
            self.root,
            repo.branch,
            workspace::checkout_identity(&repo)?
        ]))
    }

    fn bound(&self, connection: &Connection, target: &Request) -> Result<()> {
        let (_, repository, base, root) = accepted(connection, target)?;
        ensure!(
            repository == self.repository && base == self.base && root == self.root,
            "The selected project changed."
        );
        exclusive(connection, &repository)
    }
}

fn latest_receipt(
    db: &Connection,
    repo: &str,
    target: &Request,
) -> Result<Option<(String, String)>> {
    Ok(db.query_row(
        "SELECT operation_id,result_json FROM operation_receipts WHERE actor_key=?1 AND
         (operation_kind='taskdeck_delivery_pending' OR
           (operation_kind='taskdeck_delivery' AND json_extract(result_json,'$.target.snapshot_id')=?2))
         ORDER BY rowid DESC LIMIT 1",
        params![repo,target.snapshot_id],|row|Ok((row.get(0)?, row.get(1)?))).optional()?)
}

fn latest(db: &Connection, repo: &str, target: &Request) -> Result<Value> {
    Ok(latest_receipt(db, repo, target)?
        .map(|(_, raw)| serde_json::from_str(&raw))
        .transpose()?
        .unwrap_or(Value::Null))
}

fn preview_in(store: &Store, artifacts: &Path, target: &Request, plan: &Plan) -> Result<Value> {
    let last = {
        let db = store.lock()?;
        plan.bound(&db, target)?;
        latest(&db, &plan.repository, target)?
    };
    let retry = last["state"] == "interrupted";
    ensure!(
        !retry || last["target"] == serde_json::to_value(target)?,
        "Another task needs delivery recovery. Finish it first."
    );
    let undo = if retry {
        last["action"] == "undo"
    } else {
        last["state"] == "applied"
    };
    let checkout = plan.checkout(artifacts, undo || retry)?;
    let checkout_hash = json_hash(&checkout)?;
    ensure!(
        !undo || last["checkout_hash"] == checkout_hash,
        "Return to the checkout and branch where this result was applied before undoing."
    );

    if retry {
        let operation = last["operation_id"]
            .as_str()
            .context("Missing delivery ID")?;
        plan.verify_pending(artifacts, operation, undo).context(
            "Files changed since delivery stopped. Compare the project and its backup before resuming.",
        )?;
    } else {
        plan.verify(undo, artifacts).context(
            "Files changed or a folder is unsafe. Compare the project and saved result.",
        )?;
    }
    let action = if undo { "undo" } else { "apply" };
    let key = json_hash(&(
        target,
        checkout,
        action,
        if retry {
            &last["prior"]
        } else {
            &last["operation_id"]
        },
    ))?;
    ensure!(
        !retry || last["preview"] == key,
        "The original checkout changed after delivery stopped."
    );
    let files = plan
        .edits
        .iter()
        .map(|edit| {
            let status = if edit.original.is_none() {
                "added"
            } else if edit.applied.is_none() {
                "deleted"
            } else {
                "modified"
            };
            json!({"path":edit.path,"status":status})
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"target":target,"state":if retry{"interrupted"}else if undo{"applied"}else{"ready"},
        "action":action,"preview":key,"checkout_hash":checkout_hash,"files":files,"root":plan.root,
        "resume_operation_id":if retry {last["operation_id"].as_str()} else {None},
        "prior":if retry {&last["prior"]}else{&last["operation_id"]}}),
    )
}

pub(crate) fn preview(store: &Store, artifacts: &Path, target: Request) -> Value {
    let mut view = match Plan::load(store, artifacts, &target)
        .and_then(|plan| preview_in(store, artifacts, &target, &plan))
    {
        Ok(value) => value,
        Err(error) => json!({"target":target,"state":"blocked","reason":error.to_string()}),
    };
    if let Ok(Some((_, pending))) = pending_for(store, &target) {
        view["pending"] = pending;
    }
    view
}

fn pending_for(store: &Store, target: &Request) -> Result<Option<(String, Value)>> {
    let row: Option<(String, String)> = store
        .lock()?
        .query_row(
            "SELECT r.actor_key,r.result_json FROM operation_receipts r
         JOIN projects p ON p.repository_identity=r.actor_key
         WHERE p.id=?1 AND r.operation_kind='taskdeck_delivery_pending'",
            [&target.project_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((repo, raw)) = row {
        let pending: Value = serde_json::from_str(&raw)?;
        if pending["target"] == serde_json::to_value(target)? {
            return Ok(Some((repo, pending)));
        }
    }
    Ok(None)
}

// The caller reviewed the interruption and explicitly chose to leave any
// partial changes in place. Release the reservation without touching files.
fn keep_current(store: &Store, command: &Command, hash: &str) -> Result<Value> {
    let (repo, mut pending) =
        pending_for(store, &command.target)?.context("No matching delivery is pending")?;
    ensure!(
        pending["preview"] == command.preview && pending["operation_id"] != command.operation_id,
        "The selected delivery changed"
    );
    let result = json!({"target":command.target,"action":"keep","preview":command.preview,
        "operation_id":command.operation_id,"prior":pending["operation_id"],"state":"kept"});
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    exclusive(&tx, &repo)?;
    pending["state"] = "kept".into();
    let n = tx.execute(
        "UPDATE operation_receipts SET operation_kind='taskdeck_delivery',result_json=?1
         WHERE actor_key=?2 AND operation_id=?3 AND operation_kind='taskdeck_delivery_pending'
         AND json_extract(result_json,'$.preview')=?4",
        params![
            pending.to_string(),
            repo,
            pending["operation_id"].as_str(),
            command.preview
        ],
    )?;
    ensure!(n == 1, "The selected delivery changed");
    tx.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
        VALUES(?1,?2,'taskdeck_delivery',?3,?4,?5)",
        params![command.operation_id,repo,hash,result.to_string(),chrono::Utc::now().to_rfc3339()])?;
    tx.commit()?;
    Ok(json!({"result":result}))
}

// A concurrently launched child may briefly inherit a duplicate descriptor
// before exec. Release the lock at the end of this operation even in that case.
struct DeliveryLock(std::fs::File);
impl Drop for DeliveryLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

pub(crate) fn execute(store: &Store, artifacts: &Path, command: Command) -> Result<Value> {
    let target = &command.target;
    let op = &command.operation_id;
    ensure!(
        command.kind == "checkout_delivery"
            && uuid::Uuid::parse_str(op)?.to_string() == *op
            && matches!(command.action.as_str(), "apply" | "undo" | "keep"),
        "Invalid checkout operation"
    );
    let hash = json_hash(&command)?;
    // Serialize retries of the very same operation, including after an app restart.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(artifacts.join("delivery.lock"))?;
    lock.try_lock_exclusive()
        .context("Another delivery is still running.")?;
    let _delivery = DeliveryLock(lock);
    let receipt: Option<(String,String)>=store.lock()?.query_row(
        "SELECT request_hash,result_json FROM operation_receipts WHERE operation_id=?1 AND operation_kind='taskdeck_delivery'",
        [op],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if let Some((saved, result)) = receipt {
        ensure!(saved == hash, "That delivery belongs to another result.");
        return Ok(json!({"result":serde_json::from_str::<Value>(&result)?}));
    }
    if command.action == "keep" {
        return keep_current(store, &command, &hash);
    }
    let pending = pending_for(store, target)?.filter(|(_, item)| item["operation_id"] == *op);
    let prepared = Plan::load(store, artifacts, target).and_then(|plan| {
        let view = preview_in(store, artifacts, target, &plan)?;
        ensure!(
            view["preview"] == command.preview && view["action"] == command.action,
            "Review these files again."
        );
        Ok((plan, view))
    });
    let (plan, view) = match (prepared, pending) {
        (Ok(prepared), _) => prepared,
        (Err(error), None) => return Err(error.context(PreflightRefused)),
        (Err(_), Some((_, saved)))
            if saved["preview"] == command.preview && saved["action"] == command.action =>
        {
            return Ok(json!({"result":saved}))
        }
        (Err(error), Some(_)) => return Err(error),
    };
    let retry = view["state"] == "interrupted";
    let undo = command.action == "undo";
    let mut result = json!({"operation_id":op,"target":target,"action":command.action,
        "preview":command.preview,"checkout_hash":view["checkout_hash"],"prior":view["prior"],"state":"interrupted"});
    if retry {
        ensure!(
            view["resume_operation_id"] == *op,
            "Resume the original delivery."
        );
    } else {
        plan.stage(artifacts, op, undo).context(PreflightRefused)?;
    }
    {
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        plan.bound(&tx, target)?;
        let previous = latest(&tx, &plan.repository, target)?;
        if retry {
            ensure!(previous == result, "Delivery changed. Review it again.");
        } else {
            ensure!(
                previous["operation_id"] == view["prior"] && previous["state"] != "interrupted",
                "Review the latest delivery."
            );
            tx.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
             VALUES(?1,?2,'taskdeck_delivery_pending',?3,?4,?5)",
             params![op,plan.repository,hash,result.to_string(),chrono::Utc::now().to_rfc3339()])?;
        }
        tx.commit()?;
    }
    // No SQL write lock spans filesystem or Git work. The pending receipt
    // excludes claims and conversations until exact verification succeeds.
    let transfer = (|| -> Result<()> {
        let fresh = preview_in(store, artifacts, target, &plan)?;
        ensure!(fresh["preview"] == command.preview, "Checkout changed");
        plan.transfer(artifacts, op, undo)?;
        plan.checkout(artifacts, !undo)?;
        let verified = preview_in(store, artifacts, target, &plan)?;
        ensure!(
            verified["preview"] == command.preview,
            "The checkout changed during delivery"
        );
        Ok(())
    })();
    if transfer.is_ok() {
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        plan.bound(&tx, target)?;
        result["state"] = json!(if undo { "undone" } else { "applied" });
        let changed=tx.execute("UPDATE operation_receipts SET operation_kind='taskdeck_delivery',result_json=?1
            WHERE operation_id=?2 AND actor_key=?3 AND operation_kind='taskdeck_delivery_pending' AND request_hash=?4",
            params![result.to_string(),op,plan.repository,hash])?;
        ensure!(changed == 1, "Delivery receipt changed");
        tx.commit()?;
    }
    Ok(json!({"result":result}))
}
