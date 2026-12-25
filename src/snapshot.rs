use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub(crate) mod comparison;

pub(crate) const FILE_LIMIT: u64 = 10 * 1024 * 1024;
pub(crate) const SNAPSHOT_LIMIT: u64 = 100 * 1024 * 1024;
pub(crate) const REVIEW_PATH_LIMIT: usize = 256;
const METADATA_DIR: &str = ".agentpane-snapshot-meta";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub schema: u8,
    /// The immutable project revision from which this attempt started.
    #[serde(default)]
    pub original_base: String,
    /// The candidate worktree HEAD at capture time. Dirty bytes are represented by entries.
    #[serde(default)]
    pub candidate_head: String,
    /// Compatibility name for schema-1 snapshots; equals candidate_head in schema 2.
    pub snapshot_base: String,
    pub repository_identity: String,
    pub entries: Vec<SnapshotEntry>,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_changed_paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotEntry {
    pub path: String,
    pub kind: String,
    pub hash: Option<String>,
    pub mode: u32,
    pub bytes: u64,
    pub symlink_target: Option<String>,
    pub deleted: bool,
}

pub fn capture(
    repository: &crate::workspace::RepositoryInfo,
    worktree: &Path,
    destination: &Path,
) -> Result<(SnapshotManifest, String)> {
    capture_excluding(repository, worktree, destination, &Default::default())
}

