//! One decision for one queued task. The Mac previews this same selection
//! before the write transaction checks it again and reserves the workspace.
use super::{json_hash, json_rows, task_family};
use crate::domain::{OperationResult, Provider, WorkflowFamily};
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

pub(super) struct Scope {
    hash: String,
    folder: String,
    attempt: String,
    agents: Vec<Value>,
    checks: Vec<Value>,
    single: bool,
}

enum WorkspaceSource<'a> {
    Review(Option<&'a crate::workspace::reservation::QueueReview>),
    PendingStart,
}

impl Scope {
    fn load(db: &Connection, task: &str, ready_version: i64) -> Result<Self> {
        Self::reviewed(db, task, ready_version, false, None)
    }

    pub(super) fn reviewed(
        db: &Connection,
        task: &str,
        ready_version: i64,
        manual_start: bool,
        queued: Option<&crate::workspace::reservation::QueueReview>,
    ) -> Result<Self> {
        Self::build(
            db,
            task,
            ready_version,
            manual_start,
            WorkspaceSource::Review(queued),
        )
    }

    fn build(
        db: &Connection,
        task: &str,
        ready_version: i64,
        manual_start: bool,
        source: WorkspaceSource<'_>,
    ) -> Result<Self> {
        // Exclude mutable progress and queue metadata. Changes to the request,
        // checked team, verification commands or source checkout invalidate access.
        let identity: String = db.query_row(
            "SELECT json_array(t.id,t.title,t.description,t.acceptance_criteria_json,
                 p.id,p.repository_path,p.repository_identity,p.base_revision,
                 s.family,s.workspace_mode,s.selection_revision,s.selection_hash,s.allow_parallel,
                 s.definition_id,s.execution_config_revision_id,s.profile_revision_id,s.check_ids_json,
                 CASE WHEN coalesce(s.family,'trip')='trip' THEN ps.active_config_revision_id END)
             FROM tasks t JOIN projects p ON p.id=t.project_id
             LEFT JOIN task_workflow_selections s ON s.task_id=t.id
             LEFT JOIN trip_project_state ps ON ps.project_id=p.id
             WHERE t.id=?1 AND p.internal_purpose IS NULL AND t.archived_at IS NULL
               AND NOT EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=t.id)
               AND NOT EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=t.id
                    AND (?2=0 OR authorization_id IS NOT NULL))",
            params![task, manual_start], |row| row.get(0),
        ).context("Choose an ordinary project task. Use Project setup for agent checks.")?;
        let single = task_family(db, task)? == WorkflowFamily::SingleAgent;
        let agents = json_rows(
            db,
            if single {
                "SELECT json_patch(json_object('role','single_agent','provider',r.provider,'model',r.model,'effort',r.effort,
                    'profile',r.profile_hash,'revision',r.id,'config',e.content_hash,'proof',a.proof_hash,'key',a.capability_key,
                    'version',CASE WHEN a.first_use_id IS NULL THEN c.executable_version ELSE b.executable_version END),
                    CASE WHEN b.id IS NULL THEN '{}' ELSE json_object('first_use_id',b.id) END)
             FROM task_workflow_selections s JOIN agent_profile_revisions r ON r.id=s.profile_revision_id
             JOIN execution_config_revisions e ON e.id=s.execution_config_revision_id
             LEFT JOIN profile_admissions a ON a.profile_revision_id=r.id
                AND a.execution_config_revision_id=e.id AND a.state='activated'
             LEFT JOIN capabilities c ON c.config_hash=a.capability_key AND c.status='supported'
                AND c.provider=r.provider AND c.mode='single_agent_writer'
             LEFT JOIN first_use_bindings b ON b.id=a.first_use_id AND b.capability_key=a.capability_key
                AND b.invalidated_at IS NULL AND b.provider=r.provider AND b.role='single_agent'
                AND b.profile_hash=r.profile_hash AND b.execution_config_revision_id=e.id
                AND NOT EXISTS(SELECT 1 FROM capabilities n WHERE n.config_hash=b.capability_key
                  AND n.provider=b.provider AND n.executable_version=b.executable_version AND n.role=b.role
                  AND n.mode='single_agent_writer' AND n.status='unsupported')
             WHERE s.task_id=?1"
            } else {
                "SELECT json_set(rs.config_json,'$.role',rs.role,'$.revision',rs.revision,'$.id',rs.id)
             FROM role_settings rs WHERE rs.task_id=?1 AND rs.revision=(
                SELECT max(revision) FROM role_settings WHERE task_id=rs.task_id AND role=rs.role)
             ORDER BY rs.role"
            },
            task,
        )?;
        let checks = json_rows(
            db,
            if single {
                "SELECT json_array(c.original_text,c.cwd,c.id,c.command_kind,c.executable,c.arguments_json,
                               c.shell_command,c.timeout_seconds)
             FROM task_workflow_selections s JOIN execution_verification_checks c
               ON c.execution_config_revision_id=s.execution_config_revision_id
             WHERE s.task_id=?1 AND c.id IN (SELECT value FROM json_each(s.check_ids_json)) ORDER BY c.id"
            } else {
                "SELECT json_array(c.original_text,c.cwd,c.id,c.command_kind,c.executable,c.arguments_json,
                               c.shell_command,c.timeout_seconds)
             FROM tasks t JOIN trip_project_state ps ON ps.project_id=t.project_id
             JOIN trip_verification_checks c ON c.project_id=t.project_id AND c.config_revision_id=ps.active_config_revision_id
             WHERE t.id=?1 AND c.enabled=1 ORDER BY c.id"
            },
            task,
        )?;
        let (workspace, inspected_base) = match source {
            WorkspaceSource::Review(Some(review)) => (review.scope()?, Some(review.base.clone())),
            WorkspaceSource::Review(None) | WorkspaceSource::PendingStart => {
                crate::workspace::reservation::scope(db, task, manual_start)?
            }
        };
        // Pending Start compares stored inputs. The scheduler checks the live branch
        // and dependency evidence together so drift holds only this task.
        if matches!(source, WorkspaceSource::Review(_))
            && crate::delivery::dependencies::required(db, task)?
        {
            let root:String=db.query_row("SELECT repository_path FROM projects p JOIN tasks t ON t.project_id=p.id WHERE t.id=?1",
                [task],|r|r.get(0))?;
            let repo = crate::workspace::inspect_for_registration(std::path::Path::new(&root))?;
            let base = match inspected_base {
                Some(base) => base,
                None => crate::workspace::reservation::selected_base(db, task)?
                    .unwrap_or_else(|| repo.head.clone()),
            };
            crate::scheduler::Scheduler::validate_dependencies(db, task, &repo, &base, false)?;
        }
        let key = json_hash(&(
            "task_access_v2",
            identity,
            ready_version,
            &agents,
            &checks,
            workspace,
        ))?;
        // Same draft revision always previews the same service-owned path.
        let attempt = uuid::Uuid::parse_str(&key[..32])?.to_string();
        let root = db
            .path()
            .and_then(|path| std::path::Path::new(path).parent())
            .and_then(|state| state.parent())
            .context("Open this task in the local service.")?;
        let folder = root.join("artifacts/worktrees").join(&attempt);
        let folder = folder
            .to_str()
            .context("The workspace path cannot be displayed.")?
            .to_owned();
        Ok(Self {
            hash: json_hash(&(&key, &folder))?,
            folder,
            attempt,
            agents,
            checks,
            single,
        })
    }

    fn unsupported(&self) -> Option<&'static str> {
        for agent in &self.agents {
            let Some(provider) = agent["provider"]
                .as_str()
                .and_then(|p| p.parse::<Provider>().ok())
            else {
                return Some("Choose a supported agent before authorizing this task.");
            };
            if provider == Provider::Agy {
                return Some("Antigravity can ask for folder trust in the new workspace. Choose another agent or use the usual prompts.");
            }
        }
        if self.checks.iter().any(|check| {
            crate::checks::require_local_check(
                check[4].as_str(),
                check[5].as_str(),
                check[6].as_str(),
            )
            .is_err()
        }) {
            return Some("Full access requires local checks. Review the Git and publishing commands in Project settings.");
        }
        None
    }

    fn needs_preparation(&self, bundles: &crate::provider_compatibility::BundleSet) -> bool {
        if !self.single {
            return self.agents.len() != 6;
        }
        let [writer] = self.agents.as_slice() else {
            return true;
        };
        let Some(version) = writer["version"].as_str() else {
            return true;
        };
        // An old activation describes the last checked CLI. Let the Mac
        // inspect today's installation and refresh it before granting access.
        // Synthetic admissions cannot launch native processes.
        let Some(provider) = writer["provider"]
            .as_str()
            .and_then(|name| name.parse().ok())
        else {
            return true;
        };
        !bundles.is_synthetic()
            && !bundles
                .profile_version(provider, version, "writer")
                .is_some_and(|v| crate::permissions::supports_task_access(provider, &v, true))
    }
}

