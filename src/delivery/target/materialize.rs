use super::{
    model::{Change, Checkpoint, Comparison, Observation, Remote, Replay, Revision},
    notice, tree, verify,
    wire::{Decision, Receipt, ReplayKind},
};
use crate::{
    config::InstancePaths,
    delivery::{self, journal, Scratch},
    snapshot::{self, comparison::delivery as publication, SnapshotEntry, SnapshotManifest},
    store::{json_hash, Store},
    workspace::{self, branch, reservation, setup},
};
use anyhow::{ensure, Context, Result};
use nix::{dir::Dir, errno::Errno, fcntl::OFlag, sys::stat::Mode};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) mod activation;
mod policy;

#[cfg(test)]
mod tests;

const CHANGED: &str = "The task or workspace changed. Keep both copies and review recovery.";
const DIRECTORY: OFlag = OFlag::O_DIRECTORY
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);

#[derive(Serialize)]
pub(crate) struct Request<'a> {
    pub link_id: &'a str,
    pub point: &'a Checkpoint,
    pub comparison: &'a Comparison,
    pub steps: &'a [Replay],
    pub tree: &'a str,
    pub task_id: &'a str,
    pub attempt_id: &'a str,
    pub workspace_id: &'a str,
    pub workspace_generation: &'a str,
    pub branch_generation: &'a str,
    pub setup_binding: &'a str,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intent {
    binding: String,
    storage: String,
    root_id: Directory,
    storage_id: Directory,
    before: String,
    after: String,
    #[serde(default, skip_serializing_if = "policy::Overlay::is_empty")]
    policy: policy::Overlay,
    files: BTreeMap<String, Edit>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    old: Option<Proof>,
    new: Option<Proof>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Directory {
    device: u64,
    inode: u64,
}

