use super::overlay;
use super::{
    checkout_identity, inspect_for_registration, read_only_git_command, setup, RepositoryInfo,
};
use crate::domain::{TaskDto, WorkspaceEdit, WorkspaceMode, WorkspacePlan};
use crate::provider_compatibility::BundleSet;
use crate::store::{json_hash, Store};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};

mod projection;
pub(crate) use projection::DisplayInspections;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    #[serde(default)]
    pub edits: Vec<WorkspaceEdit>,
    pub task_id: String,
    #[serde(default, deserialize_with = "crate::domain::supplied_branch")]
    pub starting_branch: Option<String>,
    pub expected_version: i64,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub commands: Vec<String>,
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Review {
    pub(super) branch: String,
    pub(super) base: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<overlay::Input>,
    pub(super) checkout: Value,
    policy: String,
    pub(super) inputs: BTreeMap<String, String>,
    pub(super) copies: Vec<setup::CopyInput>,
    pub(super) commands: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) delivery_copy: bool,
}

struct Reviewed {
    review: Review,
    reserved: Option<String>,
}

fn saved(db: &Connection, task: &str) -> Result<Option<Reviewed>> {
    let row: Option<(String, String, String, Option<String>)> = db.query_row(
        "SELECT branch,reviewed_base,review_json,reserved_base FROM task_workspace_plans WHERE task_id=?1",
        [task], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    row.map(|(branch, base, raw, reserved)| {
        let review: Review = serde_json::from_str(&raw)?;
        ensure!(
            review.branch == branch
                && review.base == base
                && review.input.as_ref().is_none_or(|input| {
                    input.parent == base
                        && input.valid()
                        && reserved.as_ref().is_none_or(|pin| pin == &input.commit)
                }),
            "Refresh and review the workspace again."
        );
        Ok(Reviewed { review, reserved })
    })
    .transpose()
}

fn save(tx: &Transaction<'_>, task: &str, review: &Review, explicit: bool) -> Result<()> {
    let rows = tx.execute(
        "INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review) VALUES(?1,?2,?3,?4,?5)
         ON CONFLICT(task_id) DO UPDATE SET branch=excluded.branch,reviewed_base=excluded.reviewed_base,
            review_json=excluded.review_json,explicit_review=excluded.explicit_review WHERE reserved_base IS NULL",
        params![task, review.branch, review.base, serde_json::to_string(review)?, explicit],
    )?;
    ensure!(rows == 1, "This task already has a reserved workspace.");
    Ok(())
}

pub(crate) fn ordinary(db: &Connection, task: &str) -> Result<bool> {
    Ok(
        crate::workflow::task_workspace_mode(db, task)? == WorkspaceMode::IsolatedWorktree
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
           WHERE t.id=?1 AND p.internal_purpose IS NULL
           AND NOT EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM trip_setup_operations WHERE validation_task_id=t.id))",
                [task],
                |r| r.get::<_, bool>(0),
            )?,
    )
}

fn can_review(db: &Connection, task: &str, version: i64) -> Result<bool> {
    let chat_hold = crate::chat::project_hold("t.project_id");
    Ok(!crate::workflow::start::restore_held(db)? && db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM tasks t WHERE t.id=?1 AND version=?2 AND archived_at IS NULL
         AND lifecycle IN ('backlog','ready') AND attention IN ('none','queued_capacity','blocked','needs_input','run_next_requested')
         AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id)
         AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
         AND NOT {chat_hold}
         AND NOT EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=t.id AND authorization_id IS NOT NULL))"),
        params![task, version], |r| r.get::<_, bool>(0))?)
}

pub(crate) fn project(db: &Connection, task: &str) -> Result<(RepositoryInfo, String)> {
    let id: String = db.query_row("SELECT project_id FROM tasks WHERE id=?1", [task], |r| {
        r.get(0)
    })?;
    registered_project(db, &id)
}

fn registered_project(db: &Connection, project: &str) -> Result<(RepositoryInfo, String)> {
    let (path, identity, reference): (String, String, String) = db.query_row(
        "SELECT p.repository_path,p.repository_identity,p.base_revision FROM projects p
         WHERE p.id=?1",
        [project],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let repo = inspect_for_registration(Path::new(&path))?;
    ensure!(
        repo.root == Path::new(&path) && repo.identity == identity,
        "The project folder changed. Validate and relink it in Project settings."
    );
    Ok((repo, reference))
}

const BASE_CHANGED: &str =
    "The project's starting commit changed or is unavailable. Choose Validate and relink in Project settings.";

fn registered_commit_available(repo: &RepositoryInfo, reference: &str) -> bool {
    // HEAD was already resolved as a commit. A different registered object must resolve to itself.
    reference == repo.head
        || (reference.len() == repo.head.len()
            && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
            && super::resolve_commit(repo, reference).is_ok_and(|oid| oid == reference))
}

pub(crate) fn starting_project(
    db: &Connection,
    project: &str,
    task: &str,
) -> Result<(RepositoryInfo, String)> {
    let single =
        crate::workflow::task_family(db, task)? == crate::domain::WorkflowFamily::SingleAgent;
    let (repo, reference) = match registered_project(db, project) {
        Err(error) if single && error.is::<super::NoCommit>() => anyhow::bail!(BASE_CHANGED),
        result => result?,
    };
    if single {
        ensure!(registered_commit_available(&repo, &reference), BASE_CHANGED);
    }
    Ok((repo, reference))
}

fn policy(db: &Connection, task: &str) -> Result<String> {
    let scope: String = db.query_row(
        "SELECT json_array(p.id,p.repository_path,p.repository_identity,p.base_revision,p.settings_json,
            s.family,s.workspace_mode,s.selection_hash,s.selection_revision,s.profile_revision_id,
            s.reviewer_profile_revision_id,s.allow_parallel,s.check_ids_json,e.content_hash,e.config_json,
            r.id,r.config_json,r.adapters_json,r.preflight_json,ps.manifest_hash,
            (SELECT json_group_array(json_array(id,command_kind,executable,arguments_json,shell_command,
                cwd,timeout_seconds,relevant_inputs_json,invalidation_json) ORDER BY id)
             FROM execution_verification_checks WHERE execution_config_revision_id=e.id
             AND id IN (SELECT value FROM json_each(s.check_ids_json))),
            (SELECT json_group_array(json_array(id,command_kind,executable,arguments_json,shell_command,
                cwd,timeout_seconds,relevant_inputs_json,invalidation_json) ORDER BY id)
             FROM trip_verification_checks WHERE config_revision_id=r.id AND enabled=1))
         FROM tasks t JOIN projects p ON p.id=t.project_id
         LEFT JOIN task_workflow_selections s ON s.task_id=t.id
         LEFT JOIN execution_config_revisions e ON e.id=s.execution_config_revision_id
         LEFT JOIN trip_project_state ps ON ps.project_id=p.id AND coalesce(s.family,'trip')='trip'
         LEFT JOIN trip_config_revisions r ON r.id=ps.active_config_revision_id WHERE t.id=?1",
        [task], |r| r.get(0),
    )?;
    json_hash(&scope)
}

fn agents(db: &Connection, task: &str) -> Result<String> {
    let bindings: String = db.query_row(
        "SELECT json_array(
            (SELECT json_group_array(json_array(role,revision,config_json) ORDER BY role)
             FROM role_settings x WHERE task_id=t.id AND revision=(SELECT max(revision) FROM role_settings
                WHERE task_id=t.id AND role=x.role)),
            (SELECT json_group_array(json_array(b.id,b.role,b.executable_version,b.executable_sha256,
                b.capability_key,b.adapter_hash,b.signed_mapping_hash,b.permission_policy) ORDER BY b.id)
             FROM first_use_bindings b WHERE b.project_id=t.project_id AND b.invalidated_at IS NULL
             AND (b.task_id=t.id OR (b.task_id IS NULL AND (b.config_revision_id=ps.active_config_revision_id
                  OR b.execution_config_revision_id=s.execution_config_revision_id)))),
            (SELECT json_group_array(json_array(a.id,a.proof_hash,a.capability_key,a.first_use_id,
                a.prepared_scope_hash,c.executable_version,c.hook_hash,c.status) ORDER BY a.id,c.id)
             FROM profile_admissions a LEFT JOIN capabilities c ON c.config_hash=a.capability_key
             WHERE a.profile_revision_id=s.profile_revision_id AND a.state='activated'
                AND a.execution_config_revision_id=s.execution_config_revision_id))
         FROM tasks t LEFT JOIN task_workflow_selections s ON s.task_id=t.id
         LEFT JOIN trip_project_state ps ON ps.project_id=t.project_id AND coalesce(s.family,'trip')='trip'
         WHERE t.id=?1", [task], |r| r.get(0))?;
    json_hash(&bindings)
}

pub(crate) fn guidance(db: &Connection, task: &str, project: &str) -> Result<BTreeSet<String>> {
    let raw: String = db.query_row(
        "SELECT coalesce(json_extract(coalesce(e.config_json,r.config_json),'$.guidance'),'[]')
         FROM projects p LEFT JOIN task_workflow_selections s ON s.task_id=?1
         LEFT JOIN execution_config_revisions e ON e.id=s.execution_config_revision_id
         LEFT JOIN trip_project_state ps ON ps.project_id=p.id AND coalesce(s.family,'trip')='trip'
         LEFT JOIN trip_config_revisions r ON r.id=ps.active_config_revision_id WHERE p.id=?2",
        [task, project],
        |r| r.get(0),
    )?;
    guide_paths(&raw)
}

