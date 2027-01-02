use super::{branch, read_only_git_command, reservation, setup, WorktreeLock};
use crate::domain::{HumanCommand, OperationResult};
use crate::{config::InstancePaths, service::ownership, store::Store};
use crate::{delivery, operations::Application, store::json_hash};
use anyhow::{ensure, Context, Result};
use ownership::ReviewedEntry;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const HOLD: &str = "Cannot confirm workspace ownership. Keep the task copy and check recovery.";

#[cfg(test)]
mod linked_tests;

fn links_installed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='target_links')",
        [],
        |r| r.get(0),
    )?)
}

// A broken proof still protects the original and an unused replacement.
pub(crate) fn replacement_protected(db: &Connection, task: &str) -> Result<bool> {
    if !links_installed(db)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_links WHERE
           (source_task_id=?1 AND disposition!='retired')
           OR (successor_task_id=?1 AND disposition!='consumed'))",
        [task],
        |r| r.get(0),
    )?)
}

#[derive(Debug, Default)]
pub struct Inventory {
    pub known_files: usize,
    pub known_bytes: u64,
    pub extra_files: usize,
    pub extra_directories: usize,
    pub extra_bytes: u64,
    pub requires_review: bool,
    pub(crate) fingerprint: String,
    owner: String,
}

fn verified_owner(db: &Connection, paths: &InstancePaths, attempt: &str) -> Result<branch::Owner> {
    ensure!(
        db.path().map(Path::new) == Some(paths.database.as_path())
            && paths.database == paths.root.join("state/agentpane.sqlite3")
            && paths.artifacts == paths.root.join("artifacts")
            && paths.root.canonicalize()? == paths.root,
        HOLD
    );
    let (task, _) = reservation::pin_binding(db, attempt)?.context(HOLD)?;
    ensure!(reservation::ordinary(db, &task)?, HOLD);
    let root = paths.artifacts.join("worktrees").join(attempt);
    ensure!(
        root.parent() == Some(paths.artifacts.join("worktrees").as_path())
            && root.file_name().is_some_and(|name| name == attempt)
            && root.canonicalize()? == root
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces w WHERE w.attempt_id=?1 AND w.path=?2
                 AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
                 AND NOT EXISTS(SELECT 1 FROM projects p WHERE p.repository_path=w.path
                    OR instr(p.repository_path,w.path||'/')=1 OR instr(w.path,p.repository_path||'/')=1))",
                rusqlite::params![attempt, root.to_str()], |row| row.get::<_,bool>(0))?,
        HOLD
    );
    let owner = branch::cleanup_owner(db, attempt)?;
    let (project, _) = reservation::project(db, &task)?;
    ownership::verify_task_origin(paths, &project, &root, &owner.proof)?;
    Ok(owner)
}

/// Compare a fresh inventory with an earlier observation. Neither grants deletion.
pub fn review(
    store: &Store,
    paths: &InstancePaths,
    attempt: &str,
    previous: Option<&Inventory>,
) -> Result<Inventory> {
    let reader = store.independent_reader()?;
    let db = &*reader.lock()?;
    let owner = verified_owner(db, paths, attempt).context(HOLD)?;
    ensure!(previous.is_none_or(|old| old.owner == owner.proof), HOLD);
    let private = setup::exclusions(db, attempt)?;
    let files = reservation::bounded_output(
        read_only_git_command(&owner.repo.root)?.args([
            "ls-tree",
            "-rz",
            "--name-only",
            &owner.head,
            "--",
        ]),
        16 * 1024 * 1024,
    )?;
    let mut known = BTreeSet::new();
    for path in std::str::from_utf8(&files)?.split_terminator('\0') {
        ensure!(
            known.len() < 8192 && known.insert(path.to_owned()),
            "Check the committed workspace file list."
        );
    }
    let mut current = ownership::task_inventory(&owner.repo.root, &known, &private.paths)?;
    let after = verified_owner(db, paths, attempt).context(HOLD)?;
    ensure!(
        after.proof == owner.proof
            && after.head == owner.head
            && after.repo.branch == owner.repo.branch,
        HOLD
    );
    current.owner = owner.proof;
    current.fingerprint =
        crate::store::json_hash(&(owner.head, owner.repo.branch, current.fingerprint))?;
    current.requires_review = current.extra_files != 0
        || current.extra_directories != 0
        || previous.is_some_and(|old| old.fingerprint != current.fingerprint);
    Ok(current)
}

const BUSY: &str =
    "Close files and terminals, finish active work and check recovery before cleanup.";
const CHANGED: &str = "The reviewed task copy changed. Keep it and review cleanup again.";
const LIMIT: u64 = 32 * 1024 * 1024;

pub(crate) const WAIT: &str =
    "Waiting for cleanup in this repository. AgentPane will continue automatically.";
const RETIRING: &str =
    "Cleanup is still in progress. Check cleanup status, then try again after it finishes.";

#[derive(Default)]
pub(crate) struct Runtime {
    repositories: Mutex<Repositories>,
    jobs: Mutex<BTreeMap<String, &'static str>>,
    idle: Condvar,
    worker: Mutex<Option<JoinHandle<Result<()>>>>,
    last_merged: Mutex<Option<String>>,
    stopping: AtomicBool,
    #[cfg(test)]
    pause: Mutex<
        Option<(
            &'static str,
            std::sync::mpsc::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
}

#[derive(Default)]
struct Repositories {
    generation: u64,
    active: BTreeMap<String, Access>,
}

struct Access {
    physical: (u64, u64),
    removal: bool,
    owners: usize,
}

pub(crate) struct RepositoryGuard {
    runtime: Arc<Runtime>,
    identity: String,
}

impl Drop for RepositoryGuard {
    fn drop(&mut self) {
        let mut registry = self
            .runtime
            .repositories
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(access) = registry.active.get_mut(&self.identity) {
            access.owners -= 1;
            if access.owners == 0 {
                if access.removal {
                    registry.generation = registry.generation.wrapping_add(1);
                }
                registry.active.remove(&self.identity);
            }
        }
    }
}

fn physical(identity: &str) -> Result<(u64, u64)> {
    let path = Path::new(identity.strip_prefix("git:").context(HOLD)?);
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_dir() && path.canonicalize()? == path, HOLD);
    Ok((meta.dev(), meta.ino()))
}

impl Runtime {
    pub(crate) fn removing(&self, identity: &str) -> Result<bool> {
        {
            let registry = self
                .repositories
                .lock()
                .map_err(|_| anyhow::anyhow!(HOLD))?;
            if let Some(active) = registry.active.get(identity) {
                return Ok(active.removal);
            }
            if !registry.active.values().any(|access| access.removal) {
                return Ok(false);
            }
        }
        let directory = physical(identity).ok();
        let registry = self
            .repositories
            .lock()
            .map_err(|_| anyhow::anyhow!(HOLD))?;
        Ok(registry.active.iter().any(|(key, access)| {
            access.removal && (key == identity || Some(access.physical) == directory)
        }))
    }

    #[cfg(test)]
    pub(crate) fn pause_at(
        &self,
        phase: &'static str,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (started, ready) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *self.pause.lock().unwrap() = Some((phase, started, resume));
        (ready, release)
    }

    #[cfg(test)]
    fn checkpoint(&self, phase: &str) {
        let mut slot = self.pause.lock().unwrap();
        if slot.as_ref().is_some_and(|(target, _, _)| *target == phase) {
            let (_, started, resume) = slot.take().unwrap();
            drop(slot);
            started.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(20)).unwrap();
        }
    }

    pub(crate) fn generation(&self) -> Result<u64> {
        Ok(self
            .repositories
            .lock()
            .map_err(|_| anyhow::anyhow!(HOLD))?
            .generation)
    }

    pub(crate) fn prepare(self: &Arc<Self>, identity: &str) -> Result<Option<RepositoryGuard>> {
        self.acquire(identity, false)
    }

    fn acquire(self: &Arc<Self>, identity: &str, removal: bool) -> Result<Option<RepositoryGuard>> {
        self.running()?;
        let binding = physical(identity)?;
        let mut registry = self
            .repositories
            .lock()
            .map_err(|_| anyhow::anyhow!(HOLD))?;
        for (key, access) in &registry.active {
            if key == identity || access.physical == binding {
                ensure!(access.physical == binding, CHANGED);
                if removal || access.removal {
                    return Ok(None);
                }
            }
        }
        let access = registry.active.entry(identity.into()).or_insert(Access {
            physical: binding,
            removal,
            owners: 0,
        });
        access.owners += 1;
        if removal {
            registry.generation = registry.generation.wrapping_add(1);
        }
        drop(registry);
        let guard = RepositoryGuard {
            runtime: self.clone(),
            identity: identity.into(),
        };
        ensure!(physical(identity)? == binding, CHANGED);
        Ok(Some(guard))
    }

    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    pub(crate) fn running(&self) -> Result<()> {
        ensure!(
            !self.stopping.load(Ordering::SeqCst),
            "Cleanup interrupted. Check cleanup status."
        );
        Ok(())
    }

    fn enter(self: &Arc<Self>, task: &str, phase: &'static str) -> Result<Job> {
        let mut jobs = self.jobs.lock().map_err(|_| anyhow::anyhow!(HOLD))?;
        self.running()?;
        ensure!(!jobs.contains_key(task), RETIRING);
        jobs.insert(task.into(), phase);
        Ok(Job {
            runtime: self.clone(),
            task: task.into(),
        })
    }

    fn reap(&self) -> Result<bool> {
        let mut worker = self.worker.lock().map_err(|_| anyhow::anyhow!(HOLD))?;
        if worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(false);
        }
        if let Some(finished) = worker.take() {
            if let Err(error) = finished.join().map_err(|_| anyhow::anyhow!(HOLD))? {
                tracing::warn!(%error, "Check cleanup status before retrying.");
            }
        }
        Ok(true)
    }

    pub(crate) fn observation(&self) -> Result<Value> {
        let reaped = self.reap()?;
        let jobs = self.jobs.lock().map_err(|_| anyhow::anyhow!(HOLD))?;
        Ok(
            json!({"jobs":*jobs, "cancel_requested":self.stopping.load(Ordering::SeqCst),
                  "quiescent": reaped && jobs.is_empty()}),
        )
    }

    #[cfg(test)]
    pub(crate) fn join_scheduled(&self) -> Result<()> {
        let worker = self
            .worker
            .lock()
            .unwrap()
            .take()
            .context("Missing cleanup worker")?;
        worker.join().expect("cleanup worker panicked")
    }

    pub(crate) fn finish(&self) -> Result<()> {
        self.stop();
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        while !jobs.is_empty() {
            jobs = self.idle.wait(jobs).unwrap_or_else(|e| e.into_inner());
        }
        drop(jobs);
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = worker {
            if let Err(error) = handle.join().map_err(|_| anyhow::anyhow!(HOLD))? {
                tracing::warn!(%error, "Cleanup interrupted. Check cleanup status.");
            }
        }
        Ok(())
    }
}

struct Job {
    runtime: Arc<Runtime>,
    task: String,
}

impl Job {
    fn phase(&self, phase: &'static str) -> Result<()> {
        let mut jobs = self
            .runtime
            .jobs
            .lock()
            .map_err(|_| anyhow::anyhow!(HOLD))?;
        *jobs.get_mut(&self.task).context(HOLD)? = phase;
        self.runtime.running()
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.runtime
            .jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.task);
        self.runtime.idle.notify_all();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub task_id: String,
    pub expected_version: i64,
}

pub(crate) fn valid_command(body: &Value) -> bool {
    body.as_object().is_some_and(|o| o.len() == 6)
        && body["kind"] == "cleanup_workspace"
        && matches!(
            body["action"].as_str(),
            Some("discard" | "delete" | "retry")
        )
        && body["expected_version"].as_i64().is_some_and(|v| v > 0)
        && body["review_key"]
            .as_str()
            .is_some_and(|key| key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit()))
        && [("operation_id", 128), ("task_id", 256)]
            .iter()
            .all(|(key, limit)| {
                body[*key].as_str().is_some_and(|v| {
                    !v.trim().is_empty() && v.len() <= *limit && !v.chars().any(char::is_control)
                })
            })
}

