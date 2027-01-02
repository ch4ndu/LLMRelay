use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) mod admission;
pub(crate) mod branch;
pub(crate) mod chat;
pub mod cleanup;
pub(crate) mod overlay;
pub(crate) mod reservation;
pub use reservation::{preview as preview_setup, Request as SetupRequest};
pub(crate) mod setup;
#[cfg(test)]
mod setup_tests;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RepositoryInfo {
    pub root: PathBuf,
    pub common_directory: PathBuf,
    pub identity: String,
    pub head: String,
    pub branch: Option<String>,
    pub dirty: bool,
}

pub(crate) fn git_protected_paths(repo: &RepositoryInfo) -> Result<[PathBuf; 2]> {
    let pointer = repo.root.join(".git");
    let admin = PathBuf::from(git(&repo.root, &["rev-parse", "--absolute-git-dir"])?);
    if !cfg!(target_os = "macos")
        || pointer.canonicalize()? != pointer
        || !admin.canonicalize()?.starts_with(&repo.common_directory)
        || repo.common_directory.canonicalize()? != repo.common_directory
        || !repo.common_directory.is_dir()
    {
        bail!("Cannot protect Git administration. Check the project and workspace.")
    }
    Ok([pointer, repo.common_directory.clone()])
}

pub(crate) fn git_write_denials(repo: &RepositoryInfo) -> Result<String> {
    let [pointer, common] = git_protected_paths(repo)?;
    Ok(format!(
        "(deny file-write* (subpath {}) (subpath {}))\n",
        serde_json::to_string(&pointer)?,
        serde_json::to_string(&common)?,
    ))
}

pub fn inspect(path: &Path) -> Result<RepositoryInfo> {
    let mut repository = inspect_metadata(path)?;
    reservation::require_safe_checkout(&repository, &repository.head, &[])?;
    let status = reservation::bounded_status(
        read_only_git_command(&repository.root)?.args([
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
        ]),
        4 * 1024 * 1024,
    )?;
    if !status.status.success() {
        bail!("Could not verify the working tree.");
    }
    repository.dirty = !status.stdout.is_empty();
    Ok(repository)
}

#[derive(Debug, thiserror::Error)]
#[error("This project needs a first commit.")]
pub(crate) struct NoCommit;

/// Registration needs the physical identity and commit, never working files.
/// Leave dirty unset (false) here: status could execute a configured clean filter.
pub(crate) fn inspect_for_registration(path: &Path) -> Result<RepositoryInfo> {
    if !path.is_absolute() || !path.join(".git").try_exists()? {
        bail!("Choose the top folder of a Git project")
    }
    let repository = inspect_metadata(path)?;
    if repository.root != path.canonicalize()? {
        bail!("Choose the top folder of a Git project")
    }
    Ok(repository)
}

fn inspect_metadata(path: &Path) -> Result<RepositoryInfo> {
    if !path.is_absolute() {
        bail!("repository path must be absolute")
    }
    let query = |cwd: &Path, args: &[&str]| -> Result<String> {
        let output = reservation::bounded_status(read_only_git_command(cwd)?.args(args), 16384)?;
        if !output.status.success() {
            bail!("Could not read Git project information")
        }
        let mut value = String::from_utf8(output.stdout)?;
        if value.ends_with('\n') {
            value.pop();
        }
        Ok(value)
    };
    let root = PathBuf::from(query(path, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let common = PathBuf::from(query(&root, &["rev-parse", "--git-common-dir"])?);
    let common_directory = (if common.is_absolute() {
        common
    } else {
        root.join(common)
    })
    .canonicalize()?;
    let head = reservation::bounded_status(
        read_only_git_command(&root)?.args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            "HEAD^{commit}",
        ]),
        128,
    )?;
    if head.status.code() == Some(1) {
        return Err(NoCommit.into());
    }
    if !head.status.success() {
        bail!("Could not read the current Git commit")
    }
    let head = String::from_utf8(head.stdout)?.trim().to_owned();
    let symbolic = reservation::bounded_status(
        read_only_git_command(&root)?.args(["symbolic-ref", "--quiet", "HEAD"]),
        16384,
    )?;
    let branch = match symbolic.status.code() {
        Some(0) => std::str::from_utf8(&symbolic.stdout)?
            .trim_end_matches('\n')
            .strip_prefix("refs/heads/")
            .map(str::to_owned),
        Some(1) => None,
        _ => bail!("Could not read the current Git branch"),
    };
    let identity = format!("git:{}", common_directory.to_string_lossy());
    Ok(RepositoryInfo {
        root,
        common_directory,
        identity,
        head,
        branch,
        dirty: false,
    })
}

pub fn create_detached_worktree(
    repository: &RepositoryInfo,
    destination: &Path,
    base: &str,
) -> Result<()> {
    create_worktree(repository, destination, base, repository.head == base)
}

#[derive(Debug, thiserror::Error)]
#[error("Another Git operation is active. The workspace has not started.")]
pub(crate) struct BeforeAddBusy;

