//! A selection names one complete version per path. Only evidence survives preview.
use super::{
    checkout_identity, inspect_for_registration, read_only_git_command,
    reservation::{self, bounded_output, digest, ProjectInputs, Review},
    setup, RepositoryInfo,
};
use crate::{
    delivery,
    domain::{ChatPlanChange, ChatPlanChangeStatus, ChatPlanContent, EditSource, WorkspaceEdit},
    store::json_hash,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
};

const LIMIT: usize = 64;
const CHANGED: &str = "Selected edits changed or are unavailable. Preview workspace setup again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Refused {
    #[error(
        "This file or its content is ignored, private or a project guide, script or check input."
    )]
    Protected,
    #[error("This version matches the current commit. It has no unfinished change.")]
    NotUnfinished,
    #[error("This version is binary or too large to review here. Choose a smaller text change.")]
    Unreviewable,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Version {
    #[serde(flatten)]
    pub edit: WorkspaceEdit,
    pub status: String,
    pub mode: Option<String>,
    pub bytes: usize,
    pub digest: String,
    identity: String,
}

impl Version {
    pub(crate) fn public(&self) -> Value {
        json!({"path":self.edit.path,"source":self.edit.source,"status":self.status,
            "mode":self.mode,"bytes":self.bytes,"digest":self.digest})
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    pub parent: String,
    pub commit: String,
    pub tree: String,
    pub time: i64,
    pub files: Vec<Version>,
}

impl Input {
    pub(crate) fn valid(&self) -> bool {
        let hex = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
        !self.files.is_empty()
            && self.files.len() <= LIMIT
            && [&self.parent, &self.tree, &self.commit]
                .iter()
                .all(|s| hex(s, 40))
            && self.parent != self.commit
            && valid(
                &self
                    .files
                    .iter()
                    .map(|v| v.edit.clone())
                    .collect::<Vec<_>>(),
            )
            && self.files.iter().all(|v| {
                hex(&v.digest, 64)
                    && v.bytes <= crate::snapshot::FILE_LIMIT as usize
                    && match v.mode.as_deref() {
                        Some("100644" | "100755") => {
                            matches!(v.status.as_str(), "modified" | "added")
                        }
                        None => {
                            v.status == "deleted" && v.bytes == 0 && v.digest == digest(b"absent")
                        }
                        _ => false,
                    }
            })
    }

