//! Read-only desktop comparisons. The saved inventory supplies every path,
//! including deletions. Never recapture the live worktree for display.
use super::{SnapshotEntry, SnapshotManifest};
use crate::{store::Store, workspace};
use anyhow::{ensure, Context, Result};
use nix::{dir::Dir, fcntl::OFlag, sys::stat::Mode};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const TEXT_LIMIT: u64 = 512 * 1024;

#[cfg(test)]
mod tests;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    task_id: String,
    attempt_id: String,
    snapshot_id: String,
    candidate_hash: String,
    index: Option<usize>,
}

// Single agent keeps its candidate on acceptance. TRIP freezes a separate
// accepted snapshot and older TRIP attempts have no workflow_run_bindings row.
const CURRENT: &str = "
    SELECT s.manifest_json, p.repository_identity, a.base_revision,
           b.id, b.manifest_hash, b.manifest_json,
           CASE WHEN a.parent_attempt_id IS NULL AND COALESCE(run.family,'trip')='trip'
                     AND json_extract(w.policy_json,'$.kind')='activated_project'
                     AND b.id IS NULL THEN w.policy_json END
    FROM tasks t JOIN projects p ON p.id=t.project_id
    JOIN attempts a ON a.task_id=t.id
    JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
    JOIN snapshots s ON s.workspace_id=w.id AND s.attempt_id=a.id
    LEFT JOIN workflow_run_bindings run ON run.attempt_id=a.id
    LEFT JOIN task_workflow_selections sel ON sel.task_id=t.id
    LEFT JOIN snapshots b ON b.id=json_extract(w.policy_json,'$.baseline_snapshot_id')
       AND b.kind='baseline' AND b.complete=1
       AND b.attempt_id IN (SELECT id FROM attempts WHERE task_id=t.id)
    WHERE t.id=?1 AND a.id=?2 AND s.id=?3 AND s.manifest_hash=?4 AND s.complete=1
      AND s.manifest_hash=a.candidate_hash AND s.original_base=a.base_revision
      AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
      AND COALESCE(sel.workspace_mode,'isolated_worktree')=COALESCE(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')
      AND ((sel.workspace_mode='main_checkout' AND b.id IS NOT NULL)
           OR (COALESCE(sel.workspace_mode,'isolated_worktree')='isolated_worktree'
               AND json_extract(w.policy_json,'$.baseline_snapshot_id') IS NULL))
      AND CASE WHEN run.family='single_agent' THEN
          s.kind='candidate' AND (a.accepted_snapshot_id IS NULL OR a.accepted_snapshot_id=s.id)
          AND s.id=(SELECT r.snapshot_id FROM workflow_result_bindings r
              WHERE r.attempt_id=a.id AND r.candidate_hash=s.manifest_hash AND r.state!='superseded'
                AND r.id=(SELECT id FROM workflow_result_bindings WHERE attempt_id=a.id
                          ORDER BY created_at DESC,rowid DESC LIMIT 1))
          WHEN a.accepted_snapshot_id IS NOT NULL THEN
              s.kind='accepted' AND s.id=a.accepted_snapshot_id
          ELSE s.kind='candidate' END";

fn manifest(id: &str, raw: &str, hash: &str, repository: &str) -> Result<SnapshotManifest> {
    let saved: SnapshotManifest = serde_json::from_str(raw)?;
    ensure!(
        uuid::Uuid::parse_str(id)?.to_string() == id
            && saved.schema == 2
            && saved.repository_identity == repository
            && crate::store::json_hash(&saved)? == hash
            && saved
                .entries
                .windows(2)
                .all(|pair| pair[0].path < pair[1].path),
        "Invalid saved inventory"
    );
    Ok(saved)
}

pub(crate) fn read(store: &Store, artifacts: &Path, request: Request) -> Result<Value> {
    let args = params![
        request.task_id,
        request.attempt_id,
        request.snapshot_id,
        request.candidate_hash
    ];
    let (raw, repository, base, original, policy) =
        store.lock()?.query_row(CURRENT, args, |row| {
            let original = match row.get::<_, Option<String>>(3)? {
                Some(id) => Some((id, row.get::<_, String>(4)?, row.get::<_, String>(5)?)),
                None => None,
            };
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                original,
                row.get::<_, Option<String>>(6)?,
            ))
        })?;
    let candidate = manifest(
        &request.snapshot_id,
        &raw,
        &request.candidate_hash,
        &repository,
    )?;
    ensure!(candidate.original_base == base, "Incorrect attempt base");
    let mut response = serde_json::to_value(&request)?;
    let baseline;
    let changes = if let Some((id, hash, raw)) = original {
        ensure!(
            candidate.baseline_snapshot_id.as_deref() == Some(id.as_str()),
            "Incorrect baseline"
        );
        baseline = manifest(&id, &raw, &hash, &repository)?;
        response["baseline"] = json!(id);
        main_changes(&baseline, &candidate, request.index)?
    } else {
        ensure!(candidate.baseline_snapshot_id.is_none(), "Missing baseline");
        response["baseline"] = json!(base);
        let mut changes = isolated_changes(&candidate, request.index)?;
        if let Some(policy) = policy.as_deref() {
            identify_setup_files(&mut changes, policy);
        }
        changes
    };
    if request.index.is_some() {
        let change = changes.first().context("No such change")?;
        response["file"] = serde_json::to_value(change)?;
        response["content"] = change.content(artifacts, &request.snapshot_id)?;
    } else {
        response["files"] = serde_json::to_value(changes)?;
    }
    // The store lock is released during filesystem and Git reads.
    ensure!(
        store
            .lock()?
            .query_row(CURRENT, args, |row| row.get::<_, Option<String>>(6))?
            == policy,
        "Candidate changed"
    );
    Ok(response)
}

