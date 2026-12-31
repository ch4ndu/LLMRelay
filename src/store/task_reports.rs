use super::{RoleResultReport, Store};
use crate::domain::{ChatPlanReport, ChatPlanReportPin};
use crate::workspace;
use anyhow::{ensure, Context, Result};
use nix::dir::Dir;
use nix::fcntl::{openat, OFlag};
use nix::sys::stat::{fstat, fstatat, Mode};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const LIMIT: usize = 256 * 1024;
const SMALLER: &str =
    "Submit fewer or smaller reports. For a larger permitted workspace file, omit content.";
const INVALID: &str = "Submit unique local Markdown or HTML paths with optional UTF-8 content.";
const INVALID_NAME: &str =
    "Choose a relative Markdown or HTML name without hidden folders, such as findings.md.";

pub(super) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS task_report_documents(
 id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id), task_id TEXT NOT NULL REFERENCES tasks(id),
 result_id TEXT NOT NULL REFERENCES role_results(id), workspace_id TEXT, root TEXT,
 epoch TEXT NOT NULL, path TEXT NOT NULL, relative TEXT NOT NULL,
 sha256 TEXT NOT NULL, content BLOB NOT NULL,
 revision TEXT, replaced INTEGER NOT NULL DEFAULT 0,
 UNIQUE(result_id,relative)
);
CREATE INDEX IF NOT EXISTS task_report_documents_task ON task_report_documents(task_id);";

pub(crate) fn publish(db: &Connection, attempt: &str, result: &str, hash: &str) -> Result<()> {
    // The same snapshot can be reused by two separate accepted submissions.
    db.execute(
        "UPDATE task_report_documents SET replaced=1 WHERE revision IS NOT NULL
         AND result_id IN (SELECT r.id FROM role_results r JOIN role_generations g
           ON g.id=r.role_generation_id WHERE g.attempt_id=?1
           AND r.outcome=(SELECT outcome FROM role_results WHERE id=?2))",
        params![attempt, result],
    )?;
    db.execute(
        "UPDATE task_report_documents SET revision=?1 WHERE result_id=?2",
        params![hash, result],
    )?;
    Ok(())
}

pub(super) fn strip(report: &RoleResultReport, allowed: bool) -> Result<Cow<'_, RoleResultReport>> {
    if report.metadata.get("documents").is_none() {
        return Ok(Cow::Borrowed(report));
    }
    ensure!(allowed, "Omit documents from validation reports.");
    let mut clean = report.clone();
    clean
        .metadata
        .as_object_mut()
        .context(INVALID)?
        .remove("documents");
    Ok(Cow::Owned(clean))
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn format(path: &str) -> Option<&'static str> {
    match path.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "md" | "markdown" => Some("markdown"),
        "htm" | "html" => Some("html"),
        _ => None,
    }
}

fn valid_document_name(path: &str) -> bool {
    path.len() <= 4096
        && format(path).is_some()
        && !path.contains(['\\', ':', '?', '#', '%'])
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && part.trim() == part)
}

// Inline reports have logical names. Only workspace reads expose files on disk.
fn workspace_name_allowed(path: &str) -> bool {
    path.split('/').all(|part| {
        let lower = part.to_lowercase();
        !lower.split(['.', '-', '_']).any(|word| {
            matches!(
                word,
                "credential"
                    | "credentials"
                    | "secret"
                    | "secrets"
                    | "password"
                    | "passwords"
                    | "token"
                    | "tokens"
                    | "private"
                    | "privatekey"
                    | "keychain"
                    | "keystore"
                    | "agentpane"
                    | "passwd"
                    | "cookie"
                    | "netrc"
                    | "pem"
                    | "env"
                    | "auth"
            )
        }) && !lower.starts_with("id_rsa")
            && !lower.starts_with("id_ed25519")
    })
}

#[derive(PartialEq)]
struct Origin {
    turn: String,
    id: String,
    root: PathBuf,
    project: PathBuf,
    identity: String,
    policy: Value,
    boundaries: Vec<PathBuf>,
}

fn worktree_pointer(path: &Path) -> Result<String> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= 8192,
        "Invalid worktree pointer"
    );
    let mut text = String::new();
    file.take(8193).read_to_string(&mut text)?;
    ensure!(text.len() as u64 == meta.len(), "Worktree pointer changed");
    Ok(text)
}