pub(crate) fn start_scope_hash(db: &Connection, task: &str, version: i64) -> Result<String> {
    let scope = Scope::build(db, task, version, true, WorkspaceSource::PendingStart)?;
    reviewed_start_hash(db, task, &scope)
}

pub(super) fn reviewed_start_hash(db: &Connection, task: &str, scope: &Scope) -> Result<String> {
    let reviewed: String = db.query_row(
        "SELECT json_array(t.knowledge_selection_json,
             (SELECT json_group_array(json_array(depends_on_task_id,integration_commit,
                 integration_manifest_hash) ORDER BY depends_on_task_id)
              FROM task_dependencies WHERE task_id=t.id))
         FROM tasks t WHERE t.id=?1",
        [task],
        |row| row.get(0),
    )?;
    if let Some(parent) = crate::workspace::branch::returned_parent(db, task)? {
        return json_hash(&("start_task", &scope.hash, reviewed, parent));
    }
    json_hash(&("start_task", &scope.hash, reviewed))
}

pub(super) fn projection(
    db: &Connection,
    store: &crate::store::Store,
    task: &crate::domain::TaskDto,
) -> Result<Value> {
    let grant: Option<(String,String,Option<String>)> = db.query_row(
        "SELECT id,state,attempt_id FROM task_access_grants WHERE task_id=?1 ORDER BY rowid DESC LIMIT 1",
        [&task.id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    if let Some((id, state, attempt)) = grant {
        if matches!(state.as_str(), "active" | "queued") {
            if let Some(reason) = super::checkout_authorization_problem(db, &task.id)? {
                return Ok(json!({"state":"blocked","grant_id":id,"reason":reason}));
            }
            let valid = match attempt {
                Some(attempt) => bound_grant(db, &attempt, false)?.is_some(),
                None => queue_authorized_in(db, &task.id)? == Some(true),
            };
            return Ok(if valid {
                json!({"state":"active","grant_id":id})
            } else {
                json!({"state":"blocked","grant_id":id,"reason":"The task, agents or folder changed. Revoke access and review the task."})
            });
        }
        if task.lifecycle != "backlog" {
            return Ok(json!({"state":state}));
        }
    }
    if task.archived || task.lifecycle != "backlog" {
        return Ok(Value::Null);
    }
    if let Some(reason) = super::checkout_authorization_problem(db, &task.id)? {
        return Ok(json!({"state":"unavailable","reason":reason}));
    }
    let scope = match Scope::load(db, &task.id, task.version + 1) {
        Ok(scope) => scope,
        Err(_) => {
            return Ok(
                json!({"state":"unavailable","reason":"Full access needs an ordinary task with a verified workspace."}),
            )
        }
    };
    if let Some(reason) = scope.unsupported() {
        return Ok(json!({"state":"unavailable","reason":reason}));
    }
    if scope.needs_preparation(&store.compatibility_bundles) {
        return Ok(
            json!({"state":"needs_preparation","reason":"Prepare the selected agents before confirming full access."}),
        );
    }
    let agents: Vec<_> = scope
        .agents
        .iter()
        .map(|a| {
            let field = |k: &str| a[k].as_str().unwrap_or_default();
            format!(
                "{} · {} · {} · {}",
                field("role").replace('_', " "),
                field("provider"),
                field("model"),
                field("effort")
            )
        })
        .collect();
    // Descriptions are free text and can differ from the command the host runs.
    // Keep argument boundaries visible, including whitespace and control characters.
    let checks = scope
        .checks
        .iter()
        .map(|c| {
            let command = match c[3].as_str() {
                Some("exact_shell") => format!("/bin/sh -lc {}", c[6]),
                Some("exact_argv" | "structured_argv") => {
                    let args: Vec<String> = serde_json::from_str(c[5].as_str().unwrap_or("[]"))?;
                    std::iter::once(c[4].to_string())
                        .chain(args.into_iter().map(|arg| Value::String(arg).to_string()))
                        .collect::<Vec<_>>()
                        .join(" ")
                }
                _ => bail!("Unknown check type. Review the commands in project settings."),
            };
            Ok(format!("{command}\nFolder {} · {} seconds", c[1], c[7]))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(
        json!({"state":"available","scope_hash":scope.hash,"folder":scope.folder,"agents":agents,"checks":checks}),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn authorize_in(
    db: &Transaction<'_>,
    store: &crate::store::Store,
    scope: Scope,
    task: &str,
    version: i64,
    id: &str,
    hash: &str,
    now: &str,
) -> Result<()> {
    super::require_workspace_execution_supported(db, task)?;
    if let Some(reason) = scope.unsupported() {
        bail!("{reason}")
    }
    if scope.needs_preparation(&store.compatibility_bundles) || scope.hash != hash {
        bail!(
            "This task or its access checks changed. Review the agents, folder and commands again."
        )
    }
    db.execute("INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,folder,scope_hash,state,created_at)
                VALUES(?1,?2,?3,?4,?5,?6,'queued',?7)",
        params![id,task,version,scope.attempt,scope.folder,scope.hash,now])?;
    Ok(())
}

pub(crate) fn queue_authorized_in(db: &Connection, task: &str) -> Result<Option<bool>> {
    let grant: Option<(i64, String, bool)> = db
        .query_row(
            "SELECT g.ready_version,g.scope_hash,g.state='queued' AND t.lifecycle='ready'
                AND t.attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')
                AND t.version=g.ready_version AND t.archived_at IS NULL AND g.attempt_id IS NULL
         FROM task_access_grants g JOIN tasks t ON t.id=g.task_id
         WHERE g.task_id=?1 AND g.state IN ('queued','active')",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(grant.map(|(version, hash, pending)| {
        pending
            && Scope::load(db, task, version)
                .is_ok_and(|s| s.hash == hash && s.unsupported().is_none())
    }))
}

pub(crate) fn has_grant(db: &Connection, task: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=?1
        AND state IN ('queued','active'))",
        [task],
        |row| row.get(0),
    )?)
}

pub(crate) fn reserved_attempt_id_in(db: &Connection, task: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT reserved_attempt FROM task_access_grants WHERE task_id=?1 AND state='queued'",
            [task],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) struct CheckedGrant(String);

pub(crate) fn checked_grant(db: &Transaction<'_>, task: &str) -> Result<CheckedGrant> {
    if queue_authorized_in(db, task)? != Some(true) {
        bail!("The authorized task changed. Revoke access and review the task.")
    }
    Ok(CheckedGrant(db.query_row(
        "SELECT scope_hash FROM task_access_grants WHERE task_id=?1 AND state='queued'",
        [task],
        |r| r.get(0),
    )?))
}

pub(crate) fn bind_attempt_in(
    db: &Transaction<'_>,
    task: &str,
    attempt: &str,
    checked: CheckedGrant,
) -> Result<()> {
    let changed = db.execute(
        "UPDATE task_access_grants SET state='active',attempt_id=?2 WHERE task_id=?1 AND reserved_attempt=?2 AND state='queued'
           AND scope_hash=?3 AND attempt_id IS NULL
           AND EXISTS (SELECT 1 FROM workspaces w JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id WHERE a.task_id=?1 AND a.id=?2 AND w.path=task_access_grants.folder
             AND t.lifecycle='ready' AND t.archived_at IS NULL AND t.version=task_access_grants.ready_version
             AND t.attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')
             AND w.repository_identity=p.repository_identity AND w.base_revision=a.base_revision
             AND w.base_revision=(SELECT reserved_base FROM task_workspace_plans WHERE task_id=t.id))",
        params![task, attempt, checked.0],
    )?;
    if changed != 1 {
        bail!("The authorized workspace changed. Revoke access and review the task.")
    }
    Ok(())
}

type GrantRow = (String, String, i64, String);

fn grant_row(db: &Connection, attempt: &str, require_running: bool) -> Result<Option<GrantRow>> {
    let row: Option<GrantRow> = db.query_row(
        "SELECT g.id,t.id,g.ready_version,g.scope_hash FROM task_access_grants g
         JOIN tasks t ON t.id=g.task_id JOIN projects p ON p.id=t.project_id
         JOIN attempts a ON a.id=g.attempt_id AND a.task_id=t.id JOIN workspaces w ON w.attempt_id=a.id
         WHERE g.attempt_id=?1 AND g.state='active' AND t.lifecycle IN ('in_progress','validation')
           AND w.path=g.folder AND w.repository_identity=p.repository_identity
           AND w.base_revision=(SELECT reserved_base FROM task_workspace_plans WHERE task_id=t.id)
           AND a.base_revision=w.base_revision AND a.setup_operation_id IS NULL
           AND (?2=0 OR (a.status='running' AND w.state='ready'
             AND t.attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')
             AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND kind IN ('pause_now','cancel')
                  AND state NOT IN ('rejected','finished','cancelled','superseded'))))",
        params![attempt, require_running],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    if let Some((_, task, _, _)) = &row {
        if require_running && super::checkout_authorization_problem(db, task)?.is_some() {
            return Ok(None);
        }
    }
    Ok(row)
}

fn bound_grant(db: &Connection, attempt: &str, require_running: bool) -> Result<Option<String>> {
    checked_scope(db, attempt, require_running, WorkspaceSource::Review(None))
}

// After an Inspected workspace has been checked against the write snapshot,
// compare the current grant to the stored scope without invoking Git again.
pub(crate) fn recheck_prepared_access(db: &Transaction<'_>, attempt: &str) -> Result<()> {
    if let Some(reason) = super::attempt_checkout_problem(db, attempt)? {
        bail!("{reason}")
    }
    let active: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE attempt_id=?1 AND state='active')",
        [attempt],
        |r| r.get(0),
    )?;
    if active && checked_scope(db, attempt, false, WorkspaceSource::PendingStart)?.is_none() {
        bail!(
            "The task's access changed before launch. Refresh the task and review its permissions."
        )
    }
    Ok(())
}