fn guide_paths(raw: &str) -> Result<BTreeSet<String>> {
    let guides: Vec<Value> = serde_json::from_str(raw)?;
    ensure!(
        guides.len() <= CONFIGURED_INPUTS,
        "Review the project guides."
    );
    guides
        .iter()
        .map(|v| {
            let path = v
                .as_str()
                .or_else(|| v["path"].as_str())
                .context("Review the project guides.")?;
            ensure!(configured_path(path), "Review the project guide paths.");
            Ok(path.to_owned())
        })
        .collect()
}

/// Older configurations omit guidance. A stored value of another type is not an empty list.
fn configured_guides(config: &str) -> Result<BTreeSet<String>> {
    let config: BTreeMap<String, Value> = serde_json::from_str(config)
        .context("Review the project configurations in Project settings.")?;
    let Some(guidance) = config.get("guidance") else {
        return Ok(BTreeSet::new());
    };
    ensure!(guidance.is_array(), "Review the project guides.");
    guide_paths(&guidance.to_string())
}

const CONFIGURED_INPUTS: usize = 512;

fn configured_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && Path::new(path)
            .components()
            .all(|p| matches!(p, std::path::Component::Normal(_)))
}

/// Guides and check inputs of every configuration this project currently offers.
#[derive(PartialEq)]
pub(crate) struct ProjectInputs(BTreeSet<String>);

impl ProjectInputs {
    pub(crate) fn read(db: &Connection, project: &str) -> Result<Self> {
        ensure!(
            db.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM trip_project_state s WHERE s.project_id=?1
                    AND s.active_config_revision_id IS NOT NULL AND NOT EXISTS(
                      SELECT 1 FROM trip_config_revisions r
                      WHERE r.id=s.active_config_revision_id AND r.project_id=s.project_id))
                 AND NOT EXISTS(SELECT 1 FROM trip_project_state s
                    JOIN trip_verification_checks c ON c.config_revision_id=s.active_config_revision_id
                    WHERE s.project_id=?1 AND c.enabled=1 AND c.project_id<>s.project_id)
                 AND NOT EXISTS(SELECT 1 FROM profile_admissions a WHERE a.project_id=?1
                    AND a.state='activated' AND NOT EXISTS(
                      SELECT 1 FROM execution_config_revisions e
                      WHERE e.id=a.execution_config_revision_id AND e.project_id=a.project_id))",
                [project],
                |r| r.get::<_, bool>(0),
            )?,
            "Review the project configurations in Project settings."
        );
        // Match the execution configurations offered by the project settings view.
        let mut query = db.prepare(
            "SELECT r.config_json,
                (SELECT json_group_array(c.relevant_inputs_json) FROM trip_verification_checks c
                 WHERE c.config_revision_id=r.id AND c.enabled=1)
             FROM trip_project_state s JOIN trip_config_revisions r ON r.id=s.active_config_revision_id
             WHERE s.project_id=?1
             UNION ALL
             SELECT e.config_json,
                (SELECT json_group_array(c.relevant_inputs_json) FROM execution_verification_checks c
                 WHERE c.execution_config_revision_id=e.id)
             FROM execution_config_revisions e WHERE e.project_id=?1
               AND (e.id IN (SELECT id FROM execution_config_revisions
                       WHERE project_id=?1 ORDER BY revision DESC LIMIT 10)
                 OR e.id IN (SELECT execution_config_revision_id FROM profile_admissions
                       WHERE project_id=?1 AND state='activated'))",
        )?;
        let mut rows = query.query([project])?;
        let mut protected = BTreeSet::new();
        while let Some(row) = rows.next()? {
            let mut configured = configured_guides(&row.get::<_, String>(0)?)?;
            let checks: Vec<String> = serde_json::from_str(&row.get::<_, String>(1)?)?;
            for inputs in checks {
                let inputs: Vec<String> = serde_json::from_str(&inputs)
                    .context("Review the verification inputs in Project settings.")?;
                ensure!(
                    inputs.iter().all(|path| configured_path(path)),
                    "Review the verification inputs in Project settings."
                );
                configured.extend(inputs);
            }
            ensure!(
                configured.len() <= CONFIGURED_INPUTS,
                "Review the guides and verification inputs in Project settings."
            );
            protected.extend(configured.iter().map(|path| protected_prefix(path)));
        }
        Ok(Self(protected))
    }

    pub(super) fn protects(&self, path: &str) -> bool {
        let lower = path.to_lowercase();
        relevant(path, &BTreeSet::new())
            || self.0.iter().any(|input| {
                lower.strip_prefix(input.as_str()).is_some_and(|rest| {
                    input.is_empty() || rest.is_empty() || rest.starts_with('/')
                })
            })
    }
}

// A pattern protects the whole folder above its first wildcard.
fn protected_prefix(path: &str) -> String {
    Path::new(path)
        .iter()
        .map(|part| part.to_string_lossy().to_lowercase())
        .take_while(|part| !part.contains(['*', '?', '[', '{']))
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn policy_input(path: &str) -> bool {
    policy_path(&path.to_ascii_lowercase())
}

fn policy_path(lower: &str) -> bool {
    let leaf = lower.rsplit('/').next().unwrap_or_default();
    matches!(
        leaf,
        "agents.md"
            | "agents.override.md"
            | "claude.md"
            | "gemini.md"
            | "codeowners"
            | "copilot-instructions.md"
            | ".cursorrules"
            | ".gitignore"
            | ".gitattributes"
            | ".gitmodules"
            | ".npmrc"
    ) || leaf.ends_with(".instructions.md")
        || lower.split('/').any(|part| {
            matches!(
                part,
                ".agents" | ".claude" | ".codex" | ".gemini" | ".cursor" | ".husky" | "hooks"
            )
        })
}

pub(super) fn relevant(path: &str, guides: &BTreeSet<String>) -> bool {
    let lower = path.to_ascii_lowercase();
    let leaf = lower.rsplit('/').next().unwrap_or_default();
    guides.contains(path)
        || policy_path(&lower)
        || lower
            .split('/')
            .any(|part| matches!(part, ".github" | "scripts" | "gradle"))
        || matches!(
            leaf,
            "makefile"
                | "dockerfile"
                | "gemfile"
                | "podfile"
                | "go.mod"
                | "go.sum"
                | "package.swift"
                | "package.resolved"
                | "pom.xml"
                | "gradlew"
        )
        || leaf.starts_with("requirements")
        || leaf.starts_with("package.")
        || leaf.starts_with("setup.")
        || [
            ".lock",
            ".lockb",
            "-lock.json",
            ".sh",
            ".bash",
            ".zsh",
            ".gradle",
            ".gradle.kts",
            ".toml",
            ".yaml",
            ".yml",
            ".rb",
            ".py",
            ".ps1",
            ".xcconfig",
            ".properties",
        ]
        .iter()
        .any(|suffix| leaf.ends_with(suffix))
}

pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn read_local_input(path: &Path) -> Result<(String, Vec<u8>)> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 2 * 1024 * 1024 && path.canonicalize()? == path,
        "A workspace input is too large or uses a link. Review project settings."
    );
    let mut bytes = Vec::new();
    file.by_ref().take(meta.len() + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len(),
        "A workspace input changed. Preview it again."
    );
    Ok((json_hash(&(meta.mode(), digest(&bytes)))?, bytes))
}

fn local_input(path: &Path) -> Result<String> {
    Ok(read_local_input(path)?.0)
}

fn inventory_bytes(repo: &RepositoryInfo, args: &[&str], limit: u64) -> Result<Vec<u8>> {
    bounded_output(read_only_git_command(&repo.root)?.args(args), limit)
}

pub(super) fn bounded_output(command: &mut Command, limit: u64) -> Result<Vec<u8>> {
    let output = bounded_status(command, limit)?;
    ensure!(
        output.status.success(),
        "Git inventory unavailable. Check the project settings."
    );
    Ok(output.stdout)
}

pub(crate) fn bounded_status(command: &mut Command, limit: u64) -> Result<std::process::Output> {
    use std::io::ErrorKind;
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| -> Result<std::process::Output> {
        let mut pipe = child.stdout.take().context("Git inventory unavailable.")?;
        let mut event = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut bytes = Vec::new();
        let mut buffer = [0; 16384];
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            match unsafe { libc::poll(&mut event, 1, 100) } {
                -1 => {
                    let error = std::io::Error::last_os_error();
                    if error.kind() == ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error.into());
                }
                0 => continue,
                _ => {}
            }
            let n = match pipe.read(&mut buffer) {
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                result => result?,
            };
            if n == 0 {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        return Ok(std::process::Output {
                            status,
                            stdout: bytes,
                            stderr: Vec::new(),
                        });
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.into()),
                }
                continue;
            }
            ensure!(
                (bytes.len() + n) as u64 <= limit,
                "The Git inventory exceeds the review limit."
            );
            bytes.extend_from_slice(&buffer[..n]);
        }
        anyhow::bail!("Git inventory timed out. Check the project settings.")
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