pub(crate) fn summaries(db: &Connection) -> Result<Vec<Value>> {
    let mut statement = db.prepare(
        "SELECT t.id,t.project_id,t.version,count(*),c.state,c.reason,
        c.bytes,c.remaining_count,t.lifecycle IN ('done','cancelled')
          AND NOT EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity=p.repository_identity OR repository_identity IS NULL)
        FROM tasks t JOIN projects p ON p.id=t.project_id JOIN task_branch_owners o ON o.task_id=t.id
        LEFT JOIN workspace_cleanup c ON c.task_id=t.id
        GROUP BY t.id ORDER BY t.id",
    )?;
    let rows = statement.query_map([], |r| {
        let count: usize = r.get(3)?;
        let state: Option<String> = r.get(4)?;
        let remaining = r.get::<_,Option<usize>>(7)?.unwrap_or(count);
        Ok(json!({"task_id":r.get::<_,String>(0)?,"project_id":r.get::<_,String>(1)?,
            "version":r.get::<_,i64>(2)?,"workspace_count":count,"remaining_count":remaining,
            "state":state.as_deref().unwrap_or("workspace_retained"),
            "reason":r.get::<_,Option<String>>(5)?.as_deref().unwrap_or("Task copies are retained. Review after acceptance or End."),
            "bytes":r.get::<_,Option<i64>>(6)?,"can_review":remaining>0 && r.get::<_,bool>(8)?}))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyPlan {
    attempt: String,
    generation: String,
    physical: String,
    proof: String,
    root: PathBuf,
    admin: PathBuf,
    head: String,
    branch: String,
    inventory: String,
    count: usize,
    unexpected: Vec<String>,
    entries: Vec<ReviewedEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    task: String,
    instance: String,
    project: Value,
    version: i64,
    disposition: String,
    delivery: String,
    actors: String,
    dependents: Vec<Value>,
    copies: Vec<CopyPlan>,
    operations: Vec<(String, String, bool)>,
}

impl Plan {
    fn integrated(&self) -> bool {
        matches!(self.disposition.as_str(), "merged" | "local")
    }

    fn key(&self) -> Result<String> {
        let identities = self
            .copies
            .iter()
            .map(|c| {
                (
                    &c.attempt,
                    &c.generation,
                    &c.physical,
                    &c.proof,
                    &c.root,
                    &c.admin,
                    &c.head,
                    &c.branch,
                    &c.inventory,
                    c.count,
                )
            })
            .collect::<Vec<_>>();
        json_hash(&(
            &self.task,
            &self.instance,
            &self.project,
            self.version,
            &self.disposition,
            &self.delivery,
            &self.actors,
            &self.dependents,
            identities,
        ))
    }

    fn check_branch(&self, db: &Connection) -> Result<String> {
        let (repo, _) = reservation::project(db, &self.task)?;
        let current = self.copies.last().context(HOLD)?;
        let (head, storage) =
            branch::task_tip(&repo.root, &repo.common_directory, &current.branch)?;
        ensure!(
            super::checkout_identity(&repo)? == self.project
                && current.branch == branch::task_name(&self.task)
                && head.as_ref() == Some(&current.head),
            HOLD
        );
        for copy in &self.copies {
            ensure!(
                copy.branch == current.branch
                    && super::is_ancestor(&repo, &copy.head, &current.head)?,
                HOLD
            );
        }
        Ok(storage)
    }

    // The retirement key is stable across retries. Bind the journal's final
    // write separately to the exact request that completed the removal.
    fn completion_owner(&self) -> Result<Option<String>> {
        self.operations
            .last()
            .map(|(id, digest, _)| json_hash(&(id, digest)))
            .transpose()
    }

    fn compact(&mut self) {
        for copy in &mut self.copies {
            copy.unexpected.clear();
            copy.entries
                .retain(|e| e.entry.path == copy.root || e.entry.path == copy.admin);
        }
    }
}

#[derive(Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Progress {
    plan: String,
    next: usize,
    intent: bool,
    complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_by: Option<String>,
}

fn frozen(root: &Path, admin: &Path, check_use: bool) -> Result<Vec<ReviewedEntry>> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut entries = ownership::freeze_tree(root, deadline, check_use)?;
    entries.extend(ownership::freeze_tree(admin, deadline, check_use)?);
    Ok(entries)
}

pub(super) struct TransferBaseline {
    before: String,
    reviewed: String,
    after: String,
    entries: String,
}

impl TransferBaseline {
    pub(super) fn save(&self, db: &Connection, parent: &str) -> Result<()> {
        db.execute(
            "UPDATE cleanup_baselines SET fingerprint=?1,entries_json=?2
             WHERE attempt_id=?3 AND fingerprint=?4 AND entries_json=?5
               AND snapshot_id IN (SELECT snapshot_id FROM sealed_local_candidates WHERE attempt_id=?3)",
            params![self.after, self.entries, parent, self.before, self.reviewed],
        )?;
        Ok(())
    }
}

fn fingerprints(entries: &[ReviewedEntry]) -> Result<String> {
    let mut hashes = BTreeMap::new();
    for item in entries {
        hashes.insert(json_hash(&item.entry.path)?, json_hash(item)?);
    }
    Ok(serde_json::to_string(&hashes)?)
}

pub(super) fn registration_file(path: &Path) -> Option<ReviewedEntry> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut files = ownership::freeze_tree(path, deadline, false).ok()?;
    files
        .pop()
        .filter(|v| !v.entry.directory && v.entry.path == path)
}

pub(super) fn transfer_logs(admin: &Path) -> Result<Vec<ReviewedEntry>> {
    let dir = admin.join("logs");
    if absent(&dir)? {
        return Ok(Vec::new());
    }
    let entries = ownership::freeze_tree(&dir, Instant::now() + Duration::from_secs(1), false)?;
    ensure!(
        entries.iter().all(|v| {
            if v.entry.directory {
                v.entry.path == dir
            } else {
                v.entry.path == dir.join("HEAD")
            }
        }),
        CHANGED
    );
    Ok(entries)
}

pub(super) struct TransferLog {
    before: Vec<ReviewedEntry>,
    after: Vec<ReviewedEntry>,
}

pub(super) fn verify_transfer_log(
    owner: &branch::Owner,
    before: Vec<ReviewedEntry>,
    writer: &[u8],
    message: &str,
) -> Result<TransferLog> {
    let after = transfer_logs(&owner.admin)?;
    if before != after {
        let log = after.iter().find(|v| !v.entry.directory).context(CHANGED)?;
        let bytes = delivery::regular(&log.entry.path, 1024 * 1024)?;
        ensure!(
            log.entry.digest == Some(reservation::digest(&bytes)),
            CHANGED
        );
        let offset = if let Some(old) = before.iter().find(|v| !v.entry.directory) {
            let prefix = bytes.get(..old.entry.bytes as usize).context(CHANGED)?;
            ensure!(
                old.entry.same_file(&log.entry)
                    && old.mode == log.mode
                    && old.entry.digest == Some(reservation::digest(prefix))
                    && (prefix.is_empty() || prefix.ends_with(b"\n")),
                CHANGED
            );
            prefix.len()
        } else {
            0
        };
        ensure!(
            before
                .iter()
                .filter(|v| v.entry.directory)
                .all(|v| after.contains(v)),
            CHANGED
        );
        let ident = std::str::from_utf8(writer)?
            .strip_suffix('\n')
            .context(CHANGED)?;
        let (who_time, zone) = ident.rsplit_once(' ').context(CHANGED)?;
        let (who, start) = who_time.rsplit_once(' ').context(CHANGED)?;
        let line = std::str::from_utf8(&bytes[offset..])?;
        let prefix = format!("{} {} {who} ", owner.head, owner.head);
        let suffix = format!(" {zone}\t{message}\n");
        let stamp = line
            .strip_prefix(prefix.as_str())
            .and_then(|rest| rest.strip_suffix(suffix.as_str()))
            .context(CHANGED)?;
        let time = stamp.parse::<i64>()?;
        ensure!(
            stamp == time.to_string()
                && time >= start.parse::<i64>()?
                && time <= chrono::Utc::now().timestamp(),
            CHANGED
        );
    }
    Ok(TransferLog { before, after })
}

pub(super) fn transferred(
    owner: &branch::Owner,
    previous: ReviewedEntry,
    head_entry: ReviewedEntry,
    marker_entry: ReviewedEntry,
    record: &str,
    log: TransferLog,
) -> Result<TransferBaseline> {
    let head = owner.admin.join("HEAD");
    let marker = owner.admin.join("agentpane-transfer");
    let mut entries = frozen(&owner.repo.root, &owner.admin, false)?;
    let after = json_hash(&entries)?;
    let hashes = fingerprints(&entries)?;
    // Reverse only the verified transfer writes before comparing with the sealed inventory.
    let logs = owner.admin.join("logs");
    ensure!(
        entries
            .iter()
            .filter(|e| e.entry.path.starts_with(&logs))
            .eq(log.after.iter()),
        CHANGED
    );
    if let Some(first) = log.after.first() {
        let start = entries.iter().position(|e| e == first).context(CHANGED)?;
        entries.splice(start..start + log.after.len(), log.before);
    }
    let index = entries
        .iter()
        .position(|v| v.entry.path == marker)
        .context(CHANGED)?;
    ensure!(
        entries.remove(index) == marker_entry
            && marker_entry.entry.digest == Some(reservation::digest(record.as_bytes())),
        CHANGED
    );
    let detached = entries
        .iter_mut()
        .find(|v| v.entry.path == head)
        .context(CHANGED)?;
    ensure!(
        *detached == head_entry
            && previous.entry.path == head
            && !previous.entry.directory
            && detached.entry.digest
                == Some(reservation::digest(format!("{}\n", owner.head).as_bytes())),
        CHANGED
    );
    *detached = previous;
    Ok(TransferBaseline {
        before: json_hash(&entries)?,
        reviewed: fingerprints(&entries)?,
        after,
        entries: hashes,
    })
}

// Only a positive match to the final reviewed physical files permits automatic removal.
pub(crate) fn remember_candidate(
    db: &Connection,
    attempt: &str,
    snapshot: &str,
    admin: &Path,
) -> Result<()> {
    let root: String = db.query_row(
        "SELECT path FROM workspaces WHERE attempt_id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    db.execute(
        "DELETE FROM cleanup_baselines WHERE attempt_id=?1",
        [attempt],
    )?;
    if let Ok(entries) = frozen(Path::new(&root), admin, false) {
        db.execute(
            "INSERT INTO cleanup_baselines VALUES(?1,?2,?3,?4)",
            params![
                attempt,
                snapshot,
                json_hash(&entries)?,
                fingerprints(&entries)?
            ],
        )?;
    }
    Ok(())
}

fn inspect_copy(
    db: &Connection,
    paths: &InstancePaths,
    attempt: &str,
    dependents: &[Value],
    runtime: &Runtime,
) -> Result<CopyPlan> {
    runtime.running()?;
    let owner = verified_owner(db, paths, attempt)?;
    runtime.running()?;
    let root = &owner.repo.root;
    let private = setup::exclusions(db, attempt)?;
    for dependent in dependents {
        private.check_value(dependent)?;
    }
    let tree = reservation::bounded_output(
        read_only_git_command(root)?.args(["ls-tree", "-rz", &owner.head, "--"]),
        16 * 1024 * 1024,
    )?;
    let mut tracked = BTreeMap::new();
    runtime.running()?;
    for line in std::str::from_utf8(&tree)?.split_terminator('\0') {
        let (fields, name) = line.split_once('\t').context(CHANGED)?;
        ensure!(
            tracked.len() < 8192
                && (fields.starts_with("100644 blob ") || fields.starts_with("100755 blob "))
                && !name.chars().any(char::is_control)
                && tracked.insert(name, fields.starts_with("100755")).is_none(),
            CHANGED
        );
    }
    let names: Vec<_> = tracked.keys().copied().collect();
    runtime.running()?;
    let blobs = super::committed_files_within(root, &owner.head, &names, LIMIT as usize)?
        .context(CHANGED)?;
    runtime.running()?;
    ensure!(blobs.len() == names.len(), CHANGED);
    let mut expected = BTreeMap::new();
    let mut directories: BTreeSet<&Path> = BTreeSet::new();
    for (name, bytes) in names.into_iter().zip(blobs) {
        expected.insert(name, hex::encode(Sha256::digest(bytes.context(CHANGED)?)));
    }
    for name in tracked
        .keys()
        .copied()
        .chain(private.paths.iter().map(String::as_str))
    {
        directories.extend(Path::new(name).ancestors().skip(1));
    }
    let mut unexpected = Vec::new();
    if !super::index_matches_base(root, &owner.head)? {
        unexpected.push("Staged changes in the Git index".to_owned());
    }
    let rounds = db.prepare("SELECT freeze_id FROM local_review_rounds WHERE attempt_id=?1 AND snapshot_id IS NOT NULL")?
        .query_map([attempt], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<BTreeSet<_>>>()?;
    runtime.running()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut entries = ownership::freeze_tree(root, deadline, true)?;
    runtime.running()?;
    entries.extend(ownership::freeze_tree(&owner.admin, deadline, true)?);
    ensure!(
        super::worktree_lock(root, &owner.admin)? != WorktreeLock::Personal,
        "This task copy has a personal Git lock. Unlock it in Git, then review cleanup again."
    );
    runtime.running()?;
    let baseline = db
        .query_row(
            "SELECT b.entries_json FROM cleanup_baselines b
        JOIN snapshots s ON s.id=b.snapshot_id WHERE b.attempt_id=?1 AND s.attempt_id=?1
        AND s.candidate_head=?2 AND s.complete=1",
            params![attempt, owner.head],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    let mut fingerprints: BTreeMap<String, String> = baseline
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    for item in &entries {
        let entry = &item.entry;
        let changed = baseline.is_some()
            && fingerprints.remove(&json_hash(&entry.path)?).as_ref() != Some(&json_hash(item)?);
        if let Ok(relative) = entry.path.strip_prefix(root) {
            let name = relative.to_str().context(CHANGED)?;
            if name.is_empty() || name == ".git" {
                continue;
            }
            if !private.paths.contains(name) {
                private.check(name.as_bytes())?;
            }
            ensure!(
                !name.chars().any(char::is_control)
                    && !name
                        .split('/')
                        .any(|s| s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case("git~1")),
                HOLD
            );
            if entry.directory {
                if changed || !directories.contains(relative) {
                    unexpected.push(format!("{name}/"));
                }
            } else if let Some(digest) = expected.remove(name) {
                if changed
                    || entry.digest.as_ref() != Some(&digest)
                    || tracked[name] != (item.mode & 0o111 != 0)
                {
                    unexpected.push(name.to_owned());
                }
            } else if changed || !private.paths.contains(name) {
                unexpected.push(name.to_owned());
            }
        } else {
            let name = entry
                .path
                .strip_prefix(&owner.admin)?
                .to_str()
                .context(HOLD)?;
            if name == "glab-cli" && entry.directory {
                ensure!(
                    item.mode & 0o7000 == 0 && fs::read_dir(&entry.path)?.next().is_none(),
                    "Unexpected Git registration content. Keep this task copy."
                );
                // Even a matching baseline must not authorize automatic removal.
                unexpected.push("Git registration: glab-cli/".to_owned());
                continue;
            }
            let (dir, leaf) = name.split_once('/').unwrap_or((name, ""));
            let round = dir
                .strip_prefix("agentpane-review-")
                .is_some_and(|id| rounds.contains(id));
            ensure!(
                if entry.directory {
                    matches!(name, "" | "logs" | "refs") || (round && leaf.is_empty())
                } else {
                    matches!(
                        name,
                        "HEAD"
                            | "index"
                            | "ORIG_HEAD"
                            | "commondir"
                            | "gitdir"
                            | "locked"
                            | "logs/HEAD"
                            | "agentpane-owner"
                            | "agentpane-attached"
                            | "agentpane-transfer"
                            | "agentpane-review"
                            | "delivery.lock"
                    ) || (round
                        && matches!(
                            leaf,
                            "record" | "index-before" | "index-after" | "index-displaced"
                        ))
                },
                "Unexpected Git registration content. Keep this task copy."
            );
            if !name.is_empty()
                && (changed || name == "ORIG_HEAD" || (name == "delivery.lock" && entry.bytes != 0))
            {
                unexpected.push(format!("Git registration: {name}"));
            }
        }
    }
    unexpected.extend(
        expected
            .keys()
            .map(|name| format!("Missing tracked file: {name}")),
    );
    if baseline.is_none()
        || !fingerprints.is_empty()
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cleanup_baselines WHERE attempt_id=?1 AND fingerprint=?2)",
            params![attempt, json_hash(&entries)?],
            |r| r.get::<_, bool>(0),
        )?
    {
        unexpected.push(
            "File identities, contents or Git bookkeeping differ from the last verified review."
                .into(),
        );
    }
    private.check_value(&json!(&unexpected))?;
    ensure!(
        unexpected.len() <= 4096,
        "Too many changes for safe review. Keep this copy."
    );
    let after = verified_owner(db, paths, attempt)?;
    ensure!(
        after.proof == owner.proof && after.head == owner.head && after.admin == owner.admin,
        HOLD
    );
    Ok(CopyPlan {
        attempt: attempt.into(),
        generation: db.query_row(
            "SELECT generation FROM task_branch_owners WHERE attempt_id=?1",
            [attempt],
            |r| r.get(0),
        )?,
        physical: delivery::generation(db, attempt, false)?,
        proof: owner.proof,
        root: owner.repo.root,
        admin: owner.admin,
        head: owner.head,
        branch: owner.name,
        inventory: json_hash(&(&entries, &unexpected))?,
        count: entries.len(),
        unexpected,
        entries,
    })
}

fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn directory(paths: &InstancePaths, create: bool) -> Result<PathBuf> {
    let dir = ownership::retirement_directory(paths)?;
    if absent(&dir)? {
        if !create {
            return Ok(dir);
        }
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        fs::File::open(dir.parent().context(HOLD)?)?.sync_all()?;
    }
    let m = fs::symlink_metadata(&dir)?;
    ensure!(
        dir.canonicalize()? == dir
            && m.is_dir()
            && m.mode() & 0o077 == 0
            && m.uid() == unsafe { libc::geteuid() },
        HOLD
    );
    Ok(dir)
}

fn instance(paths: &InstancePaths) -> Result<String> {
    let m = fs::symlink_metadata(&paths.root)?;
    let state = fs::symlink_metadata(&paths.state)?;
    ensure!(
        paths.state.canonicalize()? == paths.state && paths.root.canonicalize()? == paths.root,
        HOLD
    );
    json_hash(&(paths.root_key(), m.dev(), m.ino(), state.dev(), state.ino()))
}

fn save(path: &Path, data: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(data)?;
    ensure!(
        bytes.len() <= LIMIT as usize,
        "Too many entries for safe cleanup."
    );
    crate::config::atomic_write_mode(path, &bytes, Some(0o600))
}

fn intent_path(paths: &InstancePaths, task: &str) -> Result<PathBuf> {
    Ok(directory(paths, false)?.join(format!("{}.plan", json_hash(&task)?)))
}

fn saved(paths: &InstancePaths, task: &str) -> Result<Option<Plan>> {
    let file = intent_path(paths, task)?;
    if absent(&file)? {
        return Ok(None);
    }
    let plan: Plan = serde_json::from_slice(&delivery::regular(&file, LIMIT)?)?;
    ensure!(
        plan.task == task && plan.instance == instance(paths)? && !plan.copies.is_empty(),
        HOLD
    );
    Ok(Some(plan))
}

impl CopyPlan {
    fn record(&self, paths: &InstancePaths) -> Result<PathBuf> {
        Ok(directory(paths, false)?.join(json_hash(&self.generation)?))
    }

    fn progress(&self, paths: &InstancePaths, key: &str) -> Result<Progress> {
        let path = self.record(paths)?;
        if absent(&path)? {
            return Ok(Progress {
                plan: key.into(),
                ..Default::default()
            });
        }
        let progress: Progress = serde_json::from_slice(&delivery::regular(&path, 4096)?)?;
        ensure!(
            progress.plan == key
                && progress.next <= self.count
                && (progress.complete || progress.completed_by.is_none())
                && (!progress.complete || (!progress.intent && progress.next == self.count)),
            HOLD
        );
        Ok(progress)
    }

    fn verify_recorded_owner(
        &self,
        db: &Connection,
        paths: &InstancePaths,
        task: &str,
        repository: &str,
    ) -> Result<()> {
        ownership::retained_generation(paths, &self.root, &self.proof)?;
        ensure!(
            self.root == paths.artifacts.join("worktrees").join(&self.attempt)
                && self
                    .root
                    .file_name()
                    .is_some_and(|n| n == self.attempt.as_str())
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_branch_owners o JOIN workspaces w
                ON o.workspace_id=w.id AND w.attempt_id=o.attempt_id
                JOIN delivery_workspaces d ON d.workspace_id=w.id
                WHERE o.task_id=?1 AND o.attempt_id=?2 AND o.generation=?3 AND d.generation=?4
                AND o.head=?5 AND o.branch=?6 AND w.path=?7 AND w.repository_identity=?8
                AND o.state IN ('owned','retained'))",
                    params![
                        task,
                        self.attempt,
                        self.generation,
                        self.physical,
                        self.head,
                        self.branch,
                        self.root.to_str(),
                        repository
                    ],
                    |r| r.get::<_, bool>(0)
                )?,
            HOLD
        );
        Ok(())
    }

    fn verify_binding(&self, db: &Connection, paths: &InstancePaths, task: &str) -> Result<()> {
        let (repo, _) = reservation::project(db, task)?;
        self.verify_recorded_owner(db, paths, task, &repo.identity)?;
        ensure!(
            self.admin.parent() == Some(repo.common_directory.join("worktrees").as_path())
                && self.entries.iter().all(|e| {
                    e.entry.path.starts_with(&self.root) || e.entry.path.starts_with(&self.admin)
                }),
            HOLD
        );
        for root in [&self.root, &self.admin] {
            self.entries
                .iter()
                .find(|item| item.entry.path == *root && item.entry.directory)
                .context(HOLD)?
                .check_parent()?;
        }
        Ok(())
    }

    // An interrupted removal may already have deleted the reviewed lock.
    fn check_lock(&self, progress: &Progress) -> Result<()> {
        let path = self.admin.join("locked");
        let remaining = if progress.complete {
            &[][..]
        } else {
            self.entries.get(progress.next..).context(HOLD)?
        };
        let reviewed = remaining.iter().find(|item| item.entry.path == path);
        let unchanged = match reviewed {
            Some(item) => registration_file(&path).as_ref() == Some(item),
            None => absent(&path)?,
        };
        ensure!(unchanged, CHANGED);
        Ok(())
    }

    fn remaining(&self, mut progress: Progress, runtime: &Runtime) -> Result<Progress> {
        runtime.running()?;
        ensure!(
            self.entries.len() == self.count
                && json_hash(&(&self.entries, &self.unexpected))? == self.inventory,
            HOLD
        );
        if progress.intent {
            let next = self.entries.get(progress.next).context(HOLD)?;
            next.check_parent()?;
            if absent(&next.entry.path)? {
                progress.next += 1;
            }
            progress.intent = false;
        }
        let mut current = Vec::new();
        for root in [&self.root, &self.admin] {
            if !absent(root)? {
                let deadline = Instant::now() + Duration::from_secs(30);
                let observed = ownership::Entry::inspect(root, false, deadline)?;
                ensure!(
                    self.entries[progress.next..]
                        .iter()
                        .any(|e| e.entry.same_file(&observed)),
                    HOLD
                );
                current.extend(ownership::freeze_tree(root, deadline, true)?);
                runtime.running()?;
            }
        }
        ensure!(current == self.entries[progress.next..], CHANGED);
        Ok(progress)
    }

    fn remove(
        &self,
        paths: &InstancePaths,
        key: &str,
        reviewed: &Progress,
        completed_by: Option<String>,
        runtime: &Runtime,
    ) -> Result<()> {
        let mut progress = self.remaining(self.progress(paths, key)?, runtime)?;
        ensure!(&progress == reviewed, CHANGED);
        if progress.complete {
            return Ok(());
        }
        let file = self.record(paths)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        while let Some(item) = self.entries.get(progress.next) {
            runtime.running()?;
            progress.intent = true;
            save(&file, &progress)?;
            if item.entry.path.starts_with(&self.admin) {
                ensure!(absent(&self.root)?, HOLD);
            }
            runtime.running()?;
            item.unlink(deadline)?;
            #[cfg(test)]
            if item.entry.path == self.root && branch::INTERRUPT_AFTER.get() == "workspace-root" {
                branch::INTERRUPT_AFTER.set("");
                anyhow::bail!("Interrupted after removing the reviewed task root.");
            }
            progress.next += 1;
            progress.intent = false;
            save(&file, &progress)?;
            runtime.running()?;
        }
        ensure!(absent(&self.root)? && absent(&self.admin)?, HOLD);
        progress.complete = true;
        progress.completed_by = completed_by;
        save(&file, &progress)
    }
}

// Read the publication journal on the independent reader. Publication writes
// replace files atomically. Check the directory generation, the exact task
// receipts and each corresponding file again under the publication guard.
#[derive(PartialEq)]
struct Publication {
    directory: Option<(u64, u64, i64, i64)>,
    receipts: String,
    binding: (String, bool),
    local: Option<String>,
}

impl Publication {
    fn directory(paths: &InstancePaths) -> Result<Option<(u64, u64, i64, i64)>> {
        let path = paths.root.join("pull-requests");
        if absent(&path)? {
            return Ok(None);
        }
        let m = fs::symlink_metadata(&path)?;
        ensure!(m.is_dir() && path.canonicalize()? == path, HOLD);
        Ok(Some((m.dev(), m.ino(), m.ctime(), m.ctime_nsec())))
    }

    fn receipts(db: &Connection, paths: &InstancePaths, task: &str) -> Result<String> {
        let mut query = db.prepare(
            "SELECT operation_id,request_hash,result_json
            FROM operation_receipts WHERE actor_key=?1 AND operation_kind='pull_request_v5'
            ORDER BY operation_id",
        )?;
        let mut rows = query.query([task])?;
        let mut digest = Sha256::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let request: String = row.get(1)?;
            let result: String = row.get(2)?;
            ensure!(
                Path::new(&id).file_name().and_then(|s| s.to_str()) == Some(id.as_str()),
                HOLD
            );
            let file = paths.root.join("pull-requests").join(&id);
            digest.update(json_hash(&(&id, request, result, stamp(&file)?))?);
        }
        Ok(format!("{:x}", digest.finalize()))
    }

    fn read(db: &Connection, paths: &InstancePaths, task: &str) -> Result<Self> {
        let directory = Self::directory(paths)?;
        let receipts = Self::receipts(db, paths, task)?;
        let binding = delivery::reconcile::cleanup_binding(db, paths, task)?;
        let local = delivery::dependencies::local_binding(db, task)?;
        ensure!(
            directory == Self::directory(paths)? && receipts == Self::receipts(db, paths, task)?,
            CHANGED
        );
        Ok(Self {
            directory,
            receipts,
            binding,
            local,
        })
    }

    fn confirm(&self, db: &Connection, paths: &InstancePaths, task: &str) -> Result<()> {
        Application::require_mobile_settled(db, Some(task))?;
        ensure!(
            self.directory == Self::directory(paths)?
                && self.receipts == Self::receipts(db, paths, task)?
                && self.local == delivery::dependencies::local_binding(db, task)?,
            CHANGED
        );
        if self.binding.1 && self.local.is_none() {
            let snapshot: String = db.query_row(
                "SELECT a.accepted_snapshot_id FROM attempts a
                JOIN task_branch_owners o ON o.attempt_id=a.id AND o.state='owned'
                WHERE a.task_id=?1",
                [task],
                |r| r.get(0),
            )?;
            ensure!(
                delivery::dependencies::remote_recorded(db, &snapshot)?,
                CHANGED
            );
        }
        Ok(())
    }
}