fn checked_scope(
    db: &Connection,
    attempt: &str,
    require_running: bool,
    source: WorkspaceSource<'_>,
) -> Result<Option<String>> {
    let Some((id, task, version, hash)) = grant_row(db, attempt, require_running)? else {
        return Ok(None);
    };
    let current = match source {
        WorkspaceSource::Review(_) => {
            #[cfg(test)]
            if let Some(delay) = crate::checks::DURING_GRANT.take() {
                delay();
            }
            matches!(
                crate::workspace::reservation::pinned(db, attempt),
                Ok(Some(_))
            )
        }
        WorkspaceSource::PendingStart => {
            crate::workspace::reservation::pin_binding(db, attempt)?.is_some()
        }
    };
    if !current {
        return Ok(None);
    }
    Ok(Scope::build(db, &task, version, false, source)
        .is_ok_and(|s| s.hash == hash && s.unsupported().is_none())
        .then_some(id))
}

#[cfg(test)]
pub(crate) fn check_fixture_scope(db: &Connection, task: &str, version: i64) -> Result<String> {
    Ok(Scope::load(db, task, version)?.hash)
}

pub(crate) fn recheck_grant_in(db: &Transaction<'_>, attempt: &str, grant: &str) -> Result<()> {
    if checked_scope(db, attempt, true, WorkspaceSource::PendingStart)?.as_deref() != Some(grant) {
        bail!("Task access changed. Refresh the task.")
    }
    Ok(())
}