impl Origin {
    fn load(db: &Connection, attempt: &str, session: &str) -> Result<Self> {
        let (id, root, project, identity, policy, task, turn): (String,String,String,String,String,String,String) =
            db.query_row(
                "SELECT w.id,w.path,p.repository_path,p.repository_identity,w.policy_json,t.id,
                        json_array(c.id,c.created_at,s.transcript_epoch,s.resume_count,
                          (SELECT MAX(rowid) FROM hook_events WHERE session_id=s.id AND event_name='UserPromptSubmit'))
                 FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                 JOIN role_generations g ON g.attempt_id=a.id JOIN sessions s ON s.role_generation_id=g.id
                 JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='running'
                   AND c.repository_identity=w.repository_identity
                   AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
                 WHERE t.archived_at IS NULL AND t.lifecycle IN ('in_progress','awaiting_review')
                   AND a.status IN ('running','needs_input','held','awaiting_review')
                   AND NOT EXISTS(SELECT 1 FROM claims other WHERE other.attempt_id=a.id
                       AND other.id!=c.id AND other.state IN ('reserved','launching','running','unknown','stopping'))
                   AND a.id=?1 AND s.id=?2 AND w.state='ready' AND w.base_revision=a.base_revision
                   AND w.repository_identity=p.repository_identity AND p.internal_purpose IS NULL
                   AND a.setup_operation_id IS NULL AND t.lifecycle!='validation'
                   AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id AND c.kind='main_checkout_verify'
                      AND c.state IN ('native_running','native_stopping','awaiting_native_evidence'))
                   AND a.status!='capability_validation'
                   AND NOT EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=t.id)
                   AND json_extract(s.launch_config_json,'$.cwd')=w.path
                   AND NOT EXISTS(SELECT 1 FROM workspaces other WHERE other.path=w.path
                       AND other.rowid>w.rowid AND other.state!='cancelled')
                   AND NOT EXISTS(SELECT 1 FROM attempts other WHERE other.task_id=t.id
                       AND other.created_at=a.created_at AND other.id!=a.id)
                   AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)",
                params![attempt, session],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
            )?;
        let policy: Value = serde_json::from_str(&policy)?;
        ensure!(policy.is_object(), "Invalid workspace policy");
        let mode = workspace::policy_mode(&policy)?;
        ensure!(
            mode == crate::workflow::task_workspace_mode(db, &task)?
                && mode.is_isolated_worktree() == (root != project),
            "Workspace mode changed"
        );
        if !mode.is_isolated_worktree() {
            let scope = crate::workflow::recorded_checkout_authorization(db, &task)?
                .context("Missing checkout authorization")?;
            ensure!(
                scope.task_id == task
                    && scope.repository_identity == identity
                    && scope.checkout_root == root
                    && policy["writing_lane"] == "default"
                    && policy["checkout_authorization"] == serde_json::to_value(scope)?,
                "Checkout authorization changed"
            );
        }
        let boundaries = db
            .prepare(
                "SELECT repository_path FROM projects WHERE repository_identity!=?1
             UNION SELECT path FROM workspaces WHERE id!=?2 AND path!=?3 ORDER BY 1",
            )?
            .query_map(params![identity, id, root], |r| {
                r.get::<_, String>(0).map(PathBuf::from)
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            turn,
            id,
            root: root.into(),
            project: project.into(),
            identity,
            policy,
            boundaries,
        })
    }

    fn check(&self, relative: &str) -> Result<Value> {
        workspace::require_checkout_environment()?;
        let target = self.root.join(relative);
        for path in &self.boundaries {
            ensure!(
                !target.starts_with(path)
                    && !target
                        .to_string_lossy()
                        .to_lowercase()
                        .starts_with(&format!("{}/", path.to_string_lossy().to_lowercase())),
                "Other project"
            );
        }
        for path in [&self.root, &self.project] {
            ensure!(path.canonicalize()? == *path, "Checkout moved");
            let git = path.join(".git").symlink_metadata()?;
            ensure!(git.is_dir() || git.is_file(), "Invalid Git directory");
        }
        let repo = workspace::inspect_for_registration(&self.root)?;
        ensure!(
            repo.identity == self.identity && repo.root == self.root,
            "Repository changed"
        );
        let mut identity = workspace::checkout_identity(&repo)?;
        if self.root == self.project {
            ensure!(
                self.policy["workspace_ownership"] == "borrowed_checkout"
                    && self.policy["checkout_identity"] == identity,
                "Checkout changed"
            );
        } else {
            let registered = workspace::inspect_for_registration(&self.project)?;
            ensure!(
                registered.identity == self.identity
                    && self.root.join(".git").is_file()
                    && !self.root.starts_with(&self.project),
                "Worktree changed"
            );
            let link = worktree_pointer(&self.root.join(".git"))?;
            let admin = Path::new(
                link.trim_end()
                    .strip_prefix("gitdir: ")
                    .context("Invalid worktree")?,
            );
            ensure!(
                admin.parent() == Some(repo.common_directory.join("worktrees").as_path())
                    && admin.canonicalize()? == admin
                    && Path::new(worktree_pointer(&admin.join("gitdir"))?.trim_end())
                        == self.root.join(".git"),
                "Worktree changed"
            );
            let metadata = admin.metadata()?;
            identity["admin"] = json!([metadata.dev(), metadata.ino()]);
            identity["registered"] = workspace::checkout_identity(&registered)?;
        }
        Ok(identity)
    }

    fn open(&self, relative: &str, identity: &Value) -> Result<File> {
        use nix::fcntl::AtFlags;
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
        let dir = flags | OFlag::O_DIRECTORY;
        let mode = Mode::empty();
        let mut parent = Dir::open("/", dir, mode)?;
        for part in self.root.strip_prefix("/")?.iter() {
            parent = Dir::openat(Some(parent.as_raw_fd()), part, dir, mode)?;
        }
        let root = fstat(parent.as_raw_fd())?;
        ensure!(
            identity["root"]["device"] == root.st_dev as u64
                && identity["root"]["inode"] == root.st_ino,
            "Workspace changed"
        );
        let mut parts = relative.split('/');
        let name = parts.next_back().context(INVALID)?;
        let nofollow = AtFlags::AT_SYMLINK_NOFOLLOW;
        for part in parts {
            parent = Dir::openat(Some(parent.as_raw_fd()), part, dir, mode)?;
            ensure!(
                matches!(
                    fstatat(Some(parent.as_raw_fd()), ".git", nofollow),
                    Err(nix::errno::Errno::ENOENT)
                ),
                "Nested repository"
            );
        }
        let fd = Some(parent.as_raw_fd());
        let stat = fstatat(fd, name, nofollow)?;
        ensure!(
            stat.st_mode & libc::S_IFMT == libc::S_IFREG && stat.st_nlink == 1,
            "Unsafe file"
        );
        let raw = openat(fd, name, flags, mode)?;
        // SAFETY: openat returned a fresh owned descriptor, transferred exactly once.
        let file = unsafe { File::from_raw_fd(raw) };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.ino() == stat.st_ino
                && meta.dev() == stat.st_dev as u64,
            "File changed"
        );
        Ok(file)
    }

    fn binding(&self, identity: &Value) -> Result<String> {
        super::json_hash(&(&self.turn, &self.id, &self.project, &self.policy, identity))
    }

    fn read(&self, relative: &str, binding: Option<&str>) -> Result<String, &'static str> {
        if !workspace_name_allowed(relative) {
            return Err("unsafe");
        }
        let identity = self.check(relative).map_err(|_| "unsafe")?;
        if let Some(expected) = binding {
            if self.binding(&identity).map_err(|_| "unavailable")? != expected {
                return Err("stale");
            }
        }
        let mut file = self.open(relative, &identity).map_err(|e| {
            if e.downcast_ref::<nix::errno::Errno>() == Some(&nix::errno::Errno::ENOENT) {
                "missing"
            } else {
                "unsafe"
            }
        })?;
        let before = file.metadata().map_err(|_| "unavailable")?;
        if before.len() > LIMIT as u64 {
            return Err("too_large");
        }
        let mut bytes = Vec::new();
        file.by_ref()
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "unavailable")?;
        let after = self
            .open(relative, &identity)
            .map_err(|_| "stale")?
            .metadata()
            .map_err(|_| "stale")?;
        if before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
            || bytes.len() as u64 != before.len()
            || before.len() != after.len()
            || self.check(relative).map_err(|_| "stale")? != identity
        {
            return Err("stale");
        }
        if bytes.contains(&0) {
            return Err("invalid");
        }
        String::from_utf8(bytes).map_err(|_| "invalid")
    }
}