// Keep every Git difference. Only additions that match the original preparation
// can be grouped. Reauthorized or inherited guidance may include task edits.
fn identify_setup_files(changes: &mut [Change<'_>], policy: &str) {
    let Ok(policy) = crate::trip::validate_materialized_policy(policy) else {
        return;
    };
    let original = [
        "guidance_reauthorizations",
        "rework_guidance_sources",
        "migration_guidance",
    ]
    .iter()
    .all(|key| policy.get(*key).is_none());
    for change in changes {
        let Some(expected) = policy["files"].get(change.path).and_then(Value::as_str) else {
            continue;
        };
        let unchanged = original
            && change.before_mode.is_none()
            && change.after_mode == Some(0o100644)
            && change.after.is_some_and(|entry| {
                entry.kind == "file" && entry.hash.as_deref() == Some(expected)
            });
        change.setup = Some(if unchanged { "unchanged" } else { "review" });
    }
}

#[derive(Serialize)]
struct Change<'a> {
    index: usize,
    path: &'a str,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<&'static str>,
    before_mode: Option<u32>,
    after_mode: Option<u32>,
    before_bytes: u64,
    after_bytes: u64,
    #[serde(skip)]
    before: Before<'a>,
    #[serde(skip)]
    after: Option<&'a SnapshotEntry>,
}

enum Before<'a> {
    Missing,
    Saved(&'a str, &'a SnapshotEntry),
    Git {
        mode: u32,
        size: u64,
        bytes: Vec<u8>,
    },
}

fn size(entry: &SnapshotEntry) -> u64 {
    entry
        .symlink_target
        .as_ref()
        .map_or(entry.bytes, |s| s.len() as u64)
}