    pub(crate) fn public(&self) -> Value {
        json!({"parent":self.parent,"commit":self.commit,
            "files":self.files.iter().map(Version::public).collect::<Vec<_>>()})
    }
}

pub(crate) fn valid(edits: &[WorkspaceEdit]) -> bool {
    let mut names = BTreeSet::new();
    edits.len() <= LIMIT
        && edits.iter().all(|e| {
            delivery::safe_path(&e.path)
                && setup::safe_label(&e.path)
                && !e.path.contains(['*', '?', '['])
                && names.insert(e.path.to_ascii_lowercase())
        })
}

fn git(repo: &RepositoryInfo, args: &[&str]) -> Result<Vec<u8>> {
    bounded_output(
        read_only_git_command(&repo.root)?
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(args),
        16 * 1024 * 1024,
    )
}

fn identity(path: &Path) -> Result<String> {
    let m = fs::symlink_metadata(path)?;
    ensure!(
        m.is_file() && m.nlink() == 1 && path.canonicalize()? == path,
        CHANGED
    );
    json_hash(&(
        m.dev(),
        m.ino(),
        m.mode(),
        m.len(),
        m.ctime(),
        m.ctime_nsec(),
    ))
}

fn index(repo: &RepositoryInfo) -> Result<String> {
    let raw = git(repo, &["rev-parse", "--absolute-git-dir"])?;
    let admin = Path::new(
        std::str::from_utf8(&raw)?
            .strip_suffix('\n')
            .context(CHANGED)?,
    );
    ensure!(
        admin.starts_with(&repo.common_directory)
            && admin.canonicalize()? == admin
            && !admin.join("index.lock").try_exists()?,
        CHANGED
    );
    let path = admin.join("index");
    json_hash(&(
        identity(&path)?,
        digest(&delivery::regular(&path, 16 * 1024 * 1024)?),
    ))
}

fn blob_parts(entry: &str) -> Result<(&str, &str)> {
    let (mode, oid) = entry.split_once(' ').context(CHANGED)?;
    ensure!(
        matches!(mode, "100644" | "100755")
            && oid.len() == 40
            && oid.bytes().all(|b| b.is_ascii_hexdigit()),
        CHANGED
    );
    Ok((mode, oid))
}

fn blob(repo: &RepositoryInfo, entry: Option<&str>) -> Result<(Option<String>, Vec<u8>)> {
    let Some(entry) = entry else {
        return Ok((None, vec![]));
    };
    let (mode, oid) = blob_parts(entry)?;
    let bytes = bounded_output(
        read_only_git_command(&repo.root)?.args(["cat-file", "blob", oid]),
        crate::snapshot::FILE_LIMIT,
    )?;
    Ok((Some(mode.into()), bytes))
}

fn working_metadata(repo: &RepositoryInfo, path: &str) -> Result<(Option<String>, u64, String)> {
    let file = repo.root.join(path);
    let mut parent = repo.root.clone();
    for part in Path::new(path).parent().context(CHANGED)?.iter() {
        parent.push(part);
        match fs::symlink_metadata(&parent) {
            Ok(m) => ensure!(
                m.is_dir()
                    && parent.canonicalize()? == parent
                    && !parent.join(".git").try_exists()?,
                CHANGED
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    let meta = match fs::symlink_metadata(&file) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((None, 0, "absent".into()))
        }
        Err(e) => return Err(e.into()),
    };
    let key = identity(&file)?;
    ensure!(
        meta.mode() & 0o7000 == 0 && meta.len() <= crate::snapshot::FILE_LIMIT,
        CHANGED
    );
    let mode = if meta.mode() & 0o100 != 0 {
        "100755"
    } else {
        "100644"
    };
    Ok((Some(mode.into()), meta.len(), key))
}

struct Inspected {
    version: Version,
    bytes: Vec<u8>,
    base_mode: Option<String>,
    before: Vec<u8>,
    binary: bool,
}

fn inspect(
    repo: &RepositoryInfo,
    excluded: &setup::Exclusions,
    edit: WorkspaceEdit,
    base: Option<&str>,
    staged: Option<&str>,
    index: &str,
    requested: Option<EditSource>,
) -> Result<Inspected> {
    let path = &edit.path;
    let lower = path.to_ascii_lowercase();
    ensure!(
        !lower.split('/').any(|p| p.starts_with('.')
            || p.starts_with("id_rsa")
            || p.contains("credential")
            || p.contains("secret")
            || p.ends_with(".local")
            || matches!(p, "setup.sh" | "local.properties" | "id_ed25519")
            || [".pem", ".key", ".p12", ".pfx", ".keystore"]
                .iter()
                .any(|s| p.ends_with(s)))
            && !excluded.paths.iter().any(|p| p.eq_ignore_ascii_case(path)),
        Refused::Protected
    );
    excluded.check(path.as_bytes())?;
    let ignored = reservation::bounded_status(
        read_only_git_command(&repo.root)?.args(["check-ignore", "--no-index", "-q", "--", path]),
        4096,
    )?;
    ensure!(ignored.status.code() == Some(1), Refused::Protected);
    let prior = base.map(blob_parts).transpose()?.map(|(mode, _)| mode);
    let (mode, size, identity) = match edit.source {
        EditSource::Index => {
            let (mode, size) = match staged {
                Some(entry) => {
                    let (mode, oid) = blob_parts(entry)?;
                    let raw = git(repo, &["cat-file", "-s", oid])?;
                    let size = std::str::from_utf8(&raw)?.trim().parse::<u64>()?;
                    ensure!(size <= crate::snapshot::FILE_LIMIT, Refused::Unreviewable);
                    (Some(mode.to_owned()), size)
                }
                None => (None, 0),
            };
            (mode, size, json_hash(&(index, staged))?)
        }
        EditSource::Working => {
            let (mode, size, key) = working_metadata(repo, path)?;
            (mode, size, json_hash(&(key, index, staged))?)
        }
    };
    ensure!(mode.is_some() || prior.is_some(), CHANGED);
    let status = if mode.is_none() {
        "deleted"
    } else if prior.is_none() {
        "added"
    } else {
        "modified"
    };
    // Unrelated paths only need a discovery identity. Keep the paired version's
    // content digest for a reviewed path, without generating a second diff.
    if requested.is_none() {
        let version = Version {
            edit,
            status: status.into(),
            bytes: size as usize,
            digest: String::new(),
            mode,
            identity,
        };
        return Ok(Inspected {
            version,
            bytes: Vec::new(),
            base_mode: None,
            before: Vec::new(),
            binary: false,
        });
    }
    let (prior, before) = blob(repo, base)?;
    let bytes = match edit.source {
        EditSource::Index => blob(repo, staged)?.1,
        EditSource::Working => {
            let bytes = if mode.is_some() {
                delivery::regular(&repo.root.join(path), crate::snapshot::FILE_LIMIT)?
            } else {
                Vec::new()
            };
            let (current, length, key) = working_metadata(repo, path)?;
            ensure!(
                current == mode && length == size && json_hash(&(key, index, staged))? == identity,
                CHANGED
            );
            bytes
        }
    };
    ensure!(bytes.len() as u64 == size, CHANGED);
    ensure!(mode != prior || bytes != before, Refused::NotUnfinished);
    let mut binary = false;
    for data in [&before, &bytes] {
        excluded.check(data)?;
        let text = String::from_utf8_lossy(data);
        binary |= matches!(&text, std::borrow::Cow::Owned(_)) || data.contains(&0);
        ensure!(
            delivery::valid_message(&text).is_ok()
                && crate::diagnostics::sanitize_value(json!(text.as_ref())) == text.as_ref(),
            Refused::Protected
        );
    }
    let hash = if mode.is_none() {
        digest(b"absent")
    } else {
        digest(&bytes)
    };
    Ok(Inspected {
        version: Version {
            edit,
            status: status.into(),
            mode,
            bytes: bytes.len(),
            digest: hash,
            identity,
        },
        bytes,
        base_mode: prior,
        before,
        binary,
    })
}

fn text_diff(repo: &RepositoryInfo, found: &Inspected) -> Result<String> {
    ensure!(
        found.before.len() + found.bytes.len() <= 1024 * 1024,
        Refused::Unreviewable
    );
    let mut diff = format!(
        "--- {} ({})\n+++ {} ({})\n",
        repo.head,
        found.base_mode.as_deref().unwrap_or("absent"),
        found.version.edit.path,
        found.version.mode.as_deref().unwrap_or("absent")
    );
    if found.before != found.bytes {
        crate::snapshot::comparison::append_hunk(
            &mut diff,
            std::str::from_utf8(&found.before)?,
            std::str::from_utf8(&found.bytes)?,
        )?;
    }
    Ok(diff)
}

fn setup_detail(repo: &RepositoryInfo, found: &Inspected) -> Result<String> {
    if found.binary {
        return Ok(format!(
            "Binary. Before {} bytes ({}). After {} bytes ({}).",
            found.before.len(),
            digest(&found.before),
            found.bytes.len(),
            digest(&found.bytes)
        ));
    }
    let diff = text_diff(repo, found)?;
    if diff.len() <= 32 * 1024 {
        return Ok(diff);
    }
    let mut pages = String::new();
    let mut size = 0;
    let mut page = 0;
    for line in diff.split_inclusive('\n') {
        ensure!(
            line.len() <= 32 * 1024,
            "A line exceeds the local review limit."
        );
        if size == 0 || size + line.len() > 32 * 1024 {
            page += 1;
            ensure!(page <= 16, "Select a smaller change for local review.");
            pages.push_str(&format!("Review page {page}\n"));
            size = 0;
        }
        pages.push_str(line);
        size += line.len();
    }
    Ok(pages)
}

pub(crate) struct Selection {
    pub choices: Vec<Value>,
    pub versions: Vec<Version>,
    pub contents: Vec<Vec<u8>>,
}

pub(super) fn freeze(
    store: &crate::store::Store,
    db: &rusqlite::Connection,
    attempt: &str,
    owner: &super::branch::Owner,
) -> Result<()> {
    use crate::snapshot;
    let Some(input) = reservation::input(db, &owner.task)? else {
        return Ok(());
    };
    let (workspace, existing): (String, Option<String>) = db.query_row(
        "SELECT id,json_extract(policy_json,'$.baseline_snapshot_id') FROM workspaces
         WHERE attempt_id=?1 AND base_revision=?2 AND repository_identity=?3",
        rusqlite::params![attempt, input.commit, owner.repo.identity],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if let Some(id) = existing {
        let saved = baseline(db, &owner.task, &id, &input.commit)?;
        let root = setup::db_workspace_root(db)?
            .parent()
            .context(CHANGED)?
            .join("snapshots");
        ensure!(
            uuid::Uuid::parse_str(&id)?.to_string() == id && root.canonicalize()? == root,
            CHANGED
        );
        snapshot::verify_saved(&saved, &json_hash(&saved)?, &root.join(id), None)?;
        ensure!(
            snapshot::clean_candidate_commit(&owner.repo, &saved)?.as_ref() == Some(&input.commit),
            CHANGED
        );
        return Ok(());
    }
    ensure!(
        owner.head == input.commit && owner.repo.head == input.commit,
        CHANGED
    );
    let root = setup::db_workspace_root(db)?
        .parent()
        .context(CHANGED)?
        .join("snapshots");
    snapshot::require_artifacts_excluded(&owner.repo.root, &root)?;
    let id = uuid::Uuid::new_v4().to_string();
    let (manifest, hash) = snapshot::capture(&owner.repo, &owner.repo.root, &root.join(&id))?;
    snapshot::verify_tree_coverage(&manifest, &owner.repo.root)?;
    ensure!(
        snapshot::clean_candidate_commit(&owner.repo, &manifest)?.as_ref() == Some(&input.commit)
            && snapshot::verify_materialized(&manifest, &owner.repo.root)?,
        CHANGED
    );
    let mut connection = store.admission_connection()?;
    let tx = connection.transaction()?;
    super::branch::verify(&tx, attempt)?;
    ensure!(
        reservation::input(&tx, &owner.task)?.as_ref() == Some(&input),
        CHANGED
    );
    let now = chrono::Utc::now().to_rfc3339();
    tx.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
        created_at,original_base,candidate_head,workspace_id,workspace_hash)
        VALUES(?1,?2,'baseline',?3,?4,?5,1,?6,?3,?3,?7,?4)",
        rusqlite::params![id,attempt,input.commit,hash,serde_json::to_string(&manifest)?,now,workspace])?;
    ensure!(tx.execute("UPDATE workspaces SET policy_json=json_set(policy_json,'$.baseline_snapshot_id',?1),updated_at=?2
        WHERE id=?3 AND attempt_id=?4 AND base_revision=?5 AND worktree_head=?5
          AND state IN ('reserved','unknown','recovery_required') AND json_extract(policy_json,'$.baseline_snapshot_id') IS NULL
          AND json_extract(policy_json,'$.workspace_mode')='isolated_worktree'
          AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?6)",
        rusqlite::params![id,now,workspace,attempt,input.commit,owner.task])?==1,CHANGED);
    tx.commit()?;
    Ok(())
}

