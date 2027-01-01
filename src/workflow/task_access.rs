//! One decision for one queued task. The Mac previews this same selection
//! before the write transaction checks it again and reserves the workspace.
use super::{json_hash, json_rows, task_family};
use crate::domain::{OperationResult, Provider, WorkflowFamily};
use crate::provider_compatibility::BundleSet;
use crate::workspace::reservation::DisplayInspections;
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};

mod acceptance;
mod admission;
mod consent;
mod execution;
mod preferences;
mod progression;
mod status;
mod terms;

pub(crate) use acceptance::{
    accepted_locally_at, accepted_result, records_local_decisions, AcceptedResult, LocalResult,
    Refusal,
};
pub(crate) use admission::{
    advance_start_in, bind_attempt_in, checked_grant, requires_grant, CheckedGrant,
};
pub(super) use admission::{require_explicit_start, start_request_hash};
pub(super) use consent::Consent;
pub(crate) use execution::{
    continued_after_withdrawal, exact_decision_current, withdrawal_binding, withdrawn,
    withdrawn_wait_current, LimitedAccess, LimitedCheck,
};
pub(super) use preferences::{
    clear_inapplicable, copy_defaults, project_defaults, save_choices, save_defaults,
    split_settings, SETTING as DEFAULTS_SETTING,
};
pub(crate) use progression::{PlanAuthority, PlanStep};
pub(crate) use status::{State, Status};
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
pub(crate) use terms::tests::signed;

pub(super) struct Scope {
    hash: String,
    folder: String,
    attempt: String,
    agents: Vec<Value>,
    checks: Vec<Value>,
    single: bool,
}