// Store only content identities. In particular, Git configuration values may contain credentials.
pub(super) fn local_policy(repo: &RepositoryInfo) -> Result<BTreeMap<String, String>> {
    let root = &repo.common_directory;
    let mut result = BTreeMap::new();
    for name in [
        "config",
        "config.worktree",
        "info/exclude",
        "info/attributes",
        "info/grafts",
    ] {
        let path = root.join(name);
        if path.try_exists()? {
            ensure!(
                name != "info/grafts",
                "Remove Git history overrides before preparing a workspace."
            );
            let hash = if name == "config" {
                let before = local_input(&path)?;
                let config = inventory_bytes(
                    repo,
                    &["config", "--local", "--no-includes", "-z", "--list"],
                    2 * 1024 * 1024,
                )?;
                ensure!(
                    before == local_input(&path)?,
                    "Git settings changed during inspection."
                );
                let mut pinned = Vec::new();
                for row in config.split(|b| *b == 0).filter(|row| !row.is_empty()) {
                    let destination = std::str::from_utf8(row)
                        .ok()
                        .and_then(|line| line.strip_prefix("remote."))
                        .and_then(|line| line.split_once('\n'))
                        .and_then(|(key, value)| Some((key.rsplit_once('.')?, value)))
                        .is_some_and(|((remote, key), value)| {
                            !remote.is_empty()
                                && remote
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                                && ((key == "url" && crate::delivery::destination(value).is_some())
                                    || (key == "fetch"
                                        && value
                                            == format!("+refs/heads/*:refs/remotes/{remote}/*")))
                        });
                    if !destination {
                        pinned.extend_from_slice(row);
                        pinned.push(0);
                    }
                }
                json_hash(&(path.metadata()?.mode(), digest(&pinned)))?
            } else {
                local_input(&path)?
            };
            result.insert(format!("Git/{name}"), hash);
        }
    }
    let hooks = root.join("hooks");
    if hooks.try_exists()? {
        ensure!(
            hooks.canonicalize()? == hooks,
            "Review the Git hooks folder."
        );
        for (index, entry) in std::fs::read_dir(hooks)?.enumerate() {
            ensure!(index < 96, "Too many Git hooks to verify.");
            let path = entry?.path();
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("Review the Git hook names.")?;
            if name != "pre-push" && !name.ends_with(".sample") {
                ensure!(result.len() < 64, "Too many Git hooks to verify.");
                result.insert(format!("Git/hooks/{name}"), local_input(&path)?);
            }
        }
    }
    result.insert("Git/settings".into(), git_settings(repo)?);
    Ok(result)
}

pub(super) fn git_settings(repo: &RepositoryInfo) -> Result<String> {
    let config = inventory_bytes(
        repo,
        &[
            "config",
            "--null",
            "--includes",
            "--get-regexp",
            "^(core|extensions|filter|include|includeif|submodule|protocol|safe)[.]|^remote[.].*[.](promisor|partialclonefilter)$",
        ],
        1024 * 1024,
    )?;
    for item in config.split(|v| *v == 0) {
        let mut fields = item.splitn(2, |v| *v == b'\n');
        let key = fields.next().unwrap_or_default();
        let disabled = fields.next().is_some_and(|value| {
            matches!(
                value.to_ascii_lowercase().as_slice(),
                b"false" | b"off" | b"no" | b"0" | b""
            )
        });
        let partial = key == b"extensions.partialclone"
            || (key.starts_with(b"remote.")
                && (key.ends_with(b".partialclonefilter")
                    || (!disabled && key.ends_with(b".promisor"))));
        let converts = !disabled && matches!(key, b"core.sparsecheckout" | b"core.autocrlf");
        ensure!(
            !partial && !converts,
            "Use a complete checkout without sparse files or automatic line ending conversion."
        );
    }
    Ok(digest(&config))
}

fn private_index_git(repo: &RepositoryInfo, index: &Path) -> Result<Command> {
    let mut git = read_only_git_command(&repo.root)?;
    git.env("GIT_INDEX_FILE", index)
        .args(["-c", "core.splitIndex=false"]);
    Ok(git)
}

// Git resolves nested rules, macros and global and info attributes in all three views.
fn check_paths(repo: &RepositoryInfo, index: &Path, paths: &[&str], live: bool) -> Result<()> {
    for (mut git, cached) in [
        (read_only_git_command(&repo.root)?, false),
        (read_only_git_command(&repo.root)?, true),
        (private_index_git(repo, index)?, true),
    ]
    .into_iter()
    .skip(if live { 0 } else { 2 })
    {
        git.args(["check-attr", "-z", "--all"]);
        if cached {
            git.arg("--cached");
        }
        let attrs = bounded_output(git.arg("--").args(paths), 2 * 1024 * 1024)
            .context("Git could not verify file attributes. Check the project settings.")?;
        require_safe_attributes(&attrs)?;
    }
    Ok(())
}

pub(crate) fn require_safe_attributes(attrs: &[u8]) -> Result<()> {
    let mut entries = attrs.split(|b| *b == 0);
    while let Some(path) = entries.next() {
        if path.is_empty() {
            break;
        }
        let key = entries.next().context("Missing Git attribute name.")?;
        let value = entries.next().context("Missing Git attribute value.")?;
        ensure!(!matches!(key, b"filter" | b"working-tree-encoding" | b"ident" | b"eol" | b"crlf" | b"text")
            || (value == b"unset" && key != b"filter"),
            "A project path uses a Git filter or content conversion. Remove the active rule before continuing.");
    }
    Ok(())
}

pub(crate) fn require_safe_checkout(
    repo: &RepositoryInfo,
    revision: &str,
    extra: &[String],
) -> Result<()> {
    check_checkout(repo, revision, extra, repo.head == revision)
}

pub(super) fn check_checkout(
    repo: &RepositoryInfo,
    revision: &str,
    extra: &[String],
    live: bool,
) -> Result<()> {
    git_settings(repo)?;
    let committed = inventory_bytes(
        repo,
        &["ls-tree", "-rz", "--name-only", revision, "--"],
        16 * 1024 * 1024,
    )?;
    let current = if live {
        inventory_bytes(
            repo,
            &[
                "ls-files",
                "-tz",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
            ],
            16 * 1024 * 1024,
        )?
    } else {
        Vec::new()
    };
    let mut paths: BTreeSet<_> = std::str::from_utf8(&committed)?
        .split_terminator('\0')
        .collect();
    for entry in std::str::from_utf8(&current)?.split_terminator('\0') {
        let (tag, path) = entry
            .split_once(' ')
            .context("Could not read the Git file list.")?;
        ensure!(
            matches!(tag, "H" | "?"),
            "Resolve sparse or unmerged files before preparing the workspace."
        );
        paths.insert(path);
    }
    paths.extend(extra.iter().map(String::as_str));
    if paths.is_empty() {
        return Ok(());
    }
    require_path_attributes(repo, revision, paths, live)
}