pub(crate) fn grant_id_in(db: &Connection, attempt: &str) -> Result<Option<String>> {
    bound_grant(db, attempt, true)
}

pub(crate) struct PermissionGrant<'a> {
    attempt: &'a str,
    row: GrantRow,
    base: String,
    binding: String,
    workspace: crate::workspace::admission::Inspected,
}

impl<'a> PermissionGrant<'a> {
    fn pin(db: &Connection, attempt: &str, task: &str) -> Result<String> {
        let (pinned, base) = crate::workspace::reservation::pin_binding(db, attempt)?
            .context("Task access requires a reserved workspace")?;
        anyhow::ensure!(pinned == task, "The reserved task changed");
        Ok(base)
    }

    fn review(db: &Connection, row: &GrantRow) -> Result<Scope> {
        let scope = Scope::load(db, &row.1, row.2)?;
        anyhow::ensure!(
            scope.hash == row.3 && scope.unsupported().is_none(),
            "The task's reviewed access changed"
        );
        Ok(scope)
    }

    pub(crate) fn read(db: &Transaction<'_>, attempt: &'a str) -> Result<Self> {
        let row = grant_row(db, attempt, true)?.context("Task access is not active")?;
        let base = Self::pin(db, attempt, &row.1)?;
        // Retain the owner inspection that pinned() would otherwise discard.
        crate::workspace::reservation::require_source(db, &row.1, &base)?;
        let workspace = crate::workspace::admission::Inspected::read(db, attempt)?;
        let scope = Self::review(db, &row)?;
        let binding = access_binding(db, attempt, row.clone(), scope.folder)?;
        Ok(Self {
            attempt,
            row,
            base,
            binding,
            workspace,
        })
    }

