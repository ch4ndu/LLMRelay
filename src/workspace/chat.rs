use super::branch::{self, Registration};
use super::{checkout_identity_at, inspect_for_registration, linked_admin, RepositoryInfo};
use crate::store::{json_hash, Store};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const CHECKOUT_LIMIT: usize = 32;
const BRANCH_LIMIT: usize = 256;
const CHANGED: &str = "The project changed. Refresh and review the selection.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    version: i64,
    project_id: String,
    project_version: i64,
    // A custom deserializer makes the key required while still allowing null.
    #[serde(deserialize_with = "nullable")]
    checkout_id: Option<String>,
}

fn nullable<'de, D: Deserializer<'de>>(value: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(value)
}

impl Request {
    pub(crate) fn parse(body: Value) -> Option<Self> {
        if !body.is_object() {
            return None;
        }
        serde_json::from_value(body).ok().filter(Self::valid)
    }

    fn valid(&self) -> bool {
        self.version == 1
            && !self.project_id.is_empty()
            && self.project_id.len() <= 256
            && !self.project_id.chars().any(char::is_control)
            && self.project_version >= 0
            && self
                .checkout_id
                .as_deref()
                .is_none_or(|id| id.len() == 64 && lowercase_hex(id))
    }
}

fn lowercase_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_commit(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && lowercase_hex(oid) && oid.bytes().any(|b| b != b'0')
}

// Ordered so that `max` keeps the most serious issue in a section.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Issue {
    Limited,
    Unavailable,
    Changed,
}

fn note(issue: &mut Option<Issue>, found: Issue) {
    *issue = (*issue).max(Some(found));
}

#[derive(PartialEq)]
struct Project {
    path: String,
    identity: String,
    pinned_checkout: Option<String>,
    default_branch: Option<String>,
}

impl Project {
    fn read(db: &Connection, request: &Request) -> Result<Self> {
        Ok(db.query_row(
            "SELECT p.repository_path,p.repository_identity,b.checkout_json,b.branch
             FROM projects p LEFT JOIN project_starting_branches b ON b.project_id=p.id
             WHERE p.id=?1 AND p.version=?2 AND p.internal_purpose IS NULL",
            params![request.project_id, request.project_version],
            |r| {
                Ok(Self {
                    path: r.get(0)?,
                    identity: r.get(1)?,
                    pinned_checkout: r.get(2)?,
                    default_branch: r.get(3)?,
                })
            },
        )?)
    }

    fn repository(&self) -> Result<RepositoryInfo, Issue> {
        let repo =
            inspect_for_registration(Path::new(&self.path)).map_err(|_| Issue::Unavailable)?;
        if !branch::matches_registration(
            &repo,
            &self.path,
            &self.identity,
            self.pinned_checkout.as_deref(),
        ) {
            return Err(Issue::Changed);
        }
        Ok(repo)
    }
}

fn physical_folder(path: &Path) -> Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && path.canonicalize()?.as_os_str() == path.as_os_str(),
        CHANGED
    );
    Ok((meta.dev(), meta.ino()))
}

// Binds the physical folder to its Git registration without starting a process.
// Git follows `.git` and then `commondir`, so both must still lead to `common`.
pub(crate) fn checkout_evidence(root: &Path, common: &Path) -> Result<String> {
    physical_folder(root)?;
    let pointer = root.join(".git");
    let admin = if fs::symlink_metadata(&pointer)?.is_file() {
        let admin = linked_admin(root, common)?;
        let target = crate::delivery::regular(&admin.join("commondir"), 4096)?;
        let target = std::str::from_utf8(&target)?.trim_end_matches('\n');
        ensure!(admin.join(target).canonicalize()? == common, CHANGED);
        admin
    } else {
        ensure!(
            pointer == common && !common.join("commondir").try_exists()?,
            CHANGED
        );
        pointer
    };
    let admin_folder = physical_folder(&admin)?;
    Ok(json!([
        checkout_identity_at(root, common)?,
        admin.to_str().context(CHANGED)?,
        admin_folder
    ])
    .to_string())
}

#[derive(Default)]
struct Checkouts {
    registrations: Vec<Registration>,
    verified: Vec<(Registration, String)>,
    issue: Option<Issue>,
}