fn dependent_rows(db: &Connection, task: &str) -> Result<Vec<Value>> {
    let dependents = db
        .prepare(
            "SELECT t.id,t.title FROM task_dependencies d JOIN tasks t ON t.id=d.task_id
        WHERE d.depends_on_task_id=?1 ORDER BY t.id",
        )?
        .query_map([task], |r| {
            Ok(json!({"task_id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(dependents)
}

fn scope(
    db: &Connection,
    paths: &InstancePaths,
    task: &str,
    version: i64,
    repo: &super::RepositoryInfo,
    publication: &Publication,
) -> Result<Plan> {
    ensure!(
        !replacement_protected(db, task)?
            && reservation::ordinary(db, task)?
            && !crate::workflow::start::restore_held(db)?,
        HOLD
    );
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    let ended: bool = db.query_row(&format!("SELECT t.lifecycle='cancelled' FROM tasks t
        JOIN projects p ON p.id=t.project_id
        WHERE t.id=?1 AND t.version=?2 AND t.archived_at IS NULL AND (
          (t.lifecycle='cancelled' AND EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id
            AND phase='ended' AND version=t.version))
          OR (t.lifecycle='done' AND EXISTS(SELECT 1 FROM attempts a JOIN snapshots s ON s.id=a.accepted_snapshot_id
            JOIN task_branch_owners o ON o.attempt_id=a.id AND o.workspace_id=s.workspace_id
            WHERE a.task_id=t.id AND a.status='done' AND {accepted}
            AND o.state='owned' AND o.head=s.candidate_head AND s.complete=1 AND s.manifest_hash=a.candidate_hash)))
        AND NOT EXISTS(SELECT 1 FROM chat_project_leases WHERE repository_identity=p.repository_identity)
        AND NOT EXISTS(SELECT 1 FROM occupied_claims claims WHERE repository_identity=p.repository_identity
          AND NOT (task_id=t.id AND state='running' AND t.lifecycle='done' AND EXISTS(
            SELECT 1 FROM task_branch_owners o WHERE o.attempt_id=claims.attempt_id AND o.state='owned')))
        AND NOT EXISTS(SELECT 1 FROM parked_claims sibling
          JOIN workspaces other ON other.attempt_id=sibling.attempt_id
          JOIN attempts a ON a.task_id=t.id JOIN workspaces target ON target.attempt_id=a.id
          WHERE sibling.task_id<>t.id AND (other.path=target.path
            OR instr(other.path,target.path||'/')=1 OR instr(target.path,other.path||'/')=1))
        AND NOT EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=t.id AND state IN ('opening','open','unknown'))
        AND NOT EXISTS(SELECT 1 FROM cmux_session_surfaces s JOIN cmux_task_workspaces m ON m.id=s.task_workspace_id
          WHERE m.task_id=t.id AND s.surface_state IN ('opening','open','unknown'))
        AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=t.id AND state IN ('queued','active'))
        AND NOT EXISTS(SELECT 1 FROM recovery_records r JOIN attempts a ON a.id=r.attempt_id
          WHERE a.task_id=t.id AND r.state='attention_required')
        AND NOT EXISTS(SELECT 1 FROM rework_intents i JOIN attempts a ON a.id=i.parent_attempt_id
          WHERE a.task_id=t.id AND i.state IN ('reserved','materializing','recovery_required'))
        AND NOT EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity=p.repository_identity OR repository_identity IS NULL)
        AND NOT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=t.id AND remaining_count=0)"),
        params![task,version], |r| r.get(0)).context(BUSY)?;
    publication.confirm(db, paths, task)?;
    let (delivery, integrated) = publication.binding.clone();
    ensure!(!(ended && integrated), HOLD);
    let disposition = if ended {
        "ended"
    } else if publication.local.is_some() {
        ensure!(integrated, HOLD);
        "local"
    } else if integrated {
        "merged"
    } else {
        "discarded"
    };
    let claim: (String,String,String) = db.query_row("SELECT c.id,c.attempt_id,c.state FROM claims c
        JOIN task_branch_owners o ON o.attempt_id=c.attempt_id AND o.task_id=c.task_id
        JOIN workspaces w ON w.id=o.workspace_id AND w.repository_identity=c.repository_identity
        WHERE c.task_id=?1 AND c.state=?2 AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
        AND (?3=0 OR o.state='owned')
        ORDER BY o.rowid DESC LIMIT 1", params![task,if ended {"cancelled"} else if integrated {"complete"} else {"running"},integrated],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).context(BUSY)?;
    let actors = json_hash(&(
        claim,
        crate::workflow::end::cleanup_evidence(db, task).context(BUSY)?,
    ))?;
    let dependents = dependent_rows(db, task)?;
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
         WHERE t.id=?1 AND p.repository_identity=?2 AND p.repository_path=?3)",
            params![task, repo.identity, repo.root.to_str()],
            |row| row.get::<_, bool>(0)
        )?,
        CHANGED
    );
    let project = super::checkout_identity(repo)?;
    Ok(Plan {
        task: task.into(),
        instance: instance(paths)?,
        project,
        version,
        disposition: disposition.into(),
        delivery,
        actors,
        dependents,
        copies: Vec::new(),
        operations: Vec::new(),
    })
}

struct Review {
    plan: Plan,
    positions: Vec<Progress>,
    action: &'static str,
    key: String,
    storage: String,
}

fn prepare(
    db: &Connection,
    paths: &InstancePaths,
    mut plan: Plan,
    runtime: &Runtime,
) -> Result<Review> {
    let task = plan.task.clone();
    let attempts = db
        .prepare(
            "SELECT w.attempt_id FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
        WHERE a.task_id=?1 AND a.setup_operation_id IS NULL ORDER BY w.rowid",
        )?
        .query_map([&task], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(!attempts.is_empty() && attempts.len() <= 256, HOLD);
    let previous = saved(paths, &task)?;
    let retry = previous.is_some();
    if let Some(old) = previous {
        ensure!(
            old.task == plan.task
                && old.instance == plan.instance
                && old.project == plan.project
                && old.disposition == plan.disposition
                && old.version == plan.version
                && old.actors == plan.actors
                && old.delivery == plan.delivery
                && old.dependents == plan.dependents
                && old.copies.iter().map(|c| &c.attempt).eq(attempts.iter()),
            CHANGED
        );
        plan = old;
    } else {
        for attempt in attempts {
            plan.copies.push(inspect_copy(
                db,
                paths,
                &attempt,
                &plan.dependents,
                runtime,
            )?);
        }
    }
    let id = plan.key()?;
    let stored: Option<String> = db
        .query_row(
            "SELECT intent FROM workspace_cleanup
        WHERE task_id=?1 AND intent IS NOT NULL",
            [&task],
            |r| r.get(0),
        )
        .optional()?;
    ensure!(stored.as_ref().is_none_or(|key| retry && key == &id), HOLD);
    let mut positions = Vec::new();
    let compact = plan.copies.iter().any(|c| c.entries.len() != c.count);
    if compact {
        ensure!(retry && stored.as_ref() == Some(&id), HOLD);
        verify_complete(db, paths, &plan, &id)?;
    }
    for copy in &plan.copies {
        runtime.running()?;
        crate::operations::require_schedule_member_effects_quiescent_in(db, &copy.attempt)?;
        copy.verify_binding(db, paths, &plan.task)?;
        ensure!(retry || absent(&copy.record(paths)?)?, HOLD);
        let progress = copy.progress(paths, &id)?;
        positions.push(if retry && !compact {
            copy.remaining(progress, runtime)?
        } else {
            progress
        });
    }
    runtime.running()?;
    let storage = plan.check_branch(db)?;
    runtime.running()?;
    let action = if retry {
        "retry"
    } else if plan.disposition == "discarded" {
        "discard"
    } else {
        "delete"
    };
    let key = json_hash(&(id, &positions, action, &storage))?;
    ensure!(
        serde_json::to_vec(&plan)?.len() <= LIMIT as usize,
        "Too many files for safe cleanup."
    );
    Ok(Review {
        plan,
        positions,
        action,
        key,
        storage,
    })
}

fn locked<T>(app: &Application, run: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    let _publication = crate::snapshot::comparison::delivery::acquire(&app.paths.artifacts)?;
    let _root = app.store.try_root_preparation_guard()?;
    let _intake = app
        .intake_lock
        .try_lock()
        .map_err(|_| anyhow::anyhow!(BUSY))?;
    let _rework = app
        .rework_lock
        .try_lock()
        .map_err(|_| anyhow::anyhow!(BUSY))?;
    ensure!(
        !app.is_draining()
            && app
                .delivery_runner
                .try_lock()
                .is_ok_and(|active| active.is_none()),
        BUSY
    );
    run(&mut app.store.admission_connection()?)
}

impl Review {
    fn view(&self) -> Result<Value> {
        let mut total = 0_u64;
        let mut workspaces = Vec::new();
        for (copy, progress) in self.plan.copies.iter().zip(&self.positions) {
            let remaining = if progress.complete {
                &[][..]
            } else {
                copy.entries.get(progress.next..).context(CHANGED)?
            };
            let bytes = remaining.iter().try_fold(0_u64, |sum, e| {
                sum.checked_add(e.entry.bytes).context(CHANGED)
            })?;
            total = total.checked_add(bytes).context(CHANGED)?;
            workspaces.push(json!({"attempt_id":copy.attempt,"path":copy.root,"bytes":bytes,
                "state":if progress.complete {"workspace_cleaned"} else {"workspace_retained"},
                "reason":if progress.complete {"Already removed."} else {"Includes this copy and its Git registration."},
                "unexpected":copy.unexpected}));
        }
        let mut lost = vec![
            "Remaining task copies, private setup files, ignored output and uncommitted edits."
                .to_owned(),
        ];
        if self.plan.disposition == "discarded" {
            lost.push("Discard this accepted result. Dependent tasks remain blocked.".into());
        }
        let reason = if self.positions.iter().all(|position| position.complete) {
            lost.clear();
            "All copies are already removed. Retry to verify and finish recording cleanup."
        } else {
            "Review every listed copy and any additional files before removal."
        };
        let body = json!({"task_id":self.plan.task,"version":self.plan.version,"review_key":self.key,
            "state":"workspace_retained","reason":reason,
            "actions":[self.action],"bytes":total,"workspaces":workspaces,"dependents":self.plan.dependents,
            "kept":["Original folder, local branch and commits, reports, checks, decisions, pull request history and any pushed work."],
            "lost":lost});
        ensure!(
            serde_json::to_vec(&body)?.len() <= 512 * 1024,
            "Too many changes for safe review."
        );
        Ok(body)
    }
}

fn inspect(
    app: &Application,
    q: &Query,
    repo: &super::RepositoryInfo,
    job: &Job,
    inspection: Option<(&Path, &Value)>,
) -> Result<Review> {
    let reader = app.store.independent_reader()?;
    let db = reader.lock()?;
    let tx = db.unchecked_transaction()?;
    let publication = Publication::read(&tx, &app.paths, &q.task_id)?;
    let plan = scope(
        &tx,
        &app.paths,
        &q.task_id,
        q.expected_version,
        repo,
        &publication,
    )?;
    if plan.integrated() {
        delivery::dependencies::verify_cleanup(&tx, &q.task_id, repo)?;
    }
    if let Some((file, record)) = inspection {
        ensure!(record["disposition"] == plan.disposition, CHANGED);
        if !absent(file)? {
            let previous: Value = serde_json::from_slice(&delivery::regular(file, 16384)?)?;
            ensure!(
                previous["task"] == record["task"]
                    && previous["instance"] == record["instance"]
                    && previous["repository"] == record["repository"],
                CHANGED
            );
        }
        save(file, record)?;
    }
    #[cfg(test)]
    job.runtime.checkpoint(if inspection.is_some() {
        "inspecting"
    } else {
        "preview"
    });
    job.runtime.running()?;
    let review = prepare(&tx, &app.paths, plan, &job.runtime)?;
    tx.commit()?;
    Ok(review)
}

fn revalidate(
    db: &Connection,
    paths: &InstancePaths,
    repo: &super::RepositoryInfo,
    review: &Review,
    complete: bool,
    publication: &Publication,
) -> Result<()> {
    let plan = &review.plan;
    let current = scope(db, paths, &plan.task, plan.version, repo, publication)?;
    ensure!(
        current.instance == plan.instance
            && current.project == plan.project
            && current.actors == plan.actors
            && current.disposition == plan.disposition
            && current.dependents == plan.dependents
            && current.delivery == plan.delivery,
        CHANGED
    );
    let branch = &plan.copies.last().context(HOLD)?.branch;
    ensure!(
        branch::ref_storage(&repo.common_directory, branch)?.1 == review.storage,
        CHANGED
    );
    let key = plan.key()?;
    let stored: Option<String> = db
        .query_row(
            "SELECT intent FROM workspace_cleanup WHERE task_id=?1 AND intent IS NOT NULL",
            [&plan.task],
            |row| row.get(0),
        )
        .optional()?;
    ensure!(
        stored.as_ref().is_none_or(|s| s == &key)
            && (!complete || stored.is_some())
            && (review.action == "retry" || complete || stored.is_none()),
        CHANGED
    );
    let attempts = db
        .prepare(
            "SELECT w.attempt_id FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
         WHERE a.task_id=?1 AND a.setup_operation_id IS NULL ORDER BY w.rowid",
        )?
        .query_map([&plan.task], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        attempts.iter().eq(plan.copies.iter().map(|c| &c.attempt)),
        CHANGED
    );
    for (copy, position) in plan.copies.iter().zip(&review.positions) {
        crate::operations::require_schedule_member_effects_quiescent_in(db, &copy.attempt)?;
        copy.verify_recorded_owner(db, paths, &plan.task, &repo.identity)?;
        let mut progress = copy.progress(paths, &key)?;
        if complete {
            ensure!(
                progress.complete && absent(&copy.root)? && absent(&copy.admin)?,
                CHANGED
            );
        } else {
            if progress.intent {
                let next = copy.entries.get(progress.next).context(HOLD)?;
                next.check_parent()?;
                if absent(&next.entry.path)? {
                    progress.next += 1;
                }
                progress.intent = false;
            }
            ensure!(&progress == position, CHANGED);
        }
    }
    Ok(())
}

pub fn preview(app: &Application, q: Query) -> Result<Value> {
    ensure!(
        q.expected_version > 0 && !q.task_id.trim().is_empty() && q.task_id.len() <= 256,
        HOLD
    );
    let job = app.store.cleanup.enter(&q.task_id, "preview")?;
    let result = (|| -> Result<Value> {
        let reader = app.store.independent_reader()?;
        let db = reader.lock()?;
        let (repo, _) = reservation::project(&db, &q.task_id)?;
        let review = inspect(app, &q, &repo, &job, None)?;
        let view = review.view()?;
        let tx = db.unchecked_transaction()?;
        let publication = Publication::read(&tx, &app.paths, &q.task_id)?;
        revalidate(&tx, &app.paths, &repo, &review, false, &publication)?;
        job.runtime.running()?;
        Ok(view)
    })();
    Ok(match result {
        Ok(view) => view,
        Err(error) => {
            let reason = error
                .downcast_ref::<&'static str>()
                .copied()
                .unwrap_or(BUSY);
            json!({"task_id":q.task_id,"version":q.expected_version,"review_key":null,
                "state":"cleanup_held","reason":reason,"actions":[],"bytes":null,
                "workspaces":[],"kept":["Keep the task copies until verification succeeds."],
                "lost":[],"dependents":[]})
        }
    })
}

fn status(
    db: &Connection,
    task: &str,
    state: &str,
    reason: &str,
    intent: Option<&str>,
) -> Result<()> {
    db.execute("INSERT INTO workspace_cleanup(task_id,state,reason,remaining_count,bytes,intent)
        VALUES(?1,?2,?3,CASE WHEN ?4 THEN 0 ELSE (SELECT count(*) FROM task_branch_owners WHERE task_id=?1) END,
        CASE WHEN ?4 THEN 0 END,?5) ON CONFLICT(task_id) DO UPDATE SET state=excluded.state,
        reason=excluded.reason,remaining_count=excluded.remaining_count,bytes=excluded.bytes,
        intent=coalesce(excluded.intent,workspace_cleanup.intent)",
        params![task,state,reason,matches!(state,"workspace_cleaned"|"result_discarded"),intent])?;
    db.execute("UPDATE state_revision SET revision=revision+1", [])?;
    Ok(())
}

fn finish(db: &Connection, plan: &Plan, key: &str) -> Result<&'static str> {
    let (state, reason) = match plan.disposition.as_str() {
        "discarded" => ("result_discarded","The accepted result was explicitly discarded without integration. Dependents remain blocked."),
        "merged" => ("workspace_cleaned","Removed the task copies after verified integration. The branch and merge evidence remain."),
        "local" => ("workspace_cleaned","Removed the task copies. The branch and verified local integration record remain."),
        "ended" => ("workspace_cleaned","Removed the ended task copies. The branch remains and dependents stay blocked."),
        _ => anyhow::bail!(HOLD),
    };
    status(db, &plan.task, state, reason, Some(key))?;
    let now = chrono::Utc::now().to_rfc3339();
    if plan.disposition != "local" {
        db.execute(
            "UPDATE claims SET state='complete',updated_at=?2 WHERE task_id=?1 AND state='running'",
            params![plan.task, now],
        )?;
    }
    if plan.disposition == "ended" {
        ensure!(
            db.execute(
                "UPDATE task_ends SET version=version+1,updated_at=?3
                 WHERE task_id=?1 AND phase='ended' AND version=?2
                 AND EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND version=?2 AND lifecycle='cancelled')",
                params![plan.task, plan.version, now],
            )? == 1,
            CHANGED
        );
    }
    ensure!(
        db.execute(
            "UPDATE tasks SET version=version+1,updated_at=?3,
        lifecycle=CASE WHEN ?4 THEN 'cancelled' ELSE lifecycle END WHERE id=?1 AND version=?2",
            params![plan.task, plan.version, now, state == "result_discarded"]
        )? == 1,
        CHANGED
    );
    Ok(state)
}