struct Document {
    path: String,
    relative: String,
    content: Option<String>,
}

#[derive(Default)]
pub(super) struct Batch {
    origin: Option<Origin>,
    binding: Option<String>,
    documents: Vec<Document>,
}

impl Batch {
    pub(super) fn prepare(
        db: &Connection,
        report: &RoleResultReport,
        attempt: &str,
        session: &str,
        staged: Option<Self>,
    ) -> Result<Self> {
        let items = match report.metadata.get("documents") {
            Some(raw) => raw.as_array().context(INVALID)?.as_slice(),
            None => &[],
        };
        ensure!(items.len() <= 8, "{SMALLER}");
        let mut batch = Self::default();
        let mut seen = BTreeSet::new();
        let mut inline = 0;
        let mut files = false;
        for item in items {
            let fields = item.as_object().context(INVALID)?;
            ensure!(
                fields
                    .keys()
                    .all(|k| matches!(k.as_str(), "path" | "content")),
                "{INVALID}"
            );
            let path = item["path"].as_str().context(INVALID)?;
            let content = item
                .get("content")
                .map(|v| v.as_str().context(INVALID))
                .transpose()?;
            if let Some(text) = content {
                ensure!(text.len() <= 32 * 1024, "{SMALLER}");
                inline += text.len();
                ensure!(inline <= 64 * 1024, "{SMALLER}");
                ensure!(!text.contains('\0'), "{INVALID}");
                ensure!(!Path::new(path).is_absolute(), "{INVALID_NAME}");
            } else {
                files = true;
            }
            batch.documents.push(Document {
                path: path.into(),
                relative: String::new(),
                content: content.map(String::from),
            });
        }
        if items.iter().any(|item| item.get("content").is_some()) {
            ensure!(
                serde_json::to_vec(&serde_json::to_string(report)?)?.len() < 128 * 1024,
                "{SMALLER}"
            );
        }
        let root = db
            .query_row(
                "SELECT path FROM workspaces WHERE attempt_id=?1",
                [attempt],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_default();
        let mentions_file = |text: &str| {
            mentions(text, |candidate| {
                normalize(candidate, Path::new(&root)).is_some()
            })
        };
        let mut single = Vec::new();
        if report.outcome == "result_ready" {
            for key in ["acceptance_rows", "claimed_changes"] {
                collect_strings(report.metadata[key].clone(), &mut single);
            }
        }
        if files
            || mentions_file(&report.summary)
            || report
                .evidence
                .iter()
                .chain(&single)
                .any(|s| mentions_file(s))
            || report.metadata["plan"].as_str().is_some_and(mentions_file)
        {
            let origin = Origin::load(db, attempt, session);
            batch.origin = if files {
                Some(
                    origin
                        .context("Check the current workspace or submit a small inline report.")?,
                )
            } else {
                origin.ok()
            };
            if let Some(mut captured) = staged {
                if captured.origin != batch.origin {
                    ensure!(
                        !files,
                        "The workspace changed. Check the report before submitting it again."
                    );
                    captured.binding = None;
                }
                captured.origin = None;
                return Ok(captured);
            }
        }
        for doc in &mut batch.documents {
            let relative: &str = if Path::new(&doc.path).is_absolute() {
                let root = batch
                    .origin
                    .as_ref()
                    .context(INVALID)?
                    .root
                    .to_str()
                    .context(INVALID)?;
                doc.path
                    .strip_prefix(root)
                    .and_then(|s| s.strip_prefix('/'))
                    .context(INVALID)?
            } else {
                doc.path.strip_prefix("./").unwrap_or(&doc.path)
            };
            ensure!(valid_document_name(relative), "{INVALID_NAME}");
            ensure!(
                seen.insert(relative.to_lowercase()),
                "Use a different name for each document."
            );
            doc.relative = relative.into();
        }
        Ok(batch)
    }

    pub(super) fn needs_capture(&self) -> bool {
        self.origin.is_some()
    }

    pub(super) fn capture(mut self) -> Result<Self> {
        let origin = self.origin.as_ref().context(INVALID)?;
        // Pin only checkout identity for a mention. Never open its destination on submission.
        let binding = origin
            .check("")
            .and_then(|identity| origin.binding(&identity));
        self.binding = if self.documents.iter().any(|doc| doc.content.is_none()) {
            Some(binding.context("Check the current workspace before submitting a file.")?)
        } else {
            binding.ok()
        };
        let mut total = 0;
        for doc in &mut self.documents {
            if doc.content.is_none() {
                doc.content = Some(origin.read(&doc.relative, self.binding.as_deref()).map_err(|reason| {
                    match reason {
                        "too_large" => anyhow::anyhow!(SMALLER),
                        "unsafe" => anyhow::anyhow!("This workspace path is restricted. Choose another file or submit non-sensitive report text inline."),
                        _ => anyhow::anyhow!("Check that each report is a regular UTF-8 workspace file or submit it inline."),
                    }
                })?);
            }
            total += doc.content.as_ref().context(INVALID)?.len();
            ensure!(total <= LIMIT * 2, "{SMALLER}");
        }
        Ok(self)
    }

    pub(super) fn persist(self, db: &Connection, result: &str, epoch: &str) -> Result<()> {
        // Empty relative paths are reserved for source identity, never document entries.
        if let Some(binding) = self.binding {
            db.execute(
                "INSERT INTO task_report_documents(id,project_id,task_id,result_id,workspace_id,root,epoch,path,relative,sha256,content)
                 SELECT ?1,t.project_id,t.id,r.id,w.id,w.path,?3,'','',?4,x'' FROM role_results r
                 JOIN role_generations g ON g.id=r.role_generation_id JOIN attempts a ON a.id=g.attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN workspaces w ON w.attempt_id=a.id WHERE r.id=?2",
                params![uuid::Uuid::new_v4().to_string(),result,epoch,binding],
            )?;
        }
        let protected = if self.documents.is_empty() {
            None
        } else {
            let attempt: String = db.query_row(
                "SELECT g.attempt_id FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id WHERE r.id=?1",
                [result], |r| r.get(0))?;
            if crate::workspace::setup::has_private_files(db, &attempt)? {
                Some(crate::workspace::setup::exclusions(db, &attempt)?)
            } else {
                None
            }
        };
        for doc in self.documents {
            let text = doc.content.context(INVALID)?;
            if let Some(private) = &protected {
                private.check(text.as_bytes())?;
            }
            ensure!(db.execute(
                "INSERT INTO task_report_documents(id,project_id,task_id,result_id,workspace_id,root,epoch,path,relative,sha256,content)
                 SELECT ?1,p.id,t.id,r.id,w.id,w.path,?3,?4,?5,?6,?7 FROM role_results r
                 JOIN role_generations g ON g.id=r.role_generation_id JOIN attempts a ON a.id=g.attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                 LEFT JOIN workspaces w ON w.attempt_id=a.id
                 WHERE r.id=?2 AND t.lifecycle!='validation' AND p.internal_purpose IS NULL
                   AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id AND c.kind='main_checkout_verify'
                      AND c.state IN ('native_running','native_stopping','awaiting_native_evidence'))
                   AND a.setup_operation_id IS NULL AND a.status!='capability_validation'
                   AND NOT EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=t.id)",
                params![uuid::Uuid::new_v4().to_string(),result,epoch,doc.path,doc.relative,digest(text.as_bytes()),text.as_bytes()],
            )? == 1, "Omit documents outside ordinary tasks.");
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List {
        project_id: String,
        task_id: String,
        attempt_id: Option<String>,
        result_id: Option<String>,
        cursor: Option<String>,
    },
    Document {
        project_id: String,
        task_id: String,
        attempt_id: String,
        document_id: String,
        sha256: String,
    },
    Reference {
        project_id: String,
        task_id: String,
        attempt_id: String,
        source_kind: SourceKind,
        source_id: String,
        reference: String,
    },
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Report,
    Review,
    Plan,
    Single,
}

const JOINS: &str = "
 FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
 JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id
 JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
 LEFT JOIN workflow_result_bindings b ON b.role_result_id=r.id AND b.attempt_id=a.id
   AND b.role_generation_id=g.id AND b.session_id=s.id AND r.outcome='result_ready'
 LEFT JOIN review_requests q ON q.id=json_extract(r.metadata_json,'$.review_request_id')
   AND q.role_generation_id=g.id AND q.session_id=s.id AND q.attempt_id=a.id
   AND q.review_kind=json_extract(r.metadata_json,'$.review_kind')
   AND q.candidate_hash=json_extract(r.metadata_json,'$.candidate_hash')
   AND g.role=CASE q.review_kind WHEN 'final' THEN 'final_verifier' ELSE q.review_kind||'_reviewer' END AND r.outcome IN ('approved','request_changes','needs_rework')
 LEFT JOIN snapshots p ON p.attempt_id=a.id AND p.kind='plan' AND p.complete=1
   AND r.outcome='plan_ready' AND g.role='manager' AND json_extract(p.manifest_json,'$.role_result_id')=r.id";

const DETAILS: &str = "a.id,r.id,s.provider,g.role,r.created_at,
 COALESCE(b.candidate_hash,q.candidate_hash,p.manifest_hash,d.revision,''),
 COALESCE(d.replaced OR b.state IN ('superseded','changes_requested','review_changes_requested'),0)
 OR g.status IN ('replaced','revoked')
 OR (p.id IS NOT NULL AND p.manifest_hash IS NOT a.plan_hash)
 OR (q.id IS NOT NULL AND (q.delivery_state='superseded' OR q.candidate_hash IS NOT
      CASE WHEN q.review_kind='plan' THEN a.plan_hash ELSE a.candidate_hash END))
 OR (r.outcome='candidate_ready' AND d.revision IS NOT NULL AND d.revision IS NOT a.candidate_hash)
 OR EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=r.id)
 OR EXISTS(SELECT 1 FROM audit_events e WHERE e.event_code='role_result.superseded' AND e.entity_id=r.id)";