impl<'a> Change<'a> {
    fn new(
        index: usize,
        path: &'a str,
        before: Before<'a>,
        after: Option<&'a SnapshotEntry>,
        main: bool,
    ) -> Self {
        let (before_mode, before_bytes) = match &before {
            Before::Missing => (None, 0),
            Before::Saved(_, entry) => (Some(entry.mode), size(entry)),
            Before::Git { mode, size, .. } => (Some(*mode), *size),
        };
        let status = if before_mode.is_none() {
            "added"
        } else if after.is_none() {
            "deleted"
        } else {
            "modified"
        };
        let after_mode = after.map(|entry| {
            if main {
                entry.mode
            } else {
                super::expected_git_mode(entry)
            }
        });
        Self {
            index,
            path,
            status,
            setup: None,
            before_mode,
            after_mode,
            before_bytes,
            after_bytes: after.map_or(0, size),
            before,
            after,
        }
    }

    fn content(&self, artifacts: &Path, id: &str) -> Result<Value> {
        if self.before_bytes.max(self.after_bytes) > TEXT_LIMIT {
            return Ok(json!({"kind":"too_large"}));
        }
        let before = match &self.before {
            Before::Missing => Vec::new(),
            Before::Git { bytes, .. } => bytes.clone(),
            Before::Saved(baseline, entry) => saved_bytes(artifacts, baseline, entry)?,
        };
        let after = match self.after {
            None => Vec::new(),
            Some(entry) => saved_bytes(artifacts, id, entry)?,
        };
        match (std::str::from_utf8(&before), std::str::from_utf8(&after)) {
            (Ok(before), Ok(after)) if !before.contains('\0') && !after.contains('\0') => {
                Ok(json!({"kind":"text","before":before,"after":after}))
            }
            _ => Ok(json!({"kind":"binary"})),
        }
    }
}

fn main_changes<'a>(
    baseline: &'a SnapshotManifest,
    candidate: &'a SnapshotManifest,
    index: Option<usize>,
) -> Result<Vec<Change<'a>>> {
    let baseline_id = candidate
        .baseline_snapshot_id
        .as_deref()
        .context("Missing checkout baseline")?;
    ensure!(
        candidate.task_changed_paths == super::task_changed_paths(baseline, candidate)?,
        "Inconsistent checkout delta"
    );
    let lookup = |manifest: &'a SnapshotManifest, path: &str| {
        manifest
            .entries
            .binary_search_by(|entry| entry.path.as_str().cmp(path))
            .ok()
            .map(|index| &manifest.entries[index])
            .filter(|entry| !entry.deleted)
    };
    Ok(candidate
        .task_changed_paths
        .iter()
        .enumerate()
        .filter(|(i, _)| index.is_none_or(|wanted| wanted == *i))
        .map(|(i, path)| {
            let before = lookup(baseline, path)
                .map_or(Before::Missing, |entry| Before::Saved(baseline_id, entry));
            Change::new(i, path, before, lookup(candidate, path), true)
        })
        .collect())
}