pub(crate) fn capture_task(
    store: &crate::store::Store,
    attempt: &str,
    worktree: &Path,
    destination: &Path,
) -> Result<(SnapshotManifest, String)> {
    // Freeze and re-verification use the same reservation even when the project advances.
    let reader = store.independent_reader()?;
    let (root, identity, base, exclusions, binding) = {
        let mut connection = reader.lock()?;
        let db = connection.transaction()?;
        let (root, identity, base): (String, String, String) = db
            .query_row(
                "SELECT p.repository_path,p.repository_identity,a.base_revision
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
               AND w.base_revision=a.base_revision
             WHERE a.id=?1 AND w.path=?2",
                rusqlite::params![
                    attempt,
                    worktree.to_str().context("Invalid workspace path.")?
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .context("The snapshot source does not match its reserved workspace.")?;
        (
            root,
            identity,
            base,
            crate::workspace::setup::exclusions(&db, attempt)?,
            crate::workspace::reservation::setup_binding(&db, attempt)?,
        )
    };
    let mut repository = crate::workspace::inspect_for_registration(Path::new(&root))?;
    if repository.identity != identity {
        bail!("physical repository identity changed")
    }
    if !crate::workspace::commit_exists(&repository, &base)? {
        bail!("original attempt base is no longer reachable")
    }
    repository.head = base;
    let captured = capture_excluding(&repository, worktree, destination, &exclusions)?;
    let mut connection = reader.lock()?;
    let db = connection.transaction()?;
    if crate::workspace::reservation::setup_binding(&db, attempt)? != binding {
        bail!("The workspace reservation changed during snapshot capture.")
    }
    crate::workspace::branch::verify_active(&db, attempt)?;
    if !exclusions.paths.is_empty() {
        crate::workspace::setup::require_ready(&db, attempt)?;
    }
    Ok(captured)
}

fn capture_excluding(
    repository: &crate::workspace::RepositoryInfo,
    worktree: &Path,
    destination: &Path,
    exclusions: &crate::workspace::setup::Exclusions,
) -> Result<(SnapshotManifest, String)> {
    let observed = crate::workspace::inspect(worktree)?;
    crate::workspace::require_no_gitlinks(worktree, &[&repository.head, &observed.head])?;
    if observed.identity != repository.identity {
        bail!("snapshot worktree belongs to another physical repository")
    }
    if !crate::workspace::commit_exists(repository, &observed.head)?
        || !crate::workspace::is_ancestor(repository, &repository.head, &observed.head)?
    {
        bail!("registered project base is not an ancestor of the candidate worktree head")
    }
    let mut paths = snapshot_paths(worktree)?;
    // Candidate-HEAD paths absent from the index are staged removals or renames to record.
    for commit in [repository.head.as_str(), observed.head.as_str()] {
        paths.extend(git_paths(
            &repository.root,
            &["ls-tree", "-r", "-z", "--name-only", commit],
            "enumerating a snapshot tree",
        )?);
    }
    std::fs::create_dir_all(destination)?;
    let mut entries = Vec::new();
    let mut total = 0_u64;
    for relative in paths {
        validate_relative(&relative)?;
        if exclusions
            .paths
            .iter()
            .any(|path| relative.eq_ignore_ascii_case(path))
        {
            bail!("A private setup file became part of the result. Restore the ignore rules and remove it from the index.")
        }
        exclusions.check(relative.as_bytes())?;
        if Path::new(&relative)
            .components()
            .next()
            .is_some_and(|part| part.as_os_str() == METADATA_DIR)
        {
            bail!("snapshot path uses reserved metadata directory")
        }
        let source = worktree.join(&relative);
        let target = destination.join(&relative);
        let Some(metadata) = leaf_metadata(worktree, Path::new(&relative))? else {
            entries.push(SnapshotEntry {
                path: relative,
                kind: "deleted".into(),
                hash: None,
                mode: 0,
                bytes: 0,
                symlink_target: None,
                deleted: true,
            });
            continue;
        };
        if metadata.file_type().is_symlink() {
            let link = std::fs::read_link(&source)?;
            exclusions.check(link.as_os_str().as_encoded_bytes())?;
            if link
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|target| {
                    exclusions
                        .paths
                        .iter()
                        .any(|name| target.eq_ignore_ascii_case(name))
                })
            {
                bail!("Remove the link to the private workspace file before continuing.")
            }
            if link.is_absolute() || link.components().any(|part| part == Component::ParentDir) {
                bail!("snapshot rejects external or parent-traversing symlink {relative}")
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::os::unix::fs::symlink(&link, &target)?;
            entries.push(SnapshotEntry {
                path: relative,
                kind: "symlink".into(),
                hash: None,
                mode: metadata.mode(),
                bytes: 0,
                symlink_target: Some(link.to_string_lossy().into()),
                deleted: false,
            });
        } else if metadata.is_file() {
            if metadata.len() > FILE_LIMIT {
                bail!("snapshot file exceeds 10 MiB: {relative}")
            }
            let bytes = read_snapshot_file(&source)?;
            exclusions.check_file(&relative, &bytes)?;
            total = total
                .checked_add(bytes.len() as u64)
                .context("Snapshot size overflow")?;
            if total > SNAPSHOT_LIMIT {
                bail!("snapshot exceeds 100 MiB bound")
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, &bytes)?;
            std::fs::set_permissions(
                &target,
                std::fs::Permissions::from_mode(metadata.mode() & 0o777),
            )?;
            entries.push(SnapshotEntry {
                path: relative,
                kind: "file".into(),
                hash: Some(hex::encode(Sha256::digest(&bytes))),
                mode: metadata.mode(),
                bytes: bytes.len() as u64,
                symlink_target: None,
                deleted: false,
            });
        } else {
            bail!("snapshot rejects unsupported filesystem object {relative}")
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let manifest = SnapshotManifest {
        schema: 2,
        original_base: repository.head.clone(),
        candidate_head: observed.head.clone(),
        snapshot_base: observed.head,
        repository_identity: repository.identity.clone(),
        entries,
        total_bytes: total,
        baseline_snapshot_id: None,
        task_changed_paths: Vec::new(),
    };
    let hash = write_manifest(&manifest, destination)?;
    Ok((manifest, hash))
}

pub(crate) fn write_manifest(manifest: &SnapshotManifest, destination: &Path) -> Result<String> {
    let hash = hex::encode(Sha256::digest(serde_json::to_vec(manifest)?));
    let data = serde_json::to_vec_pretty(manifest)?;
    if data.len() as u64 > FILE_LIMIT {
        bail!("The saved inventory exceeds 10 MiB. Reduce the number or length of paths.")
    }
    crate::config::atomic_write(&destination.join(METADATA_DIR).join("manifest.json"), &data)?;
    Ok(hash)
}

pub(crate) fn canonical_head(
    manifest: &mut SnapshotManifest,
    root: &Path,
    head: &str,
) -> Result<()> {
    let original = git_paths(
        root,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            &manifest.original_base,
        ],
        "checking removed review paths",
    )?;
    // A file introduced and removed between rounds no longer exists on either side.
    manifest
        .entries
        .retain(|e| !e.deleted || original.contains(&e.path));
    manifest.candidate_head = head.to_owned();
    manifest.snapshot_base = head.to_owned();
    Ok(())
}

pub fn materialize(
    manifest: &SnapshotManifest,
    snapshot_root: &Path,
    worktree: &Path,
) -> Result<()> {
    crate::workspace::require_no_gitlinks(
        worktree,
        &[original_base(manifest), candidate_head(manifest)],
    )?;
    // Remove old leaves before creating replacements. A deleted Git leaf may
    // now be a directory, or be beneath a new file, without deleting that replacement.
    for entry in manifest.entries.iter().filter(|entry| entry.deleted) {
        validate_relative(&entry.path)?;
        if leaf_metadata(worktree, Path::new(&entry.path))?.is_some() {
            std::fs::remove_file(worktree.join(&entry.path))?;
        }
    }
    for entry in manifest.entries.iter().filter(|entry| !entry.deleted) {
        validate_relative(&entry.path)?;
        prepare_owned_ancestors(worktree, Path::new(&entry.path))?;
        let destination = worktree.join(&entry.path);
        let source = snapshot_root.join(&entry.path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if std::fs::symlink_metadata(&destination).is_ok() {
            let metadata = std::fs::symlink_metadata(&destination)?;
            if metadata.is_dir() {
                std::fs::remove_dir_all(&destination)?
            } else {
                std::fs::remove_file(&destination)?
            }
        }
        match entry.kind.as_str() {
            "file" => {
                let bytes = read_snapshot_file(&source)?;
                if Some(hex::encode(Sha256::digest(&bytes))) != entry.hash {
                    bail!("snapshot content hash mismatch for {}", entry.path)
                }
                std::fs::write(&destination, bytes)?;
                std::fs::set_permissions(
                    &destination,
                    std::fs::Permissions::from_mode(entry.mode & 0o777),
                )?;
            }
            "symlink" => std::os::unix::fs::symlink(
                entry
                    .symlink_target
                    .as_deref()
                    .context("missing symlink target")?,
                destination,
            )?,
            other => bail!("unsupported manifest kind {other}"),
        }
    }
    if !verify_materialized(manifest, worktree)? {
        bail!("materialized snapshot inventory, content, or identity did not verify")
    }
    Ok(())
}

pub(crate) fn require_stable_preparation(
    first: &SnapshotManifest,
    second: &SnapshotManifest,
) -> Result<()> {
    if serde_json::to_vec(first)? != serde_json::to_vec(second)? {
        bail!("The checkout changed while its starting snapshot was captured. Finish external edits, then retry preparation; no checkout files were reset or removed.")
    }
    Ok(())
}

pub(crate) fn task_changed_paths(
    baseline: &SnapshotManifest,
    candidate: &SnapshotManifest,
) -> Result<Vec<String>> {
    if baseline.repository_identity != candidate.repository_identity {
        bail!("The candidate does not belong to its original checkout baseline")
    }
    let before = baseline
        .entries
        .iter()
        .filter(|entry| !entry.deleted)
        .map(|entry| (&entry.path, entry))
        .collect::<std::collections::BTreeMap<_, _>>();
    let after = candidate
        .entries
        .iter()
        .filter(|entry| !entry.deleted)
        .map(|entry| (&entry.path, entry))
        .collect::<std::collections::BTreeMap<_, _>>();
    let paths = before
        .keys()
        .chain(after.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    Ok(paths
        .into_iter()
        .filter(|path| before.get(path) != after.get(path))
        .cloned()
        .collect())
}

pub(crate) fn require_artifacts_excluded(worktree: &Path, artifacts: &Path) -> Result<()> {
    let Ok(relative) = artifacts.strip_prefix(worktree) else {
        return Ok(());
    };
    let contains_eligible_paths = snapshot_paths(worktree)?
        .iter()
        .any(|path| Path::new(path).starts_with(relative));
    let ignored = crate::workspace::workspace_git_command(worktree)?
        .args(["check-ignore", "--no-index", "--quiet", "--"])
        .arg(format!("{}/", relative.to_string_lossy()))
        .status()?
        .success();
    if relative.as_os_str().is_empty() || contains_eligible_paths || !ignored {
        bail!("The app's snapshot artifacts would be included in this checkout's starting snapshot. Move the app data directory outside the checkout, or exclude its snapshot artifacts from Git before retrying preparation.")
    }
    Ok(())
}

pub fn verify_integration(
    repository: &crate::workspace::RepositoryInfo,
    manifest: &SnapshotManifest,
    commit: &str,
) -> Result<Vec<String>> {
    let original_base = original_base(manifest);
    let candidate_head = candidate_head(manifest);
    if !crate::workspace::commit_exists(repository, original_base)?
        || !crate::workspace::commit_exists(repository, candidate_head)?
        || !crate::workspace::commit_exists(repository, commit)?
    {
        bail!("snapshot base, candidate head, or integration commit is unreachable")
    }
    if !crate::workspace::is_ancestor(repository, original_base, candidate_head)?
        || !crate::workspace::is_ancestor(repository, original_base, commit)?
    {
        bail!("candidate or integration commit does not descend from the original attempt base")
    }
    crate::workspace::require_no_gitlinks(
        &repository.root,
        &[original_base, candidate_head, commit],
    )?;
    let candidate_changes = git_paths(
        &repository.root,
        &[
            "diff-tree",
            "--no-renames",
            "-r",
            "-z",
            "--name-only",
            original_base,
            candidate_head,
        ],
        "enumerating candidate changes",
    )?;
    for path in &candidate_changes {
        validate_relative(path)?;
    }
    let base = commit_entries(
        repository,
        original_base,
        manifest
            .entries
            .iter()
            .filter(|entry| !candidate_changes.contains(&entry.path)),
    )?;
    // An integration may independently alter paths unchanged by the candidate.
    let changed = manifest
        .entries
        .iter()
        .filter(|entry| {
            candidate_changes.contains(&entry.path)
                || !entry_matches_commit(entry, base.get(entry.path.as_str()))
        })
        .collect::<Vec<_>>();
    let integrated = commit_entries(repository, commit, changed.iter().copied())?;
    for entry in &changed {
        if !entry_matches_commit(entry, integrated.get(entry.path.as_str())) {
            bail!("integration content/mode/type mismatch for {}", entry.path)
        }
    }
    Ok(changed
        .into_iter()
        .map(|entry| entry.path.clone())
        .collect())
}

pub fn clean_candidate_commit(
    repository: &crate::workspace::RepositoryInfo,
    manifest: &SnapshotManifest,
) -> Result<Option<String>> {
    let head = candidate_head(manifest);
    if !crate::workspace::commit_exists(repository, head)? {
        return Ok(None);
    }
    crate::workspace::require_no_gitlinks(&repository.root, &[original_base(manifest), head])?;
    let observed = commit_entries(repository, head, &manifest.entries)?;
    for entry in &manifest.entries {
        if !entry_matches_commit(entry, observed.get(entry.path.as_str())) {
            return Ok(None);
        }
    }
    Ok(Some(head.to_owned()))
}

pub fn verify_materialized(manifest: &SnapshotManifest, worktree: &Path) -> Result<bool> {
    let observed = crate::workspace::inspect(worktree)?;
    if observed.identity != manifest.repository_identity
        || observed.head != candidate_head(manifest)
    {
        return Ok(false);
    }
    match crate::workspace::require_no_gitlinks(
        worktree,
        &[original_base(manifest), &observed.head],
    ) {
        Ok(()) => {}
        Err(error) if error.is::<crate::workspace::GitlinksUnsupported>() => return Ok(false),
        Err(error) => return Err(error),
    }
    for entry in &manifest.entries {
        validate_relative(&entry.path)?;
        if !entry_matches_path(entry, worktree)? {
            return Ok(false);
        }
    }
    let mut actual_paths = BTreeSet::new();
    for path in snapshot_paths(worktree)? {
        validate_relative(&path)?;
        if leaf_metadata(worktree, Path::new(&path))?.is_some() {
            actual_paths.insert(path);
        }
    }
    let expected_paths = manifest
        .entries
        .iter()
        .filter(|entry| !entry.deleted)
        .map(|entry| entry.path.clone())
        .collect::<BTreeSet<_>>();
    Ok(actual_paths == expected_paths)
}

struct CommitEntry {
    kind: String,
    hash: Option<String>,
    mode: u32,
    symlink_target: Option<String>,
}

struct TreeBlob<'a> {
    path: &'a str,
    mode: u32,
    oid: String,
    size: u64,
}

fn tree_blobs<'a>(
    mut command: Command,
    commit: &str,
    entries: impl IntoIterator<Item = &'a SnapshotEntry>,
    with_sizes: bool,
) -> Result<Vec<TreeBlob<'a>>> {
    let paths = entries
        .into_iter()
        .map(|entry| {
            validate_relative(&entry.path)?;
            Ok((entry.path.as_bytes(), entry.path.as_str()))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    command.args(["-c", "core.quotePath=false", "ls-tree", "-r", "-z"]);
    if with_sizes {
        command.arg("-l");
    }
    command.arg(commit);
    if with_sizes && paths.len() == 1 {
        command
            .env("GIT_LITERAL_PATHSPECS", "1")
            .arg("--")
            .args(paths.values());
    }
    let output = command.output()?;
    if !output.status.success() {
        bail!("git ls-tree failed for {commit}")
    }
    let mut matched = Vec::new();
    for line in output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|row| !row.is_empty())
    {
        let separator = line
            .iter()
            .position(|&byte| byte == b'\t')
            .context("malformed git tree entry")?;
        let Some(&path) = paths.get(&line[separator + 1..]) else {
            continue;
        };
        let mut fields = std::str::from_utf8(&line[..separator])?.split_whitespace();
        let (Some(mode), Some("blob"), Some(oid), size, None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            bail!("unsupported git tree entry for {path}")
        };
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("invalid git object identity for {path}")
        }
        if with_sizes != size.is_some() {
            bail!("unexpected git tree entry size for {path}")
        }
        matched.push(TreeBlob {
            path,
            mode: u32::from_str_radix(mode, 8)?,
            oid: oid.to_owned(),
            // Only the comparison uses ls-tree --long for the blob size.
            size: size.unwrap_or("0").parse()?,
        });
    }
    Ok(matched)
}

fn commit_entries<'a>(
    repository: &crate::workspace::RepositoryInfo,
    commit: &str,
    entries: impl IntoIterator<Item = &'a SnapshotEntry>,
) -> Result<BTreeMap<&'a str, CommitEntry>> {
    let matched = tree_blobs(
        crate::workspace::workspace_git_command(&repository.root)?,
        commit,
        entries,
        false,
    )?;
    if matched.is_empty() {
        return Ok(BTreeMap::new());
    }
    let objects = matched
        .iter()
        .map(|item| (item.oid.as_str(), item.path))
        .collect::<Vec<_>>();
    let blobs = crate::workspace::snapshot_blobs(
        &repository.root,
        crate::workspace::workspace_git_command(&repository.root)?,
        &objects,
        FILE_LIMIT as usize,
        SNAPSHOT_LIMIT as usize,
    )?;
    matched
        .into_iter()
        .zip(blobs)
        .map(|(TreeBlob { path, mode, .. }, blob)| {
            let blob = blob.with_context(|| format!("missing git blob for {path}"))?;
            let symlink = mode == 0o120000;
            let (kind, hash, symlink_target) = if symlink {
                ("symlink", None, Some(String::from_utf8(blob)?))
            } else {
                ("file", Some(hex::encode(Sha256::digest(blob))), None)
            };
            Ok((
                path,
                CommitEntry {
                    kind: kind.into(),
                    hash,
                    mode,
                    symlink_target,
                },
            ))
        })
        .collect()
}