fn receipt(
    db: &Connection,
    operation: &str,
    request: &str,
    task: &str,
    version: i64,
    state: &str,
    require_existing: bool,
) -> Result<OperationResult> {
    let result = OperationResult {
        operation_id: operation.into(),
        entity_kind: "task".into(),
        entity_id: task.into(),
        version: Some(version),
        state: state.into(),
        detail: if state == "cleanup_held" {
            json!({"reason":CHANGED})
        } else {
            json!({})
        },
    };
    if let Some(old) =
        Store::operation_receipt_in(db, operation, "human_control", "human_command", request)?
    {
        ensure!(old == serde_json::to_value(&result)?, HOLD);
    } else {
        ensure!(!require_existing, HOLD);
        db.execute(
            "INSERT INTO operation_receipts VALUES(?1,'human_control','human_command',?2,?3,?4)",
            params![
                operation,
                request,
                serde_json::to_string(&result)?,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
    }
    Ok(result)
}

struct Request<'a> {
    id: &'a str,
    digest: &'a str,
    action: &'a str,
    review_key: &'a str,
}

fn prior(db: &Connection, request: Option<&Request<'_>>) -> Result<Option<OperationResult>> {
    let Some(request) = request else {
        return Ok(None);
    };
    Store::operation_receipt_in(
        db,
        request.id,
        "human_control",
        "human_command",
        request.digest,
    )?
    .map(serde_json::from_value)
    .transpose()
    .map_err(Into::into)
}

fn hold(
    app: &Application,
    q: &Query,
    request: Option<&Request<'_>>,
) -> Result<Option<OperationResult>> {
    // A final commit may still need reconciliation. Do not turn its exact
    // operation into a conflicting held receipt if a transient gate fails.
    if let Some(req) = request {
        if let Some(plan) = saved(&app.paths, &q.task_id)? {
            if plan
                .operations
                .iter()
                .any(|(id, _, done)| id == req.id && *done)
            {
                return Err(crate::trip::outcome_unknown(anyhow::anyhow!(BUSY)));
            }
        }
    }
    let mut db = app.store.admission_connection()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(result) = prior(&tx, request)? {
        return Ok(Some(result));
    }
    let version: i64 =
        tx.query_row("SELECT version FROM tasks WHERE id=?1", [&q.task_id], |r| {
            r.get(0)
        })?;
    let result = if let Some(req) = request {
        Some(receipt(
            &tx,
            req.id,
            req.digest,
            &q.task_id,
            version,
            "cleanup_held",
            false,
        )?)
    } else {
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=?1)",
            [&q.task_id],
            |r| r.get(0),
        )?;
        // A published plan can outlive a rolled-back writer. Suppress
        // repeated automatic inspection without replacing that evidence.
        // allow_version_change still checks the plan until reconciliation.
        if !existing
            && tx.query_row(
                "SELECT lifecycle='done' FROM tasks WHERE id=?1",
                [&q.task_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            status(
                &tx,
                &q.task_id,
                "workspace_retained",
                "Review changes or resolve active work before removing task copies.",
                None,
            )?;
        }
        None
    };
    tx.commit()?;
    Ok(result)
}

fn stamp(path: &Path) -> Result<(u64, u64, u64, i64, i64)> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file()
            && m.nlink() == 1
            && path.canonicalize()? == path
            && m.uid() == unsafe { libc::geteuid() }
            && m.mode() & 0o077 == 0,
        HOLD
    );
    Ok((m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()))
}

fn require_retirement(db: &Connection, plan: &Plan, key: &str) -> Result<()> {
    ensure!(!replacement_protected(db, &plan.task)?, CHANGED);
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspace_cleanup c JOIN tasks t ON t.id=c.task_id
             WHERE c.task_id=?1 AND c.intent=?2 AND c.state='cleanup_held' AND t.version=?3)",
            params![plan.task, key, plan.version],
            |row| row.get::<_, bool>(0),
        )? && dependent_rows(db, &plan.task)? == plan.dependents,
        CHANGED
    );
    Ok(())
}

fn remove_reviewed(
    app: &Application,
    repo: &super::RepositoryInfo,
    review: &Review,
    key: &str,
    job: &Job,
) -> Result<()> {
    job.phase("removing")?;
    #[cfg(test)]
    job.runtime.checkpoint("removing");
    let reader = app.store.independent_reader()?;
    let db = reader.lock()?;
    let plan = &review.plan;
    let paths = &app.paths;
    ensure!(
        saved(paths, &plan.task)?.context(HOLD)?.key()? == key,
        CHANGED
    );
    require_retirement(&db, plan, key)?;
    // A change in a later copy must stop us before touching the first one.
    for (copy, position) in plan.copies.iter().zip(&review.positions) {
        job.runtime.running()?;
        copy.verify_binding(&db, paths, &plan.task)?;
        ensure!(
            &copy.remaining(copy.progress(paths, key)?, &job.runtime)? == position,
            CHANGED
        );
    }
    ensure!(plan.check_branch(&db)? == review.storage, CHANGED);
    for (copy, progress) in plan.copies.iter().zip(&review.positions) {
        job.runtime.running()?;
        copy.verify_binding(&db, paths, &plan.task)?;
        ensure!(plan.check_branch(&db)? == review.storage, CHANGED);
        require_retirement(&db, plan, key)?;
        if plan.integrated() {
            delivery::dependencies::verify_cleanup(&db, &plan.task, repo)?;
        }
        copy.remove(paths, key, progress, plan.completion_owner()?, &job.runtime)?;
    }
    job.runtime.running()?;
    verify_complete(&db, paths, plan, key)?;
    ensure!(
        delivery::reconcile::cleanup_history(&db, paths, &plan.task)?
            == (plan.delivery.clone(), plan.integrated()),
        CHANGED
    );
    job.runtime.running()
}