// Resolve the existing prefix before creating any of the missing directories.
pub(crate) fn isolated_path(project: &Path, target: &Path) -> Result<PathBuf> {
    if !target.is_absolute()
        || target
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        || project.canonicalize()? != project
    {
        bail!("Check the physical project and workspace folders.")
    }
    let mut existing = target;
    loop {
        match existing.symlink_metadata() {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                existing = existing.parent().context("Missing workspace parent.")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut physical = existing.canonicalize()?;
    physical.extend(target.strip_prefix(existing)?.components());
    if [target, physical.as_path()]
        .into_iter()
        .any(|path| path.starts_with(project) || project.starts_with(path))
    {
        bail!(
            "Choose a workspace folder outside the project. Neither folder can contain the other."
        )
    }
    Ok(physical)
}

pub(crate) fn require_isolated_worktree(project: &Path, root: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    if isolated_path(project, root)? != root
        || !root.join(".git").symlink_metadata()?.is_file()
        || root.metadata()?.uid() != unsafe { libc::geteuid() }
    {
        bail!("The task needs its own linked worktree. Review the workspace.")
    }
    require_probe_storage(project)
}

// Attribute probes inside a linked worktree cannot infer the original project path.
fn require_probe_storage(project: &Path) -> Result<()> {
    if std::env::temp_dir().canonicalize()?.starts_with(project) {
        bail!("Choose a temporary folder outside the project.")
    }
    Ok(())
}

pub(crate) fn linked_admin(root: &Path, common: &Path) -> Result<PathBuf> {
    let pointer = root.join(".git");
    let bytes = crate::delivery::regular(&pointer, 4096)?;
    let target = std::str::from_utf8(&bytes)?
        .trim_end()
        .strip_prefix("gitdir: ")
        .context("Cannot confirm checkout registration")?;
    let admin = root.join(target).canonicalize()?;
    if admin.parent() != Some(common.join("worktrees").as_path())
        || crate::delivery::regular(&admin.join("gitdir"), 4096)?
            != format!("{}\n", pointer.display()).as_bytes()
    {
        bail!("The task worktree registration changed. Review the workspace.")
    }
    Ok(admin)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WorktreeLock {
    Missing,
    Managed,
    Personal,
}

fn managed_lock_reason(root: &Path) -> Option<String> {
    if !root.parent()?.ends_with("artifacts/worktrees") {
        return None;
    }
    let attempt = root.file_name()?.to_str()?;
    Some(format!("AgentPane task copy {attempt}"))
}

pub(crate) fn worktree_lock(root: &Path, admin: &Path) -> Result<WorktreeLock> {
    let file = admin.join("locked");
    match file.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorktreeLock::Missing)
        }
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    let recorded = crate::delivery::regular(&file, 4096)?;
    let managed = managed_lock_reason(root)
        .is_some_and(|reason| recorded == format!("{reason}\n").as_bytes());
    Ok(if managed {
        WorktreeLock::Managed
    } else {
        WorktreeLock::Personal
    })
}

// The caller holds the repository lock and has verified who created this worktree.
fn lock_managed_worktree(repository: &RepositoryInfo, root: &Path) -> Result<()> {
    let admin = linked_admin(root, &repository.common_directory)?;
    let reason = managed_lock_reason(root).context("This is not a managed task copy.")?;
    let path = root.to_str().context("worktree path must be UTF-8")?;
    command(
        &repository.root,
        &["worktree", "lock", "--reason", &reason, "--", path],
    )?;
    if linked_admin(root, &repository.common_directory)? != admin
        || worktree_lock(root, &admin)? != WorktreeLock::Managed
    {
        bail!("The task worktree registration changed. Review the workspace.")
    }
    Ok(())
}

pub(crate) fn create_worktree(
    repository: &RepositoryInfo,
    destination: &Path,
    base: &str,
    inspect_editor: bool,
) -> Result<()> {
    validate_git_path(destination)?;
    let target = isolated_path(&repository.root, destination)?;
    if isolated_path(&repository.common_directory, destination)? != target {
        bail!("The workspace folder changed before creation.")
    }
    require_probe_storage(&repository.root)?;
    let original = checkout_identity(repository)?;
    require_no_gitlinks(&repository.root, &[base])?;
    reservation::check_checkout(repository, base, &[], inspect_editor)?;
    if target.try_exists()? {
        bail!(
            "worktree destination already exists: {}",
            destination.display()
        )
    }
    let parent = target
        .parent()
        .context("worktree destination has no parent")?;
    if destination.parent().is_some_and(|path| {
        path.ends_with("artifacts/worktrees")
            && (path.is_symlink() || repository.root.starts_with(parent))
    }) {
        bail!("Keep the project and the task worktrees folder separate.")
    }
    let source = inspect_for_registration(&repository.root)?;
    if source.root != repository.root
        || source.identity != repository.identity
        || source.common_directory != repository.common_directory
        || checkout_identity(&source)? != original
    {
        bail!("The project changed before workspace creation.")
    }
    std::fs::create_dir_all(parent)?;
    resolve_commit(repository, base)?;
    let _write =
        crate::snapshot::comparison::delivery::repository_lock(&repository.common_directory)
            .map_err(|error| {
                // Only the nonblocking flock carries context around an IO source.
                if error
                    .chain()
                    .nth(1)
                    .and_then(|e| e.downcast_ref::<std::io::Error>())
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
                {
                    error.context(BeforeAddBusy)
                } else {
                    error
                }
            })?;
    if checkout_identity(repository)? != original
        || isolated_path(&repository.root, destination)? != target
        || target.try_exists()?
    {
        bail!("The project or workspace folder changed before creation.")
    }
    let lock_reason = managed_lock_reason(&target);
    let mut add = vec!["worktree", "add", "--detach", "--no-checkout"];
    if let Some(reason) = &lock_reason {
        add.extend(["--lock", "--reason", reason.as_str()]);
    }
    add.extend([
        "--",
        target
            .to_str()
            .context("worktree destination must be UTF-8")?,
        base,
    ]);
    command(&repository.root, &add)?;
    let created = inspect_for_registration(destination)?;
    require_isolated_worktree(&repository.root, &created.root)?;
    if created.root != target
        || created.identity != repository.identity
        || created.head != base
        || created.branch.is_some()
    {
        bail!("created worktree identity/base does not match reservation")
    }
    let identity = checkout_identity(&created)?;
    let admin = linked_admin(&created.root, &created.common_directory)?;
    if lock_reason.is_some() && worktree_lock(&created.root, &admin)? != WorktreeLock::Managed {
        bail!("Git did not lock the new task worktree. Review the workspace.")
    }
    let verify_roots = || -> Result<()> {
        if destination.canonicalize()? != target
            || checkout_identity(repository)? != original
            || checkout_identity(&created)? != identity
            || linked_admin(&created.root, &created.common_directory)? != admin
        {
            bail!("The project or workspace folder changed during checkout.")
        }
        Ok(())
    };
    crate::service::ownership::remember_worktree(repository, destination);
    // Conditional Git configuration can change in a linked worktree. Verify it before
    // checkout and never force replacement of a file that appeared in the meantime.
    reservation::git_settings(&created)?;
    verify_roots()?;
    command(&created.root, &["read-tree", base])?;
    reservation::require_safe_checkout(&created, base, &[])?;
    verify_roots()?;
    command(&created.root, &["checkout-index", "--all", "-u"])?;
    let checked = inspect(destination)?;
    verify_roots()?;
    if checked.root != target
        || checked.identity != created.identity
        || checked.head != base
        || checked.branch.is_some()
        || checked.dirty
    {
        bail!("The new workspace changed before checkout completed.")
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("This repository contains Git submodules, which AgentPane cannot snapshot safely yet. Use a project without submodules before preparing this task.")]
pub(crate) struct GitlinksUnsupported;

pub(crate) fn require_no_gitlinks(root: &Path, revisions: &[&str]) -> Result<()> {
    for revision in revisions {
        validate_git_ref(revision)?;
    }
    let inventories = std::iter::once(vec!["ls-files", "--stage", "-z", "--"]).chain(
        revisions
            .iter()
            .map(|revision| vec!["ls-tree", "-r", "-z", *revision, "--"]),
    );
    for arguments in inventories {
        let output = reservation::bounded_status(
            read_only_git_command(root)?.args(arguments),
            4 * 1024 * 1024,
        )?;
        if !output.status.success() {
            bail!("Could not inspect the repository for Git submodules; preparation and snapshot verification cannot continue.")
        }
        if output
            .stdout
            .split(|byte| *byte == 0)
            .any(|entry| entry.starts_with(b"160000 "))
        {
            return Err(GitlinksUnsupported.into());
        }
    }
    Ok(())
}

pub(crate) fn policy_mode(policy: &serde_json::Value) -> Result<crate::domain::WorkspaceMode> {
    match policy.get("workspace_mode") {
        None => Ok(crate::domain::WorkspaceMode::IsolatedWorktree),
        Some(value) => serde_json::from_value(value.clone()).context("invalid workspace mode"),
    }
}

pub(crate) fn checkout_identity(repository: &RepositoryInfo) -> Result<serde_json::Value> {
    checkout_identity_at(&repository.root, &repository.common_directory)
}

pub(crate) fn checkout_identity_at(root: &Path, common: &Path) -> Result<serde_json::Value> {
    use std::os::unix::fs::MetadataExt;
    let root = root.metadata()?;
    let common = common.metadata()?;
    Ok(
        serde_json::json!({"root":{"device":root.dev(),"inode":root.ino()},"common":{"device":common.dev(),"inode":common.ino()}}),
    )
}

pub(crate) fn require_checkout_environment() -> Result<()> {
    for selector in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ] {
        if std::env::var_os(selector).is_some() {
            bail!("Clear inherited {selector} in the service environment before Main checkout preparation; Git selectors must not replace the registered checkout or starting index")
        }
    }
    Ok(())
}

pub(crate) struct CheckedCheckoutResult {
    policy: String,
    snapshot: String,
    manifest_hash: String,
}

impl CheckedCheckoutResult {
    pub(crate) fn recheck(&self, connection: &rusqlite::Connection, attempt: &str) -> Result<()> {
        let current: bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
            JOIN claims c ON c.attempt_id=a.id AND c.state='running' AND c.repository_identity=w.repository_identity
            JOIN snapshots s ON s.id=?2 AND s.attempt_id=a.id AND s.complete=1
            WHERE a.id=?1 AND w.policy_json=?3 AND s.manifest_hash=?4 AND a.candidate_hash=s.manifest_hash)",
            rusqlite::params![attempt,self.snapshot,self.policy,self.manifest_hash], |row|row.get(0))?;
        let active: bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
            WHERE g.attempt_id=?1 AND (s.status NOT IN ('exited','launch_failed') OR (s.status='exited' AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)!=1)))
            OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1 AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))",
            rusqlite::params![attempt], |row|row.get(0))?;
        if !current || active {
            bail!("The reviewed checkout or its process ownership changed before acceptance; reload the result")
        }
        let task: String = connection.query_row(
            "SELECT task_id FROM attempts WHERE id=?1",
            rusqlite::params![attempt],
            |row| row.get(0),
        )?;
        crate::workflow::validate_workspace_checkout(
            connection,
            &task,
            &serde_json::from_str(&self.policy)?,
        )
    }
}