pub(crate) fn read_snapshot_file(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        bail!(
            "snapshot rejects unsupported filesystem object {}",
            path.display()
        )
    }
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_LIMIT {
        bail!("snapshot file exceeds 10 MiB: {}", path.display())
    }
    Ok(bytes)
}

fn entry_matches_commit(entry: &SnapshotEntry, observed: Option<&CommitEntry>) -> bool {
    if entry.deleted {
        return observed.is_none();
    }
    let Some(observed) = observed else {
        return false;
    };
    entry.kind == observed.kind
        && entry.hash == observed.hash
        && entry.symlink_target == observed.symlink_target
        && expected_git_mode(entry) == observed.mode
}

pub(crate) fn entry_matches_path(entry: &SnapshotEntry, root: &Path) -> Result<bool> {
    let path = root.join(&entry.path);
    let Some(metadata) = leaf_metadata(root, Path::new(&entry.path))? else {
        return Ok(entry.deleted);
    };
    if entry.deleted {
        return Ok(false);
    }
    if metadata.file_type().is_symlink() {
        return Ok(entry.kind == "symlink"
            && Some(std::fs::read_link(path)?.to_string_lossy().into_owned())
                == entry.symlink_target
            && (metadata.mode() & 0o777) == (entry.mode & 0o777));
    }
    if !metadata.is_file() || entry.kind != "file" {
        return Ok(false);
    }
    let bytes = read_snapshot_file(&path)?;
    Ok(Some(hex::encode(Sha256::digest(bytes))) == entry.hash
        && (metadata.mode() & 0o777) == (entry.mode & 0o777))
}