fn entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let text = |i| row.get::<_, String>(i);
    Ok(
        json!({"attempt_id":text(0)?,"result_id":text(1)?,"provider":text(2)?,"role":text(3)?,
        "created_at":text(4)?,"revision":text(5)?,"superseded":row.get::<_,bool>(6)?}),
    )
}

fn describe(mut entry: Value, id: &str, path: &str, hash: &str, saved: bool) -> Value {
    entry["id"] = json!(id);
    entry["path"] = json!(path);
    entry["name"] = json!(path.rsplit('/').next());
    entry["format"] = json!(format(path));
    entry["sha256"] = json!(hash);
    entry["saved"] = json!(saved);
    entry
}

fn saved(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let text = |i| row.get::<_, String>(i);
    Ok(describe(entry(row)?, &text(7)?, &text(8)?, &text(9)?, true))
}

fn list(
    db: &Connection,
    task: &str,
    attempt: Option<&str>,
    result: Option<&str>,
    cursor: Option<&str>,
    reply: &mut Value,
) -> Result<()> {
    let valid_source = match (attempt, result) {
        (None, None) => true,
        (Some(attempt), Some(result)) => db.query_row(
            "SELECT EXISTS(SELECT 1 FROM role_results r
             JOIN role_generations g ON g.id=r.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id
             WHERE a.task_id=?1 AND a.id=?2 AND r.id=?3)",
            params![task, attempt, result],
            |row| row.get(0),
        )?,
        _ => false,
    };
    ensure!(valid_source, "Refresh History and reopen the saved report.");
    let before = cursor
        .map(|id| {
            db.query_row(
                "SELECT rowid FROM task_report_documents WHERE task_id=?1 AND id=?2 AND relative!=''
                 AND (?3 IS NULL OR result_id=?3)",
                params![task, id, result],
                |r| r.get::<_, i64>(0),
            )
        })
        .transpose()?
        .unwrap_or(i64::MAX);
    let mut statement = db.prepare(&format!(
        "SELECT {DETAILS},d.id,d.path,d.sha256 {JOINS}
         JOIN task_report_documents d ON d.result_id=r.id AND d.task_id=t.id AND d.project_id=t.project_id
         WHERE d.relative!='' AND d.task_id=?1 AND d.rowid<?2 AND (?3 IS NULL OR d.result_id=?3)
         ORDER BY d.rowid DESC LIMIT 33"
    ))?;
    let mut documents = statement
        .query_map(params![task, before, result], saved)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if documents.len() > 32 {
        documents.pop();
        reply["next_cursor"] = documents[31]["id"].clone();
    } else {
        reply["next_cursor"] = Value::Null;
    }
    reply["documents"] = Value::Array(documents);
    Ok(())
}