    pub(crate) fn current(self, db: &Transaction<'_>) -> Result<String> {
        let (id, task, ..) = &self.row;
        anyhow::ensure!(
            grant_row(db, self.attempt, true)?.as_ref() == Some(&self.row)
                && Self::pin(db, self.attempt, task)? == self.base
                && check_access_binding(db, self.attempt)?.as_ref() == Some(&self.binding),
            "The task's access changed during verification"
        );
        crate::workspace::reservation::require_source(db, task, &self.base)?;
        if crate::delivery::dependencies::required(db, task)? {
            Self::review(db, &self.row)?;
        }
        self.workspace.recheck(db)?;
        Ok(id.clone())
    }
}

// A live inspection must already have verified the pin and integration.
// Compare the saved scope without following the draft or Git inspection paths.
pub(crate) fn check_access_binding(db: &Connection, attempt: &str) -> Result<Option<String>> {
    let Some(row) = grant_row(db, attempt, false)? else {
        return Ok(None);
    };
    checked_binding(db, attempt, row)
}

// Only compare the original scope after a child ended access. This fingerprint
// is never a grant ID or a positive dispatch check.
pub(crate) fn expired_child_binding(
    db: &Connection,
    attempt: &str,
    workspace: &str,
) -> Result<String> {
    let row = db.query_row(
        "SELECT g.id,g.task_id,g.ready_version,g.scope_hash FROM task_access_grants g
         JOIN workspaces w ON w.attempt_id=g.attempt_id AND w.path=g.folder
         WHERE g.reserved_attempt=?1 AND g.attempt_id=?1 AND g.state='expired' AND w.id=?2",
        [attempt, workspace],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    checked_binding(db, attempt, row)?.context("Review the original task's access and workspace.")
}

fn checked_binding(
    db: &Connection,
    attempt: &str,
    (id, task, version, hash): GrantRow,
) -> Result<Option<String>> {
    let Some((pinned_task, _)) = crate::workspace::reservation::pin_binding(db, attempt)? else {
        return Ok(None);
    };
    if pinned_task != task {
        return Ok(None);
    }
    let scope = Scope::build(db, &task, version, false, WorkspaceSource::PendingStart)?;
    if scope.hash != hash || scope.unsupported().is_some() {
        return Ok(None);
    }
    access_binding(db, attempt, (id, task, version, hash), scope.folder).map(Some)
}

fn access_binding(
    db: &Connection,
    attempt: &str,
    (id, task, version, hash): GrantRow,
    folder: String,
) -> Result<String> {
    let dependencies: String = db.query_row(
        "SELECT json_group_array(json_array(d.depends_on_task_id,d.integration_commit,
             d.integration_ref,d.verification_json,t.lifecycle,t.archived_at,
             d.integration_manifest_hash,d.verified_at,a.id,a.base_revision,a.human_acceptance_at,
             a.candidate_hash,a.accepted_snapshot_id,s.complete,s.manifest_hash,s.manifest_json,
             s.candidate_head,s.workspace_id,o.generation,o.workspace_id,o.head,o.state,
             w.generation,q.reserved_base,x.state,x.intent,p.repository_identity,
             (SELECT json_group_array(json_array(c.id,c.state,c.repository_identity) ORDER BY c.id)
                FROM claims c WHERE c.attempt_id=a.id AND c.task_id=a.task_id),
             (SELECT json_group_array(r.freeze_id ORDER BY r.rowid) FROM local_review_rounds r
                WHERE r.attempt_id=a.id),
             (SELECT json_group_array(json_array(r.operation_id,r.actor_key,r.operation_kind,r.result_json)
                  ORDER BY r.rowid) FROM operation_receipts r WHERE r.operation_kind IN
                    ('pull_request_v5','taskdeck_delivery_v5','taskdeck_delivery_pending')
                  AND json_extract(r.result_json,'$.target.snapshot_id')=s.id))
             ORDER BY d.depends_on_task_id)
         FROM task_dependencies d JOIN tasks t ON t.id=d.depends_on_task_id
         JOIN projects p ON p.id=t.project_id
         LEFT JOIN attempts a ON a.id=(SELECT id FROM attempts WHERE task_id=t.id AND status='done'
             AND accepted_snapshot_id IS NOT NULL ORDER BY created_at DESC,rowid DESC LIMIT 1)
         LEFT JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id
         LEFT JOIN delivery_workspaces w ON w.workspace_id=s.workspace_id
         LEFT JOIN task_workspace_plans q ON q.task_id=t.id
         LEFT JOIN task_branch_owners o ON o.attempt_id=a.id
         LEFT JOIN workspace_cleanup x ON x.task_id=t.id WHERE d.task_id=?1",
        [&task], |r| r.get(0),
    )?;
    json_hash(&(
        id,
        hash,
        version,
        folder,
        dependencies,
        crate::delivery::dependencies::required(db, &task)?,
        grant_row(db, attempt, true)?.is_some(),
    ))
}