pub(super) fn require_path_attributes(
    repo: &RepositoryInfo,
    revision: &str,
    paths: BTreeSet<&str>,
    live: bool,
) -> Result<()> {
    let parent = std::env::temp_dir().canonicalize()?;
    ensure!(
        !parent.starts_with(&repo.root) && !parent.starts_with(&repo.common_directory),
        "Choose a temporary folder outside the project to verify Git attributes."
    );
    let directory = parent.join(format!("agentpane-attributes-{}", uuid::Uuid::new_v4()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .context("Cannot create a private folder to verify Git attributes.")?;
    let checked = check_attributes(repo, revision, paths, &directory.join("index"), live);
    std::fs::remove_dir_all(directory).context("Cannot remove the private Git attribute index.")?;
    checked
}

fn check_attributes(
    repo: &RepositoryInfo,
    revision: &str,
    paths: BTreeSet<&str>,
    index: &Path,
    live: bool,
) -> Result<()> {
    // Git 2.33 has no check-attr --source. Load the exact tree once, without a checkout.
    let status = bounded_status(
        private_index_git(repo, index)?.args(["read-tree", revision]),
        4096,
    )?
    .status;
    ensure!(
        status.success() && std::fs::symlink_metadata(index)?.is_file(),
        "Cannot verify the file attributes of the selected commit."
    );
    let mut batch = Vec::new();
    let mut bytes = 0;
    for path in paths {
        ensure!(path.len() <= 4096, "A Git path is too long to verify.");
        if bytes + path.len() > 48 * 1024 || batch.len() == 1024 {
            check_paths(repo, index, &batch, live)?;
            batch.clear();
            bytes = 0;
        }
        bytes += path.len() + 1;
        batch.push(path);
    }
    if !batch.is_empty() {
        check_paths(repo, index, &batch, live)?;
    }
    Ok(())
}

fn tree(
    repo: &RepositoryInfo,
    revision: &str,
    guides: &BTreeSet<String>,
) -> Result<(BTreeMap<String, String>, u64)> {
    let output = inventory_bytes(
        repo,
        &["ls-tree", "-rltz", revision, "--"],
        16 * 1024 * 1024,
    )?;
    tree_inventory(&output, guides)
}

pub(crate) fn tree_inventory(
    output: &[u8],
    guides: &BTreeSet<String>,
) -> Result<(BTreeMap<String, String>, u64)> {
    let mut total = 0u64;
    let mut content = 0u64;
    let mut paths = BTreeSet::new();
    let mut inputs = BTreeMap::new();
    for item in output.split(|v| *v == 0).filter(|s| !s.is_empty()) {
        let (entry, path) = std::str::from_utf8(item)?
            .split_once('\t')
            .context("Invalid Git entry.")?;
        let mut fields = entry.split_ascii_whitespace();
        let mode = fields.next().context("Missing file mode.")?;
        ensure!(
            crate::delivery::safe_path(path)
                && paths.insert(path.to_ascii_lowercase())
                && paths.len() <= 8192,
            "Local review needs unambiguous supported file names and at most 8192 tree entries."
        );
        if mode == "040000" {
            continue;
        }
        ensure!(
            matches!(mode, "100644" | "100755") && fields.next() == Some("blob"),
            "Local review needs regular files without links or submodules."
        );
        let oid = fields.next().context("Missing Git file identity.")?;
        let size: u64 = fields
            .next()
            .context("Could not check the workspace size.")?
            .parse()?;
        content = content
            .checked_add(size)
            .context("Workspace size overflow.")?;
        ensure!(oid.len()==40 && size<=crate::snapshot::FILE_LIMIT && content<=crate::snapshot::SNAPSHOT_LIMIT,
            "Check the Git object format and project size. Local review needs SHA-1 and a bounded private copy.");
        total = total
            .checked_add(size.max(4096))
            .context("Workspace size overflow.")?;
        if mode == "100755" || relevant(path, guides) {
            ensure!(
                matches!(mode, "100644" | "100755")
                    && inputs.len() < 512
                    && path.len() <= 512
                    && !path.chars().any(char::is_control),
                "Review the project scripts and rules. Use up to 512 regular inputs."
            );
            inputs.insert(path.to_owned(), json_hash(&(mode, oid))?);
        }
    }
    Ok((inputs, total))
}

#[derive(PartialEq)]
struct ConfiguredInputs {
    guides: BTreeSet<String>,
    watched: BTreeSet<String>,
}

fn configured_inputs(db: &Connection, task: &str, project: &str) -> Result<ConfiguredInputs> {
    let guides = guidance(db, task, project)?;
    let mut watched = guides.clone();
    let mut checks = db.prepare(
        "SELECT i.value FROM task_workflow_selections s JOIN execution_verification_checks c
           ON c.execution_config_revision_id=s.execution_config_revision_id JOIN json_each(c.relevant_inputs_json) i
         WHERE s.task_id=?1 AND c.id IN (SELECT value FROM json_each(s.check_ids_json))
         UNION SELECT i.value FROM trip_project_state ps
           JOIN trip_verification_checks c ON c.config_revision_id=ps.active_config_revision_id
           JOIN json_each(c.relevant_inputs_json) i
         WHERE ps.project_id=?2 AND c.enabled=1 AND NOT EXISTS(
           SELECT 1 FROM task_workflow_selections WHERE task_id=?1 AND family='single_agent')")?;
    for path in checks.query_map([task, project], |r| r.get::<_, String>(0))? {
        let path = path?;
        ensure!(
            watched.len() < 512
                && !path.is_empty()
                && path.len() <= 512
                && Path::new(&path)
                    .components()
                    .all(|p| matches!(p, std::path::Component::Normal(_))),
            "Review the verification inputs in Project settings."
        );
        watched.insert(path);
    }
    Ok(ConfiguredInputs { guides, watched })
}

#[allow(clippy::too_many_arguments)]
fn inspect_inputs(
    db: &Connection,
    task: &str,
    project: &str,
    repo: &RepositoryInfo,
    selected: &str,
    reference: &str,
    explicit: bool,
    live: bool,
) -> Result<(BTreeMap<String, String>, u64, bool)> {
    let ConfiguredInputs { guides, watched } = configured_inputs(db, task, project)?;
    let (mut inputs, bytes) = tree(repo, selected, &watched)?;
    let inputs_changed =
        selected != reference && !explicit && tree(repo, reference, &watched)?.0 != inputs;
    ensure!(
        watched
            .difference(&guides)
            .all(|path| inputs.contains_key(path)),
        "A verification input is missing from the selected commit. Review the project checks."
    );
    let mut paths = guides.clone();
    for name in [
        "AGENTS.md",
        "CLAUDE.md",
        "GEMINI.md",
        ".gitignore",
        ".gitattributes",
    ] {
        if repo.root.join(name).try_exists()? {
            paths.insert(name.to_owned());
        }
    }
    if live {
        let tracked = inputs.keys().collect::<Vec<_>>();
        for batch in tracked.chunks(64) {
            for cached in [true, false] {
                let mut git = read_only_git_command(&repo.root)?;
                git.env("GIT_LITERAL_PATHSPECS", "1").arg("diff");
                if cached {
                    git.arg("--cached");
                }
                let status = bounded_status(
                    git.args(["--quiet", "--no-ext-diff", "--no-textconv", selected, "--"])
                        .args(batch),
                    4096,
                )?
                .status;
                ensure!(
                    status.success(),
                    "Restore or commit edits to reviewed project inputs before queuing."
                );
            }
        }
    }
    for path in paths {
        if inputs.contains_key(&path) {
            continue;
        }
        if super::tree_entry(repo, &repo.head, &path)?.is_some() {
            ensure!(
                !guides.contains(&path),
                "A selected guide is missing from the starting branch."
            );
            continue;
        }
        let (live, bytes) = read_local_input(&repo.root.join(&path))
            .context("A reviewed instruction or script is unavailable. Restore it and review workspace setup.")?;
        if path == "AGENTS.md" {
            crate::trip::require_local_task_guide(db, project, task, &bytes)?;
        }
        inputs.insert(format!("working/{path}"), live);
    }
    inputs.extend(local_policy(repo)?);
    Ok((inputs, bytes, inputs_changed))
}

struct Candidate {
    review: Review,
    free: u64,
    required: u64,
}

pub(crate) struct Inspection {
    task: String,
    observed: Observed,
}

/// Checkout evidence that names no task. Only `Inspection` can bind it to one.
struct Observed {
    project: String,
    branch: String,
    head: String,
    checkout: Value,
    inputs: BTreeMap<String, String>,
    inputs_changed: bool,
    copies: Vec<setup::CopyInput>,
    commands: Vec<String>,
    free: u64,
    required: u64,
}

impl Inspection {
    fn bind_unchanged(self, db: &Connection, task: &str) -> Result<Candidate> {
        ensure!(
            !self.observed.inputs_changed,
            "Project instructions, scripts or package files changed. Review workspace setup."
        );
        self.bind(db, task)
    }

    fn bind(self, db: &Connection, task: &str) -> Result<Candidate> {
        let mut observed = self.observed;
        ensure!(
            self.task == task
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND project_id=?2)",
                    params![task, observed.project],
                    |r| r.get::<_, bool>(0)
                )?,
            "The workspace selection changed. Review the task again."
        );
        let policy = policy(db, task)?;
        observed
            .inputs
            .insert("AgentPane/agents".into(), agents(db, task)?);
        observed
            .inputs
            .insert("AgentPane/task-policy".into(), policy.clone());
        Ok(Candidate {
            review: Review {
                input: None,
                checkout: observed.checkout,
                branch: observed.branch,
                base: observed.head,
                policy,
                inputs: observed.inputs,
                delivery_copy: !observed.copies.is_empty() || !observed.commands.is_empty(),
                copies: observed.copies,
                commands: observed.commands,
            },
            free: observed.free,
            required: observed.required,
        })
    }

    pub(crate) fn queue_new_trip(self, tx: &Transaction<'_>, task: &str) -> Result<()> {
        // Only the replacement transaction binds a held draft. A Ready task
        // must still match the registered inputs before automatic setup.
        ensure!(
            ordinary(tx, task)?
                && self.observed.free >= self.observed.required
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_starting_branches b
                     JOIN task_workflow_selections s ON s.task_id=b.task_id
                     JOIN tasks t ON t.id=b.task_id
                     WHERE b.task_id=?1 AND b.branch=?2 AND b.selected_tip=?3 AND s.family='trip'
                       AND (NOT ?4 OR (t.lifecycle='backlog' AND t.ready_at IS NULL
                         AND s.admission_state='draft' AND s.allow_parallel=0)))",
                    params![
                        task,
                        self.observed.branch,
                        self.observed.head,
                        self.observed.inputs_changed
                    ],
                    |r| r.get::<_, bool>(0)
                )?,
            "Review the new task workspace before queuing."
        );
        save(tx, task, &self.bind(tx, task)?.review, false)
    }
}

pub(crate) fn inspect_new_trip(
    db: &Connection,
    task: &str,
    project: &str,
    choice: &(String, String),
) -> Result<Inspection> {
    let (repo, reference) = registered_project(db, project)?;
    let checkout: String = db.query_row(
        "SELECT checkout_json FROM project_starting_branches WHERE project_id=?1",
        [project],
        |r| r.get(0),
    )?;
    ensure!(
        checkout_identity(&repo)?.to_string() == checkout,
        "Review the project folder."
    );
    inspect_candidate(
        db,
        task,
        project,
        repo,
        reference,
        choice.clone(),
        &[],
        &[],
        false,
    )
}

fn candidate(
    db: &Connection,
    task: &str,
    files: &[String],
    commands: &[String],
    explicit: bool,
    requested: Option<&str>,
) -> Result<Candidate> {
    let project: String =
        db.query_row("SELECT project_id FROM tasks WHERE id=?1", [task], |r| {
            r.get(0)
        })?;
    let (repo, reference) = starting_project(db, &project, task)?;
    let choice = super::branch::selected(db, task, &repo, requested, explicit)?;
    inspect_candidate(
        db, task, &project, repo, reference, choice, files, commands, explicit,
    )?
    .bind_unchanged(db, task)
}

fn require_available(
    db: &Connection,
    task: &str,
    repo: &RepositoryInfo,
    reference: &str,
    head: &str,
    explicit: bool,
) -> Result<Value> {
    let checkout = checkout_identity(repo)?;
    super::branch::available(db, repo, task, head)?;
    ensure!(
        explicit || super::is_ancestor(repo, reference, head)?,
        "The branch history changed. Review workspace setup before queuing."
    );
    Ok(checkout)
}