pub(crate) fn check_reviewed_checkout(
    store: &crate::store::Store,
    attempt: &str,
) -> Result<Option<CheckedCheckoutResult>> {
    let (task, path, policy, snapshot, hash, manifest): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = {
        let connection = store.lock()?;
        connection.query_row("SELECT a.task_id,w.path,w.policy_json,s.id,s.manifest_hash,s.manifest_json FROM attempts a
            LEFT JOIN workspaces w ON w.attempt_id=a.id LEFT JOIN snapshots s ON s.id=COALESCE(a.accepted_snapshot_id,
              (SELECT snapshot_id FROM workflow_result_bindings WHERE attempt_id=a.id AND candidate_hash=a.candidate_hash ORDER BY created_at DESC LIMIT 1))
            WHERE a.id=?1",rusqlite::params![attempt], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)))?
    };
    let Some(policy) = policy else {
        if crate::workflow::task_workspace_mode(&*store.lock()?, &task)?
            == crate::domain::WorkspaceMode::MainCheckout
        {
            bail!("Main acceptance requires its prepared borrowed checkout and reviewed snapshot")
        }
        return Ok(None);
    };
    let value: serde_json::Value = serde_json::from_str(&policy)?;
    if policy_mode(&value)? != crate::domain::WorkspaceMode::MainCheckout {
        return Ok(None);
    }
    require_checkout_environment()?;
    let reader = store.independent_reader()?;
    crate::workflow::validate_workspace_checkout(&*reader.lock()?, &task, &value)?;
    let authorization: crate::domain::TaskCheckoutScope =
        serde_json::from_value(value["checkout_authorization"].clone())?;
    let path = path.context("Main acceptance has no recorded checkout path")?;
    let root = Path::new(&path).canonicalize()?;
    let repository = inspect(&root)?;
    if value["checkout_identity"] != checkout_identity(&repository)? {
        bail!("The borrowed checkout's physical identity changed after preparation; cancel or relink before accepting")
    }
    let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(
        &manifest.context("Main acceptance has no complete reviewed snapshot")?,
    )?;
    if root.to_str() != Some(authorization.checkout_root.as_str())
        || repository.root != root
        || repository.identity != authorization.repository_identity
        || !crate::snapshot::verify_materialized(&manifest, &root)?
    {
        let mut connection = store.lock()?;
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed=tx.execute("UPDATE attempts SET status='held' WHERE id=?1 AND status IN ('running','held') AND candidate_hash=?2
            AND EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=?1 AND policy_json=?3)",rusqlite::params![attempt,hash,policy])?;
        if changed == 1 {
            tx.execute("UPDATE tasks SET attention='needs_input',version=version+1,updated_at=?1 WHERE id=?2 AND lifecycle='awaiting_review' AND attention!='needs_input'",
                rusqlite::params![chrono::Utc::now().to_rfc3339(),task])?;
            tx.execute("UPDATE workflow_result_bindings SET state_reason='The live Main checkout changed after review; restore reviewed bytes or cancel and authorize a new task to preserve the new edits'
                WHERE attempt_id=?1 AND candidate_hash=?2 AND state='awaiting_human'",rusqlite::params![attempt,hash])?;
        }
        tx.commit()?;
        bail!("The Main checkout changed after review. Restore the reviewed bytes, or cancel this task and authorize the current checkout for a new task; user files were left unchanged.")
    }
    let checked = CheckedCheckoutResult {
        policy,
        snapshot: snapshot.context("Missing reviewed snapshot")?,
        manifest_hash: hash.context("Missing reviewed snapshot hash")?,
    };
    checked.recheck(&*reader.lock()?, attempt)?;
    Ok(Some(checked))
}

pub(crate) fn prepare(
    repository: &RepositoryInfo,
    destination: &Path,
    base: &str,
    policy: &serde_json::Value,
) -> Result<()> {
    if policy_mode(policy)? == crate::domain::WorkspaceMode::IsolatedWorktree {
        return create_detached_worktree(repository, destination, base);
    }
    require_checkout_environment()?;
    require_no_gitlinks(&repository.root, &[base])?;
    if policy["workspace_ownership"].as_str() != Some("borrowed_checkout") {
        bail!("Main checkout preparation requires explicit borrowed workspace ownership")
    }
    let scope: crate::domain::TaskCheckoutScope =
        serde_json::from_value(policy["checkout_authorization"].clone())
            .context("Main checkout preparation requires its frozen authorization")?;
    let registered = inspect(&repository.root)?;
    if policy
        .get("checkout_identity")
        .is_some_and(|frozen| checkout_identity(&registered).ok().as_ref() != Some(frozen))
    {
        bail!("The Main checkout's physical root or Git metadata changed after preparation; recover the borrowed workspace before continuing")
    }
    let selected = destination.canonicalize()
        .context("The authorized checkout is unavailable. Relink the project and authorize it with Queue task.")?;
    if scope.workspace_mode != crate::domain::WorkspaceMode::MainCheckout
        || selected != registered.root
        || selected != Path::new(&scope.checkout_root)
        || registered.root != repository.root
        || registered.common_directory != repository.common_directory
        || registered.identity != repository.identity
        || registered.identity != scope.repository_identity
        || registered.head != base
    {
        bail!("The authorized checkout root, repository or commit changed. Relink the project and authorize the displayed checkout with Queue task; no checkout files were changed.")
    }
    Ok(())
}

pub fn resolve_commit(repository: &RepositoryInfo, git_ref: &str) -> Result<String> {
    validate_git_ref(git_ref)?;
    git(
        &repository.root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{git_ref}^{{commit}}"),
        ],
    )
}

pub fn is_ancestor(repository: &RepositoryInfo, ancestor: &str, descendant: &str) -> Result<bool> {
    validate_git_ref(ancestor)?;
    validate_git_ref(descendant)?;
    let status = reservation::bounded_status(
        read_only_git_command(&repository.root)?.args([
            "merge-base",
            "--is-ancestor",
            "--",
            ancestor,
            descendant,
        ]),
        4096,
    )?
    .status;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("git merge-base failed"),
    }
}

