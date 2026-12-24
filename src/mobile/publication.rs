use super::{bounded, oid, summary, Failure};
use crate::{operations::Application, snapshot::comparison, workspace};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, time::Instant};

#[derive(Serialize)]
pub(super) struct Source {
    pub attempt: String,
    pub snapshot: String,
    pub hash: String,
    pub base: String,
    pub root: String,
    identity: String,
    acceptance: String,
    conformance: String,
    pub reviews: Vec<Value>,
    pub checks: Vec<(String, String)>,
}

pub(super) fn source(db: &Connection, project: &str, task: &str) -> Result<Source> {
    // Normal TRIP handoff only. Exception decisions and Main copies have different proofs.
    let mut saved = db.query_row(
        "SELECT a.id,s.id,s.manifest_hash,a.base_revision,p.repository_path,p.repository_identity,
            a.human_acceptance_at,c.id
         FROM tasks t JOIN projects p ON t.project_id=p.id JOIN attempts a ON a.task_id=t.id
         JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
         JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.workspace_id=w.id AND s.attempt_id=a.id
         JOIN trip_conformance_receipts c ON c.attempt_id=a.id AND c.revision=a.manager_conformance_revision
            AND c.candidate_hash=a.candidate_hash
         LEFT JOIN task_workflow_selections sel ON sel.task_id=t.id
         WHERE p.id=?1 AND t.id=?2 AND t.lifecycle='done' AND a.status='done'
           AND a.phase='awaiting_human_review' AND a.human_acceptance_at IS NOT NULL
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND s.kind='accepted' AND s.complete=1 AND s.manifest_hash=a.candidate_hash
           AND s.workspace_hash=s.manifest_hash AND s.original_base=a.base_revision
           AND w.base_revision=a.base_revision AND w.path!=p.repository_path
           AND s.snapshot_base=s.candidate_head AND s.candidate_head=a.base_revision
           AND length(CAST(s.manifest_json AS BLOB))<=262144
           AND json_extract(s.manifest_json,'$.total_bytes') BETWEEN 0 AND 4194304
           AND json_array_length(s.manifest_json,'$.entries') BETWEEN 1 AND 256
           AND json_extract(s.manifest_json,'$.candidate_head')=s.candidate_head
           AND COALESCE(sel.family,'trip')='trip'
           AND COALESCE(sel.workspace_mode,'isolated_worktree')='isolated_worktree'
           AND COALESCE(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')='isolated_worktree'
           AND json_extract(w.policy_json,'$.baseline_snapshot_id') IS NULL
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings WHERE attempt_id=a.id AND family!='trip')
           AND NOT EXISTS(SELECT 1 FROM trip_progression_decisions WHERE attempt_id=a.id AND action IN ('accept','waive'))
           AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=a.id AND required=1 AND state!='yielded')
           AND NOT EXISTS(SELECT 1 FROM claims WHERE repository_identity=p.repository_identity
                AND state IN ('reserved','launching','running','unknown','stopping'))
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE (attempt_id=a.id OR id='database-restore-hold')
                AND state='attention_required')
           AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id
                AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
           AND NOT EXISTS(SELECT 1 FROM sessions x JOIN role_generations g ON g.id=x.role_generation_id
                WHERE g.attempt_id=a.id AND (x.status NOT IN ('exited','launch_failed')
                  OR (x.process_identity_json IS NOT NULL AND json_extract(x.exit_json,'$.process_group_quiescent') IS NOT 1)
                  OR EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=x.id
                      AND i.state NOT IN ('exited','proven_nondelivery'))))",
        params![project,task], |r| Ok(Source {
            attempt:r.get(0)?, snapshot:r.get(1)?, hash:r.get(2)?, base:r.get(3)?,
            root:r.get(4)?, identity:r.get(5)?, acceptance:r.get(6)?, conformance:r.get(7)?,
            reviews:vec![], checks:vec![],
        })
    ).context(Failure::Blocked)?;
    ensure!(
        oid(&saved.base) && uuid::Uuid::parse_str(&saved.snapshot)?.to_string() == saved.snapshot,
        Failure::Blocked
    );
    let mut checks = db.prepare(
        "SELECT (SELECT cr.id FROM check_runs cr WHERE cr.attempt_id=a.id AND cr.candidate_hash=a.candidate_hash
           AND cr.check_id=s.check_id AND cr.selected_check_revision=s.revision
           ORDER BY cr.rowid DESC LIMIT 1)
         FROM trip_selected_checks s JOIN attempts a ON s.attempt_id=a.id
         WHERE a.id=?1 AND s.required=1 AND s.revision=a.selected_checks_revision ORDER BY s.check_id LIMIT 33")?;
    for row in checks.query_map([&saved.attempt], |r| r.get::<_, String>(0))? {
        let run = row.context(Failure::Blocked)?;
        let name:String=db.query_row(
            "SELECT v.check_key FROM check_runs cr JOIN trip_verification_checks v ON v.id=cr.check_id
             WHERE cr.id=?1 AND v.project_id=?2 AND cr.status='finished' AND cr.exit_code=0
               AND cr.freshness_state='current' AND cr.finished_at IS NOT NULL",
            params![run,project], |r|r.get(0)).context(Failure::Blocked)?;
        saved.checks.push((run, summary::title(name)));
    }
    ensure!((1..=32).contains(&saved.checks.len()), Failure::Blocked);
    let mut history=db.prepare(
        "SELECT r.id,r.review_kind,r.verdict,r.candidate_hash,r.delivery_state,
         (SELECT MIN(rr.id) FROM role_results rr JOIN role_generations g ON g.id=rr.role_generation_id
           JOIN sessions x ON x.id=rr.session_id AND x.role_generation_id=g.id
           WHERE g.attempt_id=r.attempt_id AND g.role='final_verifier' AND x.validation_cell IS NULL
             AND g.id=r.role_generation_id AND x.id=r.session_id AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
             AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
             AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
             AND NOT EXISTS(SELECT 1 FROM role_result_supersessions u WHERE u.role_result_id=rr.id)
           HAVING COUNT(*)=1)
         FROM review_requests r WHERE r.attempt_id=?1 ORDER BY r.rowid LIMIT 65")?;
    let mut rows = history.query([&saved.attempt])?;
    while let Some(row) = rows.next()? {
        saved.reviews.push(
            json!({"id":row.get::<_,String>(0)?,"kind":row.get::<_,String>(1)?,
            "verdict":row.get::<_,Option<String>>(2)?,"candidate":row.get::<_,String>(3)?,
            "state":row.get::<_,String>(4)?,"result":row.get::<_,Option<String>>(5)?}),
        );
    }
    let last = saved.reviews.last().context(Failure::Blocked)?;
    ensure!(
        saved.reviews.len() <= 64
            && last["kind"] == "final"
            && last["state"] == "finished"
            && last["candidate"] == saved.hash
            && last["verdict"] == "approved"
            && last["result"].is_string(),
        Failure::Blocked
    );
    Ok(saved)
}