#[allow(clippy::too_many_arguments)]
fn inspect_candidate(
    db: &Connection,
    task: &str,
    project: &str,
    repo: RepositoryInfo,
    reference: String,
    choice: (String, String),
    files: &[String],
    commands: &[String],
    explicit: bool,
) -> Result<Inspection> {
    let checkout = require_available(db, task, &repo, &reference, &choice.1, explicit)?;
    Ok(Inspection {
        task: task.to_owned(),
        observed: observe(
            db, task, project, &repo, checkout, &reference, choice, files, commands, explicit,
        )?,
    })
}

#[allow(clippy::too_many_arguments)]
fn observe(
    db: &Connection,
    task: &str,
    project: &str,
    repo: &RepositoryInfo,
    checkout: Value,
    reference: &str,
    (branch, head): (String, String),
    files: &[String],
    commands: &[String],
    explicit: bool,
) -> Result<Observed> {
    let mut extra = files.to_vec();
    if !commands.is_empty() {
        extra.push(setup::OUTPUT.into());
    }
    let live = repo.head == head && repo.branch.as_deref() == Some(branch.as_str());
    check_checkout(repo, &head, &extra, live)?;
    let (mut inputs, size, inputs_changed) =
        inspect_inputs(db, task, project, repo, &head, reference, explicit, live)?;
    let commit = crate::delivery::round::policy(repo, storage(db)?)?;
    ensure!(!cfg!(target_os="macos") || (files.is_empty() && commands.is_empty()) ||
        Path::new("/usr/bin/sandbox-exec").is_file(),
        "Private setup needs the Mac sandbox for isolated checks. Review the selected files and commands.");
    ensure!(
        explicit || commit.hooks.is_empty(),
        "Review and allow the local commit hooks in Workspace setup before queuing."
    );
    ensure!(!inputs.keys().any(|k|k=="AgentPane/local-commit" || k.starts_with("AgentPane/hook/")),
        "A project input conflicts with the local commit approval. Rename that input before reviewing.");
    inputs.insert("AgentPane/local-commit".into(), commit.key()?);
    for (name, hash) in commit.hooks {
        inputs.insert(format!("AgentPane/hook/{name}"), hash);
    }
    ensure!(
        inputs.keys().all(|name| setup::safe_label(name)),
        "A project input name cannot be shown safely. Check the project files and settings."
    );
    let (copies, script) = setup::inspect_choices(repo, &head, files, commands, live)?;
    if let Some(script) = script {
        inputs.insert(setup::SCRIPT_INPUT.into(), script);
    }
    if !copies.is_empty() || !commands.is_empty() {
        ensure!(
            db.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM chat_project_leases l
           JOIN tasks t ON t.project_id=l.project_id WHERE t.id=?1)",
                [task],
                |r| r.get::<_, bool>(0)
            )?,
            "Close the project chat before preparing files."
        );
    }
    let mut required = size
        .checked_mul(4)
        .and_then(|n| n.checked_add(128 * 1024 * 1024 + commands.len() as u64 * setup::MAX_FILE))
        .context("Workspace size overflow.")?;
    for file in &copies {
        required = required
            .checked_add(file.bytes.max(4096))
            .context("Workspace size overflow.")?;
        inputs.insert(format!("copy/{}", file.path), file.digest.clone());
    }
    let artifacts = setup::db_workspace_root(db)?;
    let free = crate::database::available_capacity(&artifacts)?;
    let after = inspect_for_registration(&repo.root)?;
    ensure!(
        after.identity == repo.identity
            && checkout_identity(&after)? == checkout
            && after.branch == repo.branch
            && after.head == repo.head
            && super::branch::tip(&after, &branch)? == head,
        "The project changed while reviewing the workspace. Preview again."
    );
    Ok(Observed {
        project: project.to_owned(),
        checkout,
        branch,
        head,
        inputs,
        inputs_changed,
        copies,
        commands: commands.to_vec(),
        free,
        required,
    })
}

fn storage(db: &Connection) -> Result<&Path> {
    db.path()
        .map(Path::new)
        .and_then(Path::parent)
        .context("Check local workspace storage.")
}

pub(crate) fn commit_key(db: &Connection, task: &str) -> Result<String> {
    saved(db, task)?
        .and_then(|mut p| p.review.inputs.remove("AgentPane/local-commit"))
        .context("Review local commit settings before continuing.")
}

fn hooks(review: &Review) -> Vec<Value> {
    review
        .inputs
        .iter()
        .filter_map(|(key, digest)| {
            key.strip_prefix("AgentPane/hook/")
                .map(|name| json!({"name":name,"digest":digest}))
        })
        .collect()
}

fn changed(old: &Review, new: &Review) -> Vec<String> {
    let mut changes = Vec::new();
    if old.delivery_copy != new.delivery_copy {
        changes.push("Review access to private files in the separate delivery copy.".into());
    }
    if old.branch != new.branch || old.checkout != new.checkout {
        changes.push("The branch or project folder changed.".into());
    }
    if old.copies != new.copies || old.commands != new.commands {
        changes.push("The selected files, their identities or the setup command changed.".into());
    }
    for key in old
        .inputs
        .keys()
        .chain(new.inputs.keys())
        .collect::<BTreeSet<_>>()
    {
        if old.inputs.get(key) != new.inputs.get(key) {
            changes.push(format!("Changed input: {key}"));
        }
    }
    changes
}

fn current(db: &Connection, task: &str, saved: &Reviewed) -> Result<Candidate> {
    let old = &saved.review;
    let files = old
        .copies
        .iter()
        .map(|f| f.path.clone())
        .collect::<Vec<_>>();
    let mut candidate = candidate(db, task, &files, &old.commands, true, None)?;
    let (repo, _) = project(db, task)?;
    if let Some(input) = &old.input {
        ensure!(
            candidate.review.base == input.parent,
            "The selected starting commit moved. Review the edits again."
        );
        reviewed_edits(&repo, old, input)?;
        candidate.review.input = Some(input.clone());
    }
    ensure!(
        candidate.review.branch == old.branch
            && checkout_identity(&repo)? == candidate.review.checkout
            && super::is_ancestor(&repo, &old.base, &candidate.review.base)?,
        "The project branch or history changed. Review workspace setup and queue the task again."
    );
    let differences = changed(old, &candidate.review);
    ensure!(
        differences.is_empty(),
        "{} Review workspace setup and queue the task again.",
        differences.first().map(String::as_str).unwrap_or_default()
    );
    ensure!(
        candidate.free >= candidate.required,
        "Free space for the separate workspace and try again."
    );
    Ok(candidate)
}

pub(crate) struct QueueReview {
    review: Review,
    pub(crate) base: String,
    write: QueueWrite,
}

enum QueueWrite {
    Keep,
    Save { explicit: bool },
}

impl QueueReview {
    pub(crate) fn plain_branch(&self) -> Option<&str> {
        (self.review.input.is_none()
            && self.review.copies.is_empty()
            && self.review.commands.is_empty()
            && !self.review.delivery_copy
            && hooks(&self.review).is_empty())
        .then_some(self.review.branch.as_str())
    }

    pub(crate) fn scope(&self) -> Result<String> {
        json_hash(&self.review)
    }

    pub(crate) fn persist(
        self,
        tx: &Transaction<'_>,
        bundles: &BundleSet,
        task: &str,
    ) -> Result<String> {
        crate::workflow::task_access::advance_start_in(tx, bundles, task)?;
        if let QueueWrite::Save { explicit } = self.write {
            super::branch::record(tx, task, &self.review.branch, &self.review.base)?;
            save(tx, task, &self.review, explicit)?;
        }
        Ok(self.review.branch)
    }
}

pub(crate) fn prepare_queue(db: &Connection, task: &str) -> Result<Option<QueueReview>> {
    if !ordinary(db, task)? {
        return Ok(None);
    }
    if let Some(existing) = saved(db, task)? {
        let selected = current(db, task, &existing)?;
        crate::delivery::target::materialize::activation::queue(db, task, &selected.review.base)?;
        return Ok(Some(QueueReview {
            base: selected.review.base,
            review: existing.review,
            write: QueueWrite::Keep,
        }));
    }
    let selected = candidate(db, task, &[], &[], false, None)?;
    ensure!(
        selected.free >= selected.required,
        "Free space for the separate workspace and try again."
    );
    Ok(Some(QueueReview {
        base: selected.review.base.clone(),
        review: selected.review,
        write: QueueWrite::Save { explicit: false },
    }))
}

pub(crate) fn prepare_reviewed_start(db: &Connection, task: &str) -> Result<QueueReview> {
    ensure!(
        !crate::workflow::task_access::has_grant(db, task)?,
        "Review this task's permissions and start it on the Mac."
    );
    ensure!(
        super::branch::returned_parent(db, task)?.is_none(),
        "Review the returned task on the Mac before starting."
    );
    let mut queue = prepare_queue(db, task)?.context("Choose an isolated task workspace.")?;
    ensure!(
        queue.plain_branch().is_some(),
        "Review workspace setup before queuing this task."
    );
    if matches!(queue.write, QueueWrite::Keep) {
        let explicit = db
            .query_row(
                "SELECT p.explicit_review FROM task_workspace_plans p
             JOIN task_starting_branches b ON b.task_id=p.task_id
             WHERE p.task_id=?1 AND p.reserved_base IS NULL
               AND b.branch=p.branch AND b.selected_tip=p.reviewed_base",
                [task],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .context("Review the selected branch before starting this task.")?;
        // Hash and persist the same ancestry baseline. Later descendants remain eligible.
        if queue.review.base != queue.base {
            queue.review.base.clone_from(&queue.base);
            queue.write = QueueWrite::Save { explicit };
        }
    }
    Ok(queue)
}

#[cfg(test)]
pub(crate) fn queue(tx: &Transaction<'_>, task: &str) -> Result<Option<String>> {
    prepare_queue(tx, task)?
        .map(|q| q.persist(tx, &BundleSet::embedded(), task))
        .transpose()
}

pub(crate) fn invalidate_default(tx: &Transaction<'_>, task: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM task_workspace_plans WHERE task_id=?1 AND reserved_base IS NULL AND explicit_review=0",
        [task],
    )?;
    Ok(())
}