pub fn tree_entry(repository: &RepositoryInfo, commit: &str, path: &str) -> Result<Option<String>> {
    validate_git_ref(commit)?;
    validate_git_path(Path::new(path))?;
    let output = reservation::bounded_status(
        read_only_git_command(&repository.root)?
            .env("GIT_LITERAL_PATHSPECS", "1")
            .args(["ls-tree", commit, "--", path]),
        16384,
    )?;
    if !output.status.success() {
        bail!("git ls-tree failed for {path}")
    }
    let value = String::from_utf8(output.stdout)?.trim().to_owned();
    Ok((!value.is_empty()).then_some(value))
}

/// The commit currently checked out at `root`.
pub fn head(root: &Path) -> Result<String> {
    git(root, &["rev-parse", "--verify", "--end-of-options", "HEAD"])
}

/// The bytes of each path in `revision`, or `None` when the commit has no blob
/// there. One batched `git cat-file` process reads every requested path.
pub fn committed_files(
    root: &Path,
    revision: &str,
    paths: &[&str],
) -> Result<Vec<Option<Vec<u8>>>> {
    read_committed_files(root, revision, paths, None)?
        .context("an unbounded git cat-file read cannot exceed a bound")
}

/// Preview and configuration must bind the same regular files, even in a
/// checkout with replace refs, a clean filter or pathspec characters.
pub(crate) fn committed_guides(
    common: &Path,
    revision: &str,
    paths: &[&str],
    limit: usize,
) -> Result<Vec<Vec<u8>>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    if !matches!(revision.len(), 40 | 64) || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Invalid registered revision")
    }
    let git = || -> Result<Command> {
        let mut command = read_only_git_command(common)?;
        command
            .env("GIT_DIR", common)
            .env("GIT_LITERAL_PATHSPECS", "1");
        Ok(command)
    };
    for path in paths {
        validate_git_path(Path::new(path))?;
    }
    let output = reservation::bounded_status(
        git()?
            .args(["ls-tree", "-lz", "--full-tree", revision, "--"])
            .args(paths),
        4 * 1024 * 1024,
    )?;
    if !output.status.success() {
        bail!("Could not inspect the registered commit")
    }
    let mut files = std::collections::BTreeMap::new();
    for entry in std::str::from_utf8(&output.stdout)?.split_terminator('\0') {
        let (metadata, path) = entry.split_once('\t').context("Malformed Git file")?;
        let mut fields = metadata.split_ascii_whitespace();
        if !matches!(fields.next(), Some("100644" | "100755")) || fields.next() != Some("blob") {
            continue;
        }
        let oid = fields.next().context("Missing file identity")?;
        let size: usize = fields.next().context("Missing file size")?.parse()?;
        if size > limit {
            bail!("guidance file {path} exceeds {limit} bytes")
        }
        files.insert(path, oid);
    }
    let objects = paths.iter().map(|&path| {
        let oid = files.get(path).with_context(|| format!(
            "guidance file {path} is not a committed regular file at the registered commit {revision}"
        ))?;
        Ok((*oid, path))
    }).collect::<Result<Vec<_>>>()?;
    snapshot_blobs(
        common,
        git()?,
        &objects,
        limit,
        limit.saturating_mul(paths.len()),
    )?
    .into_iter()
    .map(|blob| blob.context("Missing guide content"))
    .collect()
}