impl Checkouts {
    fn capture(repo: &RepositoryInfo) -> Self {
        let mut result = Self::default();
        let Ok(registrations) = branch::registrations(&repo.root, &repo.common_directory) else {
            note(&mut result.issue, Issue::Unavailable);
            return result;
        };
        let mut candidates: Vec<_> = registrations.iter().filter(|r| r.head.is_some()).collect();
        candidates.sort_by_key(|r| Path::new(&r.path) != repo.root);
        if candidates.len() > CHECKOUT_LIMIT {
            candidates.truncate(CHECKOUT_LIMIT);
            note(&mut result.issue, Issue::Limited);
        }
        for entry in candidates {
            if entry.path.len() > 4096 || entry.branch.as_ref().is_some_and(|b| b.len() > 255) {
                note(&mut result.issue, Issue::Limited);
                continue;
            }
            match checkout_evidence(Path::new(&entry.path), &repo.common_directory) {
                Ok(evidence) if entry.head.as_deref().is_some_and(is_commit) => {
                    result.verified.push((entry.clone(), evidence));
                }
                _ => note(&mut result.issue, Issue::Unavailable),
            }
        }
        result.registrations = registrations;
        result
    }

    fn confirm(&mut self, repo: &RepositoryInfo) {
        if self.registrations.is_empty() {
            return;
        }
        let Ok(latest) = branch::registrations(&repo.root, &repo.common_directory) else {
            self.verified.clear();
            note(&mut self.issue, Issue::Unavailable);
            return;
        };
        let before = self.verified.len();
        self.verified.retain(|(entry, evidence)| {
            latest.contains(entry)
                && checkout_evidence(Path::new(&entry.path), &repo.common_directory)
                    .is_ok_and(|current| current == *evidence)
        });
        if latest != self.registrations || self.verified.len() != before {
            note(&mut self.issue, Issue::Changed);
        }
    }
}

#[derive(Default)]
struct Inspection {
    checkouts: Checkouts,
    branches: BTreeMap<String, String>,
    branch_issue: Option<Issue>,
}

impl Inspection {
    fn held(issue: Issue) -> Self {
        Self {
            checkouts: Checkouts {
                issue: Some(issue),
                ..Checkouts::default()
            },
            branch_issue: Some(issue),
            ..Self::default()
        }
    }

    fn read(store: &Store, project: &Project) -> Self {
        let path = Path::new(&project.path);
        let Ok(folder) = physical_folder(path) else {
            return Self::held(Issue::Unavailable);
        };
        let repo = match project.repository() {
            Ok(repo) => repo,
            Err(issue) => return Self::held(issue),
        };
        let Ok(evidence) = checkout_evidence(&repo.root, &repo.common_directory) else {
            return Self::held(Issue::Unavailable);
        };
        if physical_folder(path).ok() != Some(folder) {
            return Self::held(Issue::Changed);
        }
        let mut checkouts = Checkouts::capture(&repo);
        let (branches, branch_issue) = read_branches(store, project, &repo);
        checkouts.confirm(&repo);
        Self {
            checkouts,
            branches,
            branch_issue,
        }
        .settle(&repo, &evidence)
    }

    // Both sections came from this folder's repository, so neither survives a
    // changed link, even when the folder itself is the same.
    fn settle(self, repo: &RepositoryInfo, evidence: &str) -> Self {
        if checkout_evidence(&repo.root, &repo.common_directory)
            .is_ok_and(|current| current == evidence)
        {
            self
        } else {
            Self::held(Issue::Changed)
        }
    }
}

fn read_branches(
    store: &Store,
    project: &Project,
    repo: &RepositoryInfo,
) -> (BTreeMap<String, String>, Option<Issue>) {
    // Same guard as the branch list: a project without a pinned checkout needs
    // the full Chat ownership check first.
    if project.pinned_checkout.is_none() && crate::chat::check_folders(store).is_err() {
        return (BTreeMap::new(), Some(Issue::Unavailable));
    }
    let Ok((mut branches, omitted)) = branch::local_inventory(repo) else {
        return (BTreeMap::new(), Some(Issue::Unavailable));
    };
    let limited = omitted || branches.len() > BRANCH_LIMIT;
    if branches.len() > BRANCH_LIMIT {
        let default = project
            .default_branch
            .as_ref()
            .and_then(|name| branches.remove_entry(name));
        let others = BRANCH_LIMIT - usize::from(default.is_some());
        branches = branches.into_iter().take(others).chain(default).collect();
    }
    let mut issue = limited.then_some(Issue::Limited);
    // A saved default that cannot be offered must not read as "no default".
    if project
        .default_branch
        .as_ref()
        .is_some_and(|name| !branches.contains_key(name))
    {
        note(&mut issue, Issue::Unavailable);
    }
    (branches, issue)
}