pub(super) fn repository(origin: &str) -> Result<&str> {
    let full = origin
        .strip_prefix("https://github.com/")
        .or_else(|| origin.strip_prefix("git@github.com:"))
        .context(Failure::Blocked)?;
    let name = full.strip_suffix(".git").unwrap_or(full);
    let (owner, repo) = name.split_once('/').context(Failure::Blocked)?;
    ensure!(
        (1..=39).contains(&owner.len())
            && (1..=100).contains(&repo.len())
            && owner
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && repo
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            && !name.contains("..")
            && !repo.starts_with('.')
            && !repo.ends_with('.')
            && !repo.ends_with(".git")
            && !summary::private(name),
        Failure::Blocked
    );
    Ok(name)
}

pub(super) struct Local<'a> {
    pub saved: &'a Source,
    pub deadline: Instant,
    pub check: &'a dyn Fn() -> Result<()>,
}

impl Local<'_> {
    fn git(&self, args: &[&str], input: &[u8], limit: usize) -> Result<Vec<u8>> {
        (self.check)()?;
        let mut cmd = workspace::read_only_git_command(Path::new(&self.saved.root))?;
        // Keep workspace Git offline even when the service inherited custom helpers.
        cmd.env("PATH", "/usr/bin:/bin")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args);
        bounded(cmd, input, limit, self.deadline, self.check, |c| {
            Ok(c.spawn()?)
        })
    }

    fn line(&self, args: &[&str], input: &[u8]) -> Result<String> {
        let mut result = String::from_utf8(self.git(args, input, 4096)?)?;
        ensure!(
            result.pop() == Some('\n') && !result.contains(['\r', '\n']),
            Failure::Blocked
        );
        Ok(result)
    }

    pub fn origin(&self) -> Result<String> {
        let root = Path::new(&self.saved.root);
        let common = root.join(".git");
        ensure!(
            root.is_absolute()
                && root.canonicalize()? == root
                && common.canonicalize()? == common
                && common.is_dir()
                && format!("git:{}", common.display()) == self.saved.identity
                && self.line(&["rev-parse", "--show-toplevel"], &[])? == self.saved.root
                && self.line(&["rev-parse", "--verify", "HEAD^{commit}"], &[])? == self.saved.base,
            Failure::Blocked
        );
        let origin = self.line(
            &[
                "config",
                "--local",
                "--no-includes",
                "--get-all",
                "remote.origin.url",
            ],
            &[],
        )?;
        ensure!(
            self.line(&["remote", "get-url", "--all", "origin"], &[])? == origin
                && self.line(&["remote", "get-url", "--push", "--all", "origin"], &[])? == origin,
            Failure::Blocked
        );
        Ok(repository(&origin)?.to_owned())
    }

    fn hash(&self, kind: &str, bytes: &[u8]) -> Result<String> {
        let id = self.line(&["hash-object", "-t", kind, "--stdin"], bytes)?;
        ensure!(oid(&id), Failure::Blocked);
        Ok(id)
    }

    pub fn content(&self, app: &Application, task: &str, project: &str) -> Result<Content> {
        let saved = self.saved;
        let copy = comparison::read(
            &app.store,
            &app.paths.artifacts,
            serde_json::from_value(json!({
                "project_id":project,"task_id":task,"attempt_id":saved.attempt,
                "snapshot_id":saved.snapshot,"candidate_hash":saved.hash,"index":0
            }))?,
            comparison::View::AcceptedFiles,
        )?;
        let entries = copy["entries"].as_array().context(Failure::Blocked)?;
        ensure!(copy["entry_count"] == entries.len(), Failure::Blocked);
        let raw = self.git(&["ls-tree", "-rz", "--full-tree", &saved.base], &[], 131072)?;
        let mut base = BTreeMap::new();
        for line in std::str::from_utf8(&raw)?.split_terminator('\0') {
            let (meta, path) = line.split_once('\t').context(Failure::Blocked)?;
            let (mode, id) = meta.split_once(" blob ").context(Failure::Blocked)?;
            ensure!(
                oid(id)
                    && matches!(mode, "100644" | "100755")
                    && base.insert(path, (mode, id)).is_none(),
                Failure::Blocked
            );
        }
        let mut content = Content::default();
        let mut tree = Tree::default();
        for entry in entries {
            let path = entry["path"].as_str().context(Failure::Blocked)?;
            let old = base.remove(path);
            let after = if entry["deleted"] == true {
                ensure!(old.is_some(), Failure::Blocked);
                None
            } else {
                let bytes = STANDARD.decode(entry["data"].as_str().context(Failure::Blocked)?)?;
                let mode = if entry["mode"].as_u64().context(Failure::Blocked)? & 0o111 == 0 {
                    "100644"
                } else {
                    "100755"
                };
                let id = self.hash("blob", &bytes)?;
                tree.insert(path, mode, &id)?;
                if old == Some((mode, id.as_str())) {
                    continue;
                }
                ensure!(mode == "100644", Failure::Blocked);
                Some(bytes)
            };
            let before = match old {
                Some(("100644", id)) => Some(self.git(&["cat-file", "blob", id], &[], 32768)?),
                None => None,
                _ => return Err(Failure::Blocked.into()),
            };
            content.add(path, before, after)?;
        }
        ensure!(
            base.is_empty() && !content.changes.is_empty(),
            Failure::Blocked
        );
        content.tree = tree.digest(self)?;
        Ok(content)
    }
}