fn document(
    db: &Connection,
    task: &str,
    attempt: &str,
    id: &str,
    hash: &str,
    reply: &mut Value,
) -> Result<()> {
    let found = db.query_row(&format!(
        "SELECT {DETAILS},d.id,d.path,d.sha256,CASE WHEN length(d.content)<=262144 THEN d.content END
         {JOINS} JOIN task_report_documents d ON d.result_id=r.id AND d.task_id=t.id AND d.project_id=t.project_id
         WHERE t.id=?1 AND a.id=?2 AND d.id=?3 AND d.relative!=''"),
        params![task,attempt,id],
        |r| Ok((saved(r)?,r.get::<_,Option<Vec<u8>>>(10)?)),
    ).optional()?;
    match found {
        None => reply["unavailable"] = json!("missing"),
        Some((_, None)) => reply["unavailable"] = json!("too_large"),
        Some((info, Some(bytes))) => {
            if info["sha256"] != hash || digest(&bytes) != hash {
                reply["unavailable"] = json!("stale");
            } else if let Ok(content) = String::from_utf8(bytes) {
                reply["document"] = info;
                reply["content"] = Value::String(content);
            } else {
                reply["unavailable"] = json!("invalid");
            }
        }
    }
    Ok(())
}

pub(crate) enum SavedReference {
    Current(Box<ChatPlanReport>),
    Changed,
    Superseded,
    Unavailable,
}

/// Resolves only the exact pinned document, never a replacement for it.
pub(crate) fn saved_reference(
    db: &Connection,
    project: &str,
    pin: &ChatPlanReportPin,
) -> Result<SavedReference> {
    if !project_task(db, project, &pin.task_id)? {
        return Ok(SavedReference::Unavailable);
    }
    let mut reply = json!({});
    document(
        db,
        &pin.task_id,
        &pin.attempt_id,
        &pin.document_id,
        &pin.sha256,
        &mut reply,
    )?;
    match reply["unavailable"].as_str() {
        Some("stale") => return Ok(SavedReference::Changed),
        Some(_) => return Ok(SavedReference::Unavailable),
        None => {}
    }
    let info = &reply["document"];
    if info["result_id"] != pin.result_id {
        return Ok(SavedReference::Unavailable);
    }
    if info["superseded"] != false {
        return Ok(SavedReference::Superseded);
    }
    if pin.revision.is_empty() || info["revision"] != pin.revision {
        return Ok(SavedReference::Changed);
    }
    let Some(format) = info["format"].as_str() else {
        return Ok(SavedReference::Unavailable);
    };
    let text = |key: &str| {
        info[key]
            .as_str()
            .map(str::to_owned)
            .context("Missing report")
    };
    Ok(SavedReference::Current(Box::new(ChatPlanReport {
        pin: pin.clone(),
        name: text("name")?,
        format: format.to_owned(),
        role: text("role")?,
        provider: text("provider")?,
        created_at: text("created_at")?,
    })))
}

fn project_task(db: &Connection, project: &str, task: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
         WHERE t.id=?1 AND p.id=?2 AND p.internal_purpose IS NULL)",
        params![task, project],
        |r| r.get(0),
    )?)
}