fn run_cleanup(
    app: &Application,
    q: &Query,
    request: Option<&Request<'_>>,
    job: Job,
) -> Result<Option<OperationResult>> {
    let paths = &app.paths;
    let task = &q.task_id;
    let dir = directory(paths, true)?;
    let path = intent_path(paths, task)?;
    let inspection = path.with_extension("inspection");
    if request.is_none() && !absent(&inspection)? {
        // A prior inspection or retirement is never automatic retry authority.
        return hold(app, q, None);
    }
    let staged = path.with_extension("prepared");
    let reader = app.store.independent_reader()?;
    let (repo, publication) = match (|| -> Result<_> {
        let db = reader.lock()?;
        let (repo, _) = reservation::project(&db, task)?;
        Ok((repo, Publication::read(&db, paths, task)?))
    })() {
        Ok(pair) => pair,
        Err(_) => return hold(app, q, request),
    };
    let initial = locked(app, |db| {
        let tx = db.transaction()?;
        if let Some(result) = prior(&tx, request)? {
            return Ok(Err(result));
        }
        let plan = scope(&tx, paths, task, q.expected_version, &repo, &publication)?;
        Ok(Ok(plan))
    });
    let initial = match initial {
        Ok(Ok(plan)) => plan,
        Ok(Err(result)) => return Ok(Some(result)),
        Err(error)
            if error.is::<rusqlite::Error>()
                && !matches!(
                    error.downcast_ref::<rusqlite::Error>(),
                    Some(rusqlite::Error::QueryReturnedNoRows)
                ) =>
        {
            return Err(error)
        }
        Err(_) => return hold(app, q, request),
    };
    // A previous inspection is never deletion authority. Only the live task owner
    // can replace it, and every replacement needs a new complete inspection.
    let expires = chrono::Utc::now() + chrono::Duration::minutes(30);
    let record = json!({"instance":initial.instance, "repository":repo.identity,
        "project":initial.project, "task":task, "version":q.expected_version,
        "disposition":initial.disposition, "owner":uuid::Uuid::new_v4().to_string(),
        "operation":request.map(|r| r.id), "request":request.map(|r| r.digest),
        "review":request.map(|r| r.review_key), "expires":expires});
    let inspected = inspect(app, q, &repo, &job, Some((&inspection, &record)));
    // An exact replay after the last unlink may only settle. It cannot
    // authorize another removal, even if the original reply was lost.
    if let (Ok(review), Some(req)) = (&inspected, request) {
        if let Some((_, digest, finished)) = review
            .plan
            .operations
            .iter()
            .find(|(id, _, _)| id == req.id)
        {
            ensure!(digest == req.digest, CHANGED);
            if *finished {
                let before = stamp(&path)?;
                ensure!(
                    delivery::regular(&path, LIMIT)? == serde_json::to_vec(&review.plan)?,
                    CHANGED
                );
                let _owner = job.runtime.acquire(&repo.identity, true)?.context(BUSY)?;
                return settle(app, review, &repo, &job, request, before);
            }
            return hold(app, q, request);
        }
    }
    let mut review = match inspected {
        Ok(review)
            if review.view().is_ok()
                && match request {
                    Some(req) => req.review_key == review.key && req.action == review.action,
                    None => {
                        review.plan.disposition == "merged"
                            && review.action == "delete"
                            && review.plan.copies.iter().all(|c| c.unexpected.is_empty())
                    }
                } =>
        {
            review
        }
        _ => return hold(app, q, request),
    };
    job.runtime.running()?;
    let key = review.plan.key()?;
    let old = if review.action == "retry" {
        let before = stamp(&path)?;
        let previous = saved(paths, task)?.context(HOLD)?;
        ensure!(
            previous.key()? == key && previous.operations == review.plan.operations,
            CHANGED
        );
        Some(before)
    } else {
        ensure!(absent(&path)?, CHANGED);
        None
    };
    if let Some(req) = request {
        ensure!(
            !review.plan.operations.iter().any(|(id, _, _)| id == req.id),
            CHANGED
        );
        review
            .plan
            .operations
            .push((req.id.into(), req.digest.into(), false));
    }
    save(&staged, &review.plan)?;
    let prepared = stamp(&staged)?;
    ensure!(
        delivery::regular(&staged, LIMIT)? == serde_json::to_vec(&review.plan)?,
        HOLD
    );
    #[cfg(test)]
    job.runtime.checkpoint("before-publication");
    let Some(_owner) = job.runtime.acquire(&repo.identity, true)? else {
        return hold(app, q, request);
    };
    job.phase("retiring")?;
    let mut published = false;
    let publication = Publication::read(&*reader.lock()?, paths, task)?;
    let retirement = locked(app, |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let write = crate::snapshot::comparison::delivery::repository_lock(&repo.common_directory)?;
        ensure!(prior(&tx, request)?.is_none(), CHANGED);
        revalidate(&tx, paths, &repo, &review, false, &publication)?;
        ensure!(
            chrono::Utc::now() <= expires
                && serde_json::from_slice::<Value>(&delivery::regular(&inspection, 16384)?)?
                    == record
                && stamp(&staged)? == prepared,
            CHANGED
        );
        if let Some(before) = old {
            ensure!(stamp(&path)? == before, CHANGED);
        } else {
            ensure!(absent(&path)?, CHANGED);
        }
        job.runtime.running()?;
        for (copy, position) in review.plan.copies.iter().zip(&review.positions) {
            copy.check_lock(position)?;
        }
        fs::rename(&staged, &path)?;
        published = true;
        fs::File::open(&dir)?.sync_all()?;
        status(&tx, task, "cleanup_held", BUSY, Some(&key))?;
        tx.commit()?;
        Ok(write)
    });
    let write = match retirement {
        Ok(write) => write,
        Err(error) if published => return Err(crate::trip::outcome_unknown(error)),
        Err(_) => return hold(app, q, request),
    };
    let removed = if review.positions.iter().all(|p| p.complete) {
        verify_complete(&*reader.lock()?, paths, &review.plan, &key)
    } else {
        remove_reviewed(app, &repo, &review, &key, &job)
    };
    drop(write);
    if let Err(error) = removed {
        tracing::warn!(%error, "Cleanup stopped. Review the remaining copies.");
        return hold(app, q, request);
    }
    job.phase("settling")?;
    #[cfg(test)]
    job.runtime.checkpoint("settling");
    #[cfg(test)]
    if branch::INTERRUPT_AFTER.get() == "cleanup-before-plan-rewrite" {
        branch::INTERRUPT_AFTER.set("");
        return Err(crate::trip::outcome_unknown(anyhow::anyhow!(BUSY)));
    }
    if request.is_some() {
        review.plan.operations.last_mut().context(HOLD)?.2 = true;
    }
    review.plan.compact();
    save(&path, &review.plan)?;
    settle(app, &review, &repo, &job, request, stamp(&path)?)
}

fn settle(
    app: &Application,
    review: &Review,
    repo: &super::RepositoryInfo,
    job: &Job,
    request: Option<&Request<'_>>,
    completed: (u64, u64, u64, i64, i64),
) -> Result<Option<OperationResult>> {
    let paths = &app.paths;
    let plan = &review.plan;
    let key = plan.key()?;
    let path = intent_path(paths, &plan.task)?;
    let reader = app.store.independent_reader()?;
    let publication = {
        let db = reader.lock()?;
        verify_complete(&db, paths, plan, &key)?;
        Publication::read(&db, paths, &plan.task)?
    };
    #[cfg(test)]
    let _contended = if branch::INTERRUPT_AFTER.get() == "cleanup-final-gate" {
        branch::INTERRUPT_AFTER.set("");
        Some(
            app.intake_lock
                .try_lock()
                .map_err(|_| anyhow::anyhow!(BUSY))?,
        )
    } else {
        None
    };
    locked(app, |db| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        revalidate(&tx, paths, repo, review, true, &publication)?;
        ensure!(stamp(&path)? == completed, CHANGED);
        job.runtime.running()?;
        let state = finish(&tx, plan, &key)?;
        let mut result = None;
        for (id, digest, finished) in &plan.operations {
            let (version, outcome) = if *finished {
                (plan.version.checked_add(1).context(HOLD)?, state)
            } else {
                (plan.version, "cleanup_held")
            };
            let saved = receipt(&tx, id, digest, &plan.task, version, outcome, false)?;
            if request.is_some_and(|req| req.id == id && req.digest == digest) {
                result = Some(saved);
            }
        }
        ensure!(request.is_none() || result.is_some(), CHANGED);
        tx.commit()?;
        Ok(result)
    })
    .map_err(crate::trip::outcome_unknown)
}
pub(crate) fn execute(app: &Application, command: &HumanCommand) -> Result<OperationResult> {
    let HumanCommand::CleanupWorkspace {
        operation_id,
        task_id,
        expected_version,
        action,
        review_key,
    } = command
    else {
        anyhow::bail!(HOLD)
    };
    ensure!(valid_command(&serde_json::to_value(command)?), CHANGED);
    let digest = json_hash(command)?;
    let request = Request {
        id: operation_id,
        digest: &digest,
        action,
        review_key,
    };
    if let Some(receipt) = prior(&*app.store.lock()?, Some(&request))? {
        return Ok(receipt);
    }
    let job = app.store.cleanup.enter(task_id, "inspecting")?;
    let q = Query {
        task_id: task_id.clone(),
        expected_version: *expected_version,
    };
    run_cleanup(app, &q, Some(&request), job)?.context(HOLD)
}

fn next_merged(app: &Application) -> Result<Option<Query>> {
    let cursor = app
        .store
        .cleanup
        .last_merged
        .lock()
        .map_err(|_| anyhow::anyhow!(HOLD))?
        .clone();
    let next = app.store.lock()?.query_row(
        "SELECT t.id,t.version FROM tasks t
        JOIN operation_receipts r ON r.actor_key=t.id AND r.operation_kind='pull_request_v5'
        WHERE t.lifecycle='done' AND t.archived_at IS NULL AND json_extract(r.result_json,'$.state')='merged'
        AND NOT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=t.id)
        AND EXISTS(SELECT 1 FROM task_branch_owners WHERE task_id=t.id AND state='owned')
        ORDER BY CASE WHEN t.id>?1 THEN 0 ELSE 1 END, t.id LIMIT 1",
        [cursor], |r| Ok(Query { task_id: r.get(0)?, expected_version: r.get(1)? }),
    ).optional()?;
    if let Some(q) = &next {
        *app.store
            .cleanup
            .last_merged
            .lock()
            .map_err(|_| anyhow::anyhow!(HOLD))? = Some(q.task_id.clone());
    }
    Ok(next)
}

#[cfg(test)]
pub(crate) fn automatic(app: &Application) -> Result<()> {
    if let Some(q) = next_merged(app)? {
        let job = app.store.cleanup.enter(&q.task_id, "inspecting")?;
        run_cleanup(app, &q, None, job)?;
    }
    Ok(())
}

pub(crate) fn schedule(app: &Application) -> Result<()> {
    let runtime = &app.store.cleanup;
    if !runtime.reap()? || app.is_draining() {
        return Ok(());
    }
    let Some(q) = next_merged(app)? else {
        return Ok(());
    };
    let mut worker = runtime.worker.lock().map_err(|_| anyhow::anyhow!(HOLD))?;
    if worker.is_none() {
        let job = runtime.enter(&q.task_id, "inspecting")?;
        let app = app.clone();
        *worker = Some(
            std::thread::Builder::new()
                .name("workspace-cleanup".into())
                .spawn(move || run_cleanup(&app, &q, None, job).map(|_| ()))?,
        );
    }
    Ok(())
}

pub(super) fn paths_for(db: &Connection) -> Result<InstancePaths> {
    let path = Path::new(db.path().context(HOLD)?);
    let paths =
        InstancePaths::for_workspace_review(path.parent().and_then(Path::parent).context(HOLD)?)?;
    ensure!(paths.database == path, HOLD);
    Ok(paths)
}

pub(crate) fn require_live(db: &Connection, task: &str) -> Result<()> {
    ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=?1 AND intent IS NOT NULL)",
        [task], |r| r.get::<_,bool>(0))?, HOLD);
    let path = Path::new(db.path().context(HOLD)?);
    if !path.ends_with("state/agentpane.sqlite3") {
        return Ok(());
    }
    ensure!(
        absent(&intent_path(&paths_for(db)?, task)?)?,
        "This task has a cleanup record. Check its retained history."
    );
    Ok(())
}

pub(crate) fn allow_version_change(db: &Connection, task: &str) -> Result<()> {
    ensure!(
        !replacement_protected(db, task)?,
        "Review the linked replacement first."
    );
    let retired: Option<bool> = db
        .query_row(
            "SELECT remaining_count=0 AND state IN ('workspace_cleaned','result_discarded')
         FROM workspace_cleanup WHERE task_id=?1 AND intent IS NOT NULL",
            [task],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(terminal) = retired {
        ensure!(terminal, RETIRING);
    } else if db
        .path()
        .is_some_and(|p| Path::new(p).ends_with("state/agentpane.sqlite3"))
    {
        ensure!(absent(&intent_path(&paths_for(db)?, task)?)?, RETIRING);
    }
    Ok(())
}

const CLEANUP_UNFINISHED: &str =
    "A task has unfinished cleanup. Finish or retry it in the task before opening a terminal.";
const COPY_MISSING: &str =
    "A task copy is missing without finished cleanup. Check recovery before opening a terminal.";
const COPY_UNVERIFIED: &str =
    "A task copy's Git registration could not be confirmed. Check recovery before opening a terminal.";
const REPOSITORY_BUSY: &str =
    "Another Git operation is using a task's repository. Try again after it finishes.";

#[derive(Debug, thiserror::Error)]
#[error("{title} ({task}) · {reason}")]
pub(crate) struct HeldRegistration {
    task: String,
    title: String,
    pub(crate) reason: &'static str,
}

struct ManagedCopy {
    task: String,
    title: String,
    attempt: String,
    root: PathBuf,
}

impl ManagedCopy {
    fn held(&self, reason: &'static str) -> HeldRegistration {
        HeldRegistration {
            task: self.task.clone(),
            // The desktop limits an error message to 512 bytes.
            title: self.title.chars().take(72).collect(),
            reason,
        }
    }

    fn retired(&self, db: &Connection, paths: &InstancePaths, repository: &str) -> Result<bool> {
        let Some(plan) = saved(paths, &self.task)? else {
            return Ok(false);
        };
        let key = plan.key()?;
        let settled: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=?1 AND intent=?2
             AND remaining_count=0 AND state IN ('workspace_cleaned','result_discarded'))",
            params![self.task, key],
            |r| r.get(0),
        )?;
        let copy = plan.copies.iter().find(|c| c.attempt == self.attempt);
        let Some(copy) = copy.filter(|_| settled) else {
            return Ok(false);
        };
        copy.verify_recorded_owner(db, paths, &self.task, repository)?;
        ensure!(
            copy.root == self.root
                && copy.progress(paths, &key)?.complete
                && absent(&copy.root)?
                && absent(&copy.admin)?,
            HOLD
        );
        Ok(true)
    }

    // Returns the project only when its verified registration still needs a lock.
    fn unlocked(
        &self,
        db: &Connection,
        paths: &InstancePaths,
        common: &Path,
    ) -> Result<Option<super::RepositoryInfo>> {
        ensure!(
            self.root == paths.artifacts.join("worktrees").join(&self.attempt),
            HOLD
        );
        let missing = absent(&self.root)?;
        if missing {
            let materialized: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspaces w
                 LEFT JOIN task_branch_owners o ON o.workspace_id=w.id
                 LEFT JOIN delivery_workspaces d ON d.workspace_id=w.id
                 WHERE w.attempt_id=?1 AND (d.workspace_id IS NOT NULL OR o.state!='reserved'))",
                [&self.attempt],
                |r| r.get(0),
            )?;
            if materialized {
                return Err(self.held(COPY_MISSING).into());
            }
        } else {
            ensure!(self.root.canonicalize()? == self.root, HOLD);
            let admin = super::linked_admin(&self.root, common)?;
            if super::worktree_lock(&self.root, &admin)? != WorktreeLock::Missing {
                return Ok(None);
            }
        }
        let (project, _) = reservation::project(db, &self.task)?;
        ensure!(project.common_directory == common, HOLD);
        if missing {
            // A reservation that never reached Git is locked when it is created.
            branch::unregistered(&project, &self.root)?;
            return Ok(None);
        }
        ownership::verify_worktree_origin(paths, &project, &self.root, None)?;
        Ok(Some(project))
    }
}