// Evidence only. A failed lookup stays unknown and never reads as clear.
fn known(db: &Connection, sql: &str, parameters: [&str; 2]) -> Option<bool> {
    db.query_row(sql, parameters, |r| r.get(0)).ok()
}

fn checkout_id(
    request: &Request,
    project: &Project,
    entry: &Registration,
    evidence: &str,
) -> Result<String> {
    json_hash(&(
        "chat-checkout-v1",
        &request.project_id,
        request.project_version,
        &project.identity,
        &entry.path,
        evidence,
        &entry.branch,
        &entry.head,
    ))
}

const MANAGED_CHECKOUT: &str =
    "SELECT EXISTS(SELECT 1 FROM workspaces WHERE path=?1 AND repository_identity=?2
     AND json_extract(policy_json,'$.workspace_mode')='isolated_worktree')";

pub(crate) struct Checkout {
    pub(crate) root: PathBuf,
    pub(crate) common_directory: PathBuf,
    pub(crate) identity: String,
    pub(crate) evidence: String,
}

// Resolves exactly the reviewed checkout. It never falls back to another one.
pub(crate) fn select(
    store: &Store,
    project_id: &str,
    project_version: i64,
    selected: &str,
) -> Result<Checkout> {
    let request = Request {
        version: 1,
        project_id: project_id.to_owned(),
        project_version,
        checkout_id: Some(selected.to_owned()),
    };
    ensure!(request.valid(), CHANGED);
    let reader = store.independent_reader()?;
    let project = Project::read(&*reader.lock()?, &request)?;
    let inspection = Inspection::read(store, &project);
    ensure!(inspection.checkouts.issue != Some(Issue::Changed), CHANGED);
    let mut found = None;
    for (entry, evidence) in inspection.checkouts.verified {
        if checkout_id(&request, &project, &entry, &evidence)? == selected {
            found = Some((entry, evidence));
            break;
        }
    }
    let (entry, evidence) = found.context(CHANGED)?;
    let repo = inspect_for_registration(Path::new(&entry.path))?;
    ensure!(
        repo.identity == project.identity
            && checkout_evidence(&repo.root, &repo.common_directory)? == evidence,
        CHANGED
    );
    let db = reader.lock()?;
    ensure!(
        Project::read(&db, &request)? == project
            && known(&db, MANAGED_CHECKOUT, [&entry.path, &project.identity]) == Some(false),
        CHANGED
    );
    Ok(Checkout {
        root: repo.root,
        common_directory: repo.common_directory,
        identity: repo.identity,
        evidence,
    })
}