impl Directory {
    fn read(path: &Path) -> Result<Self> {
        let metadata = path.symlink_metadata()?;
        ensure!(metadata.is_dir() && path.canonicalize()? == path, CHANGED);
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    fn open(&self, path: &Path) -> Result<Dir> {
        let dir = Dir::open(path, DIRECTORY, Mode::empty())?;
        let stat = nix::sys::stat::fstat(dir.as_raw_fd())?;
        ensure!(
            stat.st_dev as u64 == self.device
                && stat.st_ino == self.inode
                && Self::read(path)? == *self,
            CHANGED
        );
        Ok(dir)
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Proof {
    device: u64,
    inode: u64,
    mode: u32,
    hash: String,
}

pub(crate) enum State {
    Prepared,
    Applied {
        manifest_hash: String,
        changes: Vec<Change>,
        conflicts: Vec<String>,
        remaining: Vec<Revision>,
    },
    Interrupted,
}

struct Session<'a> {
    paths: &'a InstancePaths,
    request: &'a Request<'a>,
    reader: Store,
    replay: tree::Replayed,
    comparison: Option<tree::Checkout>,
    root: PathBuf,
    scratch: Scratch,
}

impl<'a> Session<'a> {
    fn open(
        paths: &'a InstancePaths,
        request: &'a Request<'a>,
        remote: Option<&Remote>,
    ) -> Result<(Self, policy::Overlay)> {
        let point = request.point;
        ensure!(
            remote == point.target.remote.as_ref()
                && remote.is_none_or(|r| {
                    matches!(&r.target, Observation::Commit(id) if id == &point.target.local)
                        && !matches!(r.head, Observation::Unknown)
                })
                && request.task_id != point.source.task_id
                && request.attempt_id != point.source.attempt_id
                && request.workspace_id != point.source.workspace_id,
            CHANGED
        );
        let reader = Store::open_current_readonly(&paths.database)?;
        let root = paths.artifacts.join("worktrees").join(request.attempt_id);
        let comparison = if point.combined_tree.is_some() {
            Some(tree::checkout(paths, point, request.comparison)?)
        } else {
            ensure!(tree::compare(paths, point)? == *request.comparison, CHANGED);
            None
        };
        let replay = tree::replay(paths, point, request.comparison)?;
        ensure!(
            replay.checkpoint_hash == point.identity()?
                && replay.steps == request.steps
                && replay.tree == request.tree,
            CHANGED
        );
        let scratch = paths.artifacts.join(format!("inspect-{}", Uuid::new_v4()));
        journal::directory(&scratch)?;
        let scratch = Scratch(scratch);
        journal::directory(&scratch.0.join("home"))?;
        let session = Self {
            paths,
            request,
            reader,
            replay,
            comparison,
            root,
            scratch,
        };
        let policy = session.check()?;
        Ok((session, policy))
    }

    fn check_link(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        let r = self.request;
        activation::permission(tx, r.attempt_id)?;
        activation::allowance(tx, r.attempt_id)?;
        activation::remote_access(tx, r.point)?;
        ensure!(
            !crate::workflow::start::workspace_held(tx, r.attempt_id, r.workspace_id)?,
            CHANGED
        );
        let point = r.point;
        let s = &point.source;
        let raw: String = tx.query_row(
            "SELECT o.result_json FROM target_links l
             JOIN target_operations o ON o.operation_id=l.link_id
             JOIN task_branch_owners b ON b.attempt_id=l.consumed_attempt_id
             WHERE l.link_id=?1 AND l.source_task_id=?2 AND l.successor_task_id=?3
               AND l.disposition='consumed' AND l.consumed_attempt_id=?4
               AND b.workspace_id=?5 AND b.generation=?6 AND b.state='owned'",
            params![
                r.link_id,
                s.task_id,
                r.task_id,
                r.attempt_id,
                r.workspace_id,
                r.branch_generation
            ],
            |row| row.get(0),
        )?;
        let Decision::Link {
            replay,
            revisions,
            changed_scope,
            ..
        } = Receipt::read(&raw)?.request.decision
        else {
            anyhow::bail!(CHANGED);
        };
        ensure!(
            super::retained_source(tx, point)?
                && (changed_scope || r.comparison.affected_inputs.is_empty())
                && super::successor::published::acknowledged(point, changed_scope, &revisions)
                && revisions
                    .iter()
                    .eq(r.comparison.original.iter().map(|v| &v.commit))
                && (replay == ReplayKind::Repair) == self.replay.repair.is_some()
                && (replay != ReplayKind::Unpublished
                    || (s.accepted_snapshot_id.is_none()
                        && point
                            .target
                            .remote
                            .as_ref()
                            .is_none_or(|v| v.head == Observation::Absent)))
                && reservation::input(tx, &s.task_id)?
                    .as_ref()
                    .map(json_hash)
                    .transpose()?
                    == point.selected_input_hash
                && reservation::input(tx, r.task_id)?.is_none()
                && reservation::replay_binding(tx, r.attempt_id)?.as_deref()
                    == Some(r.setup_binding)
                && delivery::generation(tx, r.attempt_id, false)? == r.workspace_generation
                && delivery::generation(tx, &s.attempt_id, false)? == s.workspace_generation,
            CHANGED
        );
        Ok(())
    }

    fn check(&self) -> Result<policy::Overlay> {
        let r = self.request;
        let point = r.point;
        let s = &point.source;
        let db = self.reader.lock()?;
        let tx = db.unchecked_transaction()?;
        self.check_link(&tx)?;
        reservation::require_source(&tx, r.task_id, &point.target.local)?;
        setup::require_pinned_ready(&tx, &s.attempt_id)?;
        setup::require_pinned_ready(&tx, r.attempt_id)?;
        let owner = branch::prepare_acceptance(&tx, r.attempt_id)?.context(CHANGED)?;
        let source = branch::Owner::for_round(&tx, &s.attempt_id, None)?;
        source.verify()?;
        delivery::round::check_marker(&tx, &s.attempt_id, &source.admin)?;
        let project: String = tx.query_row(
            "SELECT project_id FROM tasks WHERE id=?1",
            [r.task_id],
            |row| row.get(0),
        )?;
        let registration = delivery::repositories(&tx, &project)?;
        let policy = reservation::commit_key(&tx, &s.task_id)?;
        let unavailable = json_hash(&("unavailable", policy, &registration.config_hash))?;
        if point.configuration_hash == unavailable {
            ensure!(point.checks.is_empty(), CHANGED);
        } else {
            let checkout = self.comparison.as_ref().context(CHANGED)?;
            let plan = verify::inspect(&tx, s, checkout.files())?;
            ensure!(
                plan.configuration_hash == point.configuration_hash && plan.checks == point.checks,
                CHANGED
            );
        }
        ensure!(
            registration.registration == point.target.registration
                && registration.repo.identity == owner.repo.identity
                && !self.paths.artifacts.starts_with(&registration.repo.root)
                && source.repo.identity == owner.repo.identity
                && source.task == s.task_id
                && source.head == s.head
                && owner.task == r.task_id
                && owner.head == point.target.local
                && owner.repo.root == self.root
                && !self.root.starts_with(&source.repo.root)
                && !source.repo.root.starts_with(&self.root)
                && workspace::index_matches_base(&self.root, &owner.head)?
                && workspace::index_matches_base(&source.repo.root, &s.head)?,
            CHANGED
        );
        let raw: String = tx.query_row(
            "SELECT manifest_json FROM snapshots WHERE id=?1 AND attempt_id=?2 AND complete=1",
            [&s.snapshot_id, &s.attempt_id],
            |row| row.get(0),
        )?;
        let manifest = serde_json::from_str(&raw)?;
        snapshot::verify_saved(
            &manifest,
            &s.candidate_hash,
            &self.paths.artifacts.join("snapshots").join(&s.snapshot_id),
            None,
        )?;
        ensure!(
            json_hash(&manifest)? == s.candidate_hash
                && snapshot::verify_materialized(&manifest, &source.repo.root)?,
            CHANGED
        );
        let overlay = policy::verify(
            self,
            &tx,
            &source.repo.root,
            &manifest,
            &registration.repo.root,
        )?;
        let (local, head) = notice::identity(
            &source.repo,
            &self.scratch.0,
            &point.git_hash,
            &point.target.branch,
            &s.task_id,
        )?;
        ensure!(local == point.target.local && head == s.head, CHANGED);
        tx.commit()?;
        let fresh = db.unchecked_transaction()?;
        self.check_link(&fresh)?;
        fresh.commit()?;
        Ok(overlay)
    }

    fn capture(&self) -> Result<(SnapshotManifest, String)> {
        let (manifest, hash) = snapshot::capture_task(
            &self.reader,
            self.request.attempt_id,
            &self.root,
            &self.scratch.0.join(Uuid::new_v4().to_string()),
        )?;
        ensure!(
            manifest.candidate_head == self.request.point.target.local
                && manifest
                    .entries
                    .iter()
                    .all(|e| e.deleted || e.kind == "file"),
            CHANGED
        );
        Ok((manifest, hash))
    }

    fn lock(&self) -> Result<publication::DeliveryLock> {
        let owner = branch::Owner::for_round(&*self.reader.lock()?, self.request.attempt_id, None)?;
        publication::repository_lock(&owner.repo.common_directory)
    }
}

fn replay_path(path: &str) -> bool {
    delivery::safe_path(path)
        && !path.to_ascii_lowercase().split('/').any(|part| {
            matches!(
                part,
                ".agentpane"
                    | ".agentpane-snapshot-meta"
                    | ".gitmodules"
                    | ".gitattributes"
                    | ".gitignore"
            )
        })
}

fn scope(
    changes: &[Change],
    excluded: &setup::Exclusions,
) -> Result<BTreeMap<String, (bool, bool)>> {
    let mut paths = BTreeMap::new();
    let mut folded = std::collections::BTreeSet::new();
    let mut add = |path: &str, old, new| -> Result<()> {
        let key = path.to_ascii_lowercase();
        ensure!(
            replay_path(path)
                && !key.split('/').any(|part| matches!(
                    part,
                    ".codex"
                        | ".agents"
                        | ".claude"
                        | "agents.md"
                        | "agents.override.md"
                        | "claude.md"
                ))
                && !excluded.paths.iter().any(|p| p.eq_ignore_ascii_case(path))
                && folded.insert(key),
            CHANGED
        );
        excluded.check(path.as_bytes())?;
        paths.insert(path.to_owned(), (old, new));
        Ok(())
    };
    for change in changes {
        if let Some(previous) = &change.previous_path {
            add(previous, true, false)?;
        }
        add(
            &change.path,
            change.previous_path.is_none() && change.before.is_some(),
            change.after.is_some(),
        )?;
    }
    Ok(paths)
}

impl Proof {
    fn read(path: &Path) -> Result<Self> {
        let meta = path.symlink_metadata()?;
        let bytes = delivery::regular(path, snapshot::FILE_LIMIT)?;
        let now = path.symlink_metadata()?;
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.dev() == now.dev()
                && meta.ino() == now.ino()
                && meta.mode() == now.mode()
                && meta.ctime() == now.ctime()
                && meta.ctime_nsec() == now.ctime_nsec(),
            CHANGED
        );
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            mode: meta.mode(),
            hash: delivery::digest(&bytes),
        })
    }
}