/// Reads one extra byte to detect overflow, then kills and reaps the exact
/// child before returning `None` instead of buffering a large historical blob.
pub(crate) fn committed_files_within(
    root: &Path,
    revision: &str,
    paths: &[&str],
    max_output_bytes: usize,
) -> Result<Option<Vec<Option<Vec<u8>>>>> {
    read_committed_files(root, revision, paths, Some(max_output_bytes))
}

fn read_committed_files(
    root: &Path,
    revision: &str,
    paths: &[&str],
    max_output_bytes: Option<usize>,
) -> Result<Option<Vec<Option<Vec<u8>>>>> {
    validate_git_ref(revision)?;
    for path in paths {
        validate_git_path(Path::new(path))?;
    }
    read_git_batch(
        root,
        read_only_git_command(root)?,
        paths.iter().map(|path| format!("{revision}:{path}")),
        max_output_bytes,
        None,
    )
}

pub(crate) fn snapshot_blobs(
    root: &Path,
    command: Command,
    objects: &[(&str, &str)],
    file_limit: usize,
    total_limit: usize,
) -> Result<Vec<Option<Vec<u8>>>> {
    read_git_batch(
        root,
        command,
        objects.iter().map(|&(oid, _)| oid.to_owned()),
        None,
        Some((objects, file_limit, total_limit)),
    )?
    .context("unbounded Git batch response exceeded its bound")
}