pub(crate) fn scope(
    db: &Connection,
    task: &str,
    require_saved: bool,
) -> Result<(String, Option<String>)> {
    if let Some(plan) = saved(db, task)? {
        if require_saved
            && (plan.reserved.is_some() || super::branch::returned_parent(db, task)?.is_some())
        {
            let selected = current(db, task, &plan)?;
            return Ok((json_hash(&plan.review)?, Some(selected.review.base)));
        }
        return Ok((json_hash(&plan.review)?, None));
    }
    ensure!(
        !require_saved,
        "Review workspace setup before starting again."
    );
    let selected = candidate(db, task, &[], &[], false, None)?;
    Ok((json_hash(&selected.review)?, Some(selected.review.base)))
}

pub(crate) fn selected_base(db: &Connection, task: &str) -> Result<Option<String>> {
    if !ordinary(db, task)? {
        return Ok(None);
    }
    let plan = saved(db, task)?.context("Review workspace setup before queuing this task.")?;
    if let Some(pin) = &plan.reserved {
        if !db.query_row(
            "SELECT lifecycle IN ('backlog','ready') FROM tasks WHERE id=?1",
            [task],
            |r| r.get::<_, bool>(0),
        )? {
            require_source(db, task, pin)?;
            return Ok(Some(pin.clone()));
        }
    }
    Ok(Some(current(db, task, &plan)?.review.base))
}

#[derive(Debug, thiserror::Error)]
#[error("Could not reserve the reviewed workspace revision.")]
pub(crate) struct ReservationWrite;

pub(crate) fn reserve(tx: &Transaction<'_>, task: &str, selected: &str) -> Result<String> {
    crate::delivery::target::materialize::activation::queue(tx, task, selected)?;
    if let Some(base) = selected_base(tx, task)? {
        let pin = input(tx, task)?.map_or_else(|| base.clone(), |i| i.commit);
        ensure!(
            base == selected
                && tx
                    .execute(
                        "UPDATE task_workspace_plans SET reserved_base=?2 WHERE task_id=?1
             AND (reserved_base IS NULL OR reserved_base=?2)",
                        params![task, pin],
                    )
                    .context(ReservationWrite)?
                    == 1,
            "The branch changed during preparation. Refresh and retry."
        );
        return Ok(pin);
    }
    Ok(selected.into())
}

pub(crate) fn input(db: &Connection, task: &str) -> Result<Option<overlay::Input>> {
    Ok(saved(db, task)?.and_then(|p| p.review.input))
}

fn reviewed_edits(
    repo: &RepositoryInfo,
    review: &Review,
    input: &overlay::Input,
) -> Result<overlay::Selection> {
    let edits = input
        .files
        .iter()
        .map(|v| v.edit.clone())
        .collect::<Vec<_>>();
    let current = overlay::read(repo, review, &edits, false)?;
    ensure!(
        current.versions == input.files,
        "Selected edits changed. Review workspace setup again."
    );
    Ok(current)
}

pub(crate) fn materialize_input(db: &Connection, bundles: &BundleSet, attempt: &str) -> Result<()> {
    let Some((task, base)) = pin_binding(db, attempt)? else {
        return Ok(());
    };
    let plan = saved(db, &task)?.context("Missing workspace plan.")?;
    let Some(input) = &plan.review.input else {
        return Ok(());
    };
    ensure!(
        input.commit == base,
        "The selected input reservation changed."
    );
    let check = || -> Result<RepositoryInfo> {
        ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM task_branch_owners o
            JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=o.attempt_id
            JOIN claims c ON c.attempt_id=o.attempt_id AND c.task_id=o.task_id
            WHERE o.attempt_id=?1 AND o.task_id=?2 AND o.state='reserved' AND o.parent IS NULL
              AND w.base_revision=?3 AND w.worktree_head=?3 AND o.head=?3
              AND w.state IN ('reserved','unknown','recovery_required') AND c.state IN ('reserved','unknown')
              AND NOT EXISTS(SELECT 1 FROM delivery_workspaces WHERE workspace_id=w.id)
              AND NOT EXISTS(SELECT 1 FROM task_access_grants g WHERE g.attempt_id=o.attempt_id AND g.state!='active')
              AND NOT EXISTS(SELECT 1 FROM controls x WHERE x.attempt_id=o.attempt_id
                 AND x.kind IN ('pause_now','cancel') AND x.state NOT IN ('rejected','finished','cancelled','superseded'))
              AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=o.task_id))",
            params![attempt,task,base],|r|r.get::<_,bool>(0))?
            && saved(db,&task)?.is_some_and(|current|current.review==plan.review),
            "The selected input reservation changed.");
        super::branch::before_materialization(db, attempt)?;
        checked_source(db, &task, &base, &input.parent)
    };
    let repo = check()?;
    let selection = reviewed_edits(&repo, &plan.review, input)?;
    crate::delivery::round::input_commit(
        &repo,
        storage(db)?,
        &commit_key(db, &task)?,
        &selection,
        input.time,
        Some(input),
        || {
            let current = check()?;
            reviewed_edits(&current, &plan.review, input)?;
            Ok(())
        },
    )?;
    ensure!(
        crate::workflow::task_access::dispatch_allowed_in(db, bundles, attempt)?,
        "Task access changed. Review the task before preparing the workspace."
    );
    Ok(())
}

pub(crate) fn require_source(db: &Connection, task: &str, base: &str) -> Result<()> {
    checked_source(db, task, base, base).map(drop)
}

fn checked_source(
    db: &Connection,
    task: &str,
    base: &str,
    existing: &str,
) -> Result<RepositoryInfo> {
    let plan = saved(db, task)?.context("The task has no reviewed workspace.")?;
    let (repo, _) = project(db, task)?;
    ensure!(
        plan.reserved.as_deref() == Some(base)
            && super::branch::choice(db, task)?.as_deref() == Some(plan.review.branch.as_str())
            && checkout_identity(&repo)? == plan.review.checkout
            && super::commit_exists(&repo, existing)?
            && plan.review.policy == policy(db, task)?,
        "The workspace, agent settings or checks changed. Review this task before continuing."
    );
    let settings = local_policy(&repo)?;
    ensure!(plan.review.inputs.get("AgentPane/local-commit") == Some(&crate::delivery::round::policy(&repo, storage(db)?)?.key()?),
        "Local commit settings, hooks or identity changed. Restore the reviewed settings before continuing.");
    ensure!(
        settings.len()
            == plan
                .review
                .inputs
                .keys()
                .filter(|key| key.starts_with("Git/"))
                .count()
            && settings
                .iter()
                .all(|(path, value)| plan.review.inputs.get(path) == Some(value)),
        "Git settings changed. Review the workspace."
    );
    if !plan.review.copies.is_empty() || !plan.review.commands.is_empty() || db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=?1 AND state IN ('queued','active'))",
        [task], |r| r.get::<_, bool>(0))?
    {
        ensure!(plan.review.inputs.get("AgentPane/agents") == Some(&agents(db, task)?),
            "The approved agents changed. Review task permissions before continuing.");
    }
    Ok(repo)
}

pub(crate) fn reviewed_guide(db: &Connection, task: &str, base: &str, path: &str) -> Result<bool> {
    let Some(plan) = saved(db, task)? else {
        return Ok(false);
    };
    if !ordinary(db, task)?
        || plan.reserved.as_deref().unwrap_or(&plan.review.base) != base
        || policy(db, task)? != plan.review.policy
    {
        return Ok(false);
    }
    let (repo, _) = project(db, task)?;
    let Some(entry) = super::tree_entry(&repo, base, path)? else {
        return Ok(false);
    };
    let mut parts = entry.split_ascii_whitespace();
    let (Some(mode), Some("blob"), Some(oid)) = (parts.next(), parts.next(), parts.next()) else {
        return Ok(false);
    };
    Ok(plan.review.inputs.get(path) == Some(&json_hash(&(mode, oid))?))
}

pub(crate) fn legacy_guide(
    db: &Connection,
    attempt: &str,
    root: &Path,
    relative: &str,
) -> Result<Vec<u8>> {
    let Some(base) = pinned(db, attempt)? else {
        return Ok(std::fs::read(crate::trip::contained_path(
            root, relative, true,
        )?)?);
    };
    let repo = inspect_for_registration(root)?;
    if super::tree_entry(&repo, &base, relative)?.is_some() {
        return super::committed_guides(
            &repo.common_directory,
            &base,
            &[relative],
            crate::workflow::MAX_GUIDANCE_FILE_BYTES,
        )?
        .pop()
        .context("The pinned guide is missing.");
    }
    // Older project-managed installations may have an approved, untracked overlay.
    let task: String =
        db.query_row("SELECT task_id FROM attempts WHERE id=?1", [attempt], |r| {
            r.get(0)
        })?;
    let plan = saved(db, &task)?.context("The workspace review is missing.")?;
    let path = crate::trip::contained_path(root, relative, true)?;
    let expected = plan
        .review
        .inputs
        .get(&format!("working/{relative}"))
        .context("Review the project guide.")?;
    let (observed, bytes) = read_local_input(&path)?;
    ensure!(
        observed == *expected,
        "Restore the approved project guide before continuing."
    );
    Ok(bytes)
}