fn normalize(destination: &str, root: &Path) -> Option<String> {
    if destination.len() > 8192 || destination.chars().any(char::is_control) {
        return None;
    }
    let raw = destination.split('#').next()?.replace("\\ ", " ");
    let path = if let Some((scheme, url)) = raw.split_once("://") {
        let (host, _) = url.split_once('/')?;
        if !scheme.eq_ignore_ascii_case("file")
            || (!host.is_empty() && !host.eq_ignore_ascii_case("localhost"))
        {
            return None;
        }
        &url[host.len()..]
    } else {
        raw.as_str()
    };
    if path.starts_with("//") {
        return None;
    }
    let mut decoded = Vec::new();
    let mut input = path.bytes();
    while let Some(b) = input.next() {
        if b != b'%' {
            decoded.push(b);
            continue;
        }
        let mut digit = || char::from(input.next()?).to_digit(16);
        let byte = (digit()? * 16 + digit()?) as u8;
        if matches!(byte, b'/' | b'\\' | b'%' | b'#' | b'?') {
            return None;
        }
        decoded.push(byte);
    }
    let decoded = String::from_utf8(decoded).ok()?;
    let relative = if decoded.starts_with('/') {
        let root = root.to_str().filter(|s| !s.is_empty())?;
        decoded.strip_prefix(root)?.strip_prefix('/')?
    } else {
        decoded.strip_prefix("./").unwrap_or(&decoded)
    };
    valid_document_name(relative).then(|| relative.to_owned())
}

fn mentions(text: &str, matches: impl Fn(&str) -> bool) -> bool {
    let bare = |span: &str| {
        span.replace("\\ ", "%20").split_whitespace().any(|word| {
            let token = word
                .trim_start_matches(['`', '"', '\'', '(', '[', '<'])
                .trim_end_matches(['`', '"', '\'', ')', ']', '>', '.', ',', ':', ';', '!', '?']);
            matches(token)
        })
    };
    // Consume labels and titles even for remote or rejected destinations.
    let mut rest = text;
    while let Some((before, label)) = rest.split_once('[') {
        if bare(before) {
            return true;
        }
        let mut brackets = 1;
        let mut escaped = false;
        let close = label.find(|c: char| {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '[' {
                brackets += 1;
            } else if c == ']' {
                brackets -= 1;
            }
            brackets == 0
        });
        let Some(close) = close else {
            return false;
        };
        rest = &label[close + 1..];
        let Some(link) = rest.strip_prefix('(') else {
            continue;
        };
        let mut depth = 1;
        let mut quote = None;
        let mut escaped = false;
        let mut space = false;
        let end = link.find(|c: char| {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if let Some(close) = quote {
                if c == close {
                    quote = None;
                }
            } else if space && matches!(c, '"' | '\'') {
                quote = Some(c);
            } else if c == '(' {
                depth += 1;
            } else if c == ')' {
                depth -= 1;
            }
            space = c.is_whitespace();
            depth == 0
        });
        let Some(end) = end else {
            return false;
        };
        let body = link[..end].trim();
        let target = if let Some(angle) = body.strip_prefix('<') {
            angle.split_once('>').map(|v| v.0)
        } else {
            body.char_indices()
                .find(|(i, c)| c.is_whitespace() && !body[..*i].ends_with('\\'))
                .map(|(i, _)| &body[..i])
                .or(Some(body))
        };
        if target.is_some_and(&matches) {
            return true;
        }
        rest = &link[end + 1..];
    }
    bare(rest)
}