fn matches_file(path: &Path, expected: Option<&Proof>) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => match expected {
            Some(proof) => Ok(Proof::read(path)? == *proof),
            None => Ok(false),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(expected.is_none()),
        Err(e) => Err(e.into()),
    }
}

fn stage(
    root: &Path,
    export: &Path,
    storage: &Path,
    excluded: &setup::Exclusions,
    changes: &[Change],
    manifest: &mut SnapshotManifest,
) -> Result<BTreeMap<String, Edit>> {
    let mut edits = BTreeMap::new();
    for (i, (path, (old, new))) in scope(changes, excluded)?.into_iter().enumerate() {
        let current = root.join(&path);
        let old = old.then(|| Proof::read(&current)).transpose()?;
        let entry = manifest.entries.iter().find(|entry| entry.path == path);
        ensure!(
            match (&old, entry) {
                (Some(proof), Some(entry)) =>
                    entry.hash.as_ref() == Some(&proof.hash) && entry.mode == proof.mode,
                (None, None) => matches_file(&current, None)?,
                _ => false,
            },
            CHANGED
        );
        if let Some(entry) = entry {
            manifest.total_bytes -= entry.bytes;
        }
        manifest.entries.retain(|entry| entry.path != path);
        let mut entry = SnapshotEntry {
            path: path.clone(),
            kind: "deleted".into(),
            hash: None,
            mode: 0,
            bytes: 0,
            symlink_target: None,
            deleted: true,
        };
        let new = if new {
            let source = export.join(&path);
            let bytes = delivery::regular(&source, snapshot::FILE_LIMIT)?;
            excluded.check_file(&path, &bytes)?;
            let mode = source.symlink_metadata()?.mode() & 0o755;
            let staged = storage.join(format!("new-{i}"));
            let mut file = File::create_new(&staged)?;
            file.write_all(&bytes)?;
            file.set_permissions(fs::Permissions::from_mode(mode))?;
            file.sync_all()?;
            let proof = Proof::read(&staged)?;
            entry.deleted = false;
            entry.kind = "file".into();
            entry.hash = Some(proof.hash.clone());
            entry.mode = proof.mode;
            entry.bytes = bytes.len() as u64;
            manifest.total_bytes += entry.bytes;
            Some(proof)
        } else {
            None
        };
        manifest.entries.push(entry);
        edits.insert(path, Edit { old, new });
    }
    manifest.entries.sort_by(|a, b| a.path.cmp(&b.path));
    ensure!(manifest.total_bytes <= snapshot::SNAPSHOT_LIMIT, CHANGED);
    File::open(storage)?.sync_all()?;
    Ok(edits)
}