pub(crate) fn pin_binding(db: &Connection, attempt: &str) -> Result<Option<(String, String)>> {
    let row: Option<(String,String,bool)> = db.query_row(
        "SELECT t.id,a.base_revision,coalesce(w.base_revision=a.base_revision AND p.repository_identity=w.repository_identity
            AND w.base_revision=q.reserved_base
            AND coalesce(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')='isolated_worktree',0)
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         JOIN task_workspace_plans q ON q.task_id=t.id LEFT JOIN workspaces w ON w.attempt_id=a.id
         WHERE a.id=?1 AND a.setup_operation_id IS NULL AND q.reserved_base IS NOT NULL
           AND coalesce(json_extract(w.policy_json,'$.validation'),0)=0", [attempt],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).optional()?;
    let Some((task, base, matches)) = row else {
        return Ok(None);
    };
    ensure!(
        matches,
        "The task's reserved commit or workspace identity changed."
    );
    Ok(Some((task, base)))
}

pub(crate) fn check_binding(db: &Connection, attempt: &str) -> Result<Option<String>> {
    let Some(setup) = setup_binding(db, attempt)? else {
        return Ok(None);
    };
    let review: String = db.query_row(
        "SELECT json_array(q.task_id,q.branch,q.reviewed_base,q.reserved_base,q.explicit_review,
            a.setup_operation_id,b.selected_tip,b.branch)
         FROM attempts a JOIN task_workspace_plans q ON q.task_id=a.task_id
         LEFT JOIN task_starting_branches b ON b.task_id=q.task_id WHERE a.id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    Ok(Some(json_hash(&(
        setup,
        review,
        super::branch::check_lineage(db, attempt)?,
    ))?))
}

pub(crate) fn setup_binding(db: &Connection, attempt: &str) -> Result<Option<String>> {
    binding(db, attempt, false)
}

// The activation proof checks the exact reservation or recovery tuple separately.
// Its file intent must survive the transition to needs_recovery.
pub(crate) fn replay_binding(db: &Connection, attempt: &str) -> Result<Option<String>> {
    binding(db, attempt, true)
}

fn binding(db: &Connection, attempt: &str, replay: bool) -> Result<Option<String>> {
    let Some((task, base)) = pin_binding(db, attempt)? else {
        return Ok(None);
    };
    let facts: String = db.query_row(
        "SELECT json_array(CASE WHEN NOT ?2 THEN t.version END,
        CASE WHEN NOT ?2 THEN a.status END,w.id,w.path,CASE WHEN NOT ?2 THEN w.state END,
        w.worktree_head,w.policy_json,o.generation,o.state,o.head,q.review_json,b.branch,
        s.state,s.inventory_json,d.generation,
        (SELECT json_group_array(json_array(id,state,scope_hash,attempt_id) ORDER BY id)
         FROM task_access_grants WHERE task_id=t.id))
        FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN workspaces w ON w.attempt_id=a.id
        JOIN task_workspace_plans q ON q.task_id=t.id
        LEFT JOIN task_starting_branches b ON b.task_id=t.id
        LEFT JOIN workspace_setup_runs s ON s.workspace_id=w.id
        LEFT JOIN delivery_workspaces d ON d.workspace_id=w.id
        LEFT JOIN task_branch_owners o ON o.attempt_id=a.id WHERE a.id=?1",
        params![attempt, replay],
        |r| r.get(0),
    )?;
    Ok(Some(json_hash(&(
        &task,
        base,
        facts,
        policy(db, &task)?,
        agents(db, &task)?,
    ))?))
}

pub(crate) fn pinned(db: &Connection, attempt: &str) -> Result<Option<String>> {
    let Some((task, base)) = pin_binding(db, attempt)? else {
        return Ok(None);
    };
    require_source(db, &task, &base)?;
    super::branch::verify_active(db, attempt)?;
    Ok(Some(base))
}

pub(super) fn for_attempt(db: &Connection, attempt: &str) -> Result<Option<Review>> {
    if pinned(db, attempt)?.is_none() {
        ensure!(
            !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM workspace_setup_runs s
            JOIN workspaces w ON w.id=s.workspace_id WHERE w.attempt_id=?1)",
                [attempt],
                |r| r.get::<_, bool>(0)
            )?,
            "Cannot confirm the workspace setup approval. Check the task."
        );
        return Ok(None);
    }
    let task: String =
        db.query_row("SELECT task_id FROM attempts WHERE id=?1", [attempt], |r| {
            r.get(0)
        })?;
    Ok(saved(db, &task)?.map(|plan| plan.review))
}

fn explicit_candidate(
    db: &Connection,
    task: &str,
    files: &[String],
    commands: &[String],
    requested: Option<&str>,
) -> Result<Candidate> {
    if let Some(reason) = crate::workflow::task_execution_retirement_problem(db, task)? {
        anyhow::bail!(reason)
    }
    let project: String =
        db.query_row("SELECT project_id FROM tasks WHERE id=?1", [task], |r| {
            r.get(0)
        })?;
    if crate::workflow::task_family(db, task)? == crate::domain::WorkflowFamily::Trip {
        let saved = super::branch::choice(db, task)?;
        let branch = requested
            .or(saved.as_deref())
            .context("Choose a starting branch.")?;
        if let Some(problem) = crate::trip::baseline_problem(db, &project, false, Some(branch))? {
            anyhow::bail!(problem)
        }
    }
    candidate(db, task, files, commands, true, requested)
}

fn review_key(
    task: &str,
    version: i64,
    review: &Review,
    edits: &[overlay::Version],
) -> Result<String> {
    if edits.is_empty() {
        return json_hash(&("workspace_setup_v1", task, version, review));
    }
    json_hash(&("workspace_edits_v1", task, version, review, edits))
}

pub fn preview(store: &Store, request: Request) -> Result<Value> {
    crate::chat::check_folders(store)?;
    let reader = store.independent_reader()?;
    let db = reader.lock()?;
    let task = &request.task_id;
    let version = request.expected_version;
    ensure!(task.len() <= 256 && version > 0 && ordinary(&db, task)? && can_review(&db, task, version)?,
        "Refresh the task. Choose a saved separate workspace with no attempt or active project chat.");
    let (repo, reference) = project(&db, task)?;
    let name = request
        .starting_branch
        .clone()
        .or(super::branch::choice(&db, task)?);
    let mut response = json!({
        "task_id":task, "version":version, "branch":name, "base_revision":name.as_deref().and_then(|b|super::branch::tip(&repo,b).ok()),
        "review_key":"", "eligible":false, "reason":"", "free_bytes":0, "required_bytes":0,
        "files":[], "commands":[], "inputs":[], "changes":[], "commit_hooks":[], "edit_choices":[]
    });
    let selected = match explicit_candidate(
        &db,
        task,
        &request.files,
        &request.commands,
        request.starting_branch.as_deref(),
    ) {
        Ok(selected) => selected,
        Err(error) => {
            let reason = error.to_string();
            response["reason"] = if reason.len() <= 512 && setup::safe_label(&reason) {
                json!(reason)
            } else {
                json!("Could not verify the selected files and project settings. Check access and preview again.")
            };
            return Ok(response);
        }
    };
    let review = &selected.review;
    ensure!(
        super::branch::tip(&repo, &review.branch)? == review.base,
        "The branch moved. Preview the workspace again."
    );
    let mut changes = Vec::new();
    let (choices, versions) = if !hooks(review).is_empty() {
        let reason =
            "Selected edits require a workspace without local commit hooks. Use a committed start.";
        if !request.edits.is_empty() {
            response["reason"] = json!(reason);
            return Ok(response);
        }
        changes.push(reason.into());
        (vec![], vec![])
    } else {
        match overlay::read(&repo, review, &request.edits, true) {
            Ok(selection) => (selection.choices, selection.versions),
            Err(_) => {
                let reason = "Check out the exact starting branch and commit, resolve index conflicts and review fewer edits. Committed-only setup remains available.";
                if !request.edits.is_empty() {
                    response["reason"] = json!(reason);
                    return Ok(response);
                }
                changes.push(reason.into());
                (vec![], vec![])
            }
        }
    };
    if !versions.is_empty() {
        changes.push("A separate local input commit will contain exactly these versions. Publishing it requires additional permission and matching files on the remote target.".into());
    }
    if let Some(old) = saved(&db, task)? {
        changes.extend(changed(&old.review, review));
        if old.review.base != review.base {
            changes.push("The starting commit changed.".into());
        }
    } else if reference != review.base {
        changes.push("The branch differs from the project setup commit. Review the listed inputs before saving.".into());
    }
    let files = setup::choices(&repo, &review.copies, !review.commands.is_empty())?;
    let inputs = review
        .inputs
        .iter()
        .map(|(path, digest)| json!({"path":path, "digest":digest}))
        .collect::<Vec<_>>();
    let eligible = selected.free >= selected.required;
    let reason = if !eligible {
        "Free space for the separate workspace and preview again."
    } else {
        "Selected agents, parallel lanes, reviewers and checks can read private files in each workspace and rework. Selected ./setup.sh runs offline at the workspace root and writes ignored local.properties. Approved local commit hooks run offline on each changed review in a private copy with those files. Hook edits stop review. Output is withheld. No paid calls or push. Pre-push is separate. Saving withdraws Start and Full access and returns the task to drafts."
    };
    Ok(json!({
        "task_id":task, "version":version, "branch":review.branch, "base_revision":review.base,
        "eligible":eligible, "reason":reason, "free_bytes":selected.free, "required_bytes":selected.required,
        "review_key":review_key(task, version, review,&versions)?, "edit_choices":choices,
        "files":files, "commands":review.commands,
        "inputs":inputs, "changes":changes, "commit_hooks":hooks(review)
    }))
}