struct GitBatchChild(std::process::Child, std::time::Instant);

impl std::io::Read for GitBatchChild {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        use std::os::fd::AsRawFd;
        let pipe = self
            .0
            .stdout
            .as_mut()
            .ok_or(std::io::ErrorKind::BrokenPipe)?;
        let mut event = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        while std::time::Instant::now() < self.1 {
            match unsafe { libc::poll(&mut event, 1, 100) } {
                -1 => return Err(std::io::Error::last_os_error()),
                0 => continue,
                _ => return std::io::Read::read(pipe, buffer),
            }
        }
        Err(std::io::ErrorKind::TimedOut.into())
    }
}

impl Drop for GitBatchChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn read_git_batch(
    root: &Path,
    mut command: Command,
    requests: impl IntoIterator<Item = String>,
    max_output_bytes: Option<usize>,
    snapshot_limits: Option<(&[(&str, &str)], usize, usize)>,
) -> Result<Option<Vec<Option<Vec<u8>>>>> {
    use std::io::{BufRead, Read, Write};
    let mut child = GitBatchChild(
        command
            .args(["cat-file", "--batch"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .with_context(|| format!("run git cat-file in {}", root.display()))?,
        std::time::Instant::now() + std::time::Duration::from_secs(20),
    );
    let mut stdin = child.0.stdin.take().context("git cat-file stdin")?;
    let mut stdout = std::io::BufReader::new(&mut child);
    let mut total_output = 0_usize;
    let mut total_blob_bytes = 0_usize;
    let mut files = Vec::new();
    let mut header = Vec::new();
    // Read each response before issuing the next request, so neither pipe can
    // fill while Git is waiting for the other pipe to drain.
    for (index, request) in requests.into_iter().enumerate() {
        if request.len() >= 4096 {
            bail!("Git file request exceeds the path limit")
        }
        writeln!(stdin, "{request}")?;
        header.clear();
        let header_bound = max_output_bytes
            .map(|limit| limit.saturating_sub(total_output).saturating_add(1))
            .unwrap_or_else(|| request.len().saturating_add(128));
        let count = (&mut stdout)
            .take(header_bound as u64)
            .read_until(b'\n', &mut header)?;
        total_output = total_output.saturating_add(count);
        if max_output_bytes.is_some_and(|limit| total_output > limit) {
            return Ok(None);
        }
        let header = header
            .strip_suffix(b"\n")
            .context("truncated git cat-file header")?;
        let header = std::str::from_utf8(header)?;
        if header.ends_with(" missing") || header.ends_with(" ambiguous") {
            files.push(None);
            continue;
        }
        let mut fields = header.split(' ');
        let (Some(_), Some(kind), Some(size), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            bail!("unexpected git cat-file header")
        };
        let size: usize = size.parse()?;
        total_output = total_output.saturating_add(size).saturating_add(1);
        if max_output_bytes.is_some_and(|limit| total_output > limit) {
            return Ok(None);
        }
        if let Some((objects, file_limit, total_limit)) = snapshot_limits {
            let (_, path) = objects.get(index).context("missing snapshot batch path")?;
            if size > file_limit {
                bail!("integration blob exceeds 10 MiB: {path}")
            }
            total_blob_bytes = total_blob_bytes.saturating_add(size);
            if total_blob_bytes > total_limit {
                bail!("snapshot exceeds 100 MiB bound")
            }
        }
        let mut content = Vec::new();
        let read = (&mut stdout).take(size as u64).read_to_end(&mut content)?;
        if read != size {
            bail!("git cat-file object was truncated")
        }
        let mut newline = [0_u8];
        stdout.read_exact(&mut newline)?;
        if newline != [b'\n'] {
            bail!("git cat-file object has no terminator")
        }
        files.push((kind == "blob").then_some(content));
    }
    drop(stdin);
    drop(stdout);
    loop {
        if let Some(status) = child.0.try_wait()? {
            if !status.success() {
                bail!("git cat-file failed in {}", root.display())
            }
            break;
        }
        if std::time::Instant::now() >= child.1 {
            bail!("Git file inspection timed out.")
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    Ok(Some(files))
}

pub fn commit_exists(repository: &RepositoryInfo, commit: &str) -> Result<bool> {
    validate_git_ref(commit)?;
    let output = reservation::bounded_status(
        workspace_git_command(&repository.root)?.args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{commit}^{{commit}}"),
        ]),
        128,
    )?;
    Ok(output.status.success())
}

/// Compare Git's index with the attempt base without reading worktree bytes,
/// running an external diff, or exposing the index to the role.
pub(crate) fn index_matches_base(root: &Path, base: &str) -> Result<bool> {
    validate_git_ref(base)?;
    let output = reservation::bounded_status(
        workspace_git_command(root)?.args([
            "diff-index",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            base,
            "--",
        ]),
        4096,
    )?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("Git index comparison unavailable"),
    }
}

fn validate_git_ref(value: &str) -> Result<()> {
    if value.trim().is_empty() || unsafe_git_operand(value.as_bytes()) {
        bail!("invalid Git revision")
    }
    Ok(())
}

fn validate_git_path(path: &Path) -> Result<()> {
    let value = path.as_os_str().as_encoded_bytes();
    if value.is_empty() || unsafe_git_operand(value) {
        bail!("invalid Git path")
    }
    Ok(())
}

fn unsafe_git_operand(value: &[u8]) -> bool {
    value.starts_with(b"-")
        || value
            .iter()
            .any(|&byte| matches!(byte, b'\0' | b'\r' | b'\n'))
}

pub(crate) fn workspace_git_command(cwd: &Path) -> Result<Command> {
    let inherited = std::env::vars_os();
    git_command_with_env(cwd, inherited.map(|(key, _)| key))
}

pub(crate) fn read_only_git_command(cwd: &Path) -> Result<Command> {
    let mut command = workspace_git_command(cwd)?;
    command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null());
    Ok(command)
}