#[derive(PartialEq)]
struct Source {
    info: Value,
    session: String,
    root: PathBuf,
    binding: Option<String>,
    texts: Vec<String>,
}

fn source(
    db: &Connection,
    project: &str,
    task: &str,
    attempt: &str,
    kind: SourceKind,
    id: &str,
) -> Result<Option<Source>> {
    let key = match kind {
        SourceKind::Report => "r.id",
        SourceKind::Review => "q.id",
        SourceKind::Plan => "p.manifest_hash",
        SourceKind::Single => "b.id",
    };
    let mut statement = db.prepare(&format!(
        "SELECT {DETAILS},s.id,COALESCE(d.root,(SELECT root FROM task_report_documents WHERE result_id=r.id LIMIT 1),w.path,''),
          d.epoch=s.transcript_epoch AND d.workspace_id=w.id AND d.root=w.path
          AND d.task_id=t.id AND d.project_id=t.project_id
          AND (r.outcome!='candidate_ready' OR (d.revision=a.candidate_hash AND r.consumed_at IS NOT NULL))
          AND (r.outcome!='result_ready' OR (b.transcript_epoch=d.epoch AND b.state NOT IN ('accepted','superseded','changes_requested')))
          AND (q.id IS NULL OR (q.delivery_state='finished' AND q.verdict=r.outcome AND q.feedback=r.summary))
          AND NOT EXISTS(SELECT 1 FROM role_generations replacement WHERE replacement.attempt_id=a.id
              AND replacement.role=g.role AND replacement.lane_id=g.lane_id AND replacement.generation>g.generation)
          AND NOT EXISTS(SELECT 1 FROM role_results later JOIN role_generations lg ON lg.id=later.role_generation_id
            WHERE lg.attempt_id=a.id AND lg.role=g.role AND lg.lane_id=g.lane_id AND later.rowid>r.rowid
              AND (later.outcome=r.outcome OR r.outcome IN ('blocked','needs_input','candidate_ready')))
          AND NOT EXISTS(SELECT 1 FROM review_requests newer WHERE newer.attempt_id=q.attempt_id
            AND newer.review_kind=q.review_kind AND newer.rowid>q.rowid),
          r.summary,CASE WHEN json_type(r.metadata_json,'$.plan')='text' THEN json_extract(r.metadata_json,'$.plan') END,q.feedback,r.evidence_json,
          json_extract(r.metadata_json,'$.acceptance_rows'),json_extract(r.metadata_json,'$.claimed_changes'),d.sha256
         {JOINS} LEFT JOIN workspaces w ON w.attempt_id=a.id
         LEFT JOIN task_report_documents d ON d.result_id=r.id AND d.relative=''
         WHERE t.id=?1 AND a.id=?2 AND {key}=?3 AND t.project_id=?4 LIMIT 2"
    ))?;
    let mut rows = statement.query(params![task, attempt, id, project])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let info = entry(row)?;
    let binding = row.get(16)?;
    let session = row.get(7)?;
    let root = PathBuf::from(row.get::<_, String>(8)?);
    let current = row.get::<_, Option<bool>>(9)?.unwrap_or(false) && info["superseded"] == false;
    let plan = row.get::<_, Option<String>>(11)?.unwrap_or_default();
    let mut texts = match kind {
        SourceKind::Plan => {
            if digest(plan.as_bytes()) != id {
                return Ok(None);
            }
            vec![plan]
        }
        SourceKind::Review => vec![row.get::<_, Option<String>>(12)?.unwrap_or_default()],
        SourceKind::Report => vec![row.get(10)?, plan],
        SourceKind::Single => vec![row.get(10)?],
    };
    if matches!(kind, SourceKind::Single | SourceKind::Report) {
        let evidence: Vec<String> = serde_json::from_str(&row.get::<_, String>(13)?)?;
        texts.extend(evidence);
        if matches!(kind, SourceKind::Single) {
            for column in [14, 15] {
                if let Some(raw) = row.get::<_, Option<String>>(column)? {
                    collect_strings(serde_json::from_str(&raw)?, &mut texts);
                }
            }
        }
    }
    if rows.next()?.is_some() {
        return Ok(None);
    }
    Ok(Some(Source {
        info,
        session,
        root,
        binding: if current { binding } else { None },
        texts,
    }))
}

