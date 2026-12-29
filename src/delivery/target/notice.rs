use super::model::Observation;
use crate::delivery::{git, oid, regular};
use crate::domain::{AppStateDto, TaskDto, WorkspaceMode, WorkspacePlan};
use crate::store::{json_hash, read_state_revision, Store};
use crate::workspace::{branch, RepositoryInfo};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

const UNKNOWN: &str = "Refresh the task and check both local branches.";

// Only for explicit actions, outside store ownership. The caller supplies the
// verified registration and private scratch directory. Identity is not ancestry.
pub(crate) fn identity(
    repo: &RepositoryInfo,
    scratch: &Path,
    git_hash: &str,
    target: &str,
    task_id: &str,
) -> Result<(String, String)> {
    ensure!(
        branch::valid(target)
            && super::model::hash(git_hash)
            && scratch.canonicalize()? == scratch
            && !scratch.starts_with(&repo.root),
        UNKNOWN
    );
    let git = git::Git::inspect(repo, scratch, Some(git_hash))?;
    let local = format!("refs/heads/{target}");
    let head = format!("refs/heads/{}", branch::task_name(task_id));
    let bytes = git::output(
        git.private_git(scratch)?
            .env("GIT_NO_LAZY_FETCH", "1")
            .arg("--git-dir")
            .arg(&repo.common_directory)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "for-each-ref",
                "--count=3",
                "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)",
                &local,
                &head,
            ]),
        scratch,
        &[],
        4096,
    )?;
    exact_pair(std::str::from_utf8(&bytes)?, &local, &head)
}

fn exact_pair(raw: &str, local: &str, head: &str) -> Result<(String, String)> {
    let mut target = None;
    let mut task = None;
    for line in raw.strip_suffix('\n').context(UNKNOWN)?.split('\n') {
        let (name, value) = line.split_once('\0').context(UNKNOWN)?;
        let id = value
            .strip_suffix("\0commit\0")
            .filter(|s| oid(s))
            .context(UNKNOWN)?;
        let slot = if name == local {
            &mut target
        } else {
            ensure!(name == head, UNKNOWN);
            &mut task
        };
        ensure!(slot.replace(id.to_owned()).is_none(), UNKNOWN);
    }
    Ok((target.context(UNKNOWN)?, task.context(UNKNOWN)?))
}

fn packed(raw: &str, reference: &str) -> Result<Observation> {
    let mut found = Observation::Absent;
    for line in raw.lines() {
        if line.starts_with(['#', '^']) {
            continue;
        }
        let (id, name) = line.split_once(' ').context(UNKNOWN)?;
        ensure!(oid(id) && name.starts_with("refs/"), UNKNOWN);
        if name == reference {
            ensure!(found == Observation::Absent, UNKNOWN);
            found = Observation::Commit(id.to_owned());
        }
    }
    Ok(found)
}