fn isolated_changes(candidate: &SnapshotManifest, index: Option<usize>) -> Result<Vec<Change<'_>>> {
    // Address the registered Git directory directly. No status, HEAD, index,
    // checkout filters or candidate worktree participate in the comparison.
    let common = Path::new(
        candidate
            .repository_identity
            .strip_prefix("git:")
            .context("Missing Git identity")?,
    );
    let commit = &candidate.original_base;
    ensure!(
        common.is_absolute()
            && common.canonicalize()? == common
            && matches!(commit.len(), 40 | 64)
            && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid Git base"
    );
    let entries = match index {
        Some(i) => std::slice::from_ref(candidate.entries.get(i).context("Invalid change index")?),
        None => &candidate.entries[..],
    };
    // Disable Git replacements and implicit network fetches for this read.
    let frozen_git = || -> Result<std::process::Command> {
        let mut command = workspace::workspace_git_command(common)?;
        command
            .env("GIT_DIR", common)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "");
        Ok(command)
    };
    let tree = super::tree_blobs(frozen_git()?, commit, entries, true)?
        .into_iter()
        .map(|item| (item.path, item))
        .collect::<BTreeMap<_, _>>();
    // Hash only blobs whose sizes and modes could match. Fetching a selected
    // change reads at most that one blob, never all the other files again.
    let mut objects = Vec::new();
    for entry in entries {
        if let Some(blob) = tree.get(entry.path.as_str()) {
            if (blob.size == size(entry) && super::expected_git_mode(entry) == blob.mode)
                || (index.is_some() && blob.size <= TEXT_LIMIT)
            {
                objects.push((blob.oid.as_str(), blob.path));
            }
        }
    }
    let mut bytes = if objects.is_empty() {
        BTreeMap::new()
    } else {
        let blobs = workspace::snapshot_blobs(
            common,
            frozen_git()?,
            &objects,
            super::FILE_LIMIT as usize,
            super::SNAPSHOT_LIMIT as usize,
        )?;
        objects
            .iter()
            .zip(blobs)
            .map(|((_, path), blob)| Ok((*path, blob.context("Missing Git blob")?)))
            .collect::<Result<BTreeMap<_, _>>>()?
    };
    let mut changes = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let path = entry.path.as_str();
        let before = if let Some(blob) = tree.get(path) {
            let data = bytes.remove(path);
            if let Some(data) = &data {
                ensure!(data.len() as u64 == blob.size, "Incorrect Git blob length");
                if super::expected_git_mode(entry) == blob.mode
                    && match entry.kind.as_str() {
                        "file" => Some(hex::encode(Sha256::digest(data))) == entry.hash,
                        "symlink" => entry
                            .symlink_target
                            .as_ref()
                            .is_some_and(|link| link.as_bytes() == data),
                        _ => false,
                    }
                {
                    continue;
                }
            }
            Before::Git {
                mode: blob.mode,
                size: blob.size,
                bytes: data.unwrap_or_default(),
            }
        } else if entry.deleted {
            continue;
        } else {
            Before::Missing
        };
        changes.push(Change::new(
            index.unwrap_or(i),
            path,
            before,
            (!entry.deleted).then_some(entry),
            false,
        ));
    }
    Ok(changes)
}

// Walk by directory descriptor so a replaced ancestor cannot redirect a read.
fn saved_bytes(artifacts: &Path, id: &str, entry: &SnapshotEntry) -> Result<Vec<u8>> {
    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
    let directory = flags | OFlag::O_DIRECTORY;
    let mode = Mode::empty();
    let mut parent = Dir::open(artifacts, directory, mode)?;
    let mut parts = entry.path.split('/');
    let name = parts.next_back().context("Missing filename")?;
    for part in ["snapshots", id].into_iter().chain(parts) {
        ensure!(
            !matches!(part, "" | "." | ".." | super::METADATA_DIR),
            "Invalid saved directory"
        );
        parent = Dir::openat(Some(parent.as_raw_fd()), part, directory, mode)?;
    }
    ensure!(
        !matches!(name, "" | "." | ".." | super::METADATA_DIR),
        "Invalid saved filename"
    );
    let fd = Some(parent.as_raw_fd());
    if entry.kind == "symlink" {
        let link = nix::fcntl::readlinkat(fd, name)?;
        ensure!(
            entry.symlink_target.as_deref() == Some(link.to_str().context("Invalid link")?),
            "Snapshot link changed"
        );
        return Ok(link.as_encoded_bytes().to_vec());
    }
    ensure!(entry.kind == "file", "Unsupported saved entry");
    let raw = nix::fcntl::openat(fd, name, flags, mode)?;
    // SAFETY: openat returned a fresh owned descriptor, transferred exactly once.
    let file = unsafe { std::fs::File::from_raw_fd(raw) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.len() == entry.bytes
            && (meta.mode() & 0o777) == (entry.mode & 0o777),
        "Saved file changed"
    );
    let mut data = Vec::new();
    file.take(TEXT_LIMIT + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == entry.bytes && Some(hex::encode(Sha256::digest(&data))) == entry.hash,
        "Snapshot hash mismatch"
    );
    Ok(data)
}