pub(crate) fn review(store: &Store, request: Request) -> Result<Value> {
    let reader = store.independent_reader()?;
    let project = Project::read(&*reader.lock()?, &request)?;
    // No database lock is held while Git runs.
    let inspection = Inspection::read(store, &project);
    let db = reader.lock()?;
    let settled = db.unchecked_transaction()?;
    ensure!(Project::read(&settled, &request)? == project, CHANGED);

    let mut checkout_issue = inspection.checkouts.issue;
    let mut checkouts = Vec::new();
    let mut selected = request.checkout_id.is_none();
    for (entry, evidence) in &inspection.checkouts.verified {
        let id = checkout_id(&request, &project, entry, evidence)?;
        selected |= request.checkout_id.as_ref() == Some(&id);
        let managed = known(&settled, MANAGED_CHECKOUT, [&entry.path, &project.identity]);
        checkouts.push(json!({
            "id": id,
            "path": entry.path,
            "current": entry.path == project.path,
            "branch": entry.branch,
            "head": entry.head,
            "managed": managed,
        }));
    }
    if !selected && checkout_issue.is_none() {
        checkout_issue = Some(Issue::Changed);
    }
    let chat_hold = known(
        &settled,
        "SELECT EXISTS(SELECT 1 FROM chat_project_leases
         WHERE project_id=?1 OR repository_identity=?2)",
        [&request.project_id, &project.identity],
    );
    let task_hold = known(
        &settled,
        "SELECT EXISTS(SELECT 1 FROM occupied_claims c JOIN tasks t ON t.id=c.task_id
         WHERE t.project_id=?1 OR c.repository_identity=?2)",
        [&request.project_id, &project.identity],
    );
    let default_branch = project
        .default_branch
        .filter(|name| inspection.branches.contains_key(name));
    let branches: Vec<_> = inspection
        .branches
        .iter()
        .map(|(name, head)| json!({"name": name, "head": head}))
        .collect();
    Ok(json!({
        "version": request.version,
        "project_id": request.project_id,
        "project_version": request.project_version,
        "checkout_id": request.checkout_id,
        "checkouts": checkouts,
        "branches": branches,
        "default_branch": default_branch,
        "checkout_issue": checkout_issue,
        "branch_issue": inspection.branch_issue,
        "chat_hold": chat_hold,
        "task_hold": task_hold,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::web_operation_tests::{server_test_application, server_test_repository};

    fn request(project_version: i64, checkout_id: Option<&str>) -> Request {
        Request::parse(json!({"version": 1, "project_id": "review",
            "project_version": project_version, "checkout_id": checkout_id}))
        .unwrap()
    }

    fn checkout<'a>(review: &'a Value, path: &Path) -> Option<&'a Value> {
        review["checkouts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["path"] == path.to_str().unwrap())
    }

    #[test]
    fn chat_review_request_is_exact() {
        let valid = json!({"version": 1, "project_id": "p", "project_version": 0,
            "checkout_id": null});
        assert!(Request::parse(valid.clone()).is_some());
        for (field, value) in [
            ("version", json!(2)),
            ("project_id", json!("")),
            ("project_id", json!("é".repeat(129))),
            ("project_version", json!(-1)),
            ("project_version", json!("1")),
            ("checkout_id", json!("A".repeat(64))),
            ("checkout_id", json!("a".repeat(63))),
            ("path", json!("/tmp")),
        ] {
            let mut body = valid.clone();
            body[field] = value;
            assert!(Request::parse(body).is_none(), "{field}");
        }
        for field in ["version", "project_id", "project_version", "checkout_id"] {
            let mut body = valid.clone();
            body.as_object_mut().unwrap().remove(field);
            assert!(Request::parse(body).is_none(), "missing {field}");
        }
        assert!(Request::parse(json!([1, "p", 0, null])).is_none());
    }

    #[test]
    fn chat_review_binds_real_checkouts_and_keeps_verified_sections() -> Result<()> {
        let (root, app, _, _) = server_test_application();
        fs::remove_dir(&app.paths.socket_dir)?;
        let store = &app.store;
        let physical_root = root.canonicalize()?;
        let repo = server_test_repository(&physical_root, 1);
        let task = physical_root.join("task-checkout");
        let sibling = physical_root.join("sibling-checkout");
        for path in [&task, &sibling] {
            super::super::create_detached_worktree(&repo, path, &repo.head)?;
        }
        {
            let db = store.lock()?;
            db.execute(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at,version)
                 VALUES('review','Review',?1,?2,?3,'now','now',3)",
                params![repo.root.to_str().unwrap(), repo.identity, repo.head],
            )?;
            db.execute(
                "INSERT INTO project_starting_branches VALUES('review',1,'main',?1)",
                [super::super::checkout_identity(&repo)?.to_string()],
            )?;
        }

        let clear = review(store, request(3, None))?;
        let rows = clear["checkouts"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["path"], repo.root.to_str().unwrap());
        assert_eq!(rows[0]["branch"], "main");
        let ids: std::collections::HashSet<_> =
            rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), 3);
        for row in rows {
            assert_eq!(row["head"], repo.head);
            assert_eq!(row["current"], row["path"] == rows[0]["path"]);
            assert_eq!(row["managed"], false);
        }
        assert_eq!(checkout(&clear, &sibling).unwrap()["branch"], Value::Null);
        assert_eq!(
            clear["branches"],
            json!([{"name": "main", "head": repo.head}])
        );
        assert_eq!(clear["default_branch"], "main");
        for field in ["checkout_id", "checkout_issue", "branch_issue"] {
            assert_eq!(clear[field], Value::Null, "{field}");
        }
        assert_eq!(clear["chat_hold"], false);
        assert_eq!(clear["task_hold"], false);
        assert!(review(store, request(2, None)).is_err());

        {
            let db = store.lock()?;
            db.execute_batch(
                "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                 VALUES('t','review','Task','ready','now','now');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 SELECT 'a','t','context','ready',base_revision,1,'running','now','now' FROM projects WHERE id='review';",
            )?;
            db.execute(
                "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                 VALUES('w','a',?1,?2,?3,?3,?4,'reserved','now','now')",
                params![
                    repo.identity,
                    task.to_str().unwrap(),
                    repo.head,
                    json!({"workspace_mode": "isolated_worktree", "workspace_ownership": "owned_worktree"}).to_string()
                ],
            )?;
            db.execute(
                "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                 VALUES('claim','t','a',?1,'reserved','now','now')",
                [&repo.identity],
            )?;
        }
        let sibling_id = checkout(&clear, &sibling).unwrap()["id"].as_str().unwrap();
        let held = review(store, request(3, Some(sibling_id)))?;
        assert_eq!(held["checkout_id"], sibling_id);
        assert_eq!(held["checkout_issue"], Value::Null);
        assert_eq!(checkout(&held, &task).unwrap()["managed"], true);
        assert_eq!(checkout(&held, &sibling).unwrap()["managed"], false);
        assert_eq!(held["task_hold"], true);
        assert_eq!(held["chat_hold"], false);

        // A linked project whose folder stays put while its Git link changes.
        let linked = inspect_for_registration(&task)?;
        let evidence = checkout_evidence(&linked.root, &linked.common_directory)?;
        let inspect_linked = || -> Result<Inspection> {
            Ok(Inspection {
                checkouts: Checkouts::capture(&linked),
                branches: branch::local_inventory(&linked)?.0,
                branch_issue: None,
            })
        };
        let kept = inspect_linked()?.settle(&linked, &evidence);
        assert_eq!(kept.checkouts.verified.len(), 3);
        assert_eq!(kept.branch_issue, None);
        let stale = inspect_linked()?;
        let pointer = fs::read(task.join(".git"))?;
        fs::copy(sibling.join(".git"), task.join(".git"))?;
        let relinked = stale.settle(&linked, &evidence);
        assert_eq!(relinked.checkouts.issue, Some(Issue::Changed));
        assert_eq!(relinked.branch_issue, Some(Issue::Changed));
        assert!(relinked.checkouts.verified.is_empty() && relinked.branches.is_empty());
        fs::write(task.join(".git"), pointer)?;

        // The replacement keeps the same path, pointer and commit. Keeping the
        // retired folder prevents inode reuse.
        let mut captured = Checkouts::capture(&repo);
        assert_eq!(captured.issue, None);
        let retired = physical_root.join("retired-checkout");
        fs::rename(&sibling, &retired)?;
        fs::create_dir(&sibling)?;
        fs::copy(retired.join(".git"), sibling.join(".git"))?;
        captured.confirm(&repo);
        assert_eq!(captured.issue, Some(Issue::Changed));
        assert_eq!(captured.verified.len(), 2);
        assert!(captured
            .verified
            .iter()
            .all(|(entry, _)| Path::new(&entry.path) != sibling));

        let replaced = review(store, request(3, Some(sibling_id)))?;
        assert_eq!(replaced["checkout_issue"], "changed");
        assert_ne!(checkout(&replaced, &sibling).unwrap()["id"], sibling_id);
        assert_eq!(replaced["branch_issue"], Value::Null);

        fs::remove_dir_all(&sibling)?;
        let partial = review(store, request(3, None))?;
        assert_eq!(partial["checkout_issue"], "unavailable");
        assert_eq!(partial["checkouts"].as_array().unwrap().len(), 2);
        assert_eq!(partial["branches"], clear["branches"]);

        {
            let db = store.lock()?;
            db.execute(
                "DELETE FROM project_starting_branches WHERE project_id='review'",
                [],
            )?;
            db.execute(
                "INSERT INTO chats(id,epoch,title,folder,folder_key,repository_identity,boot,state,reason)
                 VALUES('c','c','Personal',?1,'stale',?2,'boot','open','')",
                params![repo.root.to_str().unwrap(), repo.identity],
            )?;
        }
        let guarded = review(store, request(3, None))?;
        assert_eq!(guarded["branch_issue"], "unavailable");
        assert_eq!(guarded["branches"], json!([]));
        assert_eq!(guarded["default_branch"], Value::Null);
        assert_eq!(guarded["checkouts"], partial["checkouts"]);
        assert_eq!(guarded["chat_hold"], true);

        fs::rename(&repo.root, physical_root.join("moved-repository"))?;
        let missing = review(store, request(3, None))?;
        assert_eq!(missing["checkouts"], json!([]));
        assert_eq!(missing["checkout_issue"], "unavailable");
        assert_eq!(missing["branch_issue"], "unavailable");
        assert_eq!(missing["task_hold"], true);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