// Persist this intent and its digest with the consumed link before calling apply.
// Staged inodes distinguish an interrupted publication from an unrelated identical edit.
pub(crate) fn prepare(
    paths: &InstancePaths,
    request: &Request,
    remote: Option<&Remote>,
) -> Result<Intent> {
    let (session, policy) = Session::open(paths, request, remote)?;
    let (mut manifest, before) = session.capture()?;
    policy.verify_base(&session, &manifest)?;
    let changes = policy.task_changes(&session.replay.changes)?;
    let export = match (&session.replay.checkout, &session.replay.repair) {
        (Some(checkout), None) => checkout.files(),
        (None, Some(repair)) => repair.files(),
        _ => anyhow::bail!(CHANGED),
    };
    let storage = Uuid::new_v4().to_string();
    let dir = paths.artifacts.join(format!("replay-{storage}"));
    journal::directory(&dir)?;
    let mut guard = Scratch(dir);
    let excluded = setup::exclusions(&*session.reader.lock()?, request.attempt_id)?;
    let files = stage(
        &session.root,
        export,
        &guard.0,
        &excluded,
        &changes,
        &mut manifest,
    )?;
    session.replay.verify_tree(request.tree, &manifest)?;
    ensure!(session.check()? == policy, CHANGED);
    let intent = Intent {
        binding: json_hash(request)?,
        root_id: Directory::read(&session.root)?,
        storage_id: Directory::read(&guard.0)?,
        storage,
        before,
        after: json_hash(&manifest)?,
        policy,
        files,
    };
    guard.0.clear();
    Ok(intent)
}

