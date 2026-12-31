//! Only a reviewed private candidate can reach the journaled publication boundary.
use crate::operations::Application;
use crate::{
    config::InstancePaths,
    snapshot::comparison::{delivery::acquire, Request},
    store::{json_hash, Store},
    workspace::{self, setup, RepositoryInfo},
};
use anyhow::bail;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use uuid::Uuid;

mod checks;
pub(crate) mod dependencies;
mod git;
mod github;
mod journal;
mod merge;
mod preview;
mod publication;
mod publication_history;
mod pull;
pub(crate) mod reconcile;
#[cfg(test)]
mod remote_tests;
pub(crate) mod round;
mod runners;
pub(crate) mod service;
pub(crate) mod target;
pub(crate) use publication_history::settled_rework;
pub(crate) use runners::close_inherited_descriptors;
#[cfg(all(test, target_os = "macos"))]
mod tests;
mod transport;

pub(crate) fn require_local_write(db: &Connection, attempt: &str) -> Result<()> {
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM delivery_blocked_attempts WHERE attempt_id=?1)",
            [attempt],
            |row| row.get::<_, bool>(0)
        )?,
        "Resolve the pending publication or merge before changing this workspace."
    );
    Ok(())
}

fn safe_reason(error: &anyhow::Error) -> String {
    error.downcast_ref::<&'static str>().copied()
        .filter(|message| message.len()<=256 && !message.chars().any(char::is_control))
        .unwrap_or("Review the current project, accepted result and private delivery records before trying again.")
        .to_owned()
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() && self.0.canonicalize().is_ok_and(|p| p == self.0) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) fn bind_workspace(db: &Connection, attempt: &str) -> Result<()> {
    generation(db, attempt, true).map(|_| ())
}

pub(crate) fn generation(db: &Connection, attempt: &str, bind: bool) -> Result<String> {
    let (id, path, repository, base): (String, String, String, String) = db.query_row(
        "SELECT id,path,repository_identity,base_revision FROM workspaces WHERE attempt_id=?1",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let root = Path::new(&path);
    let file = root.join(".git");
    let link = regular(&file, 4096)?;
    let dir = Path::new(
        std::str::from_utf8(&link)?
            .trim_end()
            .strip_prefix("gitdir: ")
            .context("Expected an isolated task worktree.")?,
    );
    let common = Path::new(repository.strip_prefix("git:").context("Expected Git.")?);
    let backlink = dir.join("gitdir");
    let common_link = dir.join("commondir");
    ensure!(
        root.canonicalize()? == root
            && dir.canonicalize()? == dir
            && dir.parent() == Some(common.join("worktrees").as_path())
            && regular(&backlink, 4096)? == format!("{}\n", file.display()).as_bytes()
            && dir
                .join(std::str::from_utf8(&regular(&common_link, 4096)?)?.trim_end())
                .canonicalize()?
                == common,
        "The task workspace or its registration changed."
    );
    let identity = |path: &Path| -> Result<_> {
        let m = fs::symlink_metadata(path)?;
        Ok((m.dev(), m.ino()))
    };
    let database = Path::new(db.path().context("Missing workspace database.")?);
    let state = database.parent().context("Missing state folder.")?;
    let instance = state.parent().context("Missing instance folder.")?;
    let parent = root.parent().context("Missing workspace parent.")?;
    let artifacts = parent.parent().context("Missing artifacts folder.")?;
    let key = json_hash(&(
        (database, identity(state)?, identity(instance)?),
        (identity(parent)?, identity(artifacts)?),
        &id,
        attempt,
        &path,
        &repository,
        &base,
        identity(root)?,
        identity(&file)?,
        identity(dir)?,
        (
            identity(&backlink)?,
            identity(&common_link)?,
            identity(&common.join("worktrees"))?,
        ),
        identity(common)?,
        identity(common.parent().context("Missing project root.")?)?,
    ))?;
    if bind {
        db.execute(
            "INSERT OR IGNORE INTO delivery_workspaces(workspace_id,generation) VALUES(?1,?2)",
            params![id, key],
        )?;
    }
    ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM delivery_workspaces WHERE workspace_id=?1 AND generation=?2)",
        params![id,key], |r| r.get::<_,bool>(0))?, "The original task workspace was replaced. Keep the accepted result for inspection.");
    Ok(key)
}