// Rebuild Git's sorted tree objects in memory. hash-object without -w never
// installs an object, index or ref in the registered checkout.
#[derive(Default)]
struct Tree {
    files: BTreeMap<String, (String, String)>,
    dirs: BTreeMap<String, Tree>,
}

impl Tree {
    fn insert(&mut self, path: &str, mode: &str, id: &str) -> Result<()> {
        ensure!(
            path.len() <= 256 && path.split('/').count() <= 16,
            Failure::Blocked
        );
        let mut dir = self;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            ensure!(
                !part.is_empty()
                    && !matches!(part, "." | "..")
                    && !part.eq_ignore_ascii_case(".git"),
                Failure::Blocked
            );
            if parts.peek().is_some() {
                dir = dir.dirs.entry(part.to_owned()).or_default();
            } else {
                dir.files
                    .insert(part.to_owned(), (mode.to_owned(), id.to_owned()));
            }
        }
        Ok(())
    }

    fn digest(mut self, local: &Local<'_>) -> Result<String> {
        for (name, dir) in self.dirs {
            ensure!(!self.files.contains_key(&name), Failure::Blocked);
            self.files
                .insert(format!("{name}/"), ("40000".into(), dir.digest(local)?));
        }
        let mut bytes = Vec::new();
        for (key, (mode, id)) in self.files {
            bytes.extend(format!("{mode} {}\0", key.trim_end_matches('/')).as_bytes());
            bytes.extend(hex::decode(id)?);
        }
        local.hash("tree", &bytes)
    }
}