pub(crate) fn approve(
    tx: &Transaction<'_>,
    task: &str,
    version: i64,
    key: &str,
    edits: &[WorkspaceEdit],
    files: &[String],
    commands: &[String],
    requested: Option<&str>,
    allow_commit_hooks: bool,
) -> Result<Value> {
    ensure!(
        ordinary(tx, task)? && can_review(tx, task, version)?,
        "This task can no longer be prepared. Refresh the task."
    );
    let mut selected = explicit_candidate(tx, task, files, commands, requested)?;
    let review = &mut selected.review;
    let (repo, _) = project(tx, task)?;
    let selection = if edits.is_empty() {
        None
    } else {
        Some(overlay::read(&repo, review, edits, false)?)
    };
    let versions = selection
        .as_ref()
        .map_or(&[][..], |s| s.versions.as_slice());
    ensure!(
        selected.free >= selected.required && review_key(task, version, review, versions)? == key,
        "Workspace inputs or free space changed. Preview the workspace again."
    );
    ensure!(
        allow_commit_hooks == !hooks(review).is_empty(),
        "Review and allow exactly the listed local commit hooks."
    );
    if let Some(selection) = selection {
        review.input = Some(crate::delivery::round::input_commit(
            &repo,
            storage(tx)?,
            review
                .inputs
                .get("AgentPane/local-commit")
                .context("Review commit identity.")?,
            &selection,
            chrono::Utc::now().timestamp(),
            None,
            || Ok(()),
        )?);
        let (current, _) = project(tx, task)?;
        ensure!(
            checkout_identity(&current)? == review.checkout,
            "The project checkout changed."
        );
        reviewed_edits(
            &current,
            review,
            review.input.as_ref().context("Missing input review.")?,
        )?;
    }
    super::branch::record(tx, task, &review.branch, &review.base)?;
    save(tx, task, review, true)?;
    tx.execute(
        "UPDATE task_access_grants SET state='revoked' WHERE task_id=?1 AND state='queued'",
        [task],
    )?;
    tx.execute("DELETE FROM task_start_requests WHERE task_id=?1", [task])?;
    Ok(json!({"review_key":key, "branch":review.branch, "base_revision":review.base}))
}

pub(crate) fn projection(db: &Connection, tasks: &[TaskDto]) -> Result<Vec<WorkspacePlan>> {
    let mut rows = Vec::new();
    let mut repositories = BTreeMap::new();
    let mut observed_hooks = BTreeMap::new();
    for task in tasks {
        if task.archived
            || task.workspace_mode != WorkspaceMode::IsolatedWorktree
            || !ordinary(db, &task.id)?
        {
            continue;
        }
        let can_review = can_review(db, &task.id, task.version)?;
        let mut row = WorkspacePlan {
            task_id: task.id.clone(),
            version: task.version,
            branch: super::branch::choice(db, &task.id)?.unwrap_or_default(),
            task_branch: Some(super::branch::task_name(&task.id)),
            task_head: db
                .query_row(
                    "SELECT head FROM task_branch_owners WHERE task_id=?1 AND state='owned'",
                    [&task.id],
                    |row| row.get(0),
                )
                .optional()?,
            reviewed_base: String::new(),
            reserved_base: None,
            fresh_plan_parent: None,
            edits: vec![],
            edits_status: String::new(),
            commit_required: false,
            files: vec![],
            commands: vec![],
            can_review,
            needs_review: false,
            reason: String::new(),
        };
        let plan = match saved(db, &task.id) {
            Ok(plan) => plan,
            Err(error) if error.is::<rusqlite::Error>() => return Err(error),
            Err(_) => {
                row.needs_review = true;
                row.reason =
                    "The saved workspace plan is invalid. Review workspace setup again.".into();
                rows.push(row);
                continue;
            }
        };
        if let Some(plan) = &plan {
            row.branch.clone_from(&plan.review.branch);
            row.reviewed_base.clone_from(&plan.review.base);
            row.reserved_base.clone_from(&plan.reserved);
            if let Some(input) = &plan.review.input {
                row.edits = input.files.iter().map(|file| file.edit.clone()).collect();
                row.commit_required = true;
                row.edits_status = if row.task_head.is_some() {
                    format!("Selected input {} from {}", input.commit, input.parent)
                } else {
                    "Selected versions require a separate local input commit before work starts."
                        .into()
                };
            }
            row.files = plan
                .review
                .copies
                .iter()
                .map(|file| file.path.clone())
                .collect();
            row.commands.clone_from(&plan.review.commands);
        }
        let pending = matches!(task.lifecycle.as_str(), "backlog" | "ready");
        let returned = if pending {
            super::branch::returned_parent(db, &task.id)?
        } else {
            None
        };
        if pending && (returned.is_some() || row.reserved_base.is_some()) {
            if returned.is_some()
                && task.active_attempt.is_none()
                && !can_review
                && !row.commit_required
                && row.reserved_base.is_some()
                && row.reserved_base == row.task_head
                && plan
                    .as_ref()
                    .is_some_and(|plan| current(db, &task.id, plan).is_ok())
            {
                row.fresh_plan_parent = returned;
            } else {
                row.needs_review = true;
                row.reason = "Check the retained task copy and starting branch. Restore the reviewed state or create a separate draft.".into();
            }
        } else if row.reserved_base.is_none() {
            let observed = match repositories.entry(&task.project_id) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let repo = match project(db, &task.id) {
                        Ok((repo, reference)) => super::branch::local(&repo)
                            .ok()
                            .map(|refs| (repo, reference, refs, None)),
                        Err(error) if error.is::<rusqlite::Error>() => return Err(error),
                        Err(_) => None,
                    };
                    entry.insert(repo)
                }
            };
            if let Some((repo, reference, _, valid)) = observed.as_mut() {
                if task.workflow.as_ref().is_some_and(|selection| {
                    selection.family == crate::domain::WorkflowFamily::SingleAgent
                }) && !*valid.get_or_insert_with(|| registered_commit_available(repo, reference))
                {
                    row.needs_review = true;
                    row.reason = BASE_CHANGED.into();
                    rows.push(row);
                    continue;
                }
            }
            if let Some((repo, tip)) = observed
                .as_ref()
                .and_then(|(repo, _, refs, _)| refs.get(&row.branch).map(|tip| (repo, tip)))
            {
                let observed = observed_hooks
                    .entry(&task.project_id)
                    .or_insert_with(|| crate::delivery::round::observed_hooks(repo).ok());
                if observed.as_ref().is_none_or(|hooks| {
                    plan.as_ref().map_or(!hooks.is_empty(), |p| {
                        !p.review.inputs.contains_key("AgentPane/local-commit")
                            || !p
                                .review
                                .inputs
                                .iter()
                                .filter(|(key, _)| key.starts_with("AgentPane/hook/"))
                                .eq(hooks.iter())
                    })
                }) {
                    row.needs_review = true;
                    row.reason="Review local commit identity, signing and hooks in Workspace setup before starting.".into();
                } else if let Some(plan) = &plan {
                    let changed = checkout_identity(repo).ok().as_ref()
                        != Some(&plan.review.checkout)
                        || (row.commit_required
                            && (tip != &row.reviewed_base
                                || repo.branch.as_ref() != Some(&row.branch)))
                        || policy(db, &task.id)? != plan.review.policy
                        || plan.review.inputs.get("AgentPane/agents")
                            != Some(&agents(db, &task.id)?)
                        || !setup::identities_current(repo, &plan.review.copies);
                    if changed || task.attention == "needs_input" {
                        row.needs_review = true;
                        row.reason = "Check the branch, selected files and task settings. Preview workspace setup to review changes.".into();
                    } else if tip != &row.reviewed_base {
                        row.reason = "The starting branch moved. AgentPane will verify history and reviewed inputs before reserving the workspace.".into();
                    }
                } else {
                    row.reason = "No copies or commands selected. Queue task will check the branch and project settings.".into();
                }
            } else {
                row.needs_review = true;
                row.reason = "Check the project folder and select a named branch.".into();
            }
        } else if !row.files.is_empty() || !row.commands.is_empty() {
            let state: Option<String> = db.query_row(
                "SELECT coalesce(s.state,'pending') FROM attempts a LEFT JOIN workspaces w ON w.attempt_id=a.id
                 LEFT JOIN workspace_setup_runs s ON w.id=s.workspace_id WHERE a.task_id=?1 ORDER BY a.rowid DESC LIMIT 1",
                [&task.id], |r| r.get(0)).optional()?;
            row.reason = match state.as_deref() {
                Some("ready") => "The approved workspace setup finished.",
                Some("failed") => "Workspace setup failed. Review the task before continuing.",
                _ => "Workspace setup is pending or its outcome is unknown. Check the task before continuing.",
            }.into();
        }
        rows.push(row);
    }
    Ok(rows)
}