impl Intent {
    pub(crate) fn task_changes(&self, changes: &[Change]) -> Result<Vec<Change>> {
        self.policy.task_changes(changes)
    }

    pub(crate) fn require_binding(&self, request: &Request<'_>, digest: &str) -> Result<()> {
        ensure!(
            json_hash(self)? == digest
                && self.binding == json_hash(request)?
                && Uuid::parse_str(&self.storage)?.to_string() == self.storage,
            CHANGED
        );
        Ok(())
    }

    fn directory(&self, session: &Session, digest: &str) -> Result<PathBuf> {
        let r = session.request;
        self.require_binding(r, digest)?;
        let db = session.reader.lock()?;
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM target_materializations WHERE link_id=?1 AND attempt_id=?2
                 AND workspace_id=?3 AND tree_oid=?4 AND intent_hash=?5 AND result_json IS NULL)",
                params![r.link_id, r.attempt_id, r.workspace_id, r.tree, digest],
                |row| row.get::<_, bool>(0),
            )?,
            CHANGED
        );
        let excluded = setup::exclusions(&db, r.attempt_id)?;
        drop(db);
        let expected = scope(&self.task_changes(&session.replay.changes)?, &excluded)?;
        ensure!(
            expected.len() == self.files.len()
                && self.files.iter().all(|(path, edit)| {
                    expected.get(path) == Some(&(edit.old.is_some(), edit.new.is_some()))
                }),
            CHANGED
        );
        let dir = session
            .paths
            .artifacts
            .join(format!("replay-{}", self.storage));
        ensure!(
            Directory::read(&dir)? == self.storage_id
                && Directory::read(&session.root)? == self.root_id,
            CHANGED
        );
        Ok(dir)
    }

    fn matches(&self, root: &Path, storage: &Path, applied: bool) -> Result<bool> {
        for (i, (path, edit)) in self.files.iter().enumerate() {
            let (current, saved, staged) = if applied {
                (edit.new.as_ref(), edit.old.as_ref(), None)
            } else {
                (edit.old.as_ref(), None, edit.new.as_ref())
            };
            if !matches_file(&root.join(path), current)?
                || !matches_file(&storage.join(format!("old-{i}")), saved)?
                || !matches_file(&storage.join(format!("new-{i}")), staged)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn inspect(&self, session: &Session, storage: &Path) -> Result<State> {
        let (manifest, hash) = session.capture()?;
        let result = if hash == self.after && self.matches(&session.root, storage, true)? {
            session
                .replay
                .verify_tree(session.request.tree, &manifest)?;
            State::Applied {
                manifest_hash: hash,
                changes: self.task_changes(&session.replay.changes)?,
                conflicts: session
                    .replay
                    .steps
                    .last()
                    .context(CHANGED)?
                    .conflicts
                    .clone(),
                remaining: session
                    .replay
                    .repair
                    .as_ref()
                    .map(|r| r.remaining.clone())
                    .unwrap_or_default(),
            }
        } else if hash == self.before && self.matches(&session.root, storage, false)? {
            self.policy.verify_base(session, &manifest)?;
            State::Prepared
        } else {
            State::Interrupted
        };
        ensure!(session.check()? == self.policy, CHANGED);
        ensure!(
            snapshot::verify_materialized(&manifest, &session.root)?,
            CHANGED
        );
        Ok(result)
    }
}

pub(crate) fn recover(
    paths: &InstancePaths,
    request: &Request,
    remote: Option<&Remote>,
    intent: &Intent,
    digest: &str,
) -> Result<State> {
    let (session, policy) = Session::open(paths, request, remote)?;
    ensure!(policy == intent.policy, CHANGED);
    let _lock = session.lock()?;
    intent.inspect(&session, &intent.directory(&session, digest)?)
}

pub(crate) fn apply(
    paths: &InstancePaths,
    request: &Request,
    remote: Option<&Remote>,
    intent: &Intent,
    digest: &str,
) -> Result<State> {
    let (session, policy) = Session::open(paths, request, remote)?;
    ensure!(policy == intent.policy, CHANGED);
    let _lock = session.lock()?;
    let storage = intent.directory(&session, digest)?;
    match intent.inspect(&session, &storage)? {
        State::Prepared => {}
        other => return Ok(other),
    }
    let saved = intent.storage_id.open(&storage)?;
    for (i, (path, edit)) in intent.files.iter().enumerate() {
        let parent = intent.root_id.open(&session.root)?;
        publish(parent, &session.root, &storage, &saved, i, path, edit)?;
    }
    intent.inspect(&session, &storage)
}

fn publish(
    mut parent: Dir,
    root: &Path,
    storage: &Path,
    saved: &Dir,
    i: usize,
    path: &str,
    edit: &Edit,
) -> Result<()> {
    let mut parts = path.split('/');
    let name = parts.next_back().context(CHANGED)?;
    for part in parts {
        let fd = Some(parent.as_raw_fd());
        parent = match Dir::openat(fd, part, DIRECTORY, Mode::empty()) {
            Err(Errno::ENOENT) if edit.old.is_none() => {
                nix::sys::stat::mkdirat(fd, part, Mode::S_IRWXU)?;
                nix::unistd::fsync(parent.as_raw_fd())?;
                Dir::openat(fd, part, DIRECTORY, Mode::empty())?
            }
            other => other?,
        };
    }
    let current = root.join(path);
    let directory = current.parent().context(CHANGED)?;
    let pinned = nix::sys::stat::fstat(parent.as_raw_fd())?;
    let attached = || -> Result<bool> {
        let id = Directory::read(directory)?;
        Ok(id.device == pinned.st_dev as u64 && id.inode == pinned.st_ino)
    };
    ensure!(
        attached()? && matches_file(&current, edit.old.as_ref())?,
        CHANGED
    );
    if let Some(old) = &edit.old {
        let backup = format!("old-{i}");
        publication::move_exclusive(&parent, name, saved, &backup)?;
        ensure!(matches_file(&storage.join(backup), Some(old))?, CHANGED);
    }
    if let Some(new) = &edit.new {
        let staged = format!("new-{i}");
        ensure!(
            matches_file(&storage.join(&staged), Some(new))? && attached()?,
            CHANGED
        );
        publication::move_exclusive(saved, &staged, &parent, name)?;
    }
    ensure!(matches_file(&current, edit.new.as_ref())?, CHANGED);
    Ok(())
}