pub(crate) fn authorized_in(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(grant_id_in(db, attempt)?.is_some())
}

// Rework or replanning can create a child before the parent reaches Review.
// The parent grant covers only the original workspace.
pub(super) fn end_for_child_in(db: &Transaction<'_>, parent: &str) -> Result<()> {
    db.execute(
        "UPDATE task_access_grants SET state='expired' WHERE attempt_id=?1 AND state='active'",
        [parent],
    )?;
    Ok(())
}

pub(crate) fn end_for_replacement_in(db: &Transaction<'_>, parent: &str) -> Result<String> {
    let row = grant_row(db, parent, false)?.context("Review the original task's access.")?;
    let id = row.0.clone();
    checked_binding(db, parent, row)?.context("Review the original task's access.")?;
    end_for_child_in(db, parent)?;
    Ok(id)
}

/// A control or a plan review can spend several seconds checking the source
/// checkout. Do that on a reader, then check the same grant and attachment
/// against the current state before committing a decision.
pub(crate) struct InspectedGrant<'a> {
    attempt: &'a str,
    require_running: bool,
    observed: Option<(String, crate::workspace::admission::Inspected)>,
}

impl<'a> InspectedGrant<'a> {
    pub(crate) fn read(
        db: &Transaction<'_>,
        attempt: &'a str,
        require_running: bool,
    ) -> Result<Self> {
        let observed = match bound_grant(db, attempt, require_running)? {
            Some(id) => Some((
                id,
                crate::workspace::admission::Inspected::read(db, attempt)?,
            )),
            None => None,
        };
        Ok(Self {
            attempt,
            require_running,
            observed,
        })
    }

    pub(crate) fn current(&self, db: &Transaction<'_>) -> Result<Option<String>> {
        let Some((id, workspace)) = &self.observed else {
            return Ok(None);
        };
        let current = checked_scope(
            db,
            self.attempt,
            self.require_running,
            WorkspaceSource::PendingStart,
        )?;
        if current.as_ref() != Some(id) {
            return Ok(None);
        }
        workspace.recheck(db)?;
        Ok(current)
    }

    pub(crate) fn manual_restart_allowed(&self, db: &Transaction<'_>) -> Result<Option<bool>> {
        restart_eligibility(db, self.attempt, false, || Ok(self.current(db)?.is_some()))
    }
}

/// The restart owner additionally checks controls, session identity, workspace
/// readiness and the service's auto-resume preference. Its own recovery hold
/// must not be mistaken for a change to the task's scope.
pub(crate) fn restart_allowed_in(
    db: &Connection,
    attempt: &str,
    automatic: bool,
) -> Result<Option<bool>> {
    restart_eligibility(db, attempt, automatic, || {
        Ok(bound_grant(db, attempt, false)?.is_some())
    })
}

fn restart_eligibility(
    db: &Connection,
    attempt: &str,
    automatic: bool,
    check_active: impl FnOnce() -> Result<bool>,
) -> Result<Option<bool>> {
    if super::end::blocks_attempt(db, attempt)?
        || super::attempt_checkout_problem(db, attempt)?.is_some()
    {
        return Ok(Some(false));
    }
    let state: Option<String> = db
        .query_row(
            "SELECT state FROM task_access_grants WHERE attempt_id=?1",
            [attempt],
            |row| row.get(0),
        )
        .optional()?;
    Ok(match state.as_deref() {
        None => None,
        Some("active") => Some(check_active()?),
        Some("revoked") => Some(!automatic),
        Some(_) => Some(false),
    })
}