pub(crate) fn safe_path(path: &str) -> bool {
    path.is_ascii()
        && path.len() <= 1024
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|name| {
            !matches!(name, "" | "." | "..")
                && !name.ends_with([' ', '.'])
                && !name.eq_ignore_ascii_case(".git")
                && !name.eq_ignore_ascii_case("git~1")
        })
}

pub(crate) fn regular(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.len() <= limit
            && meta.uid() == unsafe { libc::geteuid() }
            && path.canonicalize()? == path,
        "A delivery file is too large, linked or not locally owned."
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len(),
        "A delivery file changed during inspection."
    );
    Ok(bytes)
}

#[derive(Serialize, Deserialize, PartialEq, Clone)]
pub(crate) struct ReviewFile {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

pub(crate) fn valid_repository(value: &str) -> bool {
    let Some((owner, repo)) = value.split_once('/') else {
        return false;
    };
    login(owner)
        && (1..=100).contains(&repo.len())
        && !repo.starts_with('.')
        && !repo.to_ascii_lowercase().ends_with(".git")
        && !repo.ends_with('.')
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn login(value: &str) -> bool {
    (1..=39).contains(&value.len())
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn task_branch(branch: &str) -> bool {
    branch.strip_prefix("agentpane/task-").is_some_and(|id| {
        id.len() == 20
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}

fn oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && value.bytes().any(|b| b != b'0')
}

pub(crate) fn destination(url: &str) -> Option<&str> {
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let name = path.strip_suffix(".git").unwrap_or(path);
    valid_repository(name).then_some(name)
}

pub(crate) struct RepositoryChoices {
    settings: Value,
    registration: String,
    repo: RepositoryInfo,
    config_hash: String,
}

pub(crate) fn repositories(db: &Connection, project: &str) -> Result<RepositoryChoices> {
    let (path, identity): (String,String) = db.query_row(
        "SELECT repository_path,repository_identity FROM projects WHERE id=?1 AND internal_purpose IS NULL",
        [project], |r|Ok((r.get(0)?,r.get(1)?)))?;
    let repo = workspace::inspect_for_registration(Path::new(&path))?;
    ensure!(
        repo.identity == identity && repo.root == Path::new(&path),
        "Review project registration."
    );
    let registration = json_hash(&(identity, workspace::checkout_identity(&repo)?))?;
    let config = repo.common_directory.join("config");
    ensure!(
        config.canonicalize()? == config && config.metadata()?.len() <= 256 * 1024,
        "Review Git configuration."
    );
    let config_hash = digest(&regular(&config, 256 * 1024)?);
    let result = workspace::reservation::bounded_status(
        workspace::read_only_git_command(Path::new("/"))?
            .args(["config", "--no-includes", "--null", "--file"])
            .arg(&config)
            .args(["--get-regexp", "^remote\\.[^.]+\\.url$"]),
        256 * 1024,
    )?;
    ensure!(
        matches!(result.status.code(), Some(0 | 1))
            && result.stdout.len() <= 256 * 1024
            && config_hash == digest(&regular(&config, 256 * 1024)?),
        "Review remotes."
    );
    let mut names = std::collections::BTreeSet::<&str>::new();
    for entry in result.stdout.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let (key, url) = std::str::from_utf8(entry)?
            .split_once('\n')
            .context("Invalid remote.")?;
        if key.contains(['\n', '\r']) || url.contains(['\n', '\r']) {
            continue;
        }
        if let Some(name) = destination(url) {
            ensure!(
                !names
                    .iter()
                    .any(|old| *old != name && old.eq_ignore_ascii_case(name)),
                "Resolve conflicting GitHub repository spelling in the configured remotes."
            );
            names.insert(name);
        }
        ensure!(names.len() <= 32, "Reduce the number of GitHub remotes.");
    }
    let (version,selected):(i64,Option<String>)=db.query_row(
        "SELECT version,CASE WHEN registration=?2 THEN repository END FROM delivery_repositories WHERE project_id=?1",
        params![project,registration],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.unwrap_or_default();
    let reason = match selected.as_deref() {
        Some(name) if names.contains(name) => "",
        Some(_) => "Git settings changed. Review the selected remote.",
        None if names.is_empty() => {
            "Configure a GitHub.com remote to publish. Work can stay local."
        }
        None => "Choose a repository for pull requests.",
    };
    Ok(RepositoryChoices {
        settings: json!({"project_id":project,"version":version,"repositories":names,"selected":selected,"reason":reason}),
        registration,
        repo,
        config_hash,
    })
}

pub(crate) fn select(
    db: &Connection,
    project: &str,
    expected: i64,
    name: &str,
    choices: RepositoryChoices,
) -> Result<i64> {
    let RepositoryChoices {
        settings,
        registration,
        repo,
        config_hash,
    } = choices;
    ensure!(
        settings["project_id"] == project && settings["version"] == expected
            && db.query_row("SELECT EXISTS(SELECT 1 FROM projects p LEFT JOIN delivery_repositories d
                ON d.project_id=p.id WHERE p.id=?1 AND p.internal_purpose IS NULL
                AND p.repository_path=?2 AND p.repository_identity=?3 AND coalesce(d.version,0)=?4)",
                params![project,repo.root.to_str(),repo.identity,expected], |row|row.get::<_,bool>(0))?
            && registration == json_hash(&(&repo.identity, workspace::checkout_identity(&repo)?))?
            && config_hash == digest(&regular(&repo.common_directory.join("config"), 256 * 1024)?)
            && settings["repositories"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == name)),
        "Refresh repository choices."
    );
    let next = expected
        .checked_add(1)
        .context("Settings version exhausted.")?;
    db.execute("INSERT INTO delivery_repositories VALUES(?1,?2,?3,?4)
        ON CONFLICT(project_id) DO UPDATE SET registration=excluded.registration,repository=excluded.repository,version=excluded.version",
        params![project,registration,name,next])?;
    db.execute("UPDATE state_revision SET revision=revision+1", [])?;
    Ok(next)
}

pub(crate) fn valid_message(text: &str) -> Result<()> {
    let lower = text.to_ascii_lowercase();
    ensure!(
        ![
            "co-authored-by",
            "generated-by",
            "generated with",
            "generated by",
            "co-authored by",
            "authored by openai",
            "authored by claude",
            "authored by codex",
            "authored by anthropic",
            "claude-session",
            "signed-off-by:",
            "password=",
            "token=",
            "private key",
            "authorization:",
            "api_key=",
            "/users/",
            "ghp_",
            "github_pat_",
            "gho_",
            "ghu_",
            "ghs_",
            "ghr_",
            "bearer ",
            "sk-proj-"
        ]
        .iter()
        .any(|v| lower.contains(v)),
        "Remove attribution or private data."
    );
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Query {
    target: Request,
    title: Option<String>,
    body: Option<String>,
    method: Option<String>,
    live: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Command {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    allow_input: Option<bool>,
    kind: String,
    operation_id: String,
    target: Request,
    action: String,
    preview: String,
    title: String,
    body: String,
    method: Option<String>,
    prior: Option<String>,
    feedback: Option<String>,
}

fn valid_text(title: &str, body: &str, method: Option<&str>) -> bool {
    !title.trim().is_empty()
        && title.len() <= 256
        && body.len() <= 32768
        && !title.chars().any(char::is_control)
        && !title
            .chars()
            .chain(body.chars())
            .any(|c| matches!(c,'\u{061c}'|'\u{200e}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        && !body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        && valid_message(title).is_ok()
        && valid_message(body).is_ok()
        && matches!(method, None | Some("merge" | "squash" | "rebase"))
}

fn operation(s: &str) -> bool {
    Uuid::parse_str(s).is_ok_and(|id| !id.is_nil() && id.to_string().eq_ignore_ascii_case(s))
}

fn target_ok(t: &Request) -> bool {
    t.project_id.is_some()
        && t.index.is_none()
        && t.candidate_hash.len() == 64
        && t.candidate_hash.bytes().all(|b| b.is_ascii_hexdigit())
        && [
            t.project_id.as_deref().unwrap_or_default(),
            &t.task_id,
            &t.attempt_id,
            &t.snapshot_id,
        ]
        .iter()
        .all(|s| {
            !s.is_empty()
                && s.len() <= 128
                && !s.contains(['/', '\\'])
                && !s.chars().any(char::is_control)
        })
}

pub(crate) fn valid_command(body: &Value) -> bool {
    let Ok(c) = serde_json::from_value::<Command>(body.clone()) else {
        return false;
    };
    serde_json::to_value(&c).ok().as_ref() == Some(body)
        && target_ok(&c.target)
        && c.kind == "pull_request"
        && (c.allow_input != Some(true)
            || matches!(c.action.as_str(), "create" | "update" | "open"))
        && operation(&c.operation_id)
        && c.prior.as_deref().is_none_or(operation)
        && matches!(
            c.action.as_str(),
            "create" | "open" | "update" | "refresh" | "cancel" | "merge" | "rework"
        )
        && c.preview.len() == 64
        && c.preview
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && match (&c.feedback, c.action.as_str()) {
            (Some(text), "rework") => {
                !text.trim().is_empty() && text.len() <= 4096 && valid_text("Feedback", text, None)
            }
            (None, action) => action != "rework",
            _ => false,
        }
        && valid_text(&c.title, &c.body, c.method.as_deref())
}

pub(crate) struct Active {
    target: Request,
    cancelled: std::sync::Arc<AtomicBool>,
    view: Value,
}

pub(crate) fn request(app: &Application, path: &str, body: Value) -> Result<Value> {
    ensure!(
        body.is_object() && serde_json::to_vec(&body)?.len() <= 128 * 1024,
        "Invalid request."
    );
    match path {
        target::wire::QUERY => target::service::query(app, target::wire::query(path, &body)?),
        target::wire::COMMAND if body["kind"] == "target_review" => {
            target::service::command(app, target::wire::command(path, &body)?)
        }
        "/api/delivery/repositories" => {
            let project = body["project_id"].as_str().context("Missing project.")?;
            ensure!(body == json!({"project_id":project}), "Unexpected fields.");
            let reader = Store::open_current_readonly(&app.paths.database)?;
            let db = reader.lock()?;
            Ok(repositories(&db, project)?.settings)
        }
        "/api/delivery/preview" => {
            let q: Query = serde_json::from_value(body.clone())?;
            ensure!(
                serde_json::to_value(&q)? == body
                    && target_ok(&q.target)
                    && valid_text(
                        q.title.as_deref().unwrap_or("Task changes"),
                        q.body.as_deref().unwrap_or(""),
                        q.method.as_deref()
                    ),
                "Invalid preview."
            );
            match pull::preview(app, &q) {
                Ok(v) => Ok(v),
                Err(e) => Ok(
                    json!({"target":q.target,"state":"blocked","actions":[],"reason":safe_reason(&e)}),
                ),
            }
        }
        "/api/delivery/command" if valid_command(&body) => {
            pull::execute(app, serde_json::from_value(body)?)
        }
        _ => bail!("Unsupported delivery request."),
    }
}

pub(crate) fn summaries(db: &Connection) -> Result<Vec<Value>> {
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    let mut stmt=db.prepare(&format!("SELECT p.id,t.id,a.id,s.id,s.manifest_hash,o.head,
        (SELECT result_json FROM operation_receipts WHERE actor_key=t.id AND operation_kind='pull_request_v5'
          AND json_extract(result_json,'$.target.attempt_id')=a.id ORDER BY json_extract(result_json,'$.sequence') DESC LIMIT 1)
        FROM tasks t JOIN projects p ON p.id=t.project_id JOIN attempts a ON a.task_id=t.id
        JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id AND s.complete=1
        LEFT JOIN task_branch_owners o ON o.attempt_id=a.id AND o.state='owned' AND o.head=s.candidate_head
        WHERE ((t.lifecycle='done' AND a.status='done') OR EXISTS(SELECT 1 FROM operation_receipts
          WHERE actor_key=t.id AND operation_kind='pull_request_v5' AND json_extract(result_json,'$.target.attempt_id')=a.id
          AND json_extract(result_json,'$.state') IN ('merged','rework'))) AND {accepted}
        AND t.archived_at IS NULL AND p.internal_purpose IS NULL ORDER BY a.rowid DESC"))?;
    let mut rows = stmt.query([])?;
    let mut result = Vec::new();
    while let Some(r) = rows.next()? {
        let target = Request {
            project_id: Some(r.get(0)?),
            task_id: r.get(1)?,
            attempt_id: r.get(2)?,
            snapshot_id: r.get(3)?,
            candidate_hash: r.get(4)?,
            index: None,
        };
        let head: Option<String> = r.get(5)?;
        let prior = r
            .get::<_, Option<String>>(6)?
            .map(|s| serde_json::from_str::<journal::Record>(&s))
            .transpose()?;
        let (state, reason) = match prior.as_ref() {
            Some(p)
                if p.state == "rework"
                    && (p.target != target || !reconcile::staged_rework(db, p)?) =>
            {
                ("blocked", "Restore the requested changes and task history.")
            }
            Some(p)
                if p.state == "merged"
                    && !dependencies::merged(db, &target.snapshot_id).is_ok_and(|record| {
                        record.is_some_and(|r| r.id == p.id && r.target == target)
                    }) =>
            {
                (
                    "blocked",
                    "Restore the independent merge record for this result.",
                )
            }
            Some(p)
                if p.target == target
                    && matches!(p.state.as_str(), "merged" | "rework" | "queued") =>
            {
                (p.state.as_str(), p.reason.as_str())
            }
            _ if head.is_none() => (
                "blocked",
                "No owned task branch is available. Inspect the saved result.",
            ),
            Some(p) if p.pending() => ("interrupted", p.reason.as_str()),
            Some(p) if p.target == target => (p.state.as_str(), p.reason.as_str()),
            _ => ("local", "Accepted locally. Review publication separately."),
        };
        let local = dependencies::local_integration(db, &target.snapshot_id);
        let reason = match local {
            Ok(Some(local)) if !matches!(state, "blocked" | "interrupted" | "queued") => {
                let publication = if state == "local" {
                    "GitHub publication is separate."
                } else {
                    reason
                };
                format!(
                    "Verified local integration on {} at {}. {publication}",
                    local.branch, local.commit
                )
            }
            Ok(None)
                if matches!(state, "pushed" | "open" | "failed")
                    && dependencies::installed(db)?
                    && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM target_operations i JOIN target_bound_sources b
                         ON b.proposal_id=i.proposal_id WHERE i.attempt_id=?1 AND i.task_id=?2
                         AND b.accepted_snapshot_id=?3 AND i.action='inspect_integration' AND i.state='applied')",
                        params![target.attempt_id, target.task_id, target.snapshot_id],
                        |row| row.get::<_, bool>(0),
                    )?
                    && !reconcile::can_record_local(db, &target.task_id)? =>
            {
                format!("{reason} Resolve publication on GitHub and refresh before recording local integration.")
            }
            Err(_) if state == "local" => "Check the saved local integration record.".to_owned(),
            _ => reason.to_owned(),
        };
        let head = head.or_else(|| {
            prior
                .as_ref()
                .filter(|r| r.target == target)
                .map(|r| r.head.clone())
        });
        result.push(json!({"target":target,"commit":head,"state":state,"reason":reason,"operation_id":prior.as_ref().map(|p|&p.id)}));
    }
    Ok(result)
}