fn git_command_with_env(
    cwd: &Path,
    inherited: impl Iterator<Item = std::ffi::OsString>,
) -> Result<Command> {
    validate_git_path(cwd)?;
    let mut command = Command::new("git");
    for key in inherited.filter(|key| key.as_encoded_bytes().starts_with(b"GIT_")) {
        command.env_remove(key);
    }
    command.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "protocol.ext.allow=never",
    ]);
    command.arg("-C").arg(cwd);
    command
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0");
    Ok(command)
}

fn git(cwd: &Path, arguments: &[&str]) -> Result<String> {
    let output = reservation::bounded_status(workspace_git_command(cwd)?.args(arguments), 16384)
        .with_context(|| format!("run git {} in {}", arguments.join(" "), cwd.display()))?;
    if !output.status.success() {
        bail!("git {} failed", arguments.join(" "))
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn command(cwd: &Path, arguments: &[&str]) -> Result<()> {
    git(cwd, arguments).map(|_| ())
}

#[cfg(test)]
mod preparation_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn workspace_git_strips_overrides_and_disables_external_execution_hooks() {
        use std::ffi::OsStr;

        let command = git_command_with_env(
            Path::new("."),
            ["GIT_DIR", "GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0", "HOME"]
                .into_iter()
                .map(Into::into),
        )
        .unwrap();
        let env = command
            .get_envs()
            .collect::<std::collections::BTreeMap<_, _>>();
        for key in ["GIT_DIR", "GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0"] {
            assert_eq!(env.get(OsStr::new(key)), Some(&None));
        }
        assert!(!env.contains_key(OsStr::new("HOME")));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "protocol.ext.allow=never",
                "-C",
                ".",
            ]
            .map(OsStr::new)
        );
        for operand in ["-option", "name\0tail", "name\rtail", "name\ntail"] {
            assert!(validate_git_ref(operand).is_err());
            assert!(validate_git_path(Path::new(operand)).is_err());
        }
        assert!(validate_git_ref("refs/heads/main").is_ok());
        assert!(validate_git_path(Path::new("directory/file with spaces")).is_ok());
    }

    #[test]
    fn borrowed_checkout_preserves_dirty_baseline_and_refuses_scope_drift() {
        let root =
            std::env::temp_dir().join(format!("agentpane-checkout-{}", uuid::Uuid::new_v4()));
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        command(&checkout, &["init"]).unwrap();
        std::fs::write(checkout.join("tracked.txt"), b"committed\n").unwrap();
        std::fs::write(
            checkout.join(".gitignore"),
            b"ignored.txt\nignored-snapshots/\n",
        )
        .unwrap();
        command(&checkout, &["add", "."]).unwrap();
        command(
            &checkout,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "fixture",
            ],
        )
        .unwrap();
        let repository = inspect(&checkout).unwrap();
        assert!(index_matches_base(&checkout, &repository.head).unwrap());
        std::fs::write(checkout.join("tracked.txt"), b"staged only\n").unwrap();
        command(&checkout, &["add", "tracked.txt"]).unwrap();
        std::fs::write(checkout.join("tracked.txt"), b"committed\n").unwrap();
        assert!(!index_matches_base(&checkout, &repository.head).unwrap());
        command(&checkout, &["add", "tracked.txt"]).unwrap();
        assert!(index_matches_base(&checkout, "missing-revision").is_err());
        crate::snapshot::require_artifacts_excluded(
            &repository.root,
            &repository.root.join("ignored-snapshots"),
        )
        .unwrap();
        assert!(crate::snapshot::require_artifacts_excluded(
            &repository.root,
            &repository.root.join("eligible-snapshots")
        )
        .is_err());
        let scope = crate::domain::TaskCheckoutScope {
            task_id: "task".into(),
            project_id: "project".into(),
            checkout_root: repository.root.to_str().unwrap().into(),
            repository_identity: repository.identity.clone(),
            workspace_mode: crate::domain::WorkspaceMode::MainCheckout,
            selection_revision: 1,
            selection_hash: "selection".into(),
            writer_policy_hash: "writer".into(),
            configuration_hash: "configuration".into(),
            scope_hash: "scope".into(),
        };
        let policy = serde_json::json!({"workspace_mode":"main_checkout",
            "workspace_ownership":"borrowed_checkout","checkout_authorization":scope});
        std::fs::write(checkout.join("tracked.txt"), b"preexisting tracked\n").unwrap();
        std::fs::write(checkout.join("new.txt"), b"preexisting untracked\0bytes").unwrap();
        std::fs::set_permissions(
            checkout.join("new.txt"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::write(checkout.join("ignored.txt"), b"outside snapshot coverage").unwrap();
        prepare(&repository, &checkout, &repository.head, &policy).unwrap();
        assert!(!root.join("worktrees").exists());
        let baseline = repository.root.join("ignored-snapshots/baseline");
        let (first, first_hash) =
            crate::snapshot::capture(&repository, &checkout, &baseline).unwrap();
        crate::snapshot::require_artifacts_excluded(
            &repository.root,
            &repository.root.join("ignored-snapshots"),
        )
        .unwrap();
        let (second, second_hash) =
            crate::snapshot::capture(&repository, &checkout, &root.join("verification")).unwrap();
        assert!(crate::snapshot::task_changed_paths(&first, &second)
            .unwrap()
            .is_empty());
        crate::snapshot::require_stable_preparation(&first, &second).unwrap();
        assert_eq!(first_hash, second_hash);
        assert_eq!(first.original_base, repository.head);
        assert_eq!(first.repository_identity, repository.identity);
        std::fs::write(checkout.join("task.txt"), b"agent change\n").unwrap();
        let (changed, _) =
            crate::snapshot::capture(&repository, &checkout, &root.join("candidate")).unwrap();
        assert_eq!(
            crate::snapshot::task_changed_paths(&first, &changed).unwrap(),
            vec!["task.txt"]
        );
        assert!(!crate::snapshot::verify_materialized(&first, &checkout).unwrap());
        std::fs::remove_file(checkout.join("task.txt")).unwrap();
        assert_eq!(
            std::fs::read(baseline.join("tracked.txt")).unwrap(),
            b"preexisting tracked\n"
        );
        assert_eq!(
            std::fs::read(baseline.join("new.txt")).unwrap(),
            b"preexisting untracked\0bytes"
        );
        assert_eq!(
            std::fs::metadata(baseline.join("new.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        assert!(!first
            .entries
            .iter()
            .any(|entry| entry.path == "ignored.txt"));
        for cause in ["mode", "content"] {
            std::fs::set_permissions(
                checkout.join("new.txt"),
                std::fs::Permissions::from_mode(if cause == "mode" { 0o644 } else { 0o755 }),
            )
            .unwrap();
            if cause == "content" {
                std::fs::write(checkout.join("new.txt"), b"external change").unwrap();
            }
            let (changed, _) =
                crate::snapshot::capture(&repository, &checkout, &root.join(cause)).unwrap();
            let error = crate::snapshot::require_stable_preparation(&first, &changed).unwrap_err();
            assert!(
                error.to_string().contains("checkout changed"),
                "{cause}: {error}"
            );
            assert!(!crate::snapshot::verify_materialized(&first, &checkout).unwrap());
        }
        let before = std::fs::read(checkout.join("new.txt")).unwrap();
        let mut unowned = policy.clone();
        unowned
            .as_object_mut()
            .unwrap()
            .remove("workspace_ownership");
        assert!(prepare(&repository, &checkout, &repository.head, &unowned).is_err());
        assert!(prepare(&repository, &checkout, "different-head", &policy).is_err());
        let isolated = root.join("isolated");
        prepare(
            &repository,
            &isolated,
            &repository.head,
            &serde_json::json!({}),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(isolated.join("tracked.txt")).unwrap(),
            b"committed\n"
        );
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&checkout, &alias).unwrap();
        prepare(&repository, &alias, &repository.head, &policy).unwrap();
        let nested = alias.join("artifacts/worktrees/task");
        let error = create_detached_worktree(&repository, &nested, &repository.head).unwrap_err();
        assert!(error.to_string().contains("outside the project"));
        assert!(!checkout.join("artifacts").exists());
        assert!(isolated_path(&repository.root, &root).is_err());
        std::fs::remove_file(&alias).unwrap();
        std::os::unix::fs::symlink(&isolated, &alias).unwrap();
        assert_eq!(inspect(&alias).unwrap().identity, repository.identity);
        let error = prepare(&repository, &alias, &repository.head, &policy).unwrap_err();
        assert!(
            error.to_string().contains("authorized checkout root"),
            "{error}"
        );
        assert_eq!(std::fs::read(checkout.join("new.txt")).unwrap(), before);
        assert_eq!(
            std::fs::read(checkout.join("tracked.txt")).unwrap(),
            b"preexisting tracked\n"
        );
        assert!(checkout.join(".git").exists());
        command(
            &checkout,
            &["worktree", "remove", isolated.to_str().unwrap()],
        )
        .unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