/// Explain how to work on this task without modifying a provider's profile
/// or carrying an earlier permission into a retained agent's next turn.
pub(crate) fn add_task_guidance(db: &Connection, attempt: &str, task: &mut Value) -> Result<()> {
    if authorized_in(db, attempt)? {
        task["task_access"] = json!({
            "mode": "unattended",
            "guidance": "Resolve routine implementation choices within the task and report your assumptions. Keep your assigned role, file limits and review steps. AgentPane handles covered permissions. Stop for missing authority, a required external prompt or a decision that would change scope. Never accept or publish the result."
        });
    }
    Ok(())
}

enum AccessCheck {
    Dispatch,
    Advance,
    DesktopPoll,
}

// An explicit pause leaves the grant visible and revocable. A revoked
// attempt may later continue with ordinary prompts after handback.
fn blocked_in(db: &Connection, attempt: &str, check: AccessCheck) -> Result<bool> {
    if super::end::blocks_attempt(db, attempt)? {
        return Ok(true);
    }
    if super::attempt_checkout_problem(db, attempt)?.is_some()
        && (matches!(check, AccessCheck::Dispatch) || !settling_result(db, attempt)?)
    {
        return Ok(true);
    }
    match check {
        AccessCheck::DesktopPoll => crate::workspace::branch::observe_active(db, attempt)?,
        AccessCheck::Dispatch | AccessCheck::Advance => {
            crate::workspace::branch::verify_active(db, attempt)?
        }
    }
    let row: Option<(String, bool)> = db.query_row(
        "SELECT g.state,t.attention IN ('paused','pause_requested','restart_parked','resume_failed')
            OR EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1 AND kind IN ('pause_now','cancel')
                    AND state NOT IN ('rejected','finished','cancelled','superseded'))
         FROM task_access_grants g JOIN tasks t ON t.id=g.task_id WHERE g.attempt_id=?1",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?;
    let Some((state, pausing)) = row else {
        return Ok(false);
    };
    let publishing = matches!(check, AccessCheck::Dispatch);
    Ok(match state.as_str() {
        "active" if pausing => true,
        "active" if matches!(check, AccessCheck::DesktopPoll) => {
            match checked_scope(db, attempt, false, WorkspaceSource::PendingStart) {
                Ok(grant) => grant.is_none(),
                Err(error) if error.is::<rusqlite::Error>() => return Err(error),
                Err(_) => true,
            }
        }
        "active" => bound_grant(db, attempt, false)?.is_none(),
        "revoked" => publishing || pausing,
        _ => publishing,
    })
}

// The coordinator also uses the advance gate to stop a reporting writer and
// settle checks that have already passed. Neither step starts another check.
fn settling_result(db: &Connection, attempt: &str) -> Result<bool> {
    let result: Option<(String, Option<String>, i64)> = db.query_row(
        "SELECT r.state,r.candidate_hash,r.selected_check_revision
         FROM workflow_result_bindings r JOIN attempts a ON a.id=r.attempt_id
         WHERE a.id=?1 AND ((a.phase='result_submitted' AND r.state='pending_quiescence')
            OR (a.phase='awaiting_checks' AND r.state='awaiting_checks' AND r.candidate_hash=a.candidate_hash))",
        [attempt], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    match result {
        Some((state, _, _)) if state == "pending_quiescence" => Ok(true),
        Some((_, Some(hash), revision)) => {
            match super::selected_check_receipts(db, attempt, &hash, revision) {
                Ok(_) => Ok(true),
                Err(error) if error.is::<rusqlite::Error>() => Err(error),
                Err(_) => Ok(false),
            }
        }
        _ => Ok(false),
    }
}

pub(crate) fn dispatch_allowed_in(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(!blocked_in(db, attempt, AccessCheck::Dispatch)?)
}

pub(crate) fn can_advance_in(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(!blocked_in(db, attempt, AccessCheck::Advance)?)
}

// Polls report blockers only. Selecting work requires the live grant and branch checks.
pub(crate) fn poll_blocked_in(db: &Connection, attempt: &str) -> Result<bool> {
    blocked_in(db, attempt, AccessCheck::DesktopPoll)
}

#[derive(PartialEq)]
pub(crate) enum PauseEvidence {
    MissingBinding,
    InvalidPlan,
    InvalidScope { scope: String, workspace: String },
    RequiresInspection { access: String, workspace: String },
}

// Only grant_row guarantees a saved reservation. Without one, building a
// draft scope can inspect Git, even with PendingStart.
pub(crate) fn pause_evidence(db: &Connection, attempt: &str) -> Result<PauseEvidence> {
    let Some((id, task, version, hash)) = grant_row(db, attempt, false)? else {
        return Ok(PauseEvidence::MissingBinding);
    };
    // input reads only the saved Review and checks its branch, base and selection.
    if let Err(error) = crate::workspace::reservation::input(db, &task) {
        if error.is::<rusqlite::Error>() {
            return Err(error);
        }
        return Ok(PauseEvidence::InvalidPlan);
    }
    let Some(workspace) = crate::workspace::reservation::check_binding(db, attempt)? else {
        return Ok(PauseEvidence::MissingBinding);
    };
    let scope = Scope::build(db, &task, version, false, WorkspaceSource::PendingStart)?;
    if scope.hash != hash || scope.unsupported().is_some() {
        return Ok(PauseEvidence::InvalidScope {
            scope: scope.hash,
            workspace,
        });
    }
    let access = access_binding(db, attempt, (id, task, version, hash), scope.folder)?;
    Ok(PauseEvidence::RequiresInspection { access, workspace })
}

pub(crate) fn request_pause_in(
    db: &Connection,
    attempt: &str,
    id: &str,
    now: &str,
) -> Result<bool> {
    let inserted = db.execute(
        "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
         SELECT ?1,a.id,'pause_now','requested',t.version,'{}',?3,?3,?4 FROM attempts a JOIN tasks t ON t.id=a.task_id
         WHERE a.id=?2 AND a.status='running' AND t.attention NOT IN ('paused','pause_requested')
           AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?2
            AND kind IN ('pause_now','cancel') AND state NOT IN ('rejected','finished','cancelled','superseded'))",
        params![uuid::Uuid::new_v4().to_string(),attempt,now,id])?;
    if inserted == 1 {
        db.execute("UPDATE tasks SET attention='pause_requested' WHERE id=(SELECT task_id FROM attempts WHERE id=?1)",[attempt])?;
    }
    Ok(inserted == 1)
}