#[derive(Clone, Copy)]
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
        // Pending Start compares stored inputs. The scheduler checks the live branch
        // and dependency evidence together so drift holds only this task.
        let live = matches!(source, WorkspaceSource::Review(_));
        Self::assemble(
            db,
            task,
            ready_version,
            manual_start,
            live,
            || match source {
                WorkspaceSource::Review(Some(review)) => {
                    Ok((review.scope()?, Some(review.base.clone())))
                }
                WorkspaceSource::Review(None) | WorkspaceSource::PendingStart => {
                    crate::workspace::reservation::scope(db, task, manual_start)
                }
            },
        )
    }

    /// The scope as shown to a person. Every authorization reads its own through `build`.
    fn display(
        db: &Connection,
        task: &str,
        ready_version: i64,
        inspections: &mut DisplayInspections,
    ) -> Result<Self> {
        Self::assemble(db, task, ready_version, false, true, || {
            inspections.scope(db, task)
        })
    }

    fn assemble(
        db: &Connection,
        task: &str,
        ready_version: i64,
        manual_start: bool,
        live: bool,
        inspect_workspace: impl FnOnce() -> Result<(String, Option<String>)>,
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
        let (workspace, inspected_base) = inspect_workspace()?;
        if live && crate::delivery::dependencies::required(db, task)? {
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

    fn needs_preparation(&self, bundles: &BundleSet) -> bool {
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
    inspections: &mut DisplayInspections,
) -> Result<Value> {
    let mut access = access_projection(db, store, task, inspections)?;
    status::describe(db, store, &task.id, &mut access)?;
    consent::describe(db, store, task, &mut access, inspections)?;
    Ok(access)
}

fn access_projection(
    db: &Connection,
    store: &crate::store::Store,
    task: &crate::domain::TaskDto,
    inspections: &mut DisplayInspections,
) -> Result<Value> {
    let grant: Option<(String,String,Option<String>)> = db.query_row(
        "SELECT id,state,attempt_id FROM task_access_grants WHERE task_id=?1 ORDER BY rowid DESC LIMIT 1",
        [&task.id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    if let Some((id, state, attempt)) = grant {
        if matches!(state.as_str(), "active" | "queued") {
            if let Some(reason) = super::checkout_authorization_problem(db, &task.id)? {
                return Ok(json!({"state":"blocked","grant_id":id,"reason":reason}));
            }
            if let Some(attempt) = attempt {
                if terms::has_companion(db, &id)? {
                    if let Some(access) = attached(
                        db,
                        &store.compatibility_bundles,
                        &attempt,
                        WorkspaceSource::Review(None),
                        false,
                    )? {
                        return Ok(access.projection());
                    }
                } else if bound_grant(db, &attempt, false)?.is_some() {
                    return Ok(json!({"state":"active","grant_id":id}));
                }
            } else {
                let request = super::start::Request::read(db, &task.id)?;
                if let Some(checked) =
                    checked_grant(db, &store.compatibility_bundles, &task.id, request.as_ref())?
                {
                    return Ok(checked.projection());
                }
            }
            return Ok(
                json!({"state":"blocked","grant_id":id,"reason":"The task, agents or folder changed. Revoke access and review the task."}),
            );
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
    let scope = match Scope::display(db, &task.id, task.version + 1, inspections) {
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
    let checks = scope
        .checks
        .iter()
        .map(|c| {
            Ok(format!(
                "{}\nFolder {} · {} seconds",
                check_command(c)?,
                c[1],
                c[7]
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(
        json!({"state":"available","scope_hash":scope.hash,"folder":scope.folder,"agents":agents,"checks":checks}),
    )
}

// Descriptions are free text and can differ from the command the host runs.
// Keep argument boundaries visible, including whitespace and control characters.
fn check_command(check: &Value) -> Result<String> {
    Ok(match check[3].as_str() {
        Some("exact_shell") => format!("/bin/sh -lc {}", check[6]),
        Some("exact_argv" | "structured_argv") => {
            let args: Vec<String> = serde_json::from_str(check[5].as_str().unwrap_or("[]"))?;
            std::iter::once(check[4].to_string())
                .chain(args.into_iter().map(|arg| Value::String(arg).to_string()))
                .collect::<Vec<_>>()
                .join(" ")
        }
        _ => bail!("Unknown check type. Review the commands in project settings."),
    })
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
    queue_grant(db, &scope, task, version, id, &scope.hash, now)
}

fn queue_grant(
    db: &Transaction<'_>,
    scope: &Scope,
    task: &str,
    version: i64,
    id: &str,
    hash: &str,
    now: &str,
) -> Result<()> {
    db.execute("INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,folder,scope_hash,state,created_at)
                VALUES(?1,?2,?3,?4,?5,?6,'queued',?7)",
        params![id,task,version,scope.attempt,scope.folder,hash,now])?;
    Ok(())
}

pub(crate) fn has_grant(db: &Connection, task: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=?1
        AND state IN ('queued','active'))",
        [task],
        |row| row.get(0),
    )?)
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

// A current attachment removes the common dispatch hold. It does not answer
// any of the command, check, progression or automatic restart questions.
fn attached(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    source: WorkspaceSource<'_>,
    running: bool,
) -> Result<Option<LimitedAccess>> {
    none_when_stale(LimitedAccess::read(db, bundles, attempt, source, running))
}

fn attached_check(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    source: WorkspaceSource<'_>,
) -> Result<Option<LimitedCheck>> {
    none_when_stale(LimitedAccess::check(db, bundles, attempt, source))
}

fn none_when_stale<T>(inspected: Result<Option<T>>) -> Result<Option<T>> {
    match inspected {
        Ok(access) => Ok(access),
        Err(error) => match error.downcast_ref::<rusqlite::Error>() {
            None | Some(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Some(_) => Err(error),
        },
    }
}

fn active_reservation(db: &Connection, attempt: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE reserved_attempt=?1 AND state='active')",
        [attempt],
        |r| r.get(0),
    )
}

// After an Inspected workspace has been checked against the write snapshot,
// compare the current grant to the stored scope without invoking Git again.
pub(crate) fn recheck_prepared_access(
    db: &Transaction<'_>,
    bundles: &BundleSet,
    attempt: &str,
) -> Result<()> {
    if let Some(reason) = super::attempt_checkout_problem(db, attempt)? {
        bail!("{reason}")
    }
    if active_reservation(db, attempt)?
        && checked_scope(db, attempt, false, WorkspaceSource::PendingStart)?.is_none()
        && attached(db, bundles, attempt, WorkspaceSource::PendingStart, true)?.is_none()
    {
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
    // Callers asking for Full access must never receive a limited grant ID.
    if terms::has_companion(db, &id)? {
        return Ok(None);
    }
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
            scope.hash == row.3
                && scope.unsupported().is_none()
                && !terms::has_companion(db, &row.0)?,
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
    if scope.hash != hash || scope.unsupported().is_some() || terms::has_companion(db, &id)? {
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
    let acceptance = accepted_result(db)?.identity;
    let dependencies: String = db.query_row(
        &format!(
            "SELECT json_group_array(json_array(d.depends_on_task_id,d.integration_commit,
             d.integration_ref,d.verification_json,t.lifecycle,t.archived_at,
             d.integration_manifest_hash,d.verified_at,a.id,a.base_revision,{acceptance},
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
         LEFT JOIN workspace_cleanup x ON x.task_id=t.id WHERE d.task_id=?1"
        ),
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

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum CheckCoverage {
    Ordinary,
    Full,
    FullFileWait,
    Limited,
    /// The grant was withdrawn. Saved rules cannot replace an exact decision.
    ExactOnly,
    Stale,
}

pub(crate) fn selected_check_coverage(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    check: &str,
    file_wait: bool,
) -> Result<CheckCoverage> {
    if LimitedAccess::linked(db, attempt)? {
        return Ok(
            match attached_check(db, bundles, attempt, WorkspaceSource::Review(None))? {
                Some(LimitedCheck::Live(access) | LimitedCheck::Held(access)) => {
                    if access.check_grant(false, check).is_some() {
                        CheckCoverage::Limited
                    } else {
                        CheckCoverage::Ordinary
                    }
                }
                Some(LimitedCheck::Withdrawn(_)) => CheckCoverage::ExactOnly,
                None => CheckCoverage::Stale,
            },
        );
    }
    Ok(if file_wait {
        if checked_scope(db, attempt, false, WorkspaceSource::PendingStart)?.is_some() {
            CheckCoverage::FullFileWait
        } else {
            CheckCoverage::Stale
        }
    } else if authorized_in(db, attempt)? {
        CheckCoverage::Full
    } else if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants g JOIN attempts a ON a.id=g.attempt_id
         WHERE a.id=?1 AND a.status='running' AND g.state='active')",
        [attempt],
        |r| r.get::<_, bool>(0),
    )? {
        CheckCoverage::Stale
    } else {
        CheckCoverage::Ordinary
    })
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

#[derive(PartialEq)]
enum ManualBinding {
    Legacy(String),
    Limited(String),
}

fn manual_binding(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    source: WorkspaceSource<'_>,
) -> Result<Option<ManualBinding>> {
    if LimitedAccess::linked(db, attempt)? {
        return Ok(attached(db, bundles, attempt, source, false)?
            .map(|access| ManualBinding::Limited(access.binding().to_owned())));
    }
    Ok(checked_scope(db, attempt, false, source)?.map(ManualBinding::Legacy))
}

/// Check the source on a reader before a person's Continue action.
pub(crate) struct InspectedGrant<'a> {
    attempt: &'a str,
    observed: Option<(ManualBinding, crate::workspace::admission::Inspected)>,
}

impl<'a> InspectedGrant<'a> {
    pub(crate) fn read(
        db: &Transaction<'_>,
        bundles: &BundleSet,
        attempt: &'a str,
    ) -> Result<Self> {
        let observed = match manual_binding(db, bundles, attempt, WorkspaceSource::Review(None))? {
            Some(id) => Some((
                id,
                crate::workspace::admission::Inspected::read(db, attempt)?,
            )),
            None => None,
        };
        Ok(Self { attempt, observed })
    }

    pub(crate) fn manual_restart_allowed(
        &self,
        db: &Transaction<'_>,
        bundles: &BundleSet,
    ) -> Result<Option<bool>> {
        restart_eligibility(db, self.attempt, false, || {
            let Some((binding, workspace)) = &self.observed else {
                return Ok(false);
            };
            let current = manual_binding(db, bundles, self.attempt, WorkspaceSource::PendingStart)?;
            if current.as_ref() != Some(binding) {
                return Ok(false);
            }
            workspace.recheck(db)?;
            Ok(true)
        })
    }
}

/// The restart owner additionally checks controls, session identity, workspace
/// readiness and the service's auto-resume preference. Its own recovery hold
/// must not be mistaken for a change to the task's scope.
pub(crate) fn restart_allowed_in(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    automatic: bool,
) -> Result<Option<bool>> {
    restart_eligibility(db, attempt, automatic, || {
        if automatic {
            return Ok(bound_grant(db, attempt, false)?.is_some()
                || resumes_with_local_decision(db, bundles, attempt)?);
        }
        Ok(manual_binding(db, bundles, attempt, WorkspaceSource::Review(None))?.is_some())
    })
}

fn resumes_with_local_decision(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
) -> Result<bool> {
    // The saved binding rules out other limited grants before Git is inspected.
    for source in [WorkspaceSource::PendingStart, WorkspaceSource::Review(None)] {
        if !attached(db, bundles, attempt, source, false)?
            .is_some_and(|access| access.resumes_automatically())
        {
            return Ok(false);
        }
    }
    Ok(true)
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
        None if LimitedAccess::linked(db, attempt)? => Some(false),
        None => None,
        Some("active") => Some(check_active()?),
        Some("revoked") => Some(!automatic),
        Some(_) => Some(false),
    })
}

/// Explain how to work on this task without modifying a provider's profile
/// or carrying an earlier permission into a retained agent's next turn.
pub(crate) fn add_task_guidance(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    task: &mut Value,
) -> Result<()> {
    let unattended = authorized_in(db, attempt)?
        || attached(db, bundles, attempt, WorkspaceSource::PendingStart, true)?
            .is_some_and(|access| access.resumes_automatically());
    if unattended {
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
fn blocked_in(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    check: AccessCheck,
) -> Result<bool> {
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
    let row: Option<(String, String, bool, bool)> = db.query_row(
        "SELECT g.id,g.state,t.attention IN ('paused','pause_requested','restart_parked','resume_failed')
            OR EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1 AND kind IN ('pause_now','cancel')
                    AND state NOT IN ('rejected','finished','cancelled','superseded')),
            EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND status='workspace_reserved')
         FROM task_access_grants g JOIN tasks t ON t.id=g.task_id WHERE g.attempt_id=?1",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    let Some((id, state, pausing, reserved)) = row else {
        return LimitedAccess::linked(db, attempt);
    };
    let publishing = matches!(check, AccessCheck::Dispatch);
    Ok(match state.as_str() {
        "active" if pausing => true,
        "active" if terms::has_companion(db, &id)? => {
            let source = if matches!(check, AccessCheck::DesktopPoll) {
                WorkspaceSource::PendingStart
            } else {
                WorkspaceSource::Review(None)
            };
            // A recorded check wait is current evidence, not a changed grant.
            attached(db, bundles, attempt, source, !(publishing && reserved))?.is_none()
                && (publishing
                    || !matches!(
                        attached_check(db, bundles, attempt, source)?,
                        Some(LimitedCheck::Held(_))
                    ))
        }
        "active" if matches!(check, AccessCheck::DesktopPoll) => {
            match checked_scope(db, attempt, false, WorkspaceSource::PendingStart) {
                Ok(grant) => grant.is_none(),
                Err(error) if error.is::<rusqlite::Error>() => return Err(error),
                Err(_) => true,
            }
        }
        "active" => bound_grant(db, attempt, false)?.is_none(),
        "revoked" => publishing || pausing,
        _ if terms::has_companion(db, &id)? => true,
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

pub(crate) fn dispatch_allowed_in(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
) -> Result<bool> {
    Ok(!blocked_in(db, bundles, attempt, AccessCheck::Dispatch)?)
}

pub(crate) fn can_advance_in(db: &Connection, bundles: &BundleSet, attempt: &str) -> Result<bool> {
    Ok(!blocked_in(db, bundles, attempt, AccessCheck::Advance)?)
}

// Polls report blockers only. Selecting work requires the live grant and branch checks.
pub(crate) fn poll_blocked_in(db: &Connection, bundles: &BundleSet, attempt: &str) -> Result<bool> {
    blocked_in(db, bundles, attempt, AccessCheck::DesktopPoll)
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
pub(crate) fn pause_evidence(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
) -> Result<PauseEvidence> {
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
    if terms::has_companion(db, &id)? {
        if let Some(current) = attached(db, bundles, attempt, WorkspaceSource::PendingStart, true)?
        {
            return Ok(PauseEvidence::RequiresInspection {
                access: current.binding().to_owned(),
                workspace,
            });
        }
        return Ok(PauseEvidence::InvalidScope {
            scope: Scope::build(db, &task, version, false, WorkspaceSource::PendingStart)?.hash,
            workspace,
        });
    }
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
    // The execution grant expires at review. A pending local decision outlives it.
    if let Some(withdrawn) = LocalResult::withdraw(db, id, task, version, grant)? {
        return Ok(withdrawn);
    }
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

#[cfg(test)]
mod display_tests {
    use super::*;
    use crate::domain::{TaskAccessChoices, TaskAccessCommands};
    use crate::store::Store;
    use crate::workspace::{branch, inspect_for_registration};
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    const COVERED: TaskAccessCommands = TaskAccessCommands::Covered;

    fn git(repo: &Path, args: &[&str]) -> Result<()> {
        let status = std::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(repo)
            .args(args)
            .status()?;
        anyhow::ensure!(status.success(), "git {args:?}");
        Ok(())
    }

    fn commit(repo: &Path, file: &str) -> Result<()> {
        std::fs::write(repo.join(file), file)?;
        git(repo, &["add", file])?;
        git(repo, &["commit", "-qm", file])
    }

    fn drafts(tasks: &[(&str, &str)]) -> Result<(PathBuf, Store)> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(format!("agentpane-display-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("state"))?;
        std::fs::create_dir_all(root.join("artifacts/worktrees"))?;
        let store = Store::open(&root.join("state/agentpane.sqlite3"))?;
        let db = store.lock()?;
        let (definition, _) = crate::workflow::ensure_single_agent_definition(&db, "2026-01-01")?;
        let choices = serde_json::to_string(&TaskAccessChoices {
            commands: COVERED,
            ..Default::default()
        })?;
        for (project, task) in tasks {
            let path = root.join(project);
            if !path.exists() {
                std::fs::create_dir(&path)?;
                git(&path, &["init", "-q", "-b", "main"])?;
                git(&path, &["config", "user.name", "Fixture"])?;
                git(&path, &["config", "user.email", "fixture@example.invalid"])?;
                commit(&path, "tracked.txt")?;
                let repo = inspect_for_registration(&path)?;
                db.execute(
                    "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                     VALUES(?1,?1,?2,?3,?4,'2026-01-01','2026-01-01')",
                    params![project, path.to_str(), repo.identity, repo.head],
                )?;
                branch::register(&db, project, branch::registration_input(&repo)?)?;
            }
            db.execute(
                "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                 VALUES(?1,?2,?1,'backlog','2026-01-01','2026-01-01')",
                [task, project],
            )?;
            db.execute(
                "INSERT INTO task_workflow_selections(task_id,family,definition_id,workspace_mode,selection_revision,
                     selection_hash,admission_state,created_at,updated_at)
                 VALUES(?1,'single_agent',?2,'isolated_worktree',1,'hash','draft','2026-01-01','2026-01-01')",
                params![task, definition],
            )?;
            db.execute(
                "INSERT INTO task_access_choices(task_id,choices_json) VALUES(?1,?2)",
                params![task, choices],
            )?;
            let head = inspect_for_registration(&path)?.head;
            branch::record(&db, task, "main", &head)?;
        }
        drop(db);
        Ok((root, store))
    }

    fn check(db: &Connection, task: &str, shared: &mut DisplayInspections) -> Option<Scope> {
        let fields = |scope: &Result<Scope>| match scope {
            Ok(s) => Ok(json!([s.hash, s.folder, s.attempt, s.agents, s.checks])),
            Err(error) => Err(error.to_string()),
        };
        let shown = Scope::display(db, task, 2, shared);
        assert_eq!(fields(&shown), fields(&Scope::load(db, task, 2)), "{task}");
        shown.ok()
    }

    #[test]
    fn displayed_drafts_share_one_inspection_per_project() -> Result<()> {
        let tasks = [("p", "p1"), ("q", "q1"), ("p", "p2"), ("q", "q2")];
        let (root, store) = drafts(&tasks)?;
        let db = store.lock()?;
        let bundles = BundleSet::embedded();
        let choices = TaskAccessChoices {
            commands: COVERED,
            ..Default::default()
        };
        let mut shared = DisplayInspections::default();
        let mut distinct = BTreeSet::new();
        for (_, task) in tasks {
            let mut shown = check(&db, task, &mut shared).context("The draft was refused")?;
            let mut full = Scope::load(&db, task, 2)?;
            for scope in [&mut shown, &mut full] {
                scope.agents = vec![
                    json!({"provider":"claude","role":"single_agent","version":"2.1.351 (Claude Code)"}),
                ];
            }
            let terms = |scope: &Scope| terms::Terms::review(&db, &bundles, task, scope, choices);
            let reviewed = terms(&shown)?.scope_hash;
            assert_eq!(reviewed, terms(&full)?.scope_hash);
            distinct.extend([shown.hash, shown.folder, reviewed]);
        }
        assert_eq!((shared.observed, distinct.len()), (2, 12));
        let mut next = DisplayInspections::default();
        check(&db, "p1", &mut next);
        assert_eq!(next.observed, 1);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn displayed_drafts_inspect_again_when_their_evidence_differs() -> Result<()> {
        let (root, store) = drafts(&[("p", "a"), ("p", "b"), ("p", "c"), ("q", "d"), ("q", "e")])?;
        let (p, q) = (root.join("p"), root.join("q"));
        git(&p, &["branch", &branch::task_name("b")])?;
        let state = crate::workflow::state_with_chat(&store, Some((Ok(()), &[])))?.0;
        let db = store.lock()?;
        assert_eq!(state.tasks.len(), 5);
        for task in &state.tasks {
            let alone = projection(&db, &store, task, &mut DisplayInspections::default())?;
            assert_eq!(task.task_access, alone);
            let expected = if task.id == "b" {
                "unavailable"
            } else {
                "needs_preparation"
            };
            assert_eq!(alone["consent"]["state"], expected, "{}", task.id);
        }

        let mut shared = DisplayInspections::default();
        assert!(check(&db, "a", &mut shared).is_some());
        assert!(check(&db, "b", &mut shared).is_none());
        assert_eq!(shared.observed, 1);
        git(&p, &["branch", "other"])?;
        let head = inspect_for_registration(&p)?.head;
        branch::record(&db, "c", "other", &head)?;
        assert!(check(&db, "c", &mut shared).is_some());
        assert_eq!(shared.observed, 2);
        commit(&p, "later.txt")?;
        assert!(check(&db, "a", &mut shared).is_some());
        assert_eq!(shared.observed, 3);
        db.execute("UPDATE tasks SET attention='blocked' WHERE id='a'", [])?;
        assert!(check(&db, "a", &mut shared).is_some());
        assert_eq!(shared.observed, 3);

        std::fs::write(q.join("AGENTS.md"), "Local guide")?;
        for task in ["d", "e"] {
            check(&db, task, &mut shared);
        }
        assert_eq!(shared.observed, 5);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