pub(crate) fn baseline(
    db: &rusqlite::Connection,
    task: &str,
    id: &str,
    commit: &str,
) -> Result<crate::snapshot::SnapshotManifest> {
    let (raw,hash):(String,String) = db.query_row(
        "SELECT s.manifest_json,s.manifest_hash FROM snapshots s
         JOIN task_branch_owners o ON o.attempt_id=s.attempt_id AND o.workspace_id=s.workspace_id
         JOIN task_workspace_plans p ON p.task_id=o.task_id AND p.reserved_base=s.original_base
         WHERE s.id=?1 AND o.task_id=?2 AND o.parent IS NULL AND s.kind='baseline' AND s.complete=1
           AND s.workspace_hash=s.manifest_hash AND s.original_base=?3 AND s.candidate_head=?3 AND s.snapshot_base=?3
           AND json_extract(p.review_json,'$.input.commit')=?3",
        [id,task,commit],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let saved: crate::snapshot::SnapshotManifest = serde_json::from_str(&raw)?;
    ensure!(
        saved.original_base == commit
            && saved.candidate_head == commit
            && saved.baseline_snapshot_id.is_none()
            && json_hash(&saved)? == hash,
        CHANGED
    );
    Ok(saved)
}

struct Entries {
    tree: BTreeMap<String, String>,
    staged: BTreeMap<String, String>,
    names: BTreeMap<String, String>,
}

fn entries(repo: &RepositoryInfo) -> Result<Entries> {
    let mut tree = BTreeMap::new();
    let mut staged = BTreeMap::new();
    let mut names = BTreeMap::new();
    for (cached, data) in [
        (false, git(repo, &["ls-tree", "-rz", &repo.head])?),
        (true, git(repo, &["ls-files", "--stage", "-z"])?),
    ] {
        for row in std::str::from_utf8(&data)?.split_terminator('\0') {
            let (fields, path) = row.split_once('\t').context(CHANGED)?;
            let entry = if cached {
                fields.strip_suffix(" 0").context(CHANGED)?.to_owned()
            } else {
                fields.replace(" blob ", " ")
            };
            let map = if cached { &mut staged } else { &mut tree };
            ensure!(
                map.len() < 8192 && map.insert(path.to_owned(), entry).is_none(),
                CHANGED
            );
            ensure!(
                names
                    .insert(path.to_ascii_lowercase(), path.to_owned())
                    .is_none_or(|p| p == path),
                CHANGED
            );
        }
    }
    Ok(Entries {
        tree,
        staged,
        names,
    })
}

pub(crate) struct Capture {
    pub branch: String,
    pub commit: String,
    pub changes: Vec<Result<ChatPlanChange>>,
}

/// Reads only the requested versions and their committed bases.
pub(crate) fn capture(
    root: &Path,
    identity: &str,
    protected: Option<&ProjectInputs>,
    edits: &[WorkspaceEdit],
    diff_limit: usize,
) -> Result<Capture> {
    let observe = || -> Result<(RepositoryInfo, Value)> {
        let repo = inspect_for_registration(root)?;
        ensure!(
            repo.root == root && repo.identity == identity,
            "The project folder changed. Validate and relink it in Project settings."
        );
        let content = if edits.is_empty() {
            None
        } else {
            Some((index(&repo)?, reservation::git_settings(&repo)?))
        };
        let evidence = json!([repo.head, repo.branch, checkout_identity(&repo)?, content]);
        Ok((repo, evidence))
    };
    let (repo, before) = observe()?;
    let branch = repo
        .branch
        .clone()
        .filter(|name| super::branch::valid(name))
        .context("Check out a named local branch in the project folder before reviewing inputs.")?;
    let mut changes = Vec::with_capacity(edits.len());
    if !edits.is_empty() {
        ensure!(
            valid(edits),
            "Choose one version of each project-relative path."
        );
        let protected = protected.context("Review the project configurations.")?;
        let entries = entries(&repo)?;
        let index = index(&repo)?;
        for edit in edits {
            changes.push(capture_change(
                &repo, protected, &entries, &index, edit, diff_limit,
            ));
        }
    }
    ensure!(
        observe()?.1 == before,
        "The project changed while reading it. Review the inputs again."
    );
    Ok(Capture {
        branch,
        commit: repo.head,
        changes,
    })
}

/// `ls-files --stage` lists an intent-to-add path as a staged empty file, so compare the index with the commit.
fn require_staged(repo: &RepositoryInfo, path: &str, staged: Option<&str>) -> Result<()> {
    let raw = git(
        repo,
        &[
            "diff-index",
            "--cached",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ita-invisible-in-index",
            &repo.head,
            "--",
            path,
        ],
    )?;
    let fields: Vec<_> = std::str::from_utf8(&raw)?.split_terminator('\0').collect();
    let row = fields
        .chunks_exact(2)
        .find(|row| row[1] == path)
        .ok_or(Refused::NotUnfinished)?;
    let (mode, oid) = match staged {
        Some(entry) => blob_parts(entry)?,
        None => ("000000", "0000000000000000000000000000000000000000"),
    };
    let entry: Vec<_> = row[0].split(' ').collect();
    ensure!(
        entry.len() == 5 && entry[1] == mode && entry[3] == oid,
        CHANGED
    );
    Ok(())
}

fn capture_change(
    repo: &RepositoryInfo,
    protected: &ProjectInputs,
    entries: &Entries,
    index: &str,
    edit: &WorkspaceEdit,
    diff_limit: usize,
) -> Result<ChatPlanChange> {
    let path = edit.path.as_str();
    let base = entries.tree.get(path).map(String::as_str);
    ensure!(
        !protected.protects(path) && !base.is_some_and(|entry| entry.starts_with("100755 ")),
        Refused::Protected
    );
    ensure!(
        entries
            .names
            .get(&path.to_ascii_lowercase())
            .is_none_or(|known| known == path),
        CHANGED
    );
    reservation::require_path_attributes(repo, &repo.head, BTreeSet::from([path]), true)?;
    let found = inspect(
        repo,
        &setup::Exclusions::default(),
        edit.clone(),
        base,
        entries.staged.get(path).map(String::as_str),
        index,
        Some(edit.source),
    )?;
    ensure!(
        found.version.mode.as_deref() != Some("100755"),
        Refused::Protected
    );
    if edit.source == EditSource::Index {
        require_staged(repo, path, entries.staged.get(path).map(String::as_str))?;
    }
    ensure!(!found.binary, Refused::Unreviewable);
    let diff = text_diff(repo, &found)?;
    ensure!(diff.len() <= diff_limit, Refused::Unreviewable);
    let content = |mode: Option<String>, bytes: &[u8]| {
        mode.map(|mode| ChatPlanContent {
            mode,
            bytes: bytes.len() as u64,
            sha256: digest(bytes),
        })
    };
    let before = content(found.base_mode, &found.before);
    let after = content(found.version.mode, &found.bytes);
    Ok(ChatPlanChange {
        path: path.to_owned(),
        source: edit.source,
        status: match (&before, &after) {
            (None, _) => ChatPlanChangeStatus::Added,
            (Some(_), Some(_)) => ChatPlanChangeStatus::Modified,
            (Some(_), None) => ChatPlanChangeStatus::Deleted,
        },
        before,
        after,
        diff,
    })
}

pub(super) fn read(
    repo: &RepositoryInfo,
    review: &Review,
    edits: &[WorkspaceEdit],
    preview: bool,
) -> Result<Selection> {
    ensure!(
        valid(edits) && repo.branch.as_ref() == Some(&review.branch) && repo.head == review.base,
        "Check out the exact starting branch and commit to include unfinished edits."
    );
    let key = index(repo)?;
    let excluded = setup::Exclusions::for_edits(repo, &review.copies)?;
    let mut result = Selection {
        choices: vec![],
        versions: vec![],
        contents: vec![],
    };
    let Entries {
        tree,
        staged,
        mut names,
    } = entries(repo)?;
    let mut paths = BTreeSet::new();
    for path in tree.keys().chain(staged.keys()) {
        if tree.get(path) != staged.get(path) {
            paths.insert(path.clone());
        }
    }
    for args in [
        &[
            "ls-files",
            "--modified",
            "--others",
            "--exclude-standard",
            "-z",
        ][..],
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--directory",
            "--exclude-standard",
            "-z",
        ],
    ] {
        for path in std::str::from_utf8(&git(repo, args)?)?.split_terminator('\0') {
            ensure!(paths.len() < 256 && setup::safe_label(path), CHANGED);
            paths.insert(path.to_owned());
        }
    }
    ensure!(paths.len() <= 256, CHANGED);
    for path in &paths {
        ensure!(
            names
                .insert(path.to_ascii_lowercase(), path.clone())
                .is_none_or(|p| p == *path),
            CHANGED
        );
    }
    let mut total = 0;
    for path in paths {
        let base = tree.get(&path).map(String::as_str);
        let cached = staged.get(&path).map(String::as_str);
        let requested = edits.iter().find(|e| e.path == path).map(|e| e.source);
        for source in [EditSource::Index, EditSource::Working] {
            let edit = WorkspaceEdit {
                path: path.clone(),
                source,
            };
            let selected = requested == Some(source);
            if (!preview && !selected) || (source == EditSource::Index && base == cached) {
                continue;
            }
            let version = if valid(std::slice::from_ref(&edit))
                && !review.inputs.contains_key(&path)
                && !reservation::relevant(&path, &BTreeSet::new())
            {
                inspect(repo, &excluded, edit, base, cached, &key, requested).and_then(|found| {
                    let detail = if selected {
                        setup_detail(repo, &found)?
                    } else {
                        String::new()
                    };
                    Ok((found, detail))
                })
            } else {
                Err(anyhow::anyhow!(CHANGED))
            };
            match version {
                Ok((found, detail)) => {
                    let Inspected {
                        version: file,
                        bytes,
                        ..
                    } = found;
                    if preview {
                        let mut row = file.public();
                        row["version_key"] = json!(file.identity);
                        if requested.is_none() {
                            row["digest"] = Value::Null;
                        }
                        row["eligible"] = json!(true);
                        row["reason"] = json!("");
                        row["detail"] = if selected {
                            json!(detail)
                        } else {
                            json!("Select this version to preview the change.")
                        };
                        result.choices.push(row);
                    }
                    if selected {
                        total += detail.len() + bytes.len();
                        ensure!(total <= 16 * 1024 * 1024, CHANGED);
                        result.versions.push(file);
                        result.contents.push(bytes);
                    }
                }
                Err(_) => {
                    ensure!(!selected, CHANGED);
                    result.choices.push(json!({"path":path,"source":source,"eligible":false,"mode":null,
                        "bytes":0,"digest":"","detail":"","status":"excluded",
                        "reason":"Unchanged, ignored, protected, linked or outside the safe review limits."}));
                }
            }
        }
    }
    let current = inspect_for_registration(&repo.root)?;
    ensure!(
        current.head == review.base
            && current.branch.as_ref() == Some(&review.branch)
            && current.identity == repo.identity
            && checkout_identity(&current)? == review.checkout
            && result.versions.len() == edits.len()
            && index(&current)? == key
            && serde_json::to_vec(&result.choices)?.len() <= 2 * 1024 * 1024,
        CHANGED
    );
    Ok(result)
}