// Withdrawing the current grant needs no fresh setup approval. The audit
// and receipt written by the caller still have to prove any later admission.
fn revoke_held_grant(
    db: &Transaction<'_>,
    task: &str,
    version: i64,
    grant: &str,
    now: &str,
) -> Result<()> {
    crate::workspace::cleanup::require_live(db, task)?;
    let revoked = db.execute(
        "UPDATE task_access_grants AS g SET state='revoked'
         WHERE g.id=?1 AND g.task_id=?2 AND g.ready_version=?3 AND g.state='queued'
           AND g.attempt_id IS NULL
           AND EXISTS(SELECT 1 FROM target_links l JOIN tasks t ON t.id=l.successor_task_id
               WHERE t.id=?2 AND t.version=?3 AND t.lifecycle='ready' AND t.archived_at IS NULL
                 AND l.disposition='held' AND l.consumed_attempt_id IS NULL AND l.successor_version<?3)
           AND NOT EXISTS(SELECT 1 FROM target_links WHERE source_task_id=?2 AND disposition!='retired')
           AND NOT EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=?2)
           AND NOT EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=?2 AND reserved_base IS NOT NULL)
           AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=?2 OR id=g.reserved_attempt)
           AND NOT EXISTS(SELECT 1 FROM claims WHERE task_id=?2)",
        params![grant, task, version],
    )?;
    if revoked != 1
        || db.execute(
            "UPDATE tasks SET lifecycle='backlog',attention='none',ready_at=NULL,version=version+1,updated_at=?3
             WHERE id=?1 AND version=?2 AND lifecycle='ready' AND archived_at IS NULL",
            params![task, version, now],
        )? != 1
    {
        bail!("The replacement or its access changed. Refresh the task before revoking access.")
    }
    Ok(())
}

pub(super) fn revoke_in(
    db: &Transaction<'_>,
    id: &str,
    task: &str,
    version: i64,
    grant: &str,
    now: &str,
) -> Result<OperationResult> {
    let unstarted = if crate::delivery::target::materialize::activation::queued(db, task)? {
        revoke_held_grant(db, task, version, grant, now)?;
        true
    } else {
        super::task_version(db, task, version)?;
        let attempt: Option<String> = db
            .query_row(
                "UPDATE task_access_grants SET state='revoked'
                 WHERE id=?1 AND task_id=?2 AND state IN ('queued','active') RETURNING attempt_id",
                params![grant, task],
                |r| r.get(0),
            )
            .optional()?
            .context("This access has ended. Refresh the task.")?;
        if let Some(attempt) = &attempt {
            request_pause_in(db, attempt, id, now)?;
        } else {
            db.execute(
                "UPDATE tasks SET lifecycle='backlog',ready_at=NULL,attention='none'
                 WHERE id=?1 AND lifecycle='ready'",
                [task],
            )?;
        }
        super::bump_task(db, task, version, now)?;
        attempt.is_none()
    };
    // A stale selection requires a new preview at queue time and must
    // never prevent withdrawal. Record whether the preview must be renewed.
    let preview_required = unstarted
        && crate::knowledge::advance_task_knowledge_version_in(db, task, version).is_err();
    let mut result = super::result(
        id,
        "task",
        task.to_string(),
        Some(version + 1),
        "task_access_revoked",
    );
    result.detail = json!({"grant_id":grant, "knowledge_preview_required":preview_required});
    Ok(result)
}

#[test]
fn task_access_rechecks_an_old_writer_activation_before_granting() {
    let bundles = crate::provider_compatibility::BundleSet::embedded();
    let mut scope = Scope {
        hash: String::new(),
        folder: String::new(),
        attempt: String::new(),
        agents: vec![json!({"provider":"claude","version":"2.1.325 (Claude Code)"})],
        checks: vec![],
        single: true,
    };
    assert!(scope.unsupported().is_none());
    assert!(scope.needs_preparation(&bundles));
    scope.agents[0]["version"] = json!("2.1.351 (Claude Code)");
    assert!(!scope.needs_preparation(&bundles));
}