#[derive(Default)]
pub(super) struct Content {
    pub tree: String,
    pub changes: Vec<Value>,
    pub additions: Vec<Value>,
    pub deletions: Vec<Value>,
}

impl Content {
    fn add(&mut self, path: &str, before: Option<Vec<u8>>, after: Option<Vec<u8>>) -> Result<()> {
        ensure!(
            self.changes.len() < 16
                && !summary::private(path)
                && path.split('/').all(|p| !p.starts_with('.')
                    && p.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)))
                && !["pem", "key", "p12", "env", "keystore"].contains(
                    &path
                        .rsplit('.')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .as_str()
                ),
            Failure::Blocked
        );
        let plain = |bytes: Vec<u8>| -> Result<String> {
            let text = String::from_utf8(bytes)?;
            ensure!(
                !summary::private(&text)
                    && text
                        .chars()
                        .all(|c| matches!(c, '\n' | '\t') || c.is_ascii_graphic() || c == ' '),
                Failure::Blocked
            );
            Ok(text)
        };
        let old = before.map(plain).transpose()?;
        let new = after.map(plain).transpose()?;
        if let Some(text) = &new {
            self.additions
                .push(json!({"path":path,"contents":STANDARD.encode(text)}));
        } else {
            self.deletions.push(json!({"path":path}));
        }
        self.changes
            .push(json!({"path":path,"before":old,"after":new}));
        ensure!(
            serde_json::to_vec(&self.changes)?.len() <= 32768,
            Failure::Blocked
        );
        Ok(())
    }
}