fn missing(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(!meta.is_symlink(), UNKNOWN);
            Ok(false)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

// Never resolve a symbolic ref, open a worktree file or start Git on refresh.
pub(super) fn observe(common: &Path, name: &str) -> Result<Observation> {
    ensure!(
        branch::valid(name)
            && common.is_absolute()
            && common.canonicalize()? == common
            && common.is_dir()
            && missing(&common.join("reftable"))?,
        UNKNOWN
    );
    let reference = format!("refs/heads/{name}");
    let mut path = common.to_owned();
    for component in reference.split('/') {
        path.push(component);
        if missing(&path)? {
            let file = common.join("packed-refs");
            if missing(&file)? {
                return Ok(Observation::Absent);
            }
            let bytes = regular(&file, 512 * 1024)?;
            return packed(std::str::from_utf8(&bytes)?, &reference);
        }
    }
    let bytes = regular(&path, 41)?;
    let value = std::str::from_utf8(&bytes)?;
    let id = value.strip_suffix('\n').unwrap_or(value);
    ensure!(oid(id), UNKNOWN);
    Ok(Observation::Commit(id.to_owned()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Changed,
    Unavailable,
    Compared,
    Held,
    Checking,
    Linked,
    Successor,
}

#[derive(Serialize)]
pub(crate) struct Notice {
    task_id: String,
    task_version: i64,
    attempt_id: Option<String>,
    branch: String,
    base: Option<String>,
    head: Option<String>,
    local: Option<String>,
    state: State,
    other_task_id: Option<String>,
}

struct Binding {
    task_id: String,
    version: i64,
    attempt: Option<String>,
    head: Option<String>,
    pending: Option<String>,
    compared: Option<String>,
    history: bool,
    held: bool,
    child: Option<String>,
    parent: Option<String>,
    replacement: Option<String>,
}

fn bindings(store: &Store, revision: &str) -> Result<Vec<Binding>> {
    let reader = if store.lock()?.path().is_none_or(str::is_empty) {
        store.clone()
    } else {
        store.independent_reader()?
    };
    let mut connection = reader.lock()?;
    let db = connection.savepoint()?;
    if !super::installed(&db)? || read_state_revision(&db)?.to_string() != revision {
        return Ok(Vec::new());
    }
    let mut statement = db.prepare(
        "SELECT t.id,t.version,a.id,o.head,pending.state,
                p.target_oid,c.operation_id IS NOT NULL,child.successor_task_id,
                parent.source_task_id,origin.target_branch,
                CASE WHEN p.proposal_id IS NOT NULL THEN (
                    SELECT decision.action IN ('hold','cancel_link') FROM target_operations decision
                    WHERE decision.task_id=t.id AND decision.attempt_id=a.id
                      AND decision.state='applied'
                      AND decision.action IN ('hold','cancel_link','approve','release_hold')
                    ORDER BY decision.sequence DESC LIMIT 1
                ) END
         FROM tasks t
         LEFT JOIN attempts a ON a.rowid=(SELECT rowid FROM attempts WHERE task_id=t.id
                                         ORDER BY created_at DESC,rowid DESC LIMIT 1)
         JOIN projects project ON project.id=t.project_id AND project.internal_purpose IS NULL
         LEFT JOIN task_workspace_plans q ON q.task_id=t.id
         LEFT JOIN workspaces w ON w.attempt_id=a.id AND w.base_revision=a.base_revision
           AND w.repository_identity=project.repository_identity AND w.base_revision=q.reserved_base
           AND CASE WHEN json_valid(w.policy_json) THEN
               coalesce(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')='isolated_worktree'
               AND coalesce(json_extract(w.policy_json,'$.validation'),0)=0 END
         LEFT JOIN task_branch_owners o ON o.workspace_id=w.id AND o.task_id=t.id
           AND o.attempt_id=a.id AND o.state='owned'
         LEFT JOIN target_operations pending ON pending.task_id=t.id AND pending.attempt_id=a.id
           AND pending.state IN ('pending','uncertain') AND pending.action!='stop'
         LEFT JOIN target_latest_comparisons c ON c.task_id=t.id AND c.attempt_id=a.id
         LEFT JOIN target_proposals p ON p.proposal_id=c.operation_id AND c.state='applied'
           AND p.head=o.head AND p.workspace_id=w.id AND p.target_branch=q.branch
         LEFT JOIN target_links child ON child.source_task_id=t.id AND child.disposition!='retired'
         LEFT JOIN target_links parent ON parent.successor_task_id=t.id AND parent.disposition!='retired'
         LEFT JOIN target_proposals origin ON origin.proposal_id=parent.proposal_id
         WHERE t.archived_at IS NULL AND a.setup_operation_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM task_workflow_selections s WHERE s.task_id=t.id
                          AND s.workspace_mode!='isolated_worktree')
           AND (w.id IS NOT NULL OR parent.link_id IS NOT NULL OR child.link_id IS NOT NULL
                OR c.operation_id IS NOT NULL OR pending.operation_id IS NOT NULL)
         ORDER BY pending.operation_id IS NOT NULL DESC,t.lifecycle='in_progress' DESC,t.rowid DESC
         LIMIT 512",
    )?;
    let rows = statement.query_map([], |r| {
        Ok(Binding {
            task_id: r.get(0)?,
            version: r.get(1)?,
            attempt: r.get(2)?,
            head: r.get(3)?,
            pending: r.get(4)?,
            compared: r.get(5)?,
            history: r.get(6)?,
            child: r.get(7)?,
            parent: r.get(8)?,
            replacement: r.get(9)?,
            held: r.get::<_, Option<bool>>(10)?.unwrap_or(false),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Binding {
    fn state(&self, base: Option<&str>, local: Option<&str>, held: bool) -> Option<State> {
        if let Some(state) = &self.pending {
            return Some(if state == "pending" {
                State::Checking
            } else {
                State::Held
            });
        }
        if self.attempt.is_some() {
            let (Some(base), Some(local), Some(_)) = (base, local, &self.head) else {
                return Some(State::Unavailable);
            };
            if self.compared.as_deref().unwrap_or(base) != local {
                return Some(State::Changed);
            }
        }
        if self.child.is_some() {
            Some(State::Linked)
        } else if self.parent.is_some() {
            Some(State::Successor)
        } else if self.held || (self.history && held) {
            Some(State::Held)
        } else if self.compared.is_some() {
            Some(State::Compared)
        } else if self.history {
            Some(State::Unavailable)
        } else {
            None
        }
    }
}

pub(crate) struct ObservedTargets<'a> {
    tasks: HashMap<&'a str, &'a TaskDto>,
    cleaned: HashSet<&'a str>,
    local: BTreeMap<(&'a str, &'a str), Observation>,
}

impl ObservedTargets<'_> {
    pub(crate) fn digest(&self) -> Option<String> {
        if self.local.is_empty() {
            return None;
        }
        json_hash(&self.local.iter().collect::<Vec<_>>()).ok()
    }
}

fn managed(task: &TaskDto, plan: &WorkspacePlan) -> bool {
    let Some(attempt) = &task.active_attempt else {
        return false;
    };
    plan.version == task.version
        && plan.task_head.as_deref().is_some_and(oid)
        && plan
            .reserved_base
            .as_deref()
            .is_some_and(|base| oid(base) && attempt["base_revision"] == base)
        && branch::valid(&plan.branch)
}

pub(crate) fn observe_targets(snapshot: &AppStateDto) -> ObservedTargets<'_> {
    let cleaned: HashSet<_> = snapshot
        .workspace_cleanup
        .iter()
        .filter(|row| row["remaining_count"] == 0)
        .filter_map(|row| row["task_id"].as_str())
        .collect();
    let tasks: HashMap<_, _> = snapshot
        .tasks
        .iter()
        .filter(|t| {
            !t.archived
                && t.workspace_mode == WorkspaceMode::IsolatedWorktree
                && !t.workflow.as_ref().is_some_and(|w| w.agent_check)
        })
        .map(|t| (t.id.as_str(), t))
        .collect();
    let projects: HashMap<_, _> = snapshot
        .projects
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();
    // The workspace projection already excludes setup and profile probes.
    let mut local = BTreeMap::new();
    for active in [true, false] {
        for plan in &snapshot.workspace_plans {
            if local.len() == 32 {
                break;
            }
            let Some(&task) = tasks.get(plan.task_id.as_str()) else {
                continue;
            };
            if (task.lifecycle == "in_progress") != active
                || cleaned.contains(plan.task_id.as_str())
                || !managed(task, plan)
            {
                continue;
            }
            let project = task.project_id.as_str();
            let branch = plan.branch.as_str();
            local.entry((project, branch)).or_insert_with(|| {
                projects
                    .get(project)
                    .and_then(|p| p.repository_identity.to_str())
                    .and_then(|id| id.strip_prefix("git:"))
                    .and_then(|path| observe(Path::new(path), branch).ok())
                    .unwrap_or(Observation::Unknown)
            });
        }
    }
    ObservedTargets {
        tasks,
        cleaned,
        local,
    }
}

pub(crate) fn desktop(store: &Store, snapshot: &AppStateDto) -> (Option<String>, Vec<Notice>) {
    // Finish the optional history read before touching any repository.
    let rows = bindings(store, &snapshot.revision).unwrap_or_default();
    let targets = observe_targets(snapshot);
    let plans: HashMap<_, _> = snapshot
        .workspace_plans
        .iter()
        .map(|p| (p.task_id.as_str(), p))
        .collect();
    let mut notices = Vec::new();
    for mut row in rows {
        let Some(task) = targets.tasks.get(row.task_id.as_str()) else {
            continue;
        };
        let Some(plan) = plans.get(task.id.as_str()) else {
            continue;
        };
        let attempt = task.active_attempt.as_ref();
        if (row.pending.is_none() && targets.cleaned.contains(task.id.as_str()))
            || task.version != row.version
            || plan.version != row.version
            || attempt.and_then(|a| a["id"].as_str()) != row.attempt.as_deref()
            || attempt.and_then(|a| a["base_revision"].as_str()) != plan.reserved_base.as_deref()
        {
            continue;
        }
        let related = |id: &String| {
            targets.tasks.get(id.as_str()).is_some_and(|other| {
                other.project_id == task.project_id && plans.contains_key(id.as_str())
            })
        };
        row.child = row.child.filter(related);
        row.parent = row.parent.filter(related);
        let name = if plan.branch.is_empty() && row.parent.is_some() {
            row.replacement.as_deref().unwrap_or_default()
        } else {
            &plan.branch
        };
        if !branch::valid(name) {
            continue;
        }
        let local = match targets.local.get(&(task.project_id.as_str(), name)) {
            Some(Observation::Commit(id)) => Some(id.clone()),
            _ => None,
        };
        let base = plan.reserved_base.as_ref().filter(|id| oid(id));
        row.head = row
            .head
            .filter(|id| oid(id) && Some(id) == plan.task_head.as_ref());
        // Selected edits are committed on top of the reviewed target.
        let expected = if plan.commit_required {
            Some(&plan.reviewed_base).filter(|id| oid(id))
        } else {
            base
        };
        let held = attempt.is_some_and(|a| a["status"] == "held");
        if let Some(state) = row.state(expected.map(String::as_str), local.as_deref(), held) {
            notices.push(Notice {
                task_id: row.task_id,
                task_version: row.version,
                attempt_id: row.attempt,
                branch: name.to_owned(),
                base: base.cloned(),
                head: row.head,
                local,
                state,
                other_task_id: row.child.or(row.parent),
            });
        }
    }
    (targets.digest(), notices)
}

#[cfg(test)]
mod tests;