fn managed_copies(
    db: &Connection,
    paths: &InstancePaths,
) -> Result<BTreeMap<String, Vec<ManagedCopy>>> {
    let folder = paths.artifacts.join("worktrees");
    let mut statement = db.prepare(
        "SELECT w.repository_identity,t.id,t.title,w.attempt_id,w.path,
         coalesce(json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree',0)
         FROM workspaces w JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
         ORDER BY w.rowid",
    )?;
    let mut rows = statement.query([])?;
    let mut repositories = BTreeMap::<_, Vec<_>>::new();
    while let Some(row) = rows.next()? {
        let root = PathBuf::from(row.get::<_, String>(4)?);
        if !row.get::<_, bool>(5)? && !root.starts_with(&folder) {
            continue;
        }
        let repository: String = row.get(0)?;
        let copy = ManagedCopy {
            task: row.get(1)?,
            title: row.get(2)?,
            attempt: row.get(3)?,
            root,
        };
        if !copy
            .retired(db, paths, &repository)
            .map_err(|error| error.context(copy.held(CLEANUP_UNFINISHED)))?
        {
            repositories.entry(repository).or_default().push(copy);
        }
    }
    Ok(repositories)
}

// A personal terminal cannot see managed copies, so its Git could prune them.
// Keep the returned guards until admission commits. They hold off cleanup.
pub(crate) fn protect_registrations(app: &Application) -> Result<Vec<RepositoryGuard>> {
    let runtime = &app.store.cleanup;
    let reader = app.store.independent_reader()?;
    let db = reader.lock()?;
    let repositories = managed_copies(&db, &app.paths)?;
    let mut guards = Vec::new();
    let mut writes = Vec::new();
    for (identity, copies) in &repositories {
        for copy in copies {
            let phase = runtime
                .jobs
                .lock()
                .map_err(|_| anyhow::anyhow!(HOLD))?
                .get(&copy.task)
                .copied();
            if phase.is_some_and(|phase| phase != "preview") {
                return Err(copy.held(CLEANUP_UNFINISHED).into());
            }
        }
        let first = copies.first().context(HOLD)?;
        let guard = runtime
            .prepare(identity)
            .map_err(|error| error.context(first.held(COPY_UNVERIFIED)))?
            .ok_or_else(|| first.held(CLEANUP_UNFINISHED))?;
        guards.push(guard);
        let common = Path::new(identity.strip_prefix("git:").context(HOLD)?);
        writes.push(
            crate::snapshot::comparison::delivery::repository_lock(common)
                .map_err(|error| error.context(first.held(REPOSITORY_BUSY)))?,
        );
        for copy in copies {
            require_live(&db, &copy.task)
                .map_err(|error| error.context(copy.held(CLEANUP_UNFINISHED)))?;
        }
    }
    // Finish every check before adding the first lock.
    let mut pending = Vec::new();
    for (identity, copies) in &repositories {
        let common = Path::new(identity.strip_prefix("git:").context(HOLD)?);
        for copy in copies {
            let project = copy.unlocked(&db, &app.paths, common).map_err(|error| {
                if error.is::<HeldRegistration>() {
                    error
                } else {
                    error.context(copy.held(COPY_UNVERIFIED))
                }
            })?;
            pending.extend(project.map(|project| (copy, project)));
        }
    }
    for (copy, project) in pending {
        super::lock_managed_worktree(&project, &copy.root)
            .map_err(|error| error.context(copy.held(COPY_UNVERIFIED)))?;
    }
    drop(writes);
    Ok(guards)
}

fn verify_complete(db: &Connection, paths: &InstancePaths, plan: &Plan, key: &str) -> Result<()> {
    ensure!(
        plan.instance == instance(paths)? && plan.key()? == key,
        HOLD
    );
    plan.check_branch(db)?;
    for copy in &plan.copies {
        copy.verify_binding(db, paths, &plan.task)?;
        ensure!(
            copy.progress(paths, key)?.complete && absent(&copy.root)? && absent(&copy.admin)?,
            HOLD
        );
    }
    Ok(())
}

pub(crate) fn require_merge_history(db: &Connection, task: &str, generation: &str) -> Result<()> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT state,intent FROM workspace_cleanup
        WHERE task_id=?1 AND intent IS NOT NULL",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((state, key)) = row else {
        return Ok(());
    };
    ensure!(
        matches!(state.as_str(), "cleanup_held" | "workspace_cleaned"),
        "Finish cleanup recovery before using this result."
    );
    let paths = paths_for(db)?;
    let plan = saved(&paths, task)?.context(HOLD)?;
    ensure!(
        plan.key()? == key
            && plan.integrated()
            && plan
                .copies
                .last()
                .is_some_and(|copy| copy.generation == generation)
            && delivery::reconcile::cleanup_history(db, &paths, task)?
                == (plan.delivery.clone(), true),
        HOLD
    );
    for copy in &plan.copies {
        if state == "workspace_cleaned" {
            ensure!(copy.progress(&paths, &key)?.complete, HOLD);
        }
        ownership::retained_generation(&paths, &copy.root, &copy.proof)?;
    }
    Ok(())
}

fn reconcile(db: &Connection, paths: &InstancePaths, task: &str) -> Result<()> {
    let current: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT state,intent FROM workspace_cleanup WHERE task_id=?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some(plan) = saved(paths, task)? else {
        ensure!(
            current.is_none_or(|(state, key)| key.is_none() && state == "workspace_retained"),
            HOLD
        );
        return Ok(());
    };
    ensure!(!replacement_protected(db, task)?, HOLD);
    let key = plan.key()?;
    let final_state = match plan.disposition.as_str() {
        "discarded" => "result_discarded",
        "merged" | "local" | "ended" => "workspace_cleaned",
        _ => anyhow::bail!(HOLD),
    };
    let mut retired_repository = None;
    if let Some((state, intent)) = current {
        if let Some(id) = &intent {
            ensure!(id == &key, HOLD);
        }
        if matches!(state.as_str(), "workspace_cleaned" | "result_discarded") {
            ensure!(state == final_state && intent.is_some(), HOLD);
            // A settled retirement verifies history only. No live path can authorize an effect here.
            retired_repository = Some(db.query_row(
                "SELECT p.repository_identity FROM workspace_cleanup c
                 JOIN tasks t ON t.id=c.task_id JOIN projects p ON p.id=t.project_id
                 WHERE c.task_id=?1 AND c.remaining_count=0 AND t.version>?2
                 AND t.lifecycle=CASE WHEN ?3 IN ('merged','local') THEN 'done' ELSE 'cancelled' END
                 AND (?3!='ended' OR EXISTS(SELECT 1 FROM task_ends e
                    WHERE e.task_id=t.id AND e.phase='ended' AND e.version=t.version))",
                params![task, plan.version, plan.disposition],
                |r| r.get::<_, String>(0),
            )?);
        }
    }
    if retired_repository.is_none() {
        // Even completed journals need the original evidence before any receipts.
        ensure!(dependent_rows(db, task)? == plan.dependents, HOLD);
    }
    let mut complete = true;
    let mut last_owner = None;
    for copy in &plan.copies {
        if let Some(repository) = &retired_repository {
            copy.verify_recorded_owner(db, paths, task, repository)?;
        } else {
            copy.verify_binding(db, paths, task)?;
        }
        let progress = copy.progress(paths, &key)?;
        complete &= progress.complete;
        last_owner = progress.completed_by;
    }
    if complete && retired_repository.is_none() {
        // Do all journal and Git reads before the first receipt or task write.
        verify_complete(db, paths, &plan, &key)?;
    }
    if (complete && retired_repository.is_none()) || plan.integrated() {
        let (delivery, integrated) = delivery::reconcile::cleanup_history(db, paths, task)?;
        ensure!(
            plan.delivery == delivery && integrated == plan.integrated(),
            HOLD
        );
    }
    // A crash can leave the final journal durable before the compact plan.
    // An older held receipt remains immutable. Without exact attribution a
    // manual operation needs a fresh reviewed retry, even with no files left.
    let mut settle = complete;
    let mut recovered = None;
    if complete {
        match plan.operations.last() {
            None => ensure!(plan.disposition == "merged", HOLD),
            Some((id, digest, false)) => {
                let prior =
                    Store::operation_receipt_in(db, id, "human_control", "human_command", digest)?;
                if last_owner == plan.completion_owner()?
                    && (prior.is_none()
                        || (retired_repository.is_some()
                            && prior
                                .as_ref()
                                .is_some_and(|row| row["state"] == final_state)))
                {
                    recovered = Some(id);
                } else {
                    settle = false;
                }
            }
            Some((_, _, true)) => {}
        }
    }
    for (operation, request, finished) in &plan.operations {
        // An interrupted retry can follow an earlier plan rewrite whose
        // database commit was lost. Defer that result until finish can commit.
        if *finished && !settle && retired_repository.is_none() {
            ensure!(complete, HOLD);
            continue;
        }
        let (state, version) = if *finished || recovered == Some(operation) {
            ensure!(complete, HOLD);
            (final_state, plan.version.checked_add(1).context(HOLD)?)
        } else {
            ("cleanup_held", plan.version)
        };
        receipt(
            db,
            operation,
            request,
            task,
            version,
            state,
            retired_repository.is_some(),
        )?;
    }
    if retired_repository.is_some() {
        ensure!(complete, HOLD);
        return Ok(());
    }
    if !settle {
        status(
            db,
            task,
            "cleanup_held",
            if complete {
                "The copies are gone. Review cleanup again to confirm the result."
            } else {
                "Review the remaining task copies before retrying interrupted cleanup."
            },
            Some(&key),
        )?;
        return Ok(());
    }
    finish(db, &plan, &key)?;
    Ok(())
}

fn database_failure(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<rusqlite::Error>()
        .is_some_and(|cause| !matches!(cause, rusqlite::Error::QueryReturnedNoRows))
}