fn collect_strings(value: Value, texts: &mut Vec<String>) {
    match value {
        Value::String(s) => texts.push(s),
        Value::Array(items) => items.into_iter().for_each(|v| collect_strings(v, texts)),
        Value::Object(map) => map.into_iter().for_each(|(_, v)| collect_strings(v, texts)),
        _ => {}
    }
}

pub fn read(store: &Store, request: Request) -> Result<Value> {
    let (kind, project, task) = match &request {
        Request::List {
            project_id,
            task_id,
            ..
        } => ("list", project_id, task_id),
        Request::Document {
            project_id,
            task_id,
            ..
        } => ("document", project_id, task_id),
        Request::Reference {
            project_id,
            task_id,
            ..
        } => ("reference", project_id, task_id),
    };
    let mut reply = json!({"kind":kind,"project_id":project,"task_id":task});
    let connection = store.lock()?;
    let db = connection.unchecked_transaction()?;
    reply["deliveries"] = Value::Array(
        crate::delivery::summaries(&db)?
            .into_iter()
            .filter(|item| {
                item["target"]["task_id"].as_str() == Some(task.as_str())
                    && item["target"]["project_id"].as_str() == Some(project.as_str())
            })
            .collect(),
    );
    ensure!(
        project_task(&db, project, task)?,
        "Refresh the task and select its project."
    );
    match &request {
        Request::List {
            attempt_id,
            result_id,
            cursor,
            ..
        } => list(
            &db,
            task,
            attempt_id.as_deref(),
            result_id.as_deref(),
            cursor.as_deref(),
            &mut reply,
        )?,
        Request::Document {
            attempt_id,
            document_id,
            sha256,
            ..
        } => document(&db, task, attempt_id, document_id, sha256, &mut reply)?,
        Request::Reference {
            attempt_id,
            source_kind,
            source_id,
            reference,
            ..
        } => {
            let lookup =
                |db: &Connection| source(db, project, task, attempt_id, *source_kind, source_id);
            let Some(selected) = lookup(&db)? else {
                reply["unavailable"] = json!("stale");
                return Ok(reply);
            };
            let Some(relative) = normalize(reference, &selected.root) else {
                reply["unavailable"] = json!("unsafe");
                return Ok(reply);
            };
            let result = selected.info["result_id"]
                .as_str()
                .context("Missing report")?;
            if !selected.texts.iter().any(|text| {
                mentions(text, |candidate| {
                    normalize(candidate, &selected.root).as_deref() == Some(relative.as_str())
                })
            }) {
                reply["unavailable"] = json!("stale");
                return Ok(reply);
            }
            let mut attachment = None;
            let mut uncertain_alias = false;
            let folded = relative.to_lowercase();
            {
                let mut statement = db.prepare(
                    "SELECT id,sha256,relative FROM task_report_documents
                     WHERE task_id=?1 AND result_id=?2 AND relative!=''",
                )?;
                let mut rows = statement.query(params![task, result])?;
                while let Some(row) = rows.next()? {
                    let path: String = row.get(2)?;
                    let saved_folded = path.to_lowercase();
                    if saved_folded == folded {
                        if attachment.is_some() {
                            reply["unavailable"] = json!("stale");
                            return Ok(reply);
                        }
                        attachment = Some((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
                    }
                    // SQLite NOCASE cannot rule out a macOS normalization alias.
                    uncertain_alias |= (!path.is_ascii() || !relative.is_ascii())
                        && saved_folded.rsplit('.').next() == folded.rsplit('.').next()
                        && path.split('/').count() == relative.split('/').count()
                        && path.split('/').zip(relative.split('/')).all(|(a, b)| {
                            !a.is_ascii() || !b.is_ascii() || a.eq_ignore_ascii_case(b)
                        });
                }
            }
            if let Some((id, hash)) = attachment {
                document(&db, task, attempt_id, &id, &hash, &mut reply)?;
                return Ok(reply);
            }
            if selected.binding.is_none() || uncertain_alias {
                reply["unavailable"] = json!("stale");
                return Ok(reply);
            }
            let origin = |db: &Connection| Origin::load(db, attempt_id, &selected.session);
            let Ok(workspace) = origin(&db) else {
                reply["unavailable"] = json!("unavailable");
                return Ok(reply);
            };
            drop(db);
            drop(connection);
            let content = match workspace.read(&relative, selected.binding.as_deref()) {
                Ok(content) => content,
                Err(reason) => {
                    reply["unavailable"] = json!(reason);
                    return Ok(reply);
                }
            };
            let connection = store.lock()?;
            let db = connection.unchecked_transaction()?;
            if lookup(&db)?.as_ref() != Some(&selected)
                || origin(&db).ok().as_ref() != Some(&workspace)
            {
                reply["unavailable"] = json!("stale");
                return Ok(reply);
            }
            if crate::workspace::setup::has_private_files(&db, attempt_id)? {
                crate::workspace::setup::exclusions(&db, attempt_id)?.check(content.as_bytes())?;
            }
            let hash = digest(content.as_bytes());
            let id = format!("live-{}", super::json_hash(&(result, &relative, &hash))?);
            reply["document"] = describe(selected.info, &id, &relative, &hash, false);
            reply["content"] = Value::String(content);
        }
    }
    Ok(reply)
}