fn original_base(manifest: &SnapshotManifest) -> &str {
    if manifest.original_base.is_empty() {
        &manifest.snapshot_base
    } else {
        &manifest.original_base
    }
}

fn candidate_head(manifest: &SnapshotManifest) -> &str {
    if manifest.candidate_head.is_empty() {
        &manifest.snapshot_base
    } else {
        &manifest.candidate_head
    }
}

fn expected_git_mode(entry: &SnapshotEntry) -> u32 {
    match entry.kind.as_str() {
        "symlink" => 0o120000,
        "file" if entry.mode & 0o111 != 0 => 0o100755,
        "file" => 0o100644,
        _ => 0,
    }
}

fn snapshot_paths(worktree: &Path) -> Result<BTreeSet<String>> {
    git_paths(
        worktree,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        "enumerating snapshot paths",
    )
}

fn git_paths(directory: &Path, args: &[&str], purpose: &str) -> Result<BTreeSet<String>> {
    let output = crate::workspace::workspace_git_command(directory)?
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()?;
    if !output.status.success() {
        bail!("git failed while {purpose}")
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|raw| String::from_utf8(raw.to_vec()).map_err(Into::into))
        .collect()
}

/// Resolve Git leaves without following symlink ancestors. A file replacing a
/// directory makes its old descendants absent; a directory replacing a file
/// makes that old leaf absent. Other I/O failures must not look like deletion.
fn leaf_metadata(root: &Path, relative: &Path) -> Result<Option<std::fs::Metadata>> {
    let mut current = root.to_path_buf();
    let count = relative.components().count();
    for component in relative.components().take(count.saturating_sub(1)) {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if !metadata.is_dir() => return Ok(None),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    match std::fs::symlink_metadata(root.join(relative)) {
        Ok(metadata) if metadata.is_dir() => Ok(None),
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn prepare_owned_ancestors(root: &Path, relative: &Path) -> Result<()> {
    let mut current = root.to_path_buf();
    let count = relative.components().count();
    for component in relative.components().take(count.saturating_sub(1)) {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() || metadata.is_file() => {
                std::fs::remove_file(&current)?;
                std::fs::create_dir(&current)?
            }
            Ok(metadata) if !metadata.is_dir() => {
                bail!("unsupported ancestor object {}", current.display())
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&current)?
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod gitlink_tests {
    use super::*;

    pub(crate) fn git(root: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn integration_verification_ignores_unrelated_non_utf8_tree_path() -> Result<()> {
        use std::io::Write;
        use std::os::unix::ffi::OsStrExt;
        use std::process::Stdio;

        let root =
            std::env::temp_dir().join(format!("agentpane-snapshot-path-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        git(&root, &["init", "-q"]);
        let source = Path::new(env!("CARGO_MANIFEST_DIR"));
        for key in ["user.name", "user.email"] {
            git(&root, &["config", key, &git(source, &["config", key])]);
        }
        std::fs::write(root.join("tracked.txt"), b"base")?;
        git(&root, &["add", "tracked.txt"]);
        git(&root, &["commit", "-qm", "Seed snapshot path fixture"]);
        let repository = crate::workspace::inspect(&root)?;
        std::fs::write(root.join("tracked.txt"), b"candidate")?;
        let destination = root.join(".git").join("fixture-snapshot");
        let (manifest, _) = capture(&repository, &root, &destination)?;
        git(&root, &["add", "tracked.txt"]);
        let object = git(&root, &["rev-parse", ":tracked.txt"]);
        let unrelated = std::ffi::OsStr::from_bytes(b"unrelated-\xff.txt");
        // Feed raw index bytes so the fixture works on filesystems that reject such names.
        let mut update = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["update-index", "-z", "--index-info"])
            .stdin(Stdio::piped())
            .spawn()?;
        {
            let mut input = update
                .stdin
                .take()
                .context("fixture Git index input missing")?;
            write!(input, "100644 {object}\t")?;
            input.write_all(unrelated.as_bytes())?;
            input.write_all(b"\0")?;
        }
        assert!(update.wait()?.success());
        let raw_tree = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["ls-files", "-z"])
            .output()?;
        assert!(raw_tree.status.success());
        assert!(raw_tree
            .stdout
            .split(|&byte| byte == 0)
            .any(|path| path == unrelated.as_bytes()));
        git(
            &root,
            &["commit", "-qm", "Integrate with an unrelated raw path"],
        );
        let integration = git(&root, &["rev-parse", "HEAD"]);
        assert_eq!(
            verify_integration(&repository, &manifest, &integration)?,
            vec!["tracked.txt"]
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn batched_snapshot_bounds_blobs_and_keeps_symlinks_across_long_path_lists() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("agentpane-snapshot-batch-{}", uuid::Uuid::new_v4()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo)?;
        git(&repo, &["init", "-q"]);
        let source = Path::new(env!("CARGO_MANIFEST_DIR"));
        for key in ["user.name", "user.email"] {
            git(&repo, &["config", key, &git(source, &["config", key])]);
        }
        let paths = (0..400)
            .map(|n| format!("{n:03}-{}.txt", "long".repeat(40)))
            .collect::<Vec<_>>();
        for path in &paths {
            std::fs::write(repo.join(path), b"content")?;
        }
        std::fs::write(repo.join("é name"), b"target")?;
        std::os::unix::fs::symlink("é name", repo.join("link"))?;
        git(&repo, &["add", "."]);
        let commit = |message: &str| {
            assert!(matches!(
                message,
                "Create batched snapshot fixture" | "Save oversized snapshot blob"
            ));
            git(&repo, &["commit", "-qm", message]);
            assert_eq!(git(&repo, &["log", "-1", "--format=%B"]), message);
        };
        commit("Create batched snapshot fixture");
        let repository = crate::workspace::inspect(&repo)?;
        let (manifest, _) = capture(&repository, &repo, &root.join("snapshot"))?;
        assert_eq!(manifest.entries.len(), 402);
        // Count actual differences, including mode-only changes, across a larger base.
        let mut staged = manifest.clone();
        for entry in &mut staged.entries[..REVIEW_PATH_LIMIT] {
            entry.mode |= 0o100;
        }
        comparison::require_review_bounds(&staged)?;
        staged.entries[REVIEW_PATH_LIMIT].mode |= 0o100;
        assert!(comparison::require_review_bounds(&staged)
            .unwrap_err()
            .to_string()
            .contains("256 paths"));
        let mut large = manifest.clone();
        for entry in &mut large.entries[..10] {
            entry.bytes = FILE_LIMIT;
            entry.hash = Some("0".repeat(64));
        }
        comparison::require_review_bounds(&large)?;
        large.entries[10].mode |= 0o100;
        assert!(comparison::require_review_bounds(&large)
            .unwrap_err()
            .to_string()
            .contains("100 MiB"));
        assert_eq!(
            clean_candidate_commit(&repository, &manifest)?,
            Some(repository.head.clone())
        );
        let paths = paths.iter().map(String::as_str).collect::<Vec<_>>();
        let files = crate::workspace::committed_files(&repo, &repository.head, &paths)?;
        assert_eq!(files.len(), paths.len());
        assert!(files
            .iter()
            .all(|bytes| bytes.as_deref() == Some(b"content")));
        assert!(read_snapshot_file(&repo.join("link")).is_err());

        let oversized = repo.join("é name");
        std::fs::File::create(&oversized)?.set_len(FILE_LIMIT + 1)?;
        assert!(read_snapshot_file(&oversized)
            .unwrap_err()
            .to_string()
            .contains("exceeds 10 MiB"));
        git(&repo, &["add", "--", "é name"]);
        commit("Save oversized snapshot blob");
        let newer = crate::workspace::inspect(&repo)?;
        let error = commit_entries(&newer, &newer.head, &manifest.entries)
            .err()
            .context("oversized Git blob unexpectedly accepted")?;
        assert!(error
            .to_string()
            .contains("integration blob exceeds 10 MiB"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn gitlinks_in_index_current_or_base_tree_refuse_snapshot_and_preparation() {
        let root = std::env::temp_dir().join(format!("agentpane-gitlink-{}", uuid::Uuid::new_v4()));
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        // Keep fixture commits attributed to the configured repository identity.
        let source = Path::new(env!("CARGO_MANIFEST_DIR"));
        for key in ["user.name", "user.email"] {
            git(&repo, &["config", key, &git(source, &["config", key])]);
        }
        std::fs::write(repo.join("ordinary.txt"), b"reviewed").unwrap();
        git(&repo, &["add", "ordinary.txt"]);
        git(
            &repo,
            &["commit", "-qm", "Create snapshot regression fixture"],
        );
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B"]),
            "Create snapshot regression fixture"
        );
        let repository = crate::workspace::inspect(&repo).unwrap();
        let (manifest, _) = capture(&repository, &repo, &root.join("baseline")).unwrap();
        assert!(verify_materialized(&manifest, &repo).unwrap());
        let mut missing_base = manifest.clone();
        missing_base.original_base = "missing-original-commit".into();
        assert!(verify_materialized(&missing_base, &repo)
            .unwrap_err()
            .to_string()
            .contains("Could not inspect the repository"));
        std::fs::write(repo.join("ordinary.txt"), b"changed").unwrap();
        assert!(!verify_materialized(&manifest, &repo).unwrap());
        std::fs::write(repo.join("ordinary.txt"), b"reviewed").unwrap();

        std::fs::create_dir(repo.join("module")).unwrap();
        std::fs::write(repo.join("module/value.txt"), b"unreviewed").unwrap();
        git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &repository.head,
                "module",
            ],
        );
        assert!(!verify_materialized(&manifest, &repo).unwrap());
        for result in [
            capture(&repository, &repo, &root.join("staged")).map(|_| ()),
            materialize(&manifest, &root.join("baseline"), &repo),
            crate::workspace::create_detached_worktree(
                &repository,
                &root.join("isolated"),
                &repository.head,
            ),
            crate::workspace::prepare(
                &repository,
                &repo,
                &repository.head,
                &serde_json::json!({"workspace_mode":"main_checkout"}),
            ),
        ] {
            assert!(result.unwrap_err().to_string().contains("Git submodules"));
        }
        assert!(!root.join("staged").exists());
        assert!(!root.join("isolated").exists());
        assert_eq!(
            std::fs::read(repo.join("module/value.txt")).unwrap(),
            b"unreviewed"
        );

        git(&repo, &["commit", "-qm", "Add unsupported gitlink fixture"]);
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B"]),
            "Add unsupported gitlink fixture"
        );
        let with_gitlink = crate::workspace::inspect(&repo).unwrap();
        git(&repo, &["update-index", "--force-remove", "module"]);
        assert!(capture(&repository, &repo, &root.join("current-tree"))
            .unwrap_err()
            .to_string()
            .contains("Git submodules"));
        assert!(!verify_materialized(&manifest, &repo).unwrap());
        let mut foreign_manifest = manifest.clone();
        foreign_manifest.repository_identity = "another-repository".into();
        foreign_manifest.original_base = "missing-foreign-commit".into();
        foreign_manifest.candidate_head = with_gitlink.head.clone();
        assert!(!verify_materialized(&foreign_manifest, &repo).unwrap());
        git(
            &repo,
            &["commit", "-qm", "Remove unsupported gitlink fixture"],
        );
        assert_eq!(
            git(&repo, &["log", "-1", "--format=%B"]),
            "Remove unsupported gitlink fixture"
        );
        assert!(capture(&with_gitlink, &repo, &root.join("base-tree"))
            .unwrap_err()
            .to_string()
            .contains("Git submodules"));
        std::fs::remove_dir_all(root).unwrap();
    }
}

fn validate_relative(path: &str) -> Result<()> {
    let path = PathBuf::from(path);
    if path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("unsafe snapshot path {}", path.display())
    }
    Ok(())
}

/// The current index may have drifted. Every original or candidate tree leaf
/// must still have an explicit saved entry, including removed files.
pub(crate) fn verify_tree_coverage(manifest: &SnapshotManifest, repository: &Path) -> Result<()> {
    let commits = BTreeSet::from([
        manifest.original_base.as_str(),
        manifest.candidate_head.as_str(),
    ]);
    for commit in commits {
        for path in git_paths(
            repository,
            &["ls-tree", "-r", "-z", "--name-only", commit],
            "checking saved snapshot deletions",
        )? {
            if manifest
                .entries
                .binary_search_by(|entry| entry.path.cmp(&path))
                .is_err()
            {
                bail!("The saved snapshot omits a tracked path: {path}")
            }
        }
    }
    Ok(())
}

/// A saved candidate can outlive its checkout. Read only manifest leaves and
/// create new leaves exclusively, never replacing a previous publication.
pub(crate) fn verify_saved(
    manifest: &SnapshotManifest,
    expected: &str,
    source: &Path,
    copy_to: Option<&Path>,
) -> Result<()> {
    copy_verified_files(manifest, expected, source, copy_to)?;
    if let Some(root) = copy_to {
        write_manifest(manifest, root)?;
        verify_saved(manifest, expected, root, None)?;
    }
    Ok(())
}

pub(crate) fn copy_verified_files(
    manifest: &SnapshotManifest,
    expected: &str,
    source: &Path,
    copy_to: Option<&Path>,
) -> Result<()> {
    if manifest.schema != 2
        || manifest.snapshot_base != manifest.candidate_head
        || manifest.original_base.is_empty()
        || manifest.candidate_head.is_empty()
        || hex::encode(Sha256::digest(serde_json::to_vec(manifest)?)) != expected
        || !std::fs::symlink_metadata(source)?.is_dir()
        || !std::fs::symlink_metadata(source.join(METADATA_DIR))?.is_dir()
    {
        bail!("The saved snapshot identity changed. Review a new snapshot.")
    }
    let stored: SnapshotManifest = serde_json::from_slice(&read_snapshot_file(
        &source.join(METADATA_DIR).join("manifest.json"),
    )?)?;
    if serde_json::to_vec(&stored)? != serde_json::to_vec(manifest)? {
        bail!("The saved snapshot manifest changed.")
    }
    let mut total = 0u64;
    let mut prior = "";
    for entry in &manifest.entries {
        validate_relative(&entry.path)?;
        let relative = Path::new(&entry.path);
        if entry.path.as_str() <= prior
            || entry.path.split('/').any(|part| {
                matches!(part, "" | "." | METADATA_DIR) || part.eq_ignore_ascii_case(".git")
            })
            || !entry_matches_path(entry, source)?
        {
            bail!(
                "The saved snapshot entry changed or is unsafe: {}",
                entry.path
            )
        }
        prior = &entry.path;
        if entry.deleted {
            if entry.kind != "deleted"
                || entry.bytes != 0
                || entry.mode != 0
                || entry.hash.is_some()
                || entry.symlink_target.is_some()
            {
                bail!("Invalid saved deletion: {}", entry.path)
            }
            continue;
        }
        let destination = copy_to.map(|root| root.join(relative));
        if let Some(root) = copy_to {
            let mut parent = root.to_path_buf();
            for component in relative
                .parent()
                .context("Missing snapshot parent")?
                .components()
            {
                parent.push(component);
                if !parent.try_exists()? {
                    std::fs::create_dir(&parent)?;
                }
                if !std::fs::symlink_metadata(&parent)?.is_dir() {
                    bail!("Unsafe snapshot parent")
                }
            }
        }
        if entry.kind == "file" {
            total = total
                .checked_add(entry.bytes)
                .context("Snapshot size overflow")?;
            if entry.bytes > FILE_LIMIT
                || total > SNAPSHOT_LIMIT
                || entry.symlink_target.is_some()
                || std::fs::symlink_metadata(source.join(relative))?.len() != entry.bytes
            {
                bail!("Invalid snapshot size or file type")
            }
            if let Some(path) = destination {
                use std::io::Write;
                let mut file = std::fs::File::create_new(path)?;
                file.write_all(&read_snapshot_file(&source.join(relative))?)?;
                file.set_permissions(std::fs::Permissions::from_mode(entry.mode & 0o777))?;
            }
        } else {
            let target = Path::new(
                entry
                    .symlink_target
                    .as_deref()
                    .context("Missing link target")?,
            );
            if target.is_absolute()
                || target.components().any(|c| c == Component::ParentDir)
                || entry.hash.is_some()
                || entry.bytes != 0
            {
                bail!("Unsafe snapshot link")
            }
            if let Some(path) = destination {
                std::os::unix::fs::symlink(target, path)?;
            }
        }
    }
    if total != manifest.total_bytes {
        bail!("Saved snapshot size changed")
    }
    Ok(())
}