pub(crate) fn startup(store: &Store, paths: &InstancePaths) -> Result<()> {
    if store.restore_hold()?.is_some() {
        return Ok(());
    }
    let mut db = store.lock()?;
    let tasks = db.prepare("SELECT DISTINCT task_id FROM task_branch_owners UNION SELECT task_id FROM workspace_cleanup")?
        .query_map([], |r| r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for task in tasks {
        let tx = db.transaction()?;
        if let Err(error) = reconcile(&tx, paths, &task) {
            tx.rollback()?;
            if database_failure(&error) {
                return Err(error);
            }
            let Some(plan) = saved(paths, &task)? else {
                return Err(error);
            };
            let key = plan.key()?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let previous: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT state,intent FROM workspace_cleanup WHERE task_id=?1",
                    [&task],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if previous.as_ref().is_some_and(|(state, _)| {
                matches!(state.as_str(), "workspace_cleaned" | "result_discarded")
            }) {
                return Err(error);
            }
            let retained = previous.and_then(|(_, intent)| intent).unwrap_or(key);
            status(&tx, &task, "cleanup_held",
                "Cleanup could not confirm the saved task or its files. Keep the copies and check recovery.",
                Some(&retained))?;
            tx.commit()?;
        } else {
            tx.commit()?;
        }
    }
    drop(db);
    check_linked_places(store)
}

pub(crate) struct LinkedPlace {
    link: String,
    attempt: String,
    pub(crate) claim: Option<String>,
}

pub(crate) fn linked_places(db: &Connection) -> Result<Vec<LinkedPlace>> {
    if !links_installed(db)? {
        return Ok(Vec::new());
    }
    let places = db
        .prepare(
            "SELECT l.link_id,a.id,c.id FROM target_links l
             LEFT JOIN target_proposals p ON p.proposal_id=l.proposal_id AND p.task_id=l.source_task_id
             LEFT JOIN attempts a ON a.task_id=l.source_task_id AND a.id=p.attempt_id
             LEFT JOIN claims c ON c.task_id=a.task_id AND c.attempt_id=a.id AND c.state='running'
             WHERE l.disposition!='retired'",
        )?
        .query_map([], |r| {
            Ok(LinkedPlace {
                link: r.get(0)?,
                attempt: r.get(1)?,
                claim: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(places)
}

fn check_linked_places(store: &Store) -> Result<()> {
    let db = store.lock()?;
    let revision = crate::store::read_state_revision(&db)?;
    let sources = linked_places(&db)?;
    drop(db);
    if sources.is_empty() {
        return Ok(());
    }
    let reader = store.independent_reader()?;
    let mut db = reader.lock()?;
    let read = db.transaction()?;
    ensure!(crate::store::read_state_revision(&read)? == revision, HOLD);
    let mut invalid = Vec::new();
    for source in sources {
        if let Some(id) = &source.claim {
            match parked(&read, id) {
                Ok(_) => continue,
                Err(error) if database_failure(&error) => return Err(error),
                Err(_) => {}
            }
        }
        invalid.push(source);
    }
    read.commit()?;
    let mut writer = store.lock()?;
    if invalid.is_empty() {
        ensure!(
            crate::store::read_state_revision(&writer)? == revision,
            HOLD
        );
        return Ok(());
    }
    let tx = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(crate::store::read_state_revision(&tx)? == revision, HOLD);
    for source in invalid {
        tx.execute(
            "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
             SELECT ?1,?4,'attention_required',
                json_object('kind','linked_source','link_id',?3,'automatic_signal',0),?2,?2
             WHERE NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?4 AND state='attention_required')",
            params![
                uuid::Uuid::new_v4().to_string(),
                chrono::Utc::now().to_rfc3339(),
                source.link,
                source.attempt
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn reference(db: &Connection, path: &str) -> Result<bool> {
    let owner = db
        .query_row(
            "SELECT o.task_id,o.attempt_id FROM workspaces w JOIN task_branch_owners o
        ON o.workspace_id=w.id LEFT JOIN delivery_workspaces d ON d.workspace_id=w.id
        WHERE w.path=?1 AND (d.workspace_id IS NOT NULL OR o.state!='reserved')",
            [path],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((task, attempt)) = owner else {
        return Ok(Path::new(path).is_dir());
    };
    let paths = paths_for(db)?;
    if let Some(plan) = saved(&paths, &task)? {
        ensure!(!replacement_protected(db, &task)?, HOLD);
        let key = plan.key()?;
        ensure!(
            plan.copies
                .iter()
                .any(|copy| copy.attempt == attempt && copy.root == Path::new(path)),
            HOLD
        );
        verify_complete(db, &paths, &plan, &key)?;
        if plan.integrated() {
            let current = plan.copies.last().context(HOLD)?;
            require_merge_history(db, &task, &current.generation)?;
        }
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=?1
            AND remaining_count=0 AND intent=?2)",
                params![task, key],
                |r| r.get::<_, bool>(0)
            )?,
            HOLD
        );
    } else {
        require_live(db, &task)?;
        verified_owner(db, &paths, &attempt)?;
    }
    Ok(true)
}

fn linked_binding(db: &Connection, claim: &str) -> Result<Option<String>> {
    if !links_installed(db)? {
        return Ok(None);
    }
    // A link must already own its parked place. Restore may establish a new
    // parking proof only for an ordinary, unlinked claim.
    db.query_row(
        "SELECT (SELECT json_object('place',pc.proof,'link',b.link_id,'proposal',b.proposal_id,
                    'checkpoint',b.checkpoint_hash,'round',b.round_id,'request',b.request_id,
                    'verdict',b.verdict,'cleared',b.cleared,'version',b.live_version,
                    'child',b.successor_task_id,'state',b.disposition,'reservation',l.consumed_attempt_id)
            FROM target_parking_sources b JOIN parked_claims pc
              ON pc.task_id=b.task_id AND pc.attempt_id=b.attempt_id AND pc.id=c.id
            JOIN target_operations op ON op.operation_id=b.link_id AND op.state='applied'
            WHERE b.link_id=l.link_id AND b.task_id=c.task_id AND b.attempt_id=c.attempt_id
              AND NOT EXISTS(SELECT 1 FROM occupied_claims WHERE task_id=b.task_id))
         FROM claims c JOIN target_links l ON l.source_task_id=c.task_id
         WHERE c.id=?1 AND l.disposition!='retired'",
        [claim],
        |r| r.get::<_, Option<String>>(0),
    )
    .optional()?
    .map(|proof| proof.context(HOLD))
    .transpose()
}

pub(crate) fn parked(db: &Connection, claim: &str) -> Result<String> {
    let linked = linked_binding(db, claim)?;
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    let (attempt, task, generation, proof, source): (String,String,String,String,String) = db.query_row(
        &format!(
            "SELECT a.id,t.id,o.generation,place.proof,
            json_object('task_id',t.id,'attempt_id',a.id,'base_revision',a.base_revision,
                'workspace_mode','isolated_worktree','workspace_identity',c.repository_identity,
                'candidate',json_object('snapshot_id',s.snapshot_id,'manifest_hash',s.candidate_hash,
                    'candidate_head',o.head))
         FROM claims c
         JOIN attempts a ON a.id=c.attempt_id AND a.task_id=c.task_id JOIN tasks t ON t.id=a.task_id
         JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=t.id AND o.state='owned'
         JOIN parkable_claims place ON place.id=c.id AND place.generation=o.generation
           AND (c.parked_generation IS NULL OR c.parked_generation=place.proof)
         JOIN sealed_local_candidates s ON s.attempt_id=a.id
           AND s.snapshot_id=json_extract(place.proof,'$[3]') AND s.candidate_hash=json_extract(place.proof,'$[4]')
         WHERE c.id=?1 AND c.state='running' AND (json_extract(?2,'$.place')=place.proof OR
           (?2 IS NULL AND s.candidate_hash=a.candidate_hash AND (t.lifecycle='awaiting_review' OR
           (t.lifecycle='done' AND a.status='done' AND {accepted}
             AND EXISTS(SELECT 1 FROM snapshots accepted WHERE accepted.id=a.accepted_snapshot_id
               AND accepted.attempt_id=a.id AND accepted.complete=1 AND accepted.workspace_id=o.workspace_id
               AND accepted.manifest_hash=s.candidate_hash AND accepted.candidate_head=o.head)))))
         AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
         AND NOT EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=t.id AND state IN ('opening','open','unknown'))"
        ),
        params![claim, linked], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    require_live(db, &task)?;
    for (reason, sql) in crate::operations::REWORK_PARENT_FENCES {
        ensure!(
            !db.query_row(sql, [&attempt], |r| r.get::<_, bool>(0))?,
            "{reason}"
        );
    }
    let paths = paths_for(db)?;
    let owner = verified_owner(db, &paths, &attempt)?;
    crate::workflow::progression::checked_source(
        db,
        &serde_json::from_str(&source)?,
        &paths.artifacts,
        false,
    )?;
    setup::exclusions(db, &attempt)?;
    let actors = delivery::target::settlement::parking_evidence(db, &task, false)?;
    let physical = json_hash(&(
        claim,
        attempt,
        task,
        generation,
        owner.proof,
        owner.head,
        actors,
        proof,
        source,
    ))?;
    if let Some(binding) = linked {
        ensure!(linked_binding(db, claim)?.as_ref() == Some(&binding), HOLD);
        return json_hash(&(physical, binding));
    }
    Ok(physical)
}

pub(crate) fn restore(db: &Connection, paths: &InstancePaths) -> Result<()> {
    let tasks = db
        .prepare("SELECT DISTINCT task_id FROM task_branch_owners")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for task in tasks {
        if absent(&intent_path(paths, &task)?)? {
            continue;
        }
        db.execute_batch("SAVEPOINT reconcile_retirement")?;
        if reconcile(db, paths, &task).is_err() {
            db.execute_batch("ROLLBACK TO reconcile_retirement")?;
        }
        db.execute_batch("RELEASE reconcile_retirement")?;
    }
    Ok(())
}

fn displaced_identity(root: &Path, admin: &Path) -> Result<String> {
    let mut files = Vec::new();
    for path in [
        root.to_owned(),
        admin.to_owned(),
        root.join(".git"),
        admin.join("gitdir"),
        admin.join("commondir"),
        admin.join("agentpane-owner"),
        admin.join("agentpane-attached"),
        admin.join("HEAD"),
    ] {
        files.push(ownership::Entry::inspect(
            &path,
            true,
            Instant::now() + Duration::from_secs(2),
        )?);
    }
    json_hash(&files)
}

pub(crate) fn capture_reference(db: &Connection, entry: &mut Value) -> Result<()> {
    if entry["generation"].is_null() {
        return Ok(());
    }
    if entry["physical"].is_null() {
        ensure!(entry["owner_state"] == "reserved", HOLD);
        return Ok(());
    }
    let paths = paths_for(db)?;
    let path = entry["path"].as_str().context(HOLD)?;
    let task = entry["task"].as_str().context(HOLD)?;
    if let Some(plan) = saved(&paths, task)? {
        let key = plan.key()?;
        verify_complete(db, &paths, &plan, &key)?;
        ensure!(reference(db, path)?, HOLD);
        entry["retired"] = key.into();
    } else {
        let owner = verified_owner(db, &paths, entry["attempt_id"].as_str().context(HOLD)?)?;
        let identity = displaced_identity(&owner.repo.root, &owner.admin)?;
        entry["identity"] = identity.into();
        entry["admin"] = json!(owner.admin);
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn cleanup_binds_the_reviewed_lock_and_resumes_after_removing_it() -> Result<()> {
    let (root, app, ..) = crate::server::web_operation_tests::server_test_application();
    let project = crate::server::web_operation_tests::server_test_repository(&root, 1);
    let paths = &app.paths;
    let copy = paths.artifacts.join("worktrees/copy");
    super::create_detached_worktree(&project, &copy, &project.head)?;
    let admin = super::linked_admin(&copy, &project.common_directory)?;
    let lock = admin.join("locked");
    let review = || -> Result<CopyPlan> {
        let entries = frozen(&copy, &admin, true)?;
        let unexpected = Vec::new();
        Ok(CopyPlan {
            attempt: "copy".into(),
            generation: "generation".into(),
            physical: String::new(),
            proof: String::new(),
            root: copy.clone(),
            admin: admin.clone(),
            head: project.head.clone(),
            branch: String::new(),
            inventory: json_hash(&(&entries, &unexpected))?,
            count: entries.len(),
            unexpected,
            entries,
        })
    };
    let start = Progress::default();

    let locked = review()?;
    locked.check_lock(&start)?;
    super::command(
        &project.root,
        &["worktree", "unlock", copy.to_str().context(HOLD)?],
    )?;
    assert!(locked.check_lock(&start).is_err());
    let unlocked = review()?;
    unlocked.check_lock(&start)?;
    super::lock_managed_worktree(&project, &copy)?;
    assert!(unlocked.check_lock(&start).is_err());
    assert!(copy.join("file-0").exists() && lock.exists());

    // The process stopped after deleting the lock but before recording it.
    let plan = review()?;
    plan.check_lock(&start)?;
    let next = plan
        .entries
        .iter()
        .position(|item| item.entry.path == lock)
        .context(HOLD)?;
    for item in &plan.entries[..=next] {
        item.unlink(Instant::now() + Duration::from_secs(5))?;
    }
    directory(paths, true)?;
    let interrupted = Progress {
        plan: "plan".into(),
        next,
        intent: true,
        ..Default::default()
    };
    save(&plan.record(paths)?, &interrupted)?;
    let runtime = Runtime::default();
    let position = plan.remaining(plan.progress(paths, "plan")?, &runtime)?;
    plan.check_lock(&position)?;
    plan.remove(paths, "plan", &position, None, &runtime)?;
    assert!(absent(&copy)? && absent(&admin)?);

    fs::remove_dir(&paths.socket_dir)?;
    drop(app);
    fs::remove_dir_all(root)?;
    Ok(())
}

pub(crate) fn verify_displaced(paths: &InstancePaths, entry: &Value) -> Result<()> {
    let root = Path::new(entry["path"].as_str().context(HOLD)?);
    if let Some(key) = entry["retired"].as_str() {
        let plan = saved(paths, entry["task"].as_str().context(HOLD)?)?.context(HOLD)?;
        ensure!(plan.key()? == key, HOLD);
        let copy = plan
            .copies
            .iter()
            .find(|c| {
                c.root == root
                    && entry["generation"] == c.generation
                    && entry["physical"] == c.physical
                    && entry["attempt_id"] == c.attempt
            })
            .context(HOLD)?;
        ensure!(
            copy.progress(paths, key)?.complete && absent(root)? && absent(&copy.admin)?,
            HOLD
        );
        ownership::retained_generation(paths, root, &copy.proof)?;
    } else if let Some(identity) = entry["identity"].as_str() {
        let admin = Path::new(entry["admin"].as_str().context(HOLD)?);
        ensure!(displaced_identity(root, admin)? == identity, HOLD);
    } else {
        ensure!(
            root.is_dir() && (entry["generation"].is_null() || entry["physical"].is_null()),
            HOLD
        );
    }
    Ok(())
}
