use crate::domain::{
    DecisionActionBinding, DecisionControlPolicy, DecisionDisposition, DecisionEvidenceState,
    DecisionExplanation, DecisionNextAction, DecisionObservedRevision, DecisionOwner,
    DecisionOwnership, DecisionPrerequisite, DecisionSubject, OperationResult, StartRequestDto,
    DECISION_SCHEMA_V1,
};
use crate::store::Store;
use crate::workflow::{start, task_access};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) mod run_controls;
mod successor;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DispatchPlan {
    pub task_id: String,
    pub attempt_id: String,
    pub project_id: String,
    pub repository_identity: String,
    pub repository_path: PathBuf,
    pub base_revision: String,
    pub workspace_id: String,
    pub workspace_path: PathBuf,
    pub state: String,
    pub single_step: bool,
}

#[derive(Clone)]
pub struct Scheduler {
    store: Store,
    worktrees: PathBuf,
    runtime: Option<RuntimeAdmission>,
    pending_adds: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<PendingAdd>>>,
    pub(crate) folders: std::sync::Arc<crate::chat::FolderChecks>,
}

struct PendingAdd {
    plan: DispatchPlan,
    binding: String,
    recovery_only: bool,
}

#[derive(Clone)]
struct RuntimeAdmission {
    hooks: crate::providers::HookAssets,
    role_socket: PathBuf,
    executable: PathBuf,
    compatibility_bundles: std::sync::Arc<crate::provider_compatibility::BundleSet>,
}

#[derive(Clone)]
struct ReadyTask {
    task_id: String,
    project_id: String,
    repository_identity: String,
    repository_path: String,
    base_revision: String,
    single_step: bool,
    has_task_access: bool,
    start: Option<start::Request>,
    task_version: i64,
    project_version: i64,
    queue_paused: bool,
    controls_enabled: bool,
}

impl ReadyTask {
    fn explicit_start(&self) -> Option<(String, String)> {
        self.start
            .as_ref()
            .filter(|_| !self.has_task_access)
            .map(|request| (self.task_id.clone(), request.id.clone()))
    }
}

#[derive(Clone, Copy)]
enum SchedulerMutation {
    None,
    NeedsInput,
    BacklogNeedsInput,
    QueuedCapacity,
    Blocked,
}

struct SchedulerEvaluation {
    task: ReadyTask,
    decision: DecisionExplanation,
    mutation: SchedulerMutation,
    eligible: bool,
}

pub(crate) struct SchedulerClaimOutcome {
    pub plan: Option<DispatchPlan>,
    pub decision: Option<DecisionExplanation>,
}

pub(crate) fn read_only_decisions(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    cleanup: &crate::workspace::cleanup::Runtime,
) -> Result<(Vec<DecisionExplanation>, Vec<StartRequestDto>)> {
    let generation = cleanup.generation()?;
    let (global_active, active_claims) = scheduler_capacity(connection)?;
    let mut decisions = Vec::new();
    let mut starts = Vec::new();
    for task in load_ready_tasks(connection)? {
        let SchedulerEvaluation {
            task, mut decision, ..
        } = evaluate_ready_task(
            connection,
            bundles,
            cleanup,
            None,
            global_active,
            &active_claims,
            task,
        )?;
        if decision.reason_code == "scheduler.awaiting_admission" {
            if let Some(recorded) = recorded_admission_hold(connection, &task.task_id)? {
                if task.start.is_none() || recorded.disposition == DecisionDisposition::Held {
                    decision = recorded;
                }
            }
        }
        if let Some(request) = task.start {
            let reason = decision
                .primary_blocker
                .as_ref()
                .and_then(|blocker| blocker.message.as_deref())
                .filter(|message| !message.trim().is_empty())
                .unwrap_or("Start requested. Waiting for AgentPane to check the task and reserve a workspace.");
            starts.push(StartRequestDto {
                task_id: task.task_id,
                start_id: request.id,
                version: task.task_version,
                reason: reason.to_owned(),
            });
        }
        decisions.push(decision);
    }
    if generation != cleanup.generation()? {
        bail!("Cleanup changed. Refresh the task queue.")
    }
    Ok((decisions, starts))
}

/// The scheduler's last recorded hold for a Ready task that it has marked for
/// attention, while the task is unchanged since. Runtime-only admission checks
/// are explained this way instead of being reported as merely queued.
fn recorded_admission_hold(
    connection: &Connection,
    task_id: &str,
) -> Result<Option<DecisionExplanation>> {
    let recorded: Option<(String, i64)> = connection
        .query_row(
            "SELECT e.detail_json,t.version FROM audit_events e JOIN tasks t ON t.id=e.entity_id
             WHERE e.event_code='decision.explanation.changed' AND e.entity_kind='task'
               AND e.entity_id=?1 AND t.attention NOT IN ('none','run_next_requested')
             ORDER BY e.rowid DESC LIMIT 1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((detail, version)) = recorded else {
        return Ok(None);
    };
    let explanation = serde_json::from_str::<serde_json::Value>(&detail)?
        .get("explanation")
        .cloned()
        .and_then(|value| serde_json::from_value::<DecisionExplanation>(value).ok());
    Ok(explanation.filter(|explanation| {
        explanation.reason_code.starts_with("scheduler.")
            && explanation.disposition != DecisionDisposition::Ready
            && !is_run_control_hold(&explanation.reason_code)
            && !matches!(
                explanation.reason_code.as_str(),
                "scheduler.global_capacity_full" | "scheduler.manager_capacity_full"
            )
            && explanation.observed_revision.task_version == Some(version)
    }))
}

fn is_run_control_hold(reason: &str) -> bool {
    matches!(
        reason,
        "scheduler.run_paused"
            | "scheduler.start_limit"
            | "scheduler.failure_limit"
            | "scheduler.project_capacity_full"
    )
}

fn scheduler_capacity(connection: &Connection) -> Result<(i64, Vec<serde_json::Value>)> {
    let active_claims = {
        let mut statement = connection.prepare(
            "SELECT id,task_id,attempt_id,repository_identity,state FROM occupied_claims
             WHERE state IN ('reserved','launching','running','unknown','stopping')
             ORDER BY created_at,id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok(serde_json::json!({
                    "claim_id": row.get::<_, String>(0)?,
                    "task_id": row.get::<_, String>(1)?,
                    "attempt_id": row.get::<_, String>(2)?,
                    "repository_identity": row.get::<_, String>(3)?,
                    "state": row.get::<_, String>(4)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let task_active = i64::try_from(active_claims.len())?;
    Ok((task_active, active_claims))
}

fn load_ready_tasks(connection: &Connection) -> Result<Vec<ReadyTask>> {
    // Keep explicit requests first. New projects join the rotation at creation
    // so a stream of arrivals cannot outrank a project already waiting its turn.
    let mut statement = connection.prepare(
        "SELECT t.id,p.id,p.repository_identity,p.repository_path,p.base_revision,
                t.attention='run_next_requested',t.version,p.version,p.queue_paused,
                EXISTS(SELECT 1 FROM task_access_grants
                    WHERE task_id=t.id AND state IN ('queued','active')),
                controls.started_at IS NOT NULL,request.start_id,request.version,request.scope_hash,request.branch
         FROM tasks t JOIN projects p ON p.id=t.project_id
         LEFT JOIN task_start_requests request ON request.task_id=t.id
         LEFT JOIN scheduler_projects sp ON sp.project_id=p.id
         LEFT JOIN project_run_controls controls ON controls.project_id=p.id
         WHERE t.lifecycle='ready' AND t.archived_at IS NULL
         ORDER BY request.start_id IS NULL,request.rowid,
                  COALESCE(sp.last_claimed_at,CASE
                    WHEN p.created_at>(SELECT min(last_claimed_at) FROM scheduler_projects)
                    THEN p.created_at ELSE '' END),
                  t.priority DESC,t.manual_order,t.created_at,t.rowid",
    )?;
    let tasks = statement
        .query_map([], |row| {
            Ok(ReadyTask {
                task_id: row.get(0)?,
                project_id: row.get(1)?,
                repository_identity: row.get(2)?,
                repository_path: row.get(3)?,
                base_revision: row.get(4)?,
                single_step: row.get(5)?,
                task_version: row.get(6)?,
                project_version: row.get(7)?,
                queue_paused: row.get(8)?,
                has_task_access: row.get(9)?,
                controls_enabled: row.get(10)?,
                start: match row.get(11)? {
                    Some(id) => Some(start::Request {
                        id,
                        version: row.get(12)?,
                        scope_hash: row.get(13)?,
                        branch: row.get(14)?,
                    }),
                    None => None,
                },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(tasks)
}

// A failed prerequisite at the front of the original-folder queue must not
// let a later task jump ahead, even on a subsequent scheduler tick or restart.
fn original_queue_predecessor(
    connection: &Connection,
    task: &ReadyTask,
) -> Result<Option<(String, String)>> {
    if crate::workflow::task_workspace_mode(connection, &task.task_id)?
        != crate::domain::WorkspaceMode::MainCheckout
    {
        return Ok(None);
    }
    let first: (String,String) = connection.query_row(
        "SELECT t.id,t.title FROM tasks t
         JOIN task_workflow_selections s ON s.task_id=t.id
         WHERE t.project_id=?1 AND s.workspace_mode='main_checkout' AND t.archived_at IS NULL
           AND (t.lifecycle IN ('ready','ending') OR (t.lifecycle='backlog' AND t.attention='needs_input'
                AND EXISTS (SELECT 1 FROM operation_receipts r WHERE r.actor_key='human_control'
                    AND r.operation_kind='human_command' AND json_extract(r.result_json,'$.entity_id')=t.id
                    AND json_type(r.result_json,'$.detail.checkout_authorization')='object')))
         ORDER BY t.priority DESC,t.manual_order,t.created_at,t.rowid LIMIT 1",
        params![task.project_id], |row| Ok((row.get(0)?,row.get(1)?))
    )?;
    Ok((first.0 != task.task_id).then_some(first))
}

fn cleanup_wait(task: &ReadyTask) -> SchedulerEvaluation {
    blocked_scheduler_evaluation(
        task,
        "scheduler.cleanup_in_progress",
        DecisionEvidenceState::Pending,
        DecisionOwner::Service,
        serde_json::json!({"task_id":task.task_id}),
        Some(crate::workspace::cleanup::WAIT.into()),
        Vec::new(),
        SchedulerMutation::None,
        None,
        Vec::new(),
    )
}

fn evaluate_ready_task(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    cleanup: &crate::workspace::cleanup::Runtime,
    runtime: Option<&RuntimeAdmission>,
    global_active: i64,
    active_claims: &[serde_json::Value],
    mut task: ReadyTask,
) -> Result<SchedulerEvaluation> {
    if cleanup.removing(&task.repository_identity)? {
        return Ok(cleanup_wait(&task));
    }
    let task_runtime = runtime.map(|runtime| crate::trip::CapabilityRuntime {
        hooks: runtime.hooks.clone(),
        role_socket: runtime.role_socket.clone(),
        executable: runtime.executable.clone(),
        compatibility_bundles: runtime.compatibility_bundles.clone(),
    });
    let mut prerequisites = Vec::new();
    if let Some(request) = &task.start {
        if start::restore_held(connection)? {
            return Ok(blocked_scheduler_evaluation(
                &task,
                "scheduler.restore_hold",
                DecisionEvidenceState::Pending,
                DecisionOwner::Human,
                serde_json::json!({"task_id":task.task_id}),
                Some(
                    "Review the restored workspace and release the recovery hold before starting."
                        .into(),
                ),
                prerequisites,
                SchedulerMutation::None,
                None,
                Vec::new(),
            ));
        }
        if !request.current(connection, &task.task_id, task.task_version)? {
            let returned =
                crate::workspace::branch::returned_parent(connection, &task.task_id)?.is_some();
            return Ok(blocked_scheduler_evaluation(
                &task,
                "scheduler.start_stale",
                DecisionEvidenceState::Stale,
                DecisionOwner::Human,
                serde_json::json!({"task_id":task.task_id}),
                Some(if returned {
                    "Withdraw Start and check the retained task copy, starting branch and task settings.".into()
                } else {
                    "The task, agents, checks or folder changed. Review the task before starting again.".into()
                }),
                prerequisites,
                SchedulerMutation::BacklogNeedsInput,
                None,
                Vec::new(),
            ));
        }
    }
    if task.has_task_access
        && (task.single_step
            || task_access::queue_authorized_in(connection, &task.task_id)? != Some(true))
    {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.task_access_stale",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"task_id":task.task_id}),
            Some("Full access no longer matches this task. Revoke access and review the task settings before starting.".into()),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    if crate::workflow::task_workspace_mode(connection, &task.task_id)?
        == crate::domain::WorkspaceMode::MainCheckout
        && connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_project_leases WHERE project_id=?1)",
            [&task.project_id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.chat_folder",
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"project_id":task.project_id}),
            Some("Close the chat using this Original folder before starting work.".into()),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    if let Some((id, title)) = original_queue_predecessor(connection, &task)? {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.original_queue_wait",
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"task_id":id}),
            Some(format!(
                "Waiting for “{title}”, which is ahead in the original folder queue."
            )),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    if let Err(error) = crate::knowledge::task_knowledge_confirmation_in(connection, &task.task_id)
    {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.knowledge_hold",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"remedy":"preview_and_confirm_task_knowledge"}),
            Some(format!(
                "Review the task's selected knowledge and confirm a current preview: {error}"
            )),
            prerequisites,
            SchedulerMutation::NeedsInput,
            None,
            Vec::new(),
        ));
    }
    if crate::workflow::task_workspace_mode(connection, &task.task_id)?
        == crate::domain::WorkspaceMode::MainCheckout
        && crate::workflow::require_workspace_execution_supported(connection, &task.task_id)
            .is_err()
    {
        let authorization =
            crate::workflow::checkout_authorization_problem(connection, &task.task_id)
                .unwrap_or_else(|error| Some(format!("{error:#}")));
        let (reason_code, state, owner, mutation, message) = match authorization {
            Some(reason) => (
                "scheduler.checkout_authorization_stale",
                DecisionEvidenceState::Stale,
                DecisionOwner::Human,
                SchedulerMutation::BacklogNeedsInput,
                reason,
            ),
            None => (
                "scheduler.main_checkout_pending",
                DecisionEvidenceState::Pending,
                DecisionOwner::Service,
                SchedulerMutation::None,
                "Verify this Main checkout's native permissions before starting it; worktree proof does not authorize its changed policy.".into(),
            ),
        };
        return Ok(blocked_scheduler_evaluation(
            &task,
            reason_code,
            state,
            owner,
            serde_json::json!({"workspace_mode":"main_checkout"}),
            Some(message),
            prerequisites,
            mutation,
            None,
            Vec::new(),
        ));
    }
    if task.controls_enabled {
        let controls = run_controls::load(connection, &task.project_id)?;
        let automatic = task.start.is_none()
            && !task.single_step
            && (!task.queue_paused || task.has_task_access);
        if let Some((reason, owner)) = run_controls::hold(&controls, automatic) {
            let mut evidence = serde_json::to_value(controls)?;
            if reason == "scheduler.project_capacity_full" {
                evidence["claims"] = active_claims
                    .iter()
                    .filter(|claim| claim["repository_identity"] == task.repository_identity)
                    .cloned()
                    .collect();
            }
            return Ok(blocked_scheduler_evaluation(
                &task,
                reason,
                DecisionEvidenceState::Pending,
                owner,
                evidence,
                (reason == "scheduler.project_capacity_full").then(||
                    "The automatic run is at its active task limit. Wait for a place or review the run settings.".into()),
                prerequisites,
                SchedulerMutation::None,
                None,
                Vec::new(),
            ));
        }
    }
    let (global_limit, project_limit, project_active): (i64,i64,i64) = connection.query_row(
        "SELECT global_limit,coalesce((SELECT task_limit FROM project_capacity WHERE project_id=?1),2),
         (SELECT count(*) FROM occupied_claims c JOIN tasks t ON t.id=c.task_id WHERE t.project_id=?1)
         FROM task_capacity", [&task.project_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    if global_active >= global_limit {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.global_capacity_full",
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"active":global_active,"limit":global_limit,"claims":active_claims}),
            Some("All app task places are occupied. Wait for a task to finish or park.".into()),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.global_capacity_available",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"active":global_active,"limit":global_limit}),
        None,
    ));
    if project_active >= project_limit {
        let claims: Vec<_> = active_claims
            .iter()
            .filter(|c| c["repository_identity"] == task.repository_identity)
            .collect();
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.project_capacity_full",
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"active":project_active,"limit":project_limit,"claims":claims}),
            Some("All project task places are occupied. Wait for a task to finish or park.".into()),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    if task.queue_paused && !task.single_step && !task.has_task_access && task.start.is_none() {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.queue_paused",
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"queue_paused":true,"run_next_requested":false}),
            None,
            prerequisites,
            SchedulerMutation::None,
            Some(DecisionNextAction {
                operation: "set_queue_paused".into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: DecisionActionBinding {
                    project_id: Some(task.project_id.clone()),
                    expected_project_version: Some(task.project_version),
                    desired_queue_paused: Some(false),
                    ..DecisionActionBinding::default()
                },
                accounting_note: None,
            }),
            vec!["set_queue_paused".into(), "run_next".into()],
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.queue_admission",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Human,
        serde_json::json!({
            "queue_paused":task.queue_paused,
            "run_next_requested":task.single_step,
            "start_requested":task.start.is_some(),
            "task_access":task.has_task_access,
        }),
        None,
    ));
    let delivery_pending:bool=connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity=?1 OR repository_identity IS NULL)",
        params![task.repository_identity], |row| row.get(0))?;
    if delivery_pending {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.delivery_pending",
            DecisionEvidenceState::Pending,
            DecisionOwner::Human,
            serde_json::json!({"project_id":task.project_id}),
            Some(
                "Resolve the pending publication or merge in delivery recovery before starting this task.".into(),
            ),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    let repository_claim: Option<(String, String, String, String, String, i64)> = connection
        .query_row(
            "SELECT claim.id,claim.task_id,claim.attempt_id,claim.state,owner.project_id,owner.version
             FROM claims claim JOIN tasks owner ON owner.id=claim.task_id
             WHERE claim.repository_identity=?1
               AND claim.state IN ('reserved','launching','running','unknown','stopping')
               AND (?4 OR NOT EXISTS(SELECT 1 FROM parked_claims WHERE id=claim.id))
               AND (?2=0 OR claim.state!='running' OR claim.task_id=?3 OR NOT EXISTS (
                   SELECT 1 FROM workspaces w WHERE w.attempt_id=claim.attempt_id
                   AND (claim.separate_workspace IS NOT NULL OR w.path=?5)
                   AND w.repository_identity=claim.repository_identity AND w.state='ready'))
             ORDER BY claim.created_at,claim.id LIMIT 1",
            params![task.repository_identity, crate::workflow::task_allows_parallel(connection,&task.task_id)?, task.task_id,
                crate::workflow::task_workspace_mode(connection,&task.task_id)? == crate::domain::WorkspaceMode::MainCheckout,
                task.repository_path],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    if let Some((claim_id, owner_task, owner_attempt, state, owner_project, owner_version)) =
        repository_claim
    {
        let mut evaluation = blocked_scheduler_evaluation(
            &task,
            "scheduler.repository_claim_active",
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({
                "claim_id":claim_id,
                "task_id":owner_task,
                "attempt_id":owner_attempt,
                "project_id":owner_project,
                "state":state,
            }),
            Some("Wait for the repository owner to finish. Run alone needs an idle project and Original requires exclusive access.".into()),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        );
        evaluation.decision.ownership.binding.claim_id = Some(claim_id);
        evaluation.decision.ownership.binding.project_id = Some(owner_project);
        evaluation.decision.ownership.binding.task_id = Some(owner_task);
        evaluation.decision.ownership.binding.attempt_id = Some(owner_attempt);
        evaluation.decision.ownership.binding.expected_task_version = Some(owner_version);
        return Ok(evaluation);
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.repository_available",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"repository_identity":task.repository_identity.clone()}),
        None,
    ));
    let incomplete_dependency: Option<(String, String, String, i64)> = connection
        .query_row(
            "SELECT parent.id,CASE WHEN EXISTS(SELECT 1 FROM task_ends WHERE task_id=parent.id AND phase='ended') THEN 'ended' ELSE parent.lifecycle END,parent.project_id,parent.version
             FROM task_dependencies dependency
             JOIN tasks parent ON parent.id=dependency.depends_on_task_id
             WHERE dependency.task_id=?1 AND parent.lifecycle!='done'
             ORDER BY parent.id LIMIT 1",
            params![task.task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    if let Some((dependency_id, lifecycle, dependency_project, dependency_version)) =
        incomplete_dependency
    {
        let mut evaluation = blocked_scheduler_evaluation(
            &task,
            if lifecycle == "ended" {
                "scheduler.dependency_ended"
            } else {
                "scheduler.dependency_incomplete"
            },
            DecisionEvidenceState::Pending,
            DecisionOwner::External,
            serde_json::json!({
                "project_id":dependency_project,
                "task_id":dependency_id,
                "lifecycle":lifecycle,
            }),
            None,
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        );
        evaluation.decision.ownership.binding.project_id = Some(dependency_project);
        evaluation.decision.ownership.binding.task_id = Some(dependency_id);
        evaluation.decision.ownership.binding.expected_task_version = Some(dependency_version);
        return Ok(evaluation);
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.dependencies_complete",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::External,
        serde_json::json!({"task_id":task.task_id.clone()}),
        None,
    ));
    if runtime.is_some() {
        let selected = crate::workspace::reservation::selected_base(connection, &task.task_id)
            .and_then(|base| {
                if let Some(tip) = &base {
                    if (task.has_task_access
                        || task.start.is_some()
                        || tip != &task.base_revision
                        || crate::delivery::dependencies::required(connection, &task.task_id)?)
                        && connection.query_row(
                            "SELECT EXISTS(SELECT 1 FROM task_dependencies WHERE task_id=?1)",
                            [&task.task_id],
                            |r| r.get::<_, bool>(0),
                        )?
                    {
                        let repo = crate::workspace::inspect_for_registration(Path::new(
                            &task.repository_path,
                        ))?;
                        Scheduler::validate_dependencies(
                            connection,
                            &task.task_id,
                            &repo,
                            tip,
                            false,
                        )?;
                    }
                }
                Ok(base)
            });
        match selected {
            Ok(Some(base)) => task.base_revision = base,
            Ok(None) => {}
            Err(error)
                if task.start.is_some()
                    && error
                        .downcast_ref::<rusqlite::Error>()
                        .is_some_and(|e| !matches!(e, rusqlite::Error::QueryReturnedNoRows)) =>
            {
                return Err(error);
            }
            Err(error) => {
                return Ok(blocked_scheduler_evaluation(
                    &task,
                    "scheduler.start_baseline_stale",
                    DecisionEvidenceState::Stale,
                    DecisionOwner::Human,
                    serde_json::json!({"project_id":task.project_id}),
                    Some(error.to_string()),
                    prerequisites,
                    SchedulerMutation::BacklogNeedsInput,
                    None,
                    Vec::new(),
                ))
            }
        }
    }
    if let (Some(_), Some(request)) = (runtime, &task.start) {
        let problem = match start::reviewed_branch(connection, &task.project_id, &task.task_id) {
            Ok(branch) if branch == request.branch => None,
            Ok(_) => {
                Some("The project branch changed. Review the task before starting again.".into())
            }
            Err(error) => Some(format!("Could not confirm the project folder. {error:#}")),
        };
        if let Some(problem) = problem {
            return Ok(blocked_scheduler_evaluation(
                &task,
                "scheduler.start_baseline_stale",
                DecisionEvidenceState::Stale,
                DecisionOwner::Human,
                serde_json::json!({"project_id":task.project_id,"base_revision":task.base_revision}),
                Some(problem),
                prerequisites,
                SchedulerMutation::BacklogNeedsInput,
                None,
                Vec::new(),
            ));
        }
    }
    if let Err(error) = crate::workflow::validate_ready_scope(connection, &task.task_id) {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.task_scope_incomplete",
            DecisionEvidenceState::Missing,
            DecisionOwner::Human,
            serde_json::json!({"task_id":task.task_id}),
            Some(error.to_string()),
            prerequisites,
            SchedulerMutation::BacklogNeedsInput,
            None,
            Vec::new(),
        ));
    }
    if crate::workflow::task_family(connection, &task.task_id)?
        == crate::domain::WorkflowFamily::SingleAgent
    {
        return evaluate_single_agent_ready_task(
            connection,
            bundles,
            runtime.is_some(),
            task,
            prerequisites,
        );
    }
    if let Err(error) =
        crate::trip::require_project_ready(connection, &task.project_id).and_then(|()| {
            crate::workflow::project_setup::require_trip_choice(
                connection,
                &task.project_id,
                &task.task_id,
            )
        })
    {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.project_readiness_stale",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"project_id":task.project_id.clone()}),
            Some(format!("{error:#}")),
            prerequisites,
            SchedulerMutation::NeedsInput,
            Some(DecisionNextAction {
                operation: "inspect_project".into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: DecisionActionBinding {
                    project_id: Some(task.project_id.clone()),
                    ..DecisionActionBinding::default()
                },
                accounting_note: None,
            }),
            vec!["inspect_project".into()],
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.project_ready",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Human,
        serde_json::json!({"project_id":task.project_id.clone()}),
        None,
    ));
    // Checked again inside the claim transaction, where the folder's current
    // commit is also compared, so a change after Queue task cannot start work
    // that workspace preparation would refuse.
    let start_baseline = crate::trip::task_baseline_problem(
        connection,
        &task.project_id,
        &task.task_id,
        runtime.is_some(),
    )
    .unwrap_or_else(|error| {
        Some(format!(
            "AgentPane could not check the project's workflow files: {error:#}"
        ))
    });
    if let Some(problem) = start_baseline {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.start_baseline_stale",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({
                "project_id":task.project_id.clone(),
                "base_revision":task.base_revision.clone(),
            }),
            Some(problem),
            prerequisites,
            SchedulerMutation::NeedsInput,
            Some(DecisionNextAction {
                operation: "inspect_project".into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: DecisionActionBinding {
                    project_id: Some(task.project_id.clone()),
                    ..DecisionActionBinding::default()
                },
                accounting_note: None,
            }),
            vec!["inspect_project".into()],
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.start_baseline_current",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Human,
        serde_json::json!({
            "project_id":task.project_id.clone(),
            "base_revision":task.base_revision.clone(),
        }),
        None,
    ));
    if let Err(error) = crate::recipes::require_binding_current(connection, &task.task_id) {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.recipe_pin_stale",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"task_id":task.task_id.clone()}),
            Some(error.to_string()),
            prerequisites,
            SchedulerMutation::NeedsInput,
            Some(DecisionNextAction {
                operation: "inspect_project".into(),
                enabled: true,
                owner: DecisionOwner::Human,
                binding: DecisionActionBinding {
                    project_id: Some(task.project_id.clone()),
                    ..DecisionActionBinding::default()
                },
                accounting_note: None,
            }),
            vec!["inspect_project".into()],
        ));
    }
    let role_names = {
        let mut statement = connection
            .prepare("SELECT DISTINCT role FROM role_settings WHERE task_id=?1 ORDER BY role")?;
        let rows = statement
            .query_map(params![task.task_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    if role_names.len() != 6 {
        let (reason, state, mutation) = if role_names.len() < 6 {
            (
                "scheduler.role_settings_missing",
                DecisionEvidenceState::Missing,
                SchedulerMutation::NeedsInput,
            )
        } else {
            (
                "scheduler.capability_authority_stale",
                DecisionEvidenceState::Stale,
                SchedulerMutation::Blocked,
            )
        };
        return Ok(blocked_scheduler_evaluation(
            &task,
            reason,
            state,
            DecisionOwner::Human,
            serde_json::json!({"configured":role_names.len(),"required":6}),
            None,
            prerequisites,
            mutation,
            None,
            Vec::new(),
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.role_settings_complete",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Human,
        serde_json::json!({"configured":role_names.len(),"required":6}),
        None,
    ));
    for role in &role_names {
        role.parse::<crate::domain::RoleKind>()
            .map_err(|error| anyhow!("task {} has invalid role setting: {error}", task.task_id))?;
    }
    // Profile authority needs the service runtime. A read-only projection
    // cannot prove it and reports the task as queued for admission instead.
    let profiles_checked = match task_runtime.as_ref() {
        Some(task_runtime) => {
            let require_profiles = if task.has_task_access {
                crate::trip::require_unattended_profiles
            } else {
                crate::trip::require_task_profiles_activated
            };
            if let Err(error) = require_profiles(connection, &task.task_id, task_runtime) {
                return Ok(blocked_scheduler_evaluation(
                    &task,
                    "scheduler.task_profile_authority_stale",
                    DecisionEvidenceState::Stale,
                    DecisionOwner::Human,
                    serde_json::json!({"task_id":task.task_id.clone()}),
                    Some(format!("{error:#}")),
                    prerequisites,
                    SchedulerMutation::BacklogNeedsInput,
                    None,
                    Vec::new(),
                ));
            }
            prerequisites.push(scheduler_prerequisite(
                "scheduler.task_profiles_current",
                DecisionEvidenceState::Satisfied,
                DecisionOwner::Human,
                serde_json::json!({"task_id":task.task_id.clone()}),
                None,
            ));
            true
        }
        None => {
            prerequisites.push(scheduler_prerequisite(
                "scheduler.task_profiles_checked_at_admission",
                DecisionEvidenceState::Unknown,
                DecisionOwner::Service,
                serde_json::json!({"runtime_available":false}),
                Some("Agent profile verification is rechecked when the task is picked up.".into()),
            ));
            false
        }
    };
    let manager_json: String = connection.query_row(
        "SELECT config_json FROM role_settings WHERE task_id=?1 AND role='manager' ORDER BY revision DESC LIMIT 1",
        params![task.task_id],
        |row| row.get(0),
    )?;
    let manager_config: crate::domain::RoleOverride = serde_json::from_str(&manager_json)?;
    let manager_provider = manager_config.provider.to_string();
    let mut wait = crate::store::session_wait(
        connection,
        &manager_provider,
        Some(crate::domain::RoleKind::Manager),
        None,
        None,
    )?;
    if wait.is_none() {
        wait = crate::store::worker_wait(
            connection,
            &manager_provider,
            crate::store::WorkerProfiles::Task(&task.task_id),
        )?;
    }
    if let Some(reason) = wait {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.manager_capacity_full",
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"provider":manager_provider.clone(),"role":"manager"}),
            Some(reason),
            prerequisites,
            SchedulerMutation::QueuedCapacity,
            None,
            Vec::new(),
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.manager_capacity_available",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"provider":manager_provider,"role":"manager"}),
        None,
    ));
    if !profiles_checked {
        return Ok(SchedulerEvaluation {
            decision: scheduler_decision(
                &task,
                "scheduler.awaiting_admission",
                DecisionDisposition::Waiting,
                None,
                prerequisites,
                DecisionOwnership {
                    owner: DecisionOwner::Service,
                    state: "ready".into(),
                    binding: scheduler_binding(&task),
                },
                None,
                DecisionControlPolicy::default(),
            ),
            task,
            mutation: SchedulerMutation::None,
            eligible: false,
        });
    }
    Ok(SchedulerEvaluation {
        decision: scheduler_decision(
            &task,
            "scheduler.ready_for_admission",
            DecisionDisposition::Ready,
            None,
            prerequisites,
            DecisionOwnership {
                owner: DecisionOwner::Service,
                state: "ready".into(),
                binding: scheduler_binding(&task),
            },
            Some(DecisionNextAction {
                operation: "scheduler_claim".into(),
                enabled: true,
                owner: DecisionOwner::Service,
                binding: scheduler_action_binding(&task),
                accounting_note: Some(
                    "Admission still rechecks every current predicate in its transaction.".into(),
                ),
            }),
            DecisionControlPolicy::default(),
        ),
        task,
        mutation: SchedulerMutation::None,
        eligible: true,
    })
}

/// Single agent admission: repository registration plus its own exact
/// execution configuration and one activated writer admission. TRIP
/// installation and six-role readiness do not apply.
fn evaluate_single_agent_ready_task(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    runtime_available: bool,
    task: ReadyTask,
    mut prerequisites: Vec<DecisionPrerequisite>,
) -> Result<SchedulerEvaluation> {
    let inspect_project = || DecisionNextAction {
        operation: "inspect_project".into(),
        enabled: true,
        owner: DecisionOwner::Human,
        binding: DecisionActionBinding {
            project_id: Some(task.project_id.clone()),
            ..DecisionActionBinding::default()
        },
        accounting_note: None,
    };
    if let Some(problem) =
        crate::workflow::single_agent_admission_problem(connection, bundles, &task.task_id)?
    {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.single_agent_admission_stale",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"task_id":task.task_id.clone()}),
            Some(problem),
            prerequisites,
            SchedulerMutation::BacklogNeedsInput,
            None,
            Vec::new(),
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.single_agent_admission_current",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Human,
        serde_json::json!({"task_id":task.task_id.clone()}),
        None,
    ));
    if let Err(error) = crate::recipes::require_binding_current(connection, &task.task_id) {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.recipe_pin_stale",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"task_id":task.task_id.clone()}),
            Some(error.to_string()),
            prerequisites,
            SchedulerMutation::NeedsInput,
            Some(inspect_project()),
            vec!["inspect_project".into()],
        ));
    }
    // Guidance identity needs repository reads, which only the claiming
    // service performs; projections report it as checked at admission.
    if runtime_available {
        if let Some(problem) =
            crate::workflow::single_agent_guidance_problem(connection, &task.task_id)?
        {
            return Ok(blocked_scheduler_evaluation(
                &task,
                "scheduler.single_agent_guidance_stale",
                DecisionEvidenceState::Stale,
                DecisionOwner::Human,
                serde_json::json!({"project_id":task.project_id.clone(),"base_revision":task.base_revision.clone()}),
                Some(problem),
                prerequisites,
                SchedulerMutation::NeedsInput,
                Some(inspect_project()),
                vec!["inspect_project".into()],
            ));
        }
    }
    let provider: String = connection.query_row(
        "SELECT r.provider FROM task_workflow_selections s JOIN agent_profile_revisions r ON r.id=s.profile_revision_id
         WHERE s.task_id=?1",
        params![task.task_id],
        |row| row.get(0),
    )?;
    if let Some(reason) = crate::store::session_wait(connection, &provider, None, None, None)? {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.global_capacity_full",
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({"provider":provider}),
            Some(reason),
            prerequisites,
            SchedulerMutation::QueuedCapacity,
            None,
            Vec::new(),
        ));
    }
    prerequisites.push(scheduler_prerequisite(
        "scheduler.single_agent_capacity_available",
        DecisionEvidenceState::Satisfied,
        DecisionOwner::Service,
        serde_json::json!({"provider":provider}),
        None,
    ));
    let eligible = runtime_available;
    let (reason_code, disposition) = if eligible {
        ("scheduler.ready_for_admission", DecisionDisposition::Ready)
    } else {
        ("scheduler.awaiting_admission", DecisionDisposition::Waiting)
    };
    Ok(SchedulerEvaluation {
        decision: scheduler_decision(
            &task,
            reason_code,
            disposition,
            None,
            prerequisites,
            DecisionOwnership {
                owner: DecisionOwner::Service,
                state: "ready".into(),
                binding: scheduler_binding(&task),
            },
            eligible.then(|| DecisionNextAction {
                operation: "scheduler_claim".into(),
                enabled: true,
                owner: DecisionOwner::Service,
                binding: scheduler_action_binding(&task),
                accounting_note: Some(
                    "Admission still rechecks every current predicate in its transaction.".into(),
                ),
            }),
            DecisionControlPolicy::default(),
        ),
        task,
        mutation: SchedulerMutation::None,
        eligible,
    })
}

fn blocked_scheduler_evaluation(
    task: &ReadyTask,
    reason_code: &str,
    state: DecisionEvidenceState,
    owner: DecisionOwner,
    evidence: serde_json::Value,
    message: Option<String>,
    mut prerequisites: Vec<DecisionPrerequisite>,
    mutation: SchedulerMutation,
    next_action: Option<DecisionNextAction>,
    allowed_controls: Vec<String>,
) -> SchedulerEvaluation {
    let message = message.or_else(|| crate::workflow::plain_scheduler_reason(reason_code));
    let mut evidence = evidence;
    if matches!(
        mutation,
        SchedulerMutation::NeedsInput | SchedulerMutation::Blocked
    ) {
        if let (Some(details), Some(cause)) = (evidence.as_object_mut(), message.as_deref()) {
            details.insert(
                "cause_hash".into(),
                serde_json::json!(hex::encode(<sha2::Sha256 as sha2::Digest>::digest(
                    cause.as_bytes()
                ))),
            );
        }
    }
    let blocker = scheduler_prerequisite(reason_code, state, owner, evidence, message);
    let disposition = if matches!(
        reason_code,
        "scheduler.global_capacity_full"
            | "scheduler.manager_capacity_full"
            | "scheduler.project_capacity_full"
    ) {
        DecisionDisposition::RetryDeferred
    } else if state == DecisionEvidenceState::Pending {
        DecisionDisposition::Waiting
    } else {
        DecisionDisposition::Held
    };
    let disabled_reason_code = next_action
        .as_ref()
        .is_none_or(|action| !action.enabled)
        .then(|| reason_code.into());
    prerequisites.push(blocker.clone());
    prerequisites.push(scheduler_prerequisite(
        "scheduler.remaining_admission_prerequisites",
        DecisionEvidenceState::Unknown,
        DecisionOwner::Service,
        serde_json::json!({"evaluated":false,"short_circuit":reason_code}),
        None,
    ));
    let binding = scheduler_binding(task);
    let mutation = if task.start.is_some()
        && matches!(
            state,
            DecisionEvidenceState::Stale | DecisionEvidenceState::Missing
        )
        && matches!(
            mutation,
            SchedulerMutation::NeedsInput | SchedulerMutation::Blocked
        ) {
        SchedulerMutation::BacklogNeedsInput
    } else {
        mutation
    };
    SchedulerEvaluation {
        decision: scheduler_decision(
            task,
            reason_code,
            disposition,
            Some(blocker),
            prerequisites,
            DecisionOwnership {
                owner,
                state: "ready".into(),
                binding,
            },
            next_action,
            DecisionControlPolicy {
                allowed_controls,
                disabled_reason_code,
            },
        ),
        task: task.clone(),
        mutation,
        eligible: false,
    }
}

fn scheduler_prerequisite(
    code: &str,
    state: DecisionEvidenceState,
    owner: DecisionOwner,
    evidence: serde_json::Value,
    message: Option<String>,
) -> DecisionPrerequisite {
    DecisionPrerequisite {
        code: code.into(),
        state,
        owner,
        evidence,
        message,
    }
}

fn scheduler_binding(task: &ReadyTask) -> DecisionActionBinding {
    DecisionActionBinding {
        project_id: Some(task.project_id.clone()),
        task_id: Some(task.task_id.clone()),
        expected_task_version: Some(task.task_version),
        ..DecisionActionBinding::default()
    }
}

fn scheduler_action_binding(task: &ReadyTask) -> DecisionActionBinding {
    DecisionActionBinding {
        expected_project_version: Some(task.project_version),
        ..scheduler_binding(task)
    }
}

fn scheduler_decision(
    task: &ReadyTask,
    reason_code: &str,
    disposition: DecisionDisposition,
    primary_blocker: Option<DecisionPrerequisite>,
    prerequisites: Vec<DecisionPrerequisite>,
    ownership: DecisionOwnership,
    next_action: Option<DecisionNextAction>,
    mut control_policy: DecisionControlPolicy,
) -> DecisionExplanation {
    if task.start.is_none()
        && !task.has_task_access
        && crate::workflow::ordinary_control_allowed(
            "ready", "none", None, None, None, false, "run_next",
        )
        && !control_policy
            .allowed_controls
            .iter()
            .any(|control| control == "run_next")
    {
        control_policy.allowed_controls.push("run_next".into());
    }
    DecisionExplanation {
        decision_schema: DECISION_SCHEMA_V1,
        reason_code: reason_code.into(),
        disposition,
        subject: DecisionSubject {
            project_id: Some(task.project_id.clone()),
            task_id: Some(task.task_id.clone()),
            ..DecisionSubject::default()
        },
        observed_revision: DecisionObservedRevision {
            task_version: Some(task.task_version),
            project_version: (is_run_control_hold(reason_code)
                || matches!(
                    reason_code,
                    "scheduler.queue_paused" | "scheduler.ready_for_admission"
                ))
            .then_some(task.project_version),
            ..DecisionObservedRevision::default()
        },
        primary_blocker,
        prerequisites,
        ownership,
        next_action,
        control_policy,
    }
}

fn audit_scheduler_decision(
    connection: &Connection,
    decision: &DecisionExplanation,
    now: &str,
) -> Result<()> {
    let task_id = decision
        .subject
        .task_id
        .as_deref()
        .ok_or_else(|| anyhow!("scheduler decision omitted its task identity"))?;
    let canonical = decision.canonical_value();
    let previous: Option<String> = connection
        .query_row(
            "SELECT detail_json FROM audit_events
             WHERE event_code='decision.explanation.changed'
               AND entity_kind='task' AND entity_id=?1
             ORDER BY rowid DESC LIMIT 1",
            params![task_id],
            |row| row.get(0),
        )
        .optional()?;
    if previous
        .as_deref()
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
        .and_then(|value| value.get("canonical").cloned())
        .as_ref()
        == Some(&canonical)
    {
        return Ok(());
    }
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','decision.explanation.changed','task',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            task_id,
            serde_json::json!({"canonical":canonical,"explanation":decision}).to_string(),
            now,
        ],
    )?;
    Ok(())
}

fn reservation_contention(error: &anyhow::Error) -> bool {
    error.is::<crate::workspace::branch::TaskBranchOccupied>()
        || (error.is::<crate::workspace::reservation::ReservationWrite>()
            && error
                .downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code())
                == Some(rusqlite::ErrorCode::DatabaseBusy))
}

fn start_was_claimed(db: &Connection, task: &str, operation: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM audit_events e
            JOIN attempts a ON a.id=e.entity_id
            JOIN claims c ON c.attempt_id=a.id AND c.task_id=a.task_id
            WHERE e.operation_id=?1 AND e.event_code='workspace.dispatch_intent'
              AND e.actor_kind='service' AND e.entity_kind='attempt' AND a.task_id=?2
              AND NOT EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=?2 AND start_id=?1)
        )",
        params![operation, task],
        |row| row.get(0),
    )?)
}

#[test]
fn selected_start_requires_the_same_dispatch_and_claim() -> Result<()> {
    let occupied = anyhow::Error::new(crate::workspace::branch::TaskBranchOccupied);
    assert!(reservation_contention(&occupied));
    assert!(!reservation_contention(&anyhow!(occupied.to_string())));
    assert!(!reservation_contention(
        &std::io::Error::other("inspection failed").into()
    ));
    let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
    let db = app.store.lock()?;
    crate::workflow::record_workspace_dispatch_intent(
        &db,
        "attempt",
        crate::workflow::WorkspaceDispatchIntent::Automatic,
        "start",
        "now",
    )?;
    assert!(!start_was_claimed(&db, "task", "start")?);
    db.execute(
        "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
         VALUES('claim','task','attempt','server-boundary-project','released','now','now')",
        [],
    )?;
    assert!(start_was_claimed(&db, "task", "start")?);
    assert!(!start_was_claimed(&db, "other", "start")?);
    assert!(!start_was_claimed(&db, "task", "other")?);
    drop(db);
    let mut writer = app.store.admission_connection()?;
    let collision = Scheduler::admission_step(&mut writer, |tx| -> Result<()> {
        tx.execute(
            "UPDATE tasks SET attention='needs_input' WHERE id='task'",
            [],
        )?;
        Err(crate::workspace::branch::TaskBranchOccupied.into())
    })
    .unwrap_err();
    assert!(reservation_contention(&collision));
    assert!(start_was_claimed(&writer, "task", "start")?);
    assert!(writer.query_row(
        "SELECT attention='none' FROM tasks WHERE id='task'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    drop(writer);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

impl Scheduler {
    pub fn new(store: Store, artifacts: PathBuf) -> Self {
        Self {
            store,
            worktrees: artifacts.join("worktrees"),
            runtime: None,
            pending_adds: Default::default(),
            folders: Default::default(),
        }
    }

    pub fn with_runtime(
        mut self,
        hooks: crate::providers::HookAssets,
        role_socket: PathBuf,
        executable: PathBuf,
    ) -> Self {
        self.runtime = Some(RuntimeAdmission {
            hooks,
            role_socket,
            executable,
            compatibility_bundles: self.store.compatibility_bundles.clone(),
        });
        self
    }

    pub fn claim_next(&self) -> Result<Option<DispatchPlan>> {
        Ok(self.claim_next_with_decision()?.plan)
    }

    pub(crate) fn claim_next_with_decision(&self) -> Result<SchedulerClaimOutcome> {
        self.store.require_execution_unheld("scheduler claims")?;
        let holds = self.folders.holds(&self.store)?;
        if let Some(folder) = holds.first() {
            let db = self.store.lock()?;
            let decision = load_ready_tasks(&db)?.first().map(|task| {
                blocked_scheduler_evaluation(
                    task, "scheduler.chat_folder_unverified", DecisionEvidenceState::Pending,
                    DecisionOwner::Human, serde_json::json!({"chat_id":folder.id}),
                    Some("AgentPane cannot verify a Chat folder. Open Inbox to recheck or close the chat.".into()),
                    Vec::new(), SchedulerMutation::None, None, Vec::new(),
                ).decision
            });
            return Ok(SchedulerClaimOutcome {
                decision,
                plan: None,
            });
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            anyhow!("scheduler admission requires the effective runtime capability policy")
        })?;
        if let Some(plan) = self.resume_add()? {
            return Ok(SchedulerClaimOutcome {
                plan: Some(plan),
                decision: None,
            });
        }
        let mut connection = self.store.admission_connection()?;
        // Parking may write. Release that writer before inspecting any candidate.
        Self::admission_step(&mut connection, |tx| run_controls::settle_places(tx))?;
        let mut selected = None;
        let mut access = None;
        let mut outcome = Self::admission_step(&mut connection, |tx| {
            access.take();
            self.reserve_next(tx, runtime, &mut selected, &mut access)
        })
        .or_else(|error| {
            let Some((task, start)) = selected.filter(|_| reservation_contention(&error)) else {
                return Err(error);
            };
            let proof = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let claimed = start_was_claimed(&proof, &task, &start)?;
            proof.rollback()?;
            if !claimed {
                return Err(error);
            }
            Ok(SchedulerClaimOutcome {
                plan: None,
                decision: None,
            })
        })?;
        drop(connection);
        if let Some(plan) = outcome.plan.take() {
            outcome.plan = self.create_workspace(plan, None, &mut false)?;
        }
        Ok(outcome)
    }

    // A deferred WAL reader can lose its first write to a competing commit.
    // Retry once from fresh reads, never across commit or workspace creation.
    fn admission_step<T>(
        connection: &mut Connection,
        mut evaluate: impl FnMut(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut refreshed = false;
        loop {
            let tx = connection.transaction()?;
            let version: i64 = tx.query_row("PRAGMA data_version", [], |row| row.get(0))?;
            if start::restore_held(&tx)? {
                bail!("Scheduler claims are disabled by the database restore hold")
            }
            let error = match evaluate(&tx) {
                Ok(result) => {
                    tx.commit()?;
                    return Ok(result);
                }
                Err(error) => error,
            };
            tx.rollback()?;
            if refreshed
                || error
                    .downcast_ref::<rusqlite::Error>()
                    .and_then(|e| e.sqlite_error_code())
                    != Some(rusqlite::ErrorCode::DatabaseBusy)
            {
                return Err(error);
            }
            // Wait for the competing writer only to confirm a changed snapshot.
            let barrier = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current: i64 = barrier.query_row("PRAGMA data_version", [], |row| row.get(0))?;
            barrier.rollback()?;
            if current == version {
                return Err(error);
            }
            refreshed = true;
        }
    }

    fn reserve_next(
        &self,
        transaction: &Transaction<'_>,
        runtime: &RuntimeAdmission,
        selected: &mut Option<(String, String)>,
        access: &mut Option<crate::workspace::cleanup::RepositoryGuard>,
    ) -> Result<SchedulerClaimOutcome> {
        // Another scheduler owns this exact Start and its workspace publication.
        if let Some((task, start)) = selected.take() {
            if start_was_claimed(transaction, &task, &start)? {
                return Ok(SchedulerClaimOutcome {
                    plan: None,
                    decision: None,
                });
            }
        }
        let now = Utc::now().to_rfc3339();
        let task_runtime = crate::trip::CapabilityRuntime {
            hooks: runtime.hooks.clone(),
            role_socket: runtime.role_socket.clone(),
            executable: runtime.executable.clone(),
            compatibility_bundles: runtime.compatibility_bundles.clone(),
        };
        let (global_active, active_claims) = scheduler_capacity(transaction)?;
        let tasks = load_ready_tasks(transaction)?;
        let mut first_decision = None;
        let mut candidate = None;
        let mut blocked = Vec::new();
        for task in tasks {
            let mut evaluation = evaluate_ready_task(
                transaction,
                &runtime.compatibility_bundles,
                &self.store.cleanup,
                Some(runtime),
                global_active,
                &active_claims,
                task,
            )?;
            if evaluation.eligible {
                *access = self
                    .store
                    .cleanup
                    .prepare(&evaluation.task.repository_identity)?;
                if access.is_some() {
                    *selected = evaluation.task.explicit_start();
                    candidate = Some(evaluation.task);
                    break;
                }
                evaluation = cleanup_wait(&evaluation.task);
            }
            if first_decision.is_none() {
                first_decision = Some(evaluation.decision.clone());
            }
            blocked.push(evaluation);
        }
        let mut grant = None;
        let preparation = if let Some(task) = &mut candidate {
            let id = &task.task_id;
            crate::workflow::require_workspace_execution_supported(transaction, id)?;
            let policy = crate::workflow::workspace_policy_for_task(transaction, id)?;
            let profiles = if crate::workflow::task_family(transaction, id)?
                == crate::domain::WorkflowFamily::Trip
            {
                crate::trip::prepare_attempt_profiles(
                    transaction,
                    id,
                    Path::new(&task.repository_path),
                    &task_runtime,
                )?
            } else {
                if let Some(problem) = crate::workflow::single_agent_admission_problem(
                    transaction,
                    &runtime.compatibility_bundles,
                    id,
                )? {
                    bail!("{problem}")
                }
                Vec::new()
            };
            if crate::delivery::dependencies::required(transaction, id)? {
                let repo =
                    crate::workspace::inspect_for_registration(Path::new(&task.repository_path))?;
                Self::validate_dependencies(transaction, id, &repo, &task.base_revision, false)?;
            }
            if task.has_task_access {
                grant = Some(task_access::checked_grant(transaction, id)?);
            }
            task.base_revision =
                crate::workspace::reservation::reserve(transaction, id, &task.base_revision)?;
            Some((policy, profiles))
        } else {
            None
        };
        for evaluation in blocked {
            let task_id = &evaluation.task.task_id;
            if evaluation.decision.reason_code == "scheduler.cleanup_in_progress" {
                continue;
            }
            match evaluation.mutation {
                SchedulerMutation::None => {}
                SchedulerMutation::NeedsInput => {
                    transaction.execute(
                        "UPDATE tasks SET attention='needs_input',updated_at=?1
                         WHERE id=?2 AND attention NOT IN ('needs_input','run_next_requested')",
                        params![now, task_id],
                    )?;
                }
                SchedulerMutation::BacklogNeedsInput => {
                    // A linked draft has exactly one authorized queue transition.
                    // Rewriting its version here would invalidate the parent's parking proof.
                    if crate::delivery::target::materialize::activation::queued(
                        transaction,
                        task_id,
                    )? {
                        continue;
                    }
                    // A version bump deletes the pending Start. Keep a returned task withdrawable.
                    if evaluation.task.start.is_none()
                        || crate::workspace::branch::returned_parent(transaction, task_id)?
                            .is_none()
                    {
                        if let Err(error) = transaction.execute(
                            "UPDATE tasks SET lifecycle='backlog',attention='needs_input',ready_at=NULL,
                                 updated_at=?1,version=version+?3 WHERE id=?2",
                            params![now, task_id, evaluation.task.start.is_some()],
                        ) {
                            if evaluation.decision.reason_code == "scheduler.start_baseline_stale"
                                && error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)
                            {
                                *selected = evaluation.task.explicit_start();
                                return Err(anyhow::Error::new(error).context(crate::workspace::reservation::ReservationWrite));
                            }
                            return Err(error.into());
                        }
                    }
                }
                SchedulerMutation::QueuedCapacity => {
                    // Rewriting updated_at alone would invalidate History cursors.
                    transaction.execute(
                        "UPDATE tasks SET attention='queued_capacity',updated_at=?1
                         WHERE id=?2 AND attention NOT IN ('queued_capacity','run_next_requested')",
                        params![now, task_id],
                    )?;
                }
                SchedulerMutation::Blocked => {
                    transaction.execute(
                        "UPDATE tasks SET attention='blocked',updated_at=?1
                         WHERE id=?2 AND attention NOT IN ('blocked','run_next_requested')",
                        params![now, task_id],
                    )?;
                }
            }
            audit_scheduler_decision(transaction, &evaluation.decision, &now)?;
            if let Some(reason) = evaluation
                .decision
                .primary_blocker
                .as_ref()
                .and_then(|blocker| blocker.message.as_deref())
            {
                tracing::info!(task_id = %task_id, reason = %reason, "scheduler admission held");
            }
        }
        let Some(candidate) = candidate else {
            return Ok(SchedulerClaimOutcome {
                plan: None,
                decision: first_decision,
            });
        };
        let ReadyTask {
            task_id,
            task_version,
            project_id,
            repository_identity,
            repository_path,
            base_revision,
            single_step,
            has_task_access,
            start,
            controls_enabled,
            ..
        } = candidate;
        let knowledge = crate::knowledge::task_knowledge_confirmation_in(transaction, &task_id)?;
        let attempt_id = if has_task_access {
            let reserved = task_access::reserved_attempt_id_in(transaction, &task_id)?
                .context("Full access no longer identifies a reserved workspace")?;
            uuid::Uuid::parse_str(&reserved).context("Invalid reserved workspace identifier")?
        } else {
            uuid::Uuid::new_v4()
        }
        .to_string();
        let workspace_id = uuid::Uuid::new_v4().to_string();
        let claim_id = uuid::Uuid::new_v4().to_string();
        let (mut workspace_policy, profiles) =
            preparation.context("Missing workspace admission.")?;
        let mut verification =
            crate::workflow::pending_checkout_verification(transaction, &task_id)?;
        if let Some((_, detail)) = &mut verification {
            if detail["queued_task_version"].is_i64() {
                if detail["publish_functional"] == true {
                    // Reordering can advance the ready task's version without
                    // replacing its exact, previously approved folder check.
                    detail["claimed_task_version"] = task_version
                        .checked_add(1)
                        .context("Task version exhausted")?
                        .into();
                }
                detail["deadline_at"] = (chrono::Utc::now() + chrono::Duration::seconds(300))
                    .to_rfc3339()
                    .into();
            }
        }
        if let Some((_, ref detail)) = verification {
            if detail["authorization"] != workspace_policy["checkout_authorization"] {
                bail!("The checkout changed after verification was requested; authorize it again before retrying")
            }
            workspace_policy["main_verification"] = detail.clone();
        }
        let workspace_path = if crate::workspace::policy_mode(&workspace_policy)?
            == crate::domain::WorkspaceMode::MainCheckout
        {
            PathBuf::from(
                workspace_policy["checkout_authorization"]["checkout_root"]
                    .as_str()
                    .ok_or_else(|| anyhow!("checkout authorization has no root"))?,
            )
        } else {
            self.worktrees.join(&attempt_id)
        };
        let scope: (String, String, String) = transaction.query_row(
            "SELECT title,description,acceptance_criteria_json FROM tasks WHERE id=?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let scope_hash = crate::store::json_hash(
            &serde_json::json!({"title":scope.0,"description":scope.1,"acceptance_criteria":serde_json::from_str::<serde_json::Value>(&scope.2)?,"base_revision":base_revision}),
        )?;
        let family = crate::workflow::task_family(transaction, &task_id)?;
        if family == crate::domain::WorkflowFamily::SingleAgent {
            let (selection_revision, configuration_hash): (i64, Option<String>) = transaction
                .query_row(
                    "SELECT s.selection_revision,c.content_hash FROM task_workflow_selections s
                 LEFT JOIN execution_config_revisions c ON c.id=s.execution_config_revision_id
                 WHERE s.task_id=?1",
                    params![task_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
            transaction.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,scope_hash,configuration_hash,workflow_version,workflow_hash,legacy_migration_required)
                VALUES(?1,?2,?3,'agent_execution',?4,?5,'workspace_reserved',?6,?6,?7,?8,?9,?10,0)", params![attempt_id,task_id,uuid::Uuid::new_v4().to_string(),base_revision,selection_revision,now,scope_hash,configuration_hash,crate::workflow_resources::SINGLE_AGENT_DEFINITION_ID,crate::workflow_resources::single_agent_definition_hash()])?;
            crate::workflow::persist_single_agent_run(
                transaction,
                &task_id,
                &attempt_id,
                &scope_hash,
                &now,
            )?;
        } else {
            self.bind_trip_attempt(
                transaction,
                &profiles,
                &task_id,
                &attempt_id,
                &base_revision,
                &scope_hash,
                &now,
            )?;
        }
        if let Some(knowledge) = &knowledge {
            crate::knowledge::freeze_task_knowledge_in(transaction, knowledge, &attempt_id)?;
        }
        // Fresh planning confirms knowledge without a continuation parent.
        // Attach the prior attempt for review accounting only after that exact freeze.
        if family == crate::domain::WorkflowFamily::Trip {
            crate::workflow::progression::seed(transaction, &attempt_id)?;
        }
        crate::recipes::bind_schedule_claim_in(
            transaction,
            &runtime.compatibility_bundles,
            &task_id,
            &attempt_id,
        )?;
        transaction.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
            VALUES(?1,?2,?3,?4,?5,?5,?6,'reserved',?7,?7)", params![workspace_id,attempt_id,repository_identity,workspace_path.to_string_lossy(),base_revision,
                workspace_policy.to_string(),now])?;
        crate::workspace::branch::reserve(transaction, &attempt_id, None)?;
        if crate::workspace::reservation::ordinary(transaction, &task_id)?
            && !crate::workspace::branch::managed(transaction, &attempt_id)?
        {
            bail!("The task branch could not be reserved. Review workspace setup.");
        }
        let separate = crate::workflow::task_allows_parallel(transaction, &task_id)?;
        transaction.execute("INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at,separate_workspace)
            VALUES(?1,?2,?3,?4,'reserved',?5,?5,?6)",
            params![claim_id,task_id,attempt_id,repository_identity,now,separate.then_some(&workspace_id)])?;
        if let Some(request) = &start {
            let consumed = transaction.execute(
                "DELETE FROM task_start_requests WHERE task_id=?1 AND start_id=?2 AND version=?3",
                params![task_id, request.id, task_version],
            )?;
            if consumed != 1 {
                bail!("Start changed before the workspace was reserved. Refresh the task.")
            }
        } else if controls_enabled && !single_step {
            transaction.execute(
                "INSERT INTO automatic_task_starts(attempt_id,project_id) VALUES(?1,?2)",
                params![attempt_id, project_id],
            )?;
        }
        if has_task_access {
            task_access::bind_attempt_in(
                transaction,
                &task_id,
                &attempt_id,
                grant.context("Missing checked task grant.")?,
            )?;
        }
        if let Some((operation_id, detail)) = verification {
            transaction.execute("INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at,requested_operation_id)
                VALUES(?1,?2,'main_checkout_verify','native_requested',1,?3,?4,?4,?1)",
                params![operation_id,attempt_id,detail.to_string(),now])?;
        }
        transaction.execute("INSERT INTO scheduler_projects(project_id,last_claimed_at) VALUES(?1,?2) ON CONFLICT(project_id) DO UPDATE SET last_claimed_at=excluded.last_claimed_at", params![project_id,now])?;
        transaction.execute("UPDATE tasks SET lifecycle='in_progress',attention='none',version=version+1,updated_at=?1 WHERE id=?2", params![now,task_id])?;
        crate::delivery::target::materialize::activation::reserved(transaction, &attempt_id)?;
        let dispatch_id = start
            .map(|request| request.id)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        crate::workflow::record_workspace_dispatch_intent(
            transaction,
            &attempt_id,
            if single_step {
                crate::workflow::WorkspaceDispatchIntent::PrepareOnly
            } else {
                crate::workflow::WorkspaceDispatchIntent::Automatic
            },
            &dispatch_id,
            &now,
        )?;
        let plan = DispatchPlan {
            task_id,
            attempt_id,
            project_id,
            repository_identity,
            repository_path: repository_path.into(),
            base_revision,
            workspace_id,
            workspace_path,
            state: "workspace_reserved".into(),
            single_step,
        };
        Ok(SchedulerClaimOutcome {
            plan: Some(plan),
            decision: None,
        })
    }

    /// The TRIP attempt record, its pinned role profiles and ordinary review
    /// allowances, exactly as before Single agent existed.
    #[allow(clippy::too_many_arguments)]
    fn bind_trip_attempt(
        &self,
        transaction: &Transaction<'_>,
        profiles: &[crate::trip::TaskProfileAuthority],
        task_id: &str,
        attempt_id: &str,
        base_revision: &str,
        scope_hash: &str,
        now: &str,
    ) -> Result<()> {
        let configurations = {
            let mut statement=transaction.prepare("SELECT role,revision,config_json FROM role_settings r WHERE task_id=?1 AND revision=(SELECT MAX(revision) FROM role_settings WHERE task_id=r.task_id AND role=r.role) ORDER BY role")?;
            let rows = statement
                .query_map(params![task_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let configuration_hash = crate::store::json_hash(&configurations)?;
        let configuration_revision = configurations.iter().map(|item| item.1).max().unwrap_or(1);
        transaction.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at,scope_hash,configuration_hash,workflow_version,workflow_hash,upstream_source_hash,overlay_hash,legacy_migration_required)
            VALUES(?1,?2,?3,'planning',?4,?5,'workspace_reserved',?6,?6,?7,?8,?9,?10,?11,?12,0)", params![attempt_id,task_id,uuid::Uuid::new_v4().to_string(),base_revision,configuration_revision,now,scope_hash,configuration_hash,crate::workflow_resources::WORKFLOW_VERSION,crate::workflow_resources::workflow_hash(),crate::trip::source_hash(),crate::trip::overlay_hash()])?;
        crate::trip::persist_attempt_profiles(transaction, attempt_id, profiles, now)?;
        Ok(())
    }

    fn add_binding(
        &self,
        plan: &DispatchPlan,
        repo: &crate::workspace::RepositoryInfo,
    ) -> Result<String> {
        let db = self.store.admission_connection()?;
        let tx = db.unchecked_transaction()?;
        self.store.cleanup.running()?;
        crate::workflow::require_supported_attempt_execution(&tx, &plan.attempt_id)?;
        if start::workspace_held(&tx, &plan.attempt_id, &plan.workspace_id)?
            || !task_access::dispatch_allowed_in(&tx, &plan.attempt_id)?
        {
            bail!("Workspace preparation is on hold.")
        }
        let schedule = self
            .store
            .require_schedule_preparation_in(&tx, &plan.attempt_id)?;
        let row: String = tx.query_row(
            "SELECT json_array(c.id,w.policy_json,t.version,p.version,o.generation,
                     a.scope_hash,a.configuration_hash,c.created_at,w.created_at)
             FROM workspaces w JOIN claims c ON c.attempt_id=w.attempt_id
             JOIN attempts a ON a.id=c.attempt_id AND a.task_id=c.task_id
             JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN task_branch_owners o ON o.attempt_id=a.id AND o.workspace_id=w.id AND o.task_id=t.id
             WHERE w.id=?1 AND w.path=?2 AND w.base_revision=?3 AND w.worktree_head=?3
               AND a.id=?4 AND a.base_revision=?3 AND t.id=?5 AND p.id=?6 AND p.repository_path=?7
               AND p.repository_identity=?8 AND w.repository_identity=?8 AND c.repository_identity=?8
               AND t.lifecycle='in_progress' AND t.archived_at IS NULL AND t.attention='none'
               AND w.state='reserved' AND a.status='workspace_reserved' AND c.state='reserved'
               AND o.state='reserved' AND o.head=?3
               AND NOT EXISTS(SELECT 1 FROM delivery_workspaces WHERE workspace_id=w.id)
               AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id
                   AND state IN ('requested','draining'))
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id
                   AND state='attention_required')",
            params![plan.workspace_id,plan.workspace_path.to_str(),plan.base_revision,
                plan.attempt_id,plan.task_id,plan.project_id,repo.root.to_str(),repo.identity],
            |row| row.get(0),
        )?;
        crate::store::json_hash(&(
            plan,
            row,
            schedule,
            crate::workspace::checkout_identity(repo)?,
        ))
    }

    fn resume_add(&self) -> Result<Option<DispatchPlan>> {
        let queue = || {
            self.pending_adds
                .lock()
                .map_err(|_| anyhow!("Workspace wait is unavailable"))
        };
        let Some(mut pending) = queue()?.pop_front() else {
            return Ok(None);
        };
        // Only the thread holding this entry may continue. Keep the proof
        // through fallible reads, but revoke permission before any Git effect.
        let result = (|| {
            let plan = &pending.plan;
            {
                let db = self.store.lock()?;
                if crate::workflow::end::blocks_attempt(&db, &plan.attempt_id)?
                    || !db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM workspaces w
                        JOIN attempts a ON a.id=w.attempt_id JOIN claims c ON c.attempt_id=a.id
                        WHERE a.id=?1 AND w.id=?2 AND a.status='workspace_reserved'
                        AND w.state='reserved' AND c.state='reserved')",
                        params![plan.attempt_id, plan.workspace_id],
                        |r| r.get::<_, bool>(0),
                    )?
                {
                    return Ok(Some(None));
                }
            }
            if pending.recovery_only {
                record_workspace_reservation_recovery(
                    &self.store,
                    &plan.attempt_id,
                    &plan.workspace_id,
                    "Workspace creation could not be confirmed. Check recovery.",
                    serde_json::json!({"stage":"worktree_create"}),
                )?;
                return Ok(Some(None));
            }
            let _guard = match self.store.cleanup.prepare(&plan.repository_identity) {
                Ok(Some(guard)) => guard,
                Ok(None) => return Ok(None),
                Err(error) => return self.fail_claim(plan, "Check the reserved project folder.",
                    serde_json::json!({"stage":"repository_identity","error":error.to_string()})).map(Some),
            };
            self.create_workspace(
                plan.clone(),
                Some(&pending.binding),
                &mut pending.recovery_only,
            )
            .map(Some)
        })();
        match result {
            Ok(Some(plan)) => Ok(plan),
            retry => {
                queue()?.push_back(pending);
                retry.map(|_| None)
            }
        }
    }

    fn create_workspace(
        &self,
        mut plan: DispatchPlan,
        resume: Option<&str>,
        effect: &mut bool,
    ) -> Result<Option<DispatchPlan>> {
        let _preparation = self.store.root_preparation_guard()?;
        let policy: serde_json::Value = {
            let connection = self.store.lock()?;
            if crate::workflow::end::blocks_attempt(&connection, &plan.attempt_id)? {
                return Ok(None);
            }
            let json: String = connection.query_row(
                "SELECT w.policy_json FROM workspaces w JOIN claims c ON c.attempt_id=w.attempt_id
                 JOIN attempts a ON a.id=w.attempt_id
                 WHERE w.id=?1 AND w.attempt_id=?2 AND a.task_id=?3 AND w.path=?4
                   AND w.repository_identity=?5 AND c.repository_identity=w.repository_identity
                   AND w.state='reserved' AND c.state='reserved' AND a.status='workspace_reserved'",
                params![
                    plan.workspace_id,
                    plan.attempt_id,
                    plan.task_id,
                    plan.workspace_path.to_string_lossy(),
                    plan.repository_identity
                ],
                |row| row.get(0),
            )?;
            serde_json::from_str(&json)?
        };
        let main_checkout =
            crate::workspace::policy_mode(&policy)? == crate::domain::WorkspaceMode::MainCheckout;
        let authorization = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            crate::workflow::validate_workspace_checkout(&connection, &plan.task_id, &policy)
        };
        if let Err(error) = authorization {
            return self.fail_claim(
                &plan,
                &format!("Checkout preparation needs authorization: {error:#}"),
                serde_json::json!({"stage":"checkout_authorization","error":format!("{error:#}")}),
            );
        }
        let repository = match crate::workspace::inspect_for_registration(&plan.repository_path) {
            Ok(repository) => repository,
            Err(_) => {
                return self.fail_claim(
                    &plan,
                    "Check the registered project folder and retry workspace preparation.",
                    serde_json::json!({
                        "stage":"repository_inspection",
                        "repository_path":plan.repository_path,
                        "worktree_path":plan.workspace_path,
                        "worktree_path_exists":plan.workspace_path.exists(),
                    }),
                );
            }
        };
        if repository.identity != plan.repository_identity {
            return self.fail_claim(
                &plan,
                "The repository identity changed after reservation. Verify the project folder before retrying.",
                serde_json::json!({
                    "stage":"repository_identity",
                    "repository_path":repository.root,
                    "expected_repository_identity":plan.repository_identity,
                    "observed_repository_identity":repository.identity,
                    "expected_base_revision":plan.base_revision,
                    "observed_base_revision":repository.head,
                    "worktree_path":plan.workspace_path,
                    "worktree_path_exists":plan.workspace_path.exists(),
                }),
            );
        }
        let pin = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            crate::workspace::branch::before_materialization(&connection, &plan.attempt_id)
                .and_then(|_| {
                    if resume.is_some() {
                        Ok(())
                    } else {
                        crate::workspace::reservation::materialize_input(
                            &connection,
                            &plan.attempt_id,
                        )
                    }
                })
                .and_then(|_| crate::workspace::reservation::pinned(&connection, &plan.attempt_id))
        };
        let separate = matches!(&pin, Ok(Some(_)));
        let hold = match &pin {
            Ok(Some(base)) if !main_checkout && base == &plan.base_revision => None,
            Ok(None) if repository.head == plan.base_revision => None,
            Ok(None) => Some((
                "repository_base_revision",
                "registered base revision drifted before dispatch",
            )),
            Ok(Some(_)) => Some((
                "repository_base_revision",
                "Check the reserved commit and workspace choice before retrying.",
            )),
            Err(error) => Some(reservation_hold(error)),
        };
        if let Some((stage, reason)) = hold {
            return self.fail_claim(
                &plan,
                reason,
                serde_json::json!({
                    "stage":stage,
                    "repository_path":repository.root,
                    "repository_identity":repository.identity,
                    "expected_repository_identity":plan.repository_identity,
                    "expected_base_revision":plan.base_revision,
                    "observed_base_revision":repository.head,
                    "worktree_path":plan.workspace_path,
                    "worktree_path_exists":plan.workspace_path.exists(),
                }),
            );
        }
        let dependencies = {
            let connection = self.store.admission_connection()?;
            Self::validate_dependencies(
                &connection,
                &plan.task_id,
                &repository,
                &plan.base_revision,
                true,
            )
        };
        if let Err(error) = dependencies {
            return self.release_claim(
                &plan,
                &format!("dependency integration became stale: {error:#}"),
            );
        }
        if resume.is_some() && !separate {
            return self.fail_claim(
                &plan,
                "The workspace reservation changed. Check recovery.",
                serde_json::json!({"stage":"worktree_create"}),
            );
        }
        let binding = if separate {
            let current = self.add_binding(&plan, &repository).ok();
            if resume.is_some()
                && (current.as_deref() != resume
                    || crate::workspace::branch::unregistered(&repository, &plan.workspace_path)
                        .is_err()
                    || self.store.cleanup.running().is_err())
            {
                return self.fail_claim(
                    &plan,
                    "The reserved workspace changed. Check recovery.",
                    serde_json::json!({"stage":"worktree_create"}),
                );
            }
            current
        } else {
            None
        };
        *effect = true;
        let prepared = if separate {
            crate::workspace::create_worktree(
                &repository,
                &plan.workspace_path,
                &plan.base_revision,
                false,
            )
        } else {
            crate::workspace::prepare(
                &repository,
                &plan.workspace_path,
                &plan.base_revision,
                &policy,
            )
        };
        if prepared
            .as_ref()
            .is_err_and(|error| error.is::<crate::workspace::BeforeAddBusy>())
        {
            if let Some(binding) = binding.filter(|saved| {
                crate::workspace::branch::unregistered(&repository, &plan.workspace_path).is_ok()
                    && self
                        .add_binding(&plan, &repository)
                        .is_ok_and(|current| &current == saved)
            }) {
                self.pending_adds
                    .lock()
                    .map_err(|_| anyhow!("Workspace wait is unavailable"))?
                    .push_back(PendingAdd {
                        plan,
                        binding,
                        recovery_only: false,
                    });
                return Ok(None);
            }
        }
        if let Err(error) = prepared
            .and_then(|_| crate::workspace::branch::stage(&self.store, &plan.attempt_id, true))
        {
            if main_checkout {
                return self.fail_claim(&plan, &format!("Main checkout preparation was held: {error:#}"),
                    serde_json::json!({"stage":"main_checkout_preparation","error":format!("{error:#}")}));
            }
            record_workspace_reservation_recovery(
                &self.store,
                &plan.attempt_id,
                &plan.workspace_id,
                &format!("worktree creation outcome requires recovery: {error:#}"),
                serde_json::json!({
                    "stage":"worktree_create",
                    "path_exists":plan.workspace_path.exists(),
                    "error":format!("{error:#}"),
                }),
            )?;
            bail!("worktree creation outcome requires recovery: {error:#}")
        }
        let baseline = if main_checkout {
            let artifacts = self
                .worktrees
                .parent()
                .ok_or_else(|| anyhow!("workspace artifacts parent"))?;
            match crate::review::ReviewService::new(self.store.clone(), artifacts.to_path_buf())
                .capture_workspace_baseline(&plan.attempt_id, &plan.workspace_id)
            {
                Ok(manifest) => Some(manifest),
                Err(error) => return self.fail_claim(
                    &plan,
                    &format!("Starting snapshot preparation was held: {error:#}"),
                    serde_json::json!({"stage":"baseline_snapshot","error":format!("{error:#}")}),
                ),
            }
        } else {
            None
        };
        let trip_policy = {
            let connection = self.store.lock()?;
            crate::workflow::attempt_family(&connection, &plan.attempt_id)?
                == crate::domain::WorkflowFamily::Trip
        };
        let materialized = if trip_policy {
            crate::trip::materialize_project_policy(
                &self.store,
                &plan.attempt_id,
                &plan.workspace_path,
            )
            .map(|_| ())
        } else {
            Ok(())
        };
        if let Err(error) = materialized {
            return self.fail_claim(
                &plan,
                &format!("TRIP policy materialization requires recovery: {error:#}"),
                serde_json::json!({
                    "stage":"policy_materialization",
                    "repository_path":repository.root,
                    "repository_identity":repository.identity,
                    "base_revision":repository.head,
                    "worktree_path":plan.workspace_path,
                    "worktree_path_exists":plan.workspace_path.exists(),
                    "error":format!("{error:#}"),
                }),
            );
        }
        if let Some(baseline) = baseline {
            let unchanged = crate::workspace::prepare(
                &repository,
                &plan.workspace_path,
                &plan.base_revision,
                &policy,
            )
            .and_then(|()| crate::snapshot::verify_materialized(&baseline, &plan.workspace_path));
            if !matches!(unchanged, Ok(true)) {
                return self.fail_claim(&plan,
                    "The checkout changed before preparation could finish. Finish external edits, then retry preparation; no checkout files were reset or removed.",
                    serde_json::json!({"stage":"baseline_verification","observation":format!("{unchanged:?}")}));
            }
        }
        if let Err(error) = crate::workspace::setup::prepare(&self.store, &plan.attempt_id) {
            return self.fail_claim(
                &plan,
                &error.to_string(),
                serde_json::json!({"stage":"workspace_setup"}),
            );
        }
        let setup_binding = crate::workspace::setup::ready_binding(&self.store, &plan.attempt_id)?;
        let lessons = crate::ledger::prepare_lessons(
            &self.store,
            &plan.attempt_id,
            crate::ledger::lesson_deadline(),
        );
        let replay =
            match successor::prepare(&self.store, &plan.attempt_id, &mut successor::Mode::Create) {
                Ok(replay) => replay,
                Err(error) if error.is::<successor::RemoteRequired>() => {
                    record_workspace_reservation_recovery(
                        &self.store,
                        &plan.attempt_id,
                        &plan.workspace_id,
                        &error.to_string(),
                        serde_json::json!({"stage":"replacement_remote"}),
                    )?;
                    return Ok(None);
                }
                Err(error) => {
                    return self.fail_claim(
                        &plan,
                        &error.to_string(),
                        serde_json::json!({"stage":"replacement_files"}),
                    );
                }
            };
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.admission_connection()?;
        let transaction =
            connection.transaction_with_behavior(successor::publication(replay.as_ref()))?;
        let workspace_started = std::time::Instant::now();
        let policy_json: String = transaction.query_row(
            "SELECT policy_json FROM workspaces WHERE id=?1 AND attempt_id=?2 AND repository_identity=?3
             AND path=?4 AND base_revision=?5 AND state='reserved'",
            params![plan.workspace_id, plan.attempt_id,plan.repository_identity,
                plan.workspace_path.to_string_lossy(),plan.base_revision],
            |row| row.get(0),
        )?;
        crate::workflow::validate_workspace_checkout(
            &transaction,
            &plan.task_id,
            &serde_json::from_str(&policy_json)?,
        )?;
        if main_checkout
            && transaction.query_row(
                crate::review::ACTIVE_WRITER_SQL,
                params![plan.attempt_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            bail!("A writer became active before Main checkout preparation was published")
        }
        if trip_policy {
            crate::trip::validate_materialized_policy(&policy_json)?;
        }
        // The grant can be revoked while the worktree is prepared outside the transaction.
        if crate::workspace::reservation::setup_binding(&transaction, &plan.attempt_id)?
            != setup_binding
        {
            bail!("Workspace setup changed before publication.");
        }
        let held = plan.single_step
            || (replay.is_none()
                && !task_access::dispatch_allowed_in(&transaction, &plan.attempt_id)?)
            || start::workspace_held(&transaction, &plan.attempt_id, &plan.workspace_id)?;
        successor::publish(&transaction, &plan.attempt_id, &plan.workspace_id, replay)?;
        let workspace_elapsed = workspace_started.elapsed();
        let workspace_changed = transaction.execute(
            "UPDATE workspaces SET state='ready',updated_at=?1 WHERE id=?2 AND attempt_id=?3 AND state='reserved'",
            params![now, plan.workspace_id, plan.attempt_id],
        )?;
        let claim_changed = transaction.execute(
            "UPDATE claims SET state='running',updated_at=?1 WHERE attempt_id=?2 AND state='reserved'",
            params![now, plan.attempt_id],
        )?;
        let attempt_changed = transaction.execute(
            "UPDATE attempts SET status=?1,updated_at=?2 WHERE id=?3 AND status='workspace_reserved'",
            params![
                if held { "held" } else { "running" },
                now,
                plan.attempt_id
            ],
        )?;
        if workspace_changed != 1 || claim_changed != 1 || attempt_changed != 1 {
            bail!("workspace claim tuple changed before atomic publication")
        }
        if held && !crate::workflow::end::blocks_attempt(&transaction, &plan.attempt_id)? {
            let task_changed = transaction.execute(
                "UPDATE tasks SET attention='paused',version=version+1,updated_at=?1 WHERE id=?2 AND lifecycle NOT IN ('done','cancelled')",
                params![now, plan.task_id],
            )?;
            if task_changed != 1 {
                bail!("held task changed before atomic workspace publication")
            }
        }
        crate::ledger::publish_workspace_lessons(
            &transaction,
            &plan.attempt_id,
            lessons,
            workspace_elapsed,
        )?;
        transaction.commit()?;
        plan.state = if held { "ready_held" } else { "ready" }.into();
        Ok(Some(plan))
    }

    pub(crate) fn validate_dependencies(
        connection: &Connection,
        task_id: &str,
        repository: &crate::workspace::RepositoryInfo,
        base: &str,
        record: bool,
    ) -> Result<()> {
        let mut statement = connection.prepare(
            "SELECT d.depends_on_task_id,d.integration_commit,d.integration_manifest_hash,
                    s.manifest_json,s.id,s.manifest_hash
             FROM task_dependencies d
             JOIN attempts a ON a.id=(SELECT accepted.id FROM attempts accepted
               WHERE accepted.task_id=d.depends_on_task_id AND accepted.status='done'
                 AND accepted.accepted_snapshot_id IS NOT NULL
               ORDER BY accepted.created_at DESC,accepted.rowid DESC LIMIT 1)
             LEFT JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id AND s.complete=1
             WHERE d.task_id=?1",
        )?;
        let rows = statement
            .query_map(params![task_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for (depends_on, recorded_commit, expected_hash, manifest_json, snapshot, accepted_hash) in
            rows
        {
            let (Some(manifest_json), Some(snapshot), Some(accepted_hash)) =
                (manifest_json, snapshot, accepted_hash)
            else {
                bail!("The accepted dependency snapshot is missing or incomplete. Review the dependency before starting again.")
            };
            let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(&manifest_json)?;
            let observed_hash = crate::store::json_hash(&manifest)?;
            if observed_hash != accepted_hash
                || manifest.repository_identity != repository.identity
                || expected_hash
                    .as_deref()
                    .is_some_and(|value| value != observed_hash)
            {
                bail!("accepted dependency snapshot changed")
            }
            if crate::delivery::dependencies::verified(
                connection,
                repository,
                &snapshot,
                &observed_hash,
                base,
            )?
            .is_some()
            {
                if let Some(commit) = recorded_commit.as_deref() {
                    if !crate::workspace::is_ancestor(repository, commit, base)? {
                        bail!("The confirmed integration is outside the selected branch.");
                    }
                    crate::delivery::dependencies::verified(
                        connection,
                        repository,
                        &snapshot,
                        &observed_hash,
                        commit,
                    )?;
                }
                continue;
            }
            let automatic = recorded_commit.is_none();
            let commit = match recorded_commit {
                Some(commit) => commit,
                None => crate::snapshot::clean_candidate_commit(repository, &manifest)?
                    .ok_or_else(|| {
                        anyhow!("dirty dependency requires an explicit integration commit")
                    })?,
            };
            if !crate::workspace::is_ancestor(repository, &commit, base)? {
                bail!("integration commit {commit} is not in current base")
            }
            crate::snapshot::verify_integration(repository, &manifest, &commit)?;
            if commit != base {
                crate::snapshot::verify_integration(repository, &manifest, base)?;
            }
            if automatic && record {
                let changed = connection.execute(
                    "UPDATE task_dependencies SET integration_commit=?1,integration_manifest_hash=?2,
                       verified_at=?3,verification_json=?4
                     WHERE task_id=?5 AND depends_on_task_id=?6 AND integration_commit IS NULL
                       AND integration_manifest_hash IS NULL AND EXISTS(
                         SELECT 1 FROM snapshots s JOIN attempts a ON a.accepted_snapshot_id=s.id
                         WHERE a.id=(SELECT id FROM attempts WHERE task_id=?6 AND status='done'
                           AND accepted_snapshot_id IS NOT NULL ORDER BY created_at DESC,rowid DESC LIMIT 1)
                           AND s.attempt_id=a.id AND s.complete=1 AND s.manifest_json=?7
                           AND s.id=?8 AND s.manifest_hash=?2
                           AND EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
                             WHERE t.id=?5 AND p.repository_identity=?9))",
                    params![
                        commit,
                        observed_hash,
                        Utc::now().to_rfc3339(),
                        serde_json::json!({"automatic":"clean_candidate_ancestry",
                            "candidate_head":commit,"repository_identity":repository.identity}).to_string(),
                        task_id,
                        depends_on,
                        manifest_json,
                        snapshot,
                        repository.identity
                    ],
                )?;
                if changed != 1 {
                    bail!("Dependency integration changed during verification. Review the dependency before starting again.")
                }
            } else if !automatic && expected_hash.is_none() {
                bail!("Recorded dependency integration has no accepted manifest. Record integration again.")
            }
        }
        Ok(())
    }

    pub(crate) fn release_claim(
        &self,
        plan: &DispatchPlan,
        reason: &str,
    ) -> Result<Option<DispatchPlan>> {
        if crate::delivery::target::materialize::activation::linked(
            &*self.store.lock()?,
            &plan.attempt_id,
        )? {
            return self.fail_claim(
                plan,
                reason,
                serde_json::json!({"stage":"replacement_reservation"}),
            );
        }
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        transaction.execute(
            "UPDATE claims SET state='failed',updated_at=?1 WHERE attempt_id=?2",
            params![now, plan.attempt_id],
        )?;
        transaction.execute(
            "UPDATE workspaces SET state='failed',updated_at=?1 WHERE attempt_id=?2",
            params![now, plan.attempt_id],
        )?;
        transaction.execute(
            "UPDATE task_branch_owners SET state='retained'
            WHERE attempt_id=?1 AND state='reserved'",
            [&plan.attempt_id],
        )?;
        transaction.execute(
            "UPDATE attempts SET status='failed',updated_at=?1 WHERE id=?2",
            params![now, plan.attempt_id],
        )?;
        // Both Full access and Start are spent even if workspace preparation fails.
        let one_shot: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE attempt_id=?1)
             OR EXISTS(SELECT 1 FROM audit_events e JOIN operation_receipts r ON r.operation_id=e.operation_id
                WHERE e.entity_kind='attempt' AND e.entity_id=?1 AND e.event_code='workspace.dispatch_intent'
                  AND ((r.actor_key='human_control' AND r.operation_kind='human_command')
                    OR (r.operation_kind='mobile_companion' AND r.actor_key GLOB 'mobile-start:*'
                      AND r.actor_key=json_extract(r.result_json,'$.detail.mobile.actor')
                      AND json_extract(r.result_json,'$.detail.mobile.key.feature')='start'
                      AND json_extract(r.result_json,'$.detail.mobile.key.target.task')=?2
                      AND json_extract(r.result_json,'$.detail.mobile.marker.kind')='start'
                      AND json_extract(r.result_json,'$.detail.start_id')=e.operation_id))
                  AND json_extract(r.result_json,'$.entity_id')=?2
                  AND json_extract(r.result_json,'$.state')='start_requested')",
            params![plan.attempt_id, plan.task_id],
            |row| row.get(0),
        )?;
        transaction.execute(
            "UPDATE tasks SET lifecycle=?3,attention='blocked',version=version+1,updated_at=?1,
                ready_at=CASE WHEN ?3='ready' THEN ready_at END WHERE id=?2",
            params![
                now,
                plan.task_id,
                if one_shot { "backlog" } else { "ready" }
            ],
        )?;
        transaction.commit()?;
        bail!("{reason}")
    }

    fn fail_claim(
        &self,
        plan: &DispatchPlan,
        reason: &str,
        observation: serde_json::Value,
    ) -> Result<Option<DispatchPlan>> {
        record_workspace_reservation_recovery(
            &self.store,
            &plan.attempt_id,
            &plan.workspace_id,
            reason,
            observation,
        )?;
        bail!("{reason}")
    }

    pub fn reconcile_unknown(&self) -> Result<Vec<String>> {
        let connection = self.store.lock()?;
        // An unfinished rework child's workspace belongs to `prepare_rework`:
        // its claim stays with the parent until that path transfers it.
        let mut statement = connection.prepare(
            "SELECT w.id,w.path,w.base_revision,w.repository_identity,w.attempt_id,w.policy_json,
                    EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=a.id)
             FROM workspaces w JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id
             WHERE p.internal_purpose IS NULL AND a.setup_operation_id IS NULL
               AND (w.state IN ('reserved','unknown','recovery_required')
                    OR (w.state='ready' AND a.status='workspace_reserved'))
               AND a.status NOT IN ('cancelled','done','failed')
               AND t.lifecycle NOT IN ('done','cancelled','ending')
               AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM rework_intents ri WHERE ri.new_attempt_id=w.attempt_id
                 AND ri.state NOT IN ('completed','cancelled'))",
        )?;
        let rows = statement
            .query_map([], |row| {
                let policy_json = match row.get_ref(5)? {
                    rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes)
                        .map(str::to_owned)
                        .map_err(|error| anyhow!("workspace policy is not valid UTF-8: {error}")),
                    value => Err(anyhow!(
                        "workspace policy has SQLite type {}, expected TEXT",
                        value.data_type()
                    )),
                };
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    policy_json,
                    row.get::<_, bool>(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        drop(connection);
        let mut recovered = Vec::new();
        for (workspace, path, base, identity, attempt, policy_json, has_claim) in rows {
            if !has_claim && fence_workspace_without_claim(&self.store, &attempt, &workspace)? {
                continue;
            }
            let policy = policy_json.and_then(|raw| {
                let policy = serde_json::from_str(&raw)?;
                Ok((raw, crate::workspace::policy_mode(&policy)?))
            });
            let (policy_json, mode) = match policy {
                Ok(policy) => policy,
                Err(error) => {
                    record_workspace_reservation_recovery(
                        &self.store,
                        &attempt,
                        &workspace,
                        &format!("Startup could not read the recorded workspace policy: {error:#}"),
                        serde_json::json!({"stage":"startup_policy"}),
                    )?;
                    continue;
                }
            };
            if mode == crate::domain::WorkspaceMode::MainCheckout {
                match promote_workspace_reservation(&self.store, &workspace, &attempt) {
                    Ok(true) => recovered.push(attempt),
                    Ok(false) => {}
                    Err(error) => {
                        let error = local_workspace_recovery_error(error)?;
                        record_workspace_reservation_recovery(
                            &self.store,
                            &attempt,
                            &workspace,
                            &format!("Main checkout preparation needs recovery: {error:#}. The checkout was left unchanged."),
                            serde_json::json!({"stage":"main_checkout_startup","workspace_ownership":"borrowed_checkout"}),
                        )?;
                    }
                }
                continue;
            }
            {
                let mut connection = self.store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // A generic recovery record would fence the receipt's explicit migration recovery.
                if crate::trip::pending_attempt_migration(&tx, &attempt)?.is_some() {
                    let now = Utc::now().to_rfc3339();
                    tx.execute(
                        "UPDATE workspaces SET state='recovery_required',updated_at=?1
                         WHERE id=?2 AND attempt_id=?3 AND state IN ('reserved','recovery_required')",
                        params![now,workspace,attempt],
                    )?;
                    tx.execute(
                        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
                        params![now, attempt],
                    )?;
                    tx.execute(
                        "UPDATE tasks SET attention='needs_recovery',updated_at=?1
                         WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",
                        params![now, attempt],
                    )?;
                    tx.commit()?;
                    continue;
                }
            }
            if std::fs::symlink_metadata(&path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                && lost_owned_workspace(&*self.store.lock()?, &attempt)?
            {
                record_workspace_reservation_recovery(
                    &self.store,
                    &attempt,
                    &workspace,
                    LOST_WORKSPACE,
                    serde_json::json!({"stage":"startup_missing_owned_workspace","path_exists":false}),
                )?;
                continue;
            }
            let observed = if std::path::Path::new(&path).exists() {
                crate::workspace::inspect_for_registration(std::path::Path::new(&path))
                    .map(|repo| {
                        serde_json::json!({
                            "path_exists":true,
                            "repository_identity":repo.identity,
                            "head":repo.head,
                        })
                    })
                    .unwrap_or_else(|error| {
                        serde_json::json!({
                            "path_exists":true,"inspection_error":format!("{error:#}"),
                        })
                    })
            } else {
                serde_json::json!({"path_exists":false})
            };
            let valid = observed
                .get("repository_identity")
                .and_then(serde_json::Value::as_str)
                == Some(identity.as_str())
                && observed.get("head").and_then(serde_json::Value::as_str) == Some(base.as_str());
            let policy_validation = {
                let connection = self.store.lock()?;
                validate_workspace_recovery_policy(&connection, &attempt, &policy_json)
            }
            .and_then(|()| crate::workspace::require_no_gitlinks(Path::new(&path), &[&base]));
            let policy_error = match policy_validation {
                Ok(()) if valid => {
                    match promote_workspace_reservation(&self.store, &workspace, &attempt) {
                        Ok(true) => {
                            recovered.push(attempt);
                            continue;
                        }
                        Ok(false) => continue,
                        Err(error) if error.is::<successor::RemoteRequired>() => {
                            record_workspace_reservation_recovery(
                                &self.store,
                                &attempt,
                                &workspace,
                                &error.to_string(),
                                serde_json::json!({"stage":"replacement_remote"}),
                            )?;
                            continue;
                        }
                        Err(error) => {
                            let error = local_workspace_recovery_error(error)?;
                            Some(format!("{error:#}"))
                        }
                    }
                }
                Ok(()) => None,
                Err(error) => {
                    let error = local_workspace_recovery_error(error)?;
                    Some(format!("{error:#}"))
                }
            };
            record_workspace_reservation_recovery(
                &self.store,
                &attempt,
                &workspace,
                "startup reconciliation could not prove the recorded workspace tuple",
                serde_json::json!({"filesystem":observed,"policy_error":policy_error}),
            )?;
        }
        Ok(recovered)
    }

    pub(crate) fn retry_workspace_reservation(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
    ) -> Result<OperationResult> {
        self.retry_workspace_reservation_inner(
            operation_id,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
            || {},
        )
    }

    #[doc(hidden)]
    pub fn synthetic_workspace_retry_interleaving_for_tests(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
        before_promotion: impl FnOnce(),
    ) -> Result<OperationResult> {
        if !self.store.compatibility_bundles.is_synthetic() {
            bail!("synthetic workspace recovery interleaving is unavailable in production")
        }
        self.retry_workspace_reservation_inner(
            operation_id,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
            before_promotion,
        )
    }

    fn retry_workspace_reservation_inner(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
        before_promotion: impl FnOnce(),
    ) -> Result<OperationResult> {
        {
            let connection = self.store.lock()?;
            crate::workflow::require_supported_attempt_execution(&connection, attempt_id)?;
        }
        let preparation_guard = self.store.try_root_preparation_guard()?;
        let request = serde_json::json!({
            "operation":"retry_workspace_reservation","task_id":task_id,
            "attempt_id":attempt_id,"workspace_id":workspace_id,
            "expected_version":expected_version,
        });
        let request_hash = crate::store::json_hash(&request)?;
        {
            let connection = self.store.lock()?;
            let policy_json: Option<String> = connection
                .query_row(
                    "SELECT policy_json FROM workspaces WHERE id=?1",
                    params![workspace_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(policy_json) = policy_json {
                if crate::workspace::policy_mode(&serde_json::from_str(&policy_json)?)?
                    == crate::domain::WorkspaceMode::MainCheckout
                {
                    let policy: serde_json::Value = serde_json::from_str(&policy_json)?;
                    crate::workflow::validate_workspace_checkout(&connection, task_id, &policy)?;
                }
            }
        }
        let identity: String = self.store.lock()?.query_row(
            "SELECT repository_identity FROM workspaces WHERE id=?1 AND attempt_id=?2",
            params![workspace_id, attempt_id],
            |row| row.get(0),
        )?;
        let repository_guard = self
            .store
            .cleanup
            .prepare(&identity)?
            .context(crate::workspace::cleanup::WAIT)?;
        let Some(tuple) = reserve_workspace_recovery_operation(
            &self.store,
            operation_id,
            "retry_workspace_reservation",
            &request_hash,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
        )?
        else {
            return self
                .store
                .operation_receipt(
                    operation_id,
                    "human_control",
                    "workspace_recovery",
                    &request_hash,
                )?
                .map(serde_json::from_value)
                .transpose()?
                .ok_or_else(|| anyhow!("workspace recovery receipt disappeared"));
        };
        let pin = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            let absent = std::fs::symlink_metadata(&tuple.workspace_path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            let prepare = if absent && lost_owned_workspace(&connection, attempt_id)? {
                Err(anyhow!(LOST_WORKSPACE))
            } else {
                crate::workspace::branch::verify_fresh_recovery(&connection, attempt_id).and_then(
                    |()| {
                        if absent {
                            crate::workspace::reservation::materialize_input(
                                &connection,
                                attempt_id,
                            )?;
                        }
                        Ok(())
                    },
                )
            };
            prepare.and_then(|_| crate::workspace::reservation::pinned(&connection, attempt_id))
        };
        let source = crate::workspace::inspect_for_registration(&tuple.repository_path);
        let source_ok = source.as_ref().is_ok_and(|repository| {
            repository.identity == tuple.repository_identity
                && pin.as_ref().is_ok_and(|base| {
                    base.as_ref().unwrap_or(&repository.head) == &tuple.base_revision
                })
        });
        if !source_ok {
            let reason = match (source, pin) {
                (Err(error), _) => format!("registered repository inspection failed: {error:#}"),
                (Ok(repo), Err(_)) if tuple.workspace_path.canonicalize().is_ok_and(|path| path==repo.root)
                    && crate::workspace::branch::managed(&*self.store.lock()?, attempt_id)? =>
                    "This task requires its separate isolated worktree. The Original folder cannot replace it.".to_owned(),
                (_, Err(error)) => format!("The reserved workspace could not be verified: {error:#}"),
                _ => "registered repository identity or base revision changed".to_owned(),
            };
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &reason,
                serde_json::json!({"stage":"retry_source_reinspection","reason":reason}),
            );
        }
        let repository = source.expect("source inspection was checked");
        if matches!(pin, Ok(Some(_))) {
            let dependencies = {
                let reader = self.store.independent_reader()?;
                let connection = reader.lock()?;
                Self::validate_dependencies(
                    &connection,
                    task_id,
                    &repository,
                    &tuple.base_revision,
                    false,
                )
            };
            if dependencies.is_err() {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    "Could not verify dependency changes in the reserved input. Review the dependencies before retrying.",
                    serde_json::json!({"stage":"retry_dependency_validation"}),
                );
            }
        }
        let recovery_policy = (|| -> Result<(String, bool, bool)> {
            let connection = self.store.lock()?;
            let policy_json: String = connection.query_row(
                "SELECT policy_json FROM workspaces WHERE id=?1",
                params![workspace_id],
                |row| row.get(0),
            )?;
            let main = crate::workspace::policy_mode(&serde_json::from_str(&policy_json)?)?
                == crate::domain::WorkspaceMode::MainCheckout;
            let single_agent = crate::workflow::attempt_family(&connection, attempt_id)?
                == crate::domain::WorkflowFamily::SingleAgent;
            Ok((policy_json, main, single_agent))
        })();
        let (policy_json, main, single_agent) = match recovery_policy {
            Ok(policy) => policy,
            Err(error) => {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Workspace preparation policy could not be read: {error:#}"),
                    serde_json::json!({"stage":"retry_policy"}),
                );
            }
        };
        let control_validation = {
            let connection = self.store.lock()?;
            require_workspace_recovery_without_cancellation(&connection, attempt_id)
        };
        if let Err(error) = control_validation {
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &error.to_string(),
                serde_json::json!({"stage":"retry_pending_cancellation"}),
            );
        }
        if single_agent {
            let validation = {
                let reader = self.store.independent_reader()?;
                let connection = reader.lock()?;
                crate::workflow::require_single_agent_workspace_recovery(&connection, attempt_id)
            };
            if let Err(error) = validation {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Single agent preparation cannot be restored safely: {error:#}"),
                    serde_json::json!({"stage":"retry_single_agent_authority","error":format!("{error:#}")}),
                );
            }
        }
        if main {
            let preparation = validate_borrowed_reservation(&self.store, attempt_id, &policy_json)
                .and_then(|()| {
                    if !single_agent {
                        crate::trip::materialize_project_policy(
                            &self.store,
                            attempt_id,
                            &tuple.workspace_path,
                        )?;
                    }
                    Ok(())
                });
            if let Err(error) = preparation {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Main preparation cannot be restored safely: {error:#}"),
                    serde_json::json!({"borrowed_checkout_unchanged":true}),
                );
            }
        } else {
            let observed = inspect_workspace_tuple(&tuple);
            let valid_existing = observed
                .get("repository_identity")
                .and_then(serde_json::Value::as_str)
                == Some(tuple.repository_identity.as_str())
                && observed.get("head").and_then(serde_json::Value::as_str)
                    == Some(tuple.base_revision.as_str());
            let fresh = std::fs::symlink_metadata(&tuple.workspace_path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if fresh {
                let reader = self.store.independent_reader()?;
                if lost_owned_workspace(&*reader.lock()?, attempt_id)? {
                    return retain_workspace_recovery(
                        &self.store,
                        operation_id,
                        &request_hash,
                        &tuple,
                        LOST_WORKSPACE,
                        serde_json::json!({"stage":"retry_missing_owned_workspace"}),
                    );
                }
                crate::workspace::branch::before_materialization(&*reader.lock()?, attempt_id)?;
                let inspect_editor = repository.head == tuple.base_revision
                    && !crate::workspace::branch::managed(&*self.store.lock()?, attempt_id)?;
                if let Err(error) = crate::workspace::create_worktree(
                    &repository,
                    &tuple.workspace_path,
                    &tuple.base_revision,
                    inspect_editor,
                ) {
                    return retain_workspace_recovery(
                        &self.store,
                        operation_id,
                        &request_hash,
                        &tuple,
                        &format!(
                            "explicit worktree retry could not establish an exact outcome: {error:#}"
                        ),
                        serde_json::json!({"stage":"retry_worktree_create","error":format!("{error:#}"),"before":observed}),
                    );
                }
            } else if !valid_existing {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    "the recorded workspace path exists but is not the exact expected worktree",
                    serde_json::json!({"stage":"retry_existing_worktree_reinspection","observed":observed}),
                );
            }
            if !workspace_path_matches_tuple(&tuple) {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    "the worktree created by the explicit retry did not match the immutable repository identity and base revision",
                    serde_json::json!({"stage":"retry_postcreate_reinspection","observed":inspect_workspace_tuple(&tuple)}),
                );
            }
            if let Err(error) = crate::workspace::require_no_gitlinks(
                &tuple.workspace_path,
                &[&tuple.base_revision],
            ) {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!(
                        "explicit worktree retry cannot safely prepare this repository: {error:#}"
                    ),
                    serde_json::json!({"stage":"retry_gitlink_inspection","error":format!("{error:#}")}),
                );
            }
            if let Err(error) = crate::workspace::branch::stage(&self.store, attempt_id, fresh) {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Cannot confirm workspace ownership. Keep this copy and check recovery. {error:#}"),
                    serde_json::json!({"stage":"retry_workspace_ownership"}),
                );
            }
            if !single_agent {
                if let Err(error) = crate::trip::materialize_project_policy(
                    &self.store,
                    &tuple.attempt_id,
                    &tuple.workspace_path,
                ) {
                    return retain_workspace_recovery(
                        &self.store,
                        operation_id,
                        &request_hash,
                        &tuple,
                        &format!(
                            "explicit worktree retry policy materialization requires recovery: {error:#}"
                        ),
                        serde_json::json!({"stage":"retry_policy_materialization","error":format!("{error:#}"),"after":inspect_workspace_tuple(&tuple)}),
                    );
                }
            }
        }
        if let Err(error) = crate::workspace::setup::prepare(&self.store, attempt_id) {
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &error.to_string(),
                serde_json::json!({"stage":"retry_workspace_setup"}),
            );
        }
        before_promotion();
        let detail = if main {
            serde_json::json!({"attempt_id":attempt_id,"workspace_path":tuple.workspace_path,
                "borrowed_checkout_unchanged":true,"fresh_provider_call":false})
        } else {
            serde_json::json!({"attempt_id":attempt_id,"task_id":task_id,
                "workspace_path":tuple.workspace_path.to_string_lossy(),
                "worktree_deleted":false,"fresh_provider_call":false})
        };
        let mut mode = successor::Mode::Retry {
            operation: operation_id,
            tuple: &tuple,
            guards: Some((preparation_guard, repository_guard)),
        };
        match publish_workspace_recovery(
            &self.store,
            operation_id,
            &request_hash,
            &tuple,
            detail,
            &mut mode,
        ) {
            Ok(result) => Ok(result),
            Err(error) => retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &format!("Workspace preparation changed before recovery publication: {error:#}"),
                serde_json::json!({"stage":"retry_promotion","error":format!("{error:#}")}),
            ),
        }
    }

    pub(crate) fn cancel_workspace_reservation(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
    ) -> Result<OperationResult> {
        let _preparation = self.store.try_root_preparation_guard()?;
        let request = serde_json::json!({
            "operation":"cancel_workspace_reservation","task_id":task_id,
            "attempt_id":attempt_id,"workspace_id":workspace_id,
            "expected_version":expected_version,
        });
        let request_hash = crate::store::json_hash(&request)?;
        let Some(tuple) = reserve_workspace_recovery_operation(
            &self.store,
            operation_id,
            "cancel_workspace_reservation",
            &request_hash,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
        )?
        else {
            return self
                .store
                .operation_receipt(
                    operation_id,
                    "human_control",
                    "workspace_recovery",
                    &request_hash,
                )?
                .map(serde_json::from_value)
                .transpose()?
                .ok_or_else(|| anyhow!("workspace recovery receipt disappeared"));
        };
        let observation = inspect_workspace_tuple(&tuple);
        let active_ownership = {
            let connection = self.store.lock()?;
            connection.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                     WHERE rg.attempt_id=?1 AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
                    UNION ALL
                    SELECT 1 FROM check_runs WHERE attempt_id=?1
                     AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous')
                 )",
                params![attempt_id],
                |row| row.get::<_, bool>(0),
            )?
        };
        if active_ownership {
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                "workspace cancellation is blocked while exact provider or check ownership remains active or uncertain",
                serde_json::json!({"stage":"cancel_ownership_inventory","workspace":observation}),
            );
        }
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = workspace_recovery_tuple_in(
            &transaction,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
        )?;
        if current.is_none() {
            let result = OperationResult {
                operation_id: operation_id.to_owned(),
                entity_kind: "workspace".to_owned(),
                entity_id: workspace_id.to_owned(),
                version: Some(expected_version),
                state: "workspace_recovery_stale".to_owned(),
                detail: serde_json::json!({
                    "task_id":task_id,
                    "attempt_id":attempt_id,
                    "workspace_path":tuple.workspace_path.to_string_lossy(),
                    "reason":"workspace recovery was reconciled or superseded before cancellation could commit",
                    "worktree_deleted":false,
                }),
            };
            finalize_workspace_recovery_operation_in(
                &transaction,
                operation_id,
                &request_hash,
                &result,
                &now,
            )?;
            transaction.commit()?;
            return Ok(result);
        }
        transaction.execute(
            "UPDATE workspaces SET state='abandoned',updated_at=?1 WHERE id=?2 AND attempt_id=?3",
            params![now, workspace_id, attempt_id],
        )?;
        transaction.execute(
            "UPDATE claims SET state='cancelled',updated_at=?1 WHERE id=?2 AND state='unknown'",
            params![now, tuple.claim_id],
        )?;
        transaction.execute(
            "UPDATE attempts SET status='cancelled',updated_at=?1 WHERE id=?2 AND status='needs_recovery'",
            params![now, attempt_id],
        )?;
        transaction.execute(
            "UPDATE tasks SET lifecycle='cancelled',attention='none',version=version+1,updated_at=?1
             WHERE id=?2 AND version=?3",
            params![now, task_id, expected_version],
        )?;
        transaction.execute(
            "UPDATE recovery_records SET state='resolved_workspace_cancelled',resolved_at=?1,updated_at=?1,
                    detail_json=json_set(detail_json,'$.cancellation_observation',json(?2),'$.worktree_deleted',false)
             WHERE attempt_id=?3 AND state='attention_required'
               AND json_extract(detail_json,'$.kind')='workspace_reservation'
               AND json_extract(detail_json,'$.workspace_id')=?4",
            params![now, observation.to_string(), attempt_id, workspace_id],
        )?;
        let result = OperationResult {
            operation_id: operation_id.to_owned(),
            entity_kind: "workspace".to_owned(),
            entity_id: workspace_id.to_owned(),
            version: Some(expected_version + 1),
            state: "workspace_reservation_cancelled".to_owned(),
            detail: serde_json::json!({
                "task_id":task_id,"attempt_id":attempt_id,"workspace_path":tuple.workspace_path.to_string_lossy(),
                "worktree_deleted":false,"surviving_path_requires_explicit_cleanup":tuple.workspace_path.exists(),
            }),
        };
        finalize_workspace_recovery_operation_in(
            &transaction,
            operation_id,
            &request_hash,
            &result,
            &now,
        )?;
        transaction.commit()?;
        Ok(result)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceRecoveryTuple {
    task_id: String,
    task_version: i64,
    attempt_id: String,
    workspace_id: String,
    claim_id: String,
    repository_identity: String,
    repository_path: PathBuf,
    base_revision: String,
    workspace_path: PathBuf,
}

fn workspace_recovery_tuple_in(
    transaction: &Connection,
    task_id: &str,
    attempt_id: &str,
    workspace_id: &str,
    expected_version: i64,
) -> Result<Option<WorkspaceRecoveryTuple>> {
    transaction
        .query_row(
            "SELECT a.task_id,a.id,w.id,c.id,w.repository_identity,p.repository_path,w.base_revision,w.path
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN workspaces w ON w.attempt_id=a.id JOIN claims c ON c.attempt_id=a.id
             WHERE t.id=?1 AND t.version=?2 AND a.id=?3 AND a.status='needs_recovery'
               AND t.lifecycle NOT IN ('done','cancelled') AND t.archived_at IS NULL
               AND w.id=?4 AND w.state IN ('unknown','recovery_required') AND c.state='unknown'
               AND NOT EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=a.id)
               AND c.task_id=t.id AND c.repository_identity=w.repository_identity
               AND EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id
                   AND r.state='attention_required'
                   AND json_extract(r.detail_json,'$.kind')='workspace_reservation'
                   AND json_extract(r.detail_json,'$.workspace_id')=w.id)",
            params![task_id, expected_version, attempt_id, workspace_id],
            |row| {
                Ok(WorkspaceRecoveryTuple {
                    task_id: row.get(0)?,
                    task_version: expected_version,
                    attempt_id: row.get(1)?,
                    workspace_id: row.get(2)?,
                    claim_id: row.get(3)?,
                    repository_identity: row.get(4)?,
                    repository_path: row.get::<_, String>(5)?.into(),
                    base_revision: row.get(6)?,
                    workspace_path: row.get::<_, String>(7)?.into(),
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn reserve_workspace_recovery_operation(
    store: &Store,
    operation_id: &str,
    operation: &str,
    request_hash: &str,
    task_id: &str,
    attempt_id: &str,
    workspace_id: &str,
    expected_version: i64,
) -> Result<Option<WorkspaceRecoveryTuple>> {
    if operation_id.trim().is_empty() {
        bail!("operation_id is required")
    }
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String)> = transaction
        .query_row(
            "SELECT request_hash,result_json FROM operation_receipts WHERE operation_id=?1
             AND actor_key='human_control' AND operation_kind='workspace_recovery'",
            params![operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((stored_hash, _)) = existing {
        if stored_hash != request_hash {
            bail!("operation ID was already used with different input")
        }
        transaction.commit()?;
        return Ok(None);
    }
    if operation == "retry_workspace_reservation" {
        crate::delivery::require_local_write(&transaction, attempt_id)?;
    }
    let tuple = workspace_recovery_tuple_in(
        &transaction,
        task_id,
        attempt_id,
        workspace_id,
        expected_version,
    )?
    .ok_or_else(|| {
        anyhow!("workspace recovery tuple is stale, terminal, or lacks its exact recovery record")
    })?;
    let now = Utc::now().to_rfc3339();
    let pending = OperationResult {
        operation_id: operation_id.to_owned(),
        entity_kind: "workspace".to_owned(),
        entity_id: workspace_id.to_owned(),
        version: Some(expected_version),
        state: "workspace_recovery_reserved".to_owned(),
        detail: serde_json::json!({"operation":operation,"attempt_id":attempt_id}),
    };
    transaction.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES(?1,'human_control','workspace_recovery',?2,?3,?4)",
        params![operation_id, request_hash, serde_json::to_string(&pending)?, now],
    )?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','workspace.recovery.reserved','workspace',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            workspace_id,
            serde_json::json!({"operation":operation,"attempt_id":attempt_id,"task_id":task_id}).to_string(),
            now
        ],
    )?;
    transaction.commit()?;
    Ok(Some(tuple))
}

fn publish_workspace_recovery<'a>(
    store: &'a Store,
    operation_id: &str,
    request_hash: &str,
    tuple: &WorkspaceRecoveryTuple,
    detail: serde_json::Value,
    mode: &mut successor::Mode<'a>,
) -> Result<OperationResult> {
    let prepared =
        prepare_workspace_promotion(store, &tuple.workspace_id, &tuple.attempt_id, mode)?;
    let now = Utc::now().to_rfc3339();
    let mut connection = store.admission_connection()?;
    let transaction =
        connection.transaction_with_behavior(successor::publication(prepared.replay.as_ref()))?;
    if workspace_recovery_tuple_in(
        &transaction,
        &tuple.task_id,
        &tuple.attempt_id,
        &tuple.workspace_id,
        tuple.task_version,
    )?
    .as_ref()
        != Some(tuple)
        || !latest_recovery(&transaction, &tuple.workspace_id, operation_id)?
    {
        bail!("workspace recovery tuple is stale or terminal")
    }
    if !promote_workspace_reservation_in(
        &transaction,
        &tuple.workspace_id,
        &tuple.attempt_id,
        prepared,
        &now,
    )? {
        bail!("workspace reservation did not promote")
    }
    let version = transaction.query_row(
        "SELECT version FROM tasks WHERE id=?1",
        params![tuple.task_id],
        |row| row.get(0),
    )?;
    let result = OperationResult {
        operation_id: operation_id.into(),
        entity_kind: "workspace".into(),
        entity_id: tuple.workspace_id.clone(),
        version: Some(version),
        state: "workspace_reservation_recovered".into(),
        detail,
    };
    finalize_workspace_recovery_operation_in(
        &transaction,
        operation_id,
        request_hash,
        &result,
        &now,
    )?;
    transaction.commit()?;
    Ok(result)
}

fn finalize_workspace_recovery_operation_in(
    transaction: &rusqlite::Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    result: &OperationResult,
    now: &str,
) -> Result<()> {
    let changed = transaction.execute(
        "UPDATE operation_receipts SET result_json=?1 WHERE operation_id=?2
         AND actor_key='human_control' AND operation_kind='workspace_recovery' AND request_hash=?3
         AND json_extract(result_json,'$.state')='workspace_recovery_reserved'",
        params![serde_json::to_string(result)?, operation_id, request_hash],
    )?;
    if changed != 1 {
        bail!("workspace recovery receipt is missing or changed")
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','workspace.recovery.finalized','workspace',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            &result.entity_id,
            serde_json::to_string(result)?,
            now
        ],
    )?;
    Ok(())
}

// A GitHub read releases preparation ownership. A newer recovery can then
// supersede the reader even if the workspace tuple has not changed.
fn latest_recovery(db: &Connection, workspace: &str, operation: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT operation_id=?1 FROM audit_events
         WHERE entity_kind='workspace' AND entity_id=?2 AND event_code='workspace.recovery.reserved'
         ORDER BY rowid DESC LIMIT 1",
        params![operation, workspace],
        |r| r.get(0),
    )?)
}

fn retain_workspace_recovery(
    store: &Store,
    operation_id: &str,
    request_hash: &str,
    tuple: &WorkspaceRecoveryTuple,
    reason: &str,
    observation: serde_json::Value,
) -> Result<OperationResult> {
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = workspace_recovery_tuple_in(
        &transaction,
        &tuple.task_id,
        &tuple.attempt_id,
        &tuple.workspace_id,
        tuple.task_version,
    )?;
    // Filesystem work can outlive cancellation or another recovery. Only the
    // original recovery tuple may be held again; a late failure owns its receipt.
    let result = if current.as_ref() == Some(tuple)
        && latest_recovery(&transaction, &tuple.workspace_id, operation_id)?
    {
        record_workspace_reservation_recovery_in(
            &transaction,
            &tuple.attempt_id,
            Some(&tuple.task_id),
            &tuple.workspace_id,
            reason,
            observation,
        )?;
        OperationResult {
            operation_id: operation_id.to_owned(),
            entity_kind: "workspace".to_owned(),
            entity_id: tuple.workspace_id.clone(),
            version: None,
            state: "workspace_recovery_required".to_owned(),
            detail: serde_json::json!({
                "task_id":tuple.task_id,"attempt_id":tuple.attempt_id,"reason":reason,
                "worktree_deleted":false,
            }),
        }
    } else {
        OperationResult {
            operation_id: operation_id.to_owned(),
            entity_kind: "workspace".to_owned(),
            entity_id: tuple.workspace_id.clone(),
            version: None,
            state: "workspace_recovery_stale".to_owned(),
            detail: serde_json::json!({
                "task_id":tuple.task_id,"attempt_id":tuple.attempt_id,
                "reason":"Workspace recovery was reconciled or superseded before this operation could record its failure.",
                "worktree_deleted":false,
            }),
        }
    };
    finalize_workspace_recovery_operation_in(
        &transaction,
        operation_id,
        request_hash,
        &result,
        &Utc::now().to_rfc3339(),
    )?;
    transaction.commit()?;
    Ok(result)
}

fn inspect_workspace_tuple(tuple: &WorkspaceRecoveryTuple) -> serde_json::Value {
    if !tuple.workspace_path.exists() {
        return serde_json::json!({"path_exists":false,"path":tuple.workspace_path});
    }
    crate::workspace::inspect_for_registration(&tuple.workspace_path)
        .map(|repository| {
            serde_json::json!({
                "path_exists":true,"path":tuple.workspace_path,
                "repository_identity":repository.identity,"head":repository.head,
            })
        })
        .unwrap_or_else(|error| {
            serde_json::json!({
                "path_exists":true,"path":tuple.workspace_path,
                "inspection_error":format!("{error:#}"),
            })
        })
}

fn workspace_path_matches_tuple(tuple: &WorkspaceRecoveryTuple) -> bool {
    let observed = inspect_workspace_tuple(tuple);
    observed
        .get("repository_identity")
        .and_then(serde_json::Value::as_str)
        == Some(tuple.repository_identity.as_str())
        && observed.get("head").and_then(serde_json::Value::as_str)
            == Some(tuple.base_revision.as_str())
}

pub(crate) fn record_workspace_reservation_recovery(
    store: &Store,
    attempt_id: &str,
    workspace_id: &str,
    reason: &str,
    observation: serde_json::Value,
) -> Result<()> {
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    record_workspace_reservation_recovery_in(
        &transaction,
        attempt_id,
        None,
        workspace_id,
        reason,
        observation,
    )?;
    transaction.commit()?;
    Ok(())
}

pub(crate) fn record_workspace_reservation_recovery_in(
    transaction: &Transaction<'_>,
    attempt_id: &str,
    expected_task_id: Option<&str>,
    workspace_id: &str,
    reason: &str,
    observation: serde_json::Value,
) -> Result<()> {
    // A late producer must not reopen an already committed cancellation.
    let cancelled: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
         JOIN claims c ON c.attempt_id=a.id WHERE a.id=?1 AND w.id=?2
           AND (?3 IS NULL OR a.task_id=?3) AND a.status='cancelled'
           AND w.state='abandoned' AND c.state='cancelled')",
        params![attempt_id, workspace_id, expected_task_id],
        |row| row.get(0),
    )?;
    if cancelled {
        return Ok(());
    }
    let now = Utc::now().to_rfc3339();
    let (task_id, claim_id, identity, path, base, repository_path): (
        String,
        String,
        String,
        String,
        String,
        String,
    ) = transaction.query_row(
        "SELECT a.task_id,c.id,w.repository_identity,w.path,w.base_revision,p.repository_path
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN claims c ON c.attempt_id=a.id JOIN workspaces w ON w.attempt_id=a.id
             JOIN projects p ON p.id=t.project_id
             WHERE a.id=?1 AND w.id=?2 AND (?3 IS NULL OR a.task_id=?3)",
        params![attempt_id, workspace_id, expected_task_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    transaction.execute(
        "UPDATE workspaces SET state='recovery_required',updated_at=?1
         WHERE id=?2 AND attempt_id=?3",
        params![now, workspace_id, attempt_id],
    )?;
    transaction.execute(
        "UPDATE claims SET state='unknown',updated_at=?1 WHERE id=?2 AND attempt_id=?3",
        params![now, claim_id, attempt_id],
    )?;
    transaction.execute(
        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
        params![now, attempt_id],
    )?;
    // Generic Cancel shares pause_requested with Pause. Only a failed Cancel
    // that produced this task revision can yield to recovery.
    transaction.execute(
        "UPDATE tasks SET attention='needs_recovery',version=version+CASE WHEN attention='needs_recovery' THEN 0 ELSE 1 END,updated_at=?1 WHERE id=?2
           AND attention NOT IN ('paused','restart_parked','resume_failed')
           AND (attention <> 'pause_requested' OR (
               EXISTS(SELECT 1 FROM controls WHERE attempt_id=?3 AND kind='cancel'
                   AND state='recovery_required' AND expected_version=tasks.version-1)
               AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?3 AND kind='pause_now'
                   AND state NOT IN ('rejected','finished','cancelled','superseded'))
           ))
           AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?2)",
        params![now, task_id, attempt_id],
    )?;
    let detail = serde_json::json!({
        "kind":"workspace_reservation",
        "workspace_id":workspace_id,
        "claim_id":claim_id,
        "attempt_id":attempt_id,
        "task_id":task_id,
        "repository_identity":identity,
        "repository_path":repository_path,
        "worktree_path":path,
        "base_revision":base,
        "reason":reason,
        "observed_filesystem":observation,
        "observed_at":now,
    });
    let existing: Option<String> = transaction
        .query_row(
            "SELECT id FROM recovery_records WHERE attempt_id=?1 AND state='attention_required'
               AND json_extract(detail_json,'$.kind')='workspace_reservation'
               AND json_extract(detail_json,'$.workspace_id')=?2 ORDER BY created_at DESC LIMIT 1",
            params![attempt_id, workspace_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        transaction.execute(
            "UPDATE recovery_records SET detail_json=?1,updated_at=?2 WHERE id=?3",
            params![detail.to_string(), now, id],
        )?;
    } else {
        transaction.execute(
            "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
             VALUES(?1,?2,'attention_required',?3,?4,?4)",
            params![
                uuid::Uuid::new_v4().to_string(),
                attempt_id,
                detail.to_string(),
                now
            ],
        )?;
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','workspace.reservation.recovery_required','workspace',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            workspace_id,
            detail.to_string(),
            now
        ],
    )?;
    Ok(())
}

// Only known, static workspace failures can identify a more specific pre-creation stage.
fn reservation_hold(error: &anyhow::Error) -> (&'static str, &'static str) {
    if error.is::<crate::workspace::branch::TaskBranchOccupied>() {
        return (
            "repository_inspection",
            "The task branch is already in use. Keep the existing work and review the task branch.",
        );
    }
    match error.downcast_ref::<&'static str>().copied() {
        Some("Selected edits changed or are unavailable. Preview workspace setup again."
            | "Selected edits changed. Review workspace setup again."
            | "Check out the exact starting branch and commit to include unfinished edits."
            | "The reviewed input changed. Review the workspace again.") => (
            "repository_inspection",
            "The selected edits or checkout changed. Keep your files and review a new workspace selection before starting again.",
        ),
        Some("The project folder changed. Validate and relink it in Project settings.") => (
            "repository_identity",
            "The project registration changed after reservation. Verify the project folder in Project settings before retrying.",
        ),
        Some("Resolve the pending publication or merge before changing this workspace.") => (
            "repository_inspection",
            "Resolve the pending publication or merge before retrying workspace preparation.",
        ),
        Some("The starting branch changed before the workspace could be prepared."
            | "Choose an existing, unambiguous local starting branch in Workspace setup.") => (
            "repository_base_revision",
            "Check the selected starting branch and its reserved commit before retrying.",
        ),
        Some("The task's reserved commit or workspace identity changed.") => (
            "repository_inspection",
            "Check the reserved commit and workspace identity before retrying.",
        ),
        _ => (
            "repository_inspection",
            "Review the workspace reservation and project settings before retrying.",
        ),
    }
}

fn local_workspace_recovery_error(error: anyhow::Error) -> Result<anyhow::Error> {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(|error| {
                !matches!(error, rusqlite::Error::QueryReturnedNoRows)
                    && error.sqlite_error_code() != Some(rusqlite::ErrorCode::ConstraintViolation)
            })
    }) {
        return Err(
            error.context("Workspace startup reconciliation could not use the state database")
        );
    }
    Ok(error)
}

fn fence_workspace_without_claim(store: &Store, attempt: &str, workspace: &str) -> Result<bool> {
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task: Option<String> = tx
        .query_row(
            "SELECT a.task_id FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
             JOIN tasks t ON t.id=a.task_id
             WHERE a.id=?1 AND w.id=?2 AND a.status NOT IN ('cancelled','done','failed')
               AND t.lifecycle NOT IN ('done','cancelled')
               AND NOT EXISTS(SELECT 1 FROM claims WHERE attempt_id=a.id)",
            params![attempt, workspace],
            |row| row.get(0),
        )
        .optional()?;
    let Some(task) = task else {
        return Ok(false);
    };
    let now = Utc::now().to_rfc3339();
    tx.execute(
        "UPDATE workspaces SET state='recovery_required',updated_at=?1
         WHERE id=?2 AND state!='recovery_required'",
        params![now, workspace],
    )?;
    tx.execute(
        "UPDATE attempts SET status='needs_recovery',updated_at=?1
         WHERE id=?2 AND status!='needs_recovery'",
        params![now, attempt],
    )?;
    tx.execute(
        "UPDATE tasks SET attention='needs_recovery',version=version+1,updated_at=?1
         WHERE id=?2 AND attention!='needs_recovery'",
        params![now, task],
    )?;
    let recorded = tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         SELECT ?1,?1,'service','workspace.reservation.missing_claim','workspace',?2,
                json_object('attempt_id',?3,'task_id',?4,'reason','Workspace reservation has no required claim'),?5
         WHERE NOT EXISTS(SELECT 1 FROM audit_events
           WHERE event_code='workspace.reservation.missing_claim' AND entity_kind='workspace' AND entity_id=?2)",
        params![uuid::Uuid::new_v4().to_string(), workspace, attempt, task, now],
    )?;
    tx.commit()?;
    if recorded == 1 {
        tracing::error!(
            workspace_id = %workspace,
            attempt_id = %attempt,
            task_id = %task,
            "Workspace reservation fenced because its claim is missing"
        );
    }
    Ok(true)
}

fn validate_borrowed_reservation(store: &Store, attempt: &str, policy_json: &str) -> Result<()> {
    let policy: serde_json::Value = serde_json::from_str(policy_json)?;
    let (task, path, repository, base, baseline): (String, String, String, String, String) = {
        let connection = store.lock()?;
        connection.query_row("SELECT a.task_id,w.path,p.repository_path,w.base_revision,b.manifest_json FROM workspaces w
            JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
            JOIN claims c ON c.attempt_id=a.id AND c.repository_identity=w.repository_identity AND c.state IN ('reserved','unknown','running')
            JOIN snapshots b ON b.id=json_extract(w.policy_json,'$.baseline_snapshot_id') AND b.attempt_id=a.id AND b.workspace_id=w.id
              AND b.kind='baseline' AND b.complete=1 WHERE a.id=?1 AND w.policy_json=?2",params![attempt,policy_json], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))?
    };
    let reader = store.independent_reader()?;
    let connection = reader.lock()?;
    crate::workflow::validate_workspace_checkout(&connection, &task, &policy)?;
    let active: bool =
        connection.query_row(crate::review::ACTIVE_WRITER_SQL, params![attempt], |row| {
            row.get(0)
        })?;
    drop(connection);
    if active {
        bail!("Exact writer quiescence is required before recovering Main preparation")
    }
    let repository = crate::workspace::inspect(Path::new(&repository))?;
    crate::workspace::prepare(&repository, Path::new(&path), &base, &policy)?;
    if !crate::snapshot::verify_materialized(&serde_json::from_str(&baseline)?, Path::new(&path))? {
        bail!("Starting checkout bytes changed or the baseline is unavailable; restore the reviewed starting state or cancel and authorize a new task")
    }
    Ok(())
}

fn require_workspace_recovery_without_cancellation(
    connection: &Connection,
    attempt_id: &str,
) -> Result<()> {
    let cancellation_pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1 AND kind='cancel'
           AND state IN ('requested','draining','recovery_required'))",
        params![attempt_id],
        |row| row.get(0),
    )?;
    if cancellation_pending {
        bail!("Cancellation is still pending. Choose Verify and cancel reservation to finish cancelling this task.")
    }
    Ok(())
}

fn validate_workspace_recovery_policy(
    connection: &Connection,
    attempt_id: &str,
    policy_json: &str,
) -> Result<()> {
    require_workspace_recovery_without_cancellation(connection, attempt_id)?;
    match crate::workflow::attempt_family(connection, attempt_id)? {
        crate::domain::WorkflowFamily::Trip => {
            crate::trip::validate_materialized_policy(policy_json)?;
            Ok(())
        }
        crate::domain::WorkflowFamily::SingleAgent => {
            let task_id: String = connection.query_row(
                "SELECT task_id FROM attempts WHERE id=?1",
                params![attempt_id],
                |row| row.get(0),
            )?;
            crate::workflow::validate_workspace_checkout(
                connection,
                &task_id,
                &serde_json::from_str(policy_json)?,
            )?;
            crate::workflow::require_single_agent_workspace_recovery_state(connection, attempt_id)?;
            Ok(())
        }
    }
}

#[derive(PartialEq, Eq)]
struct WorkspacePromotionIdentity {
    path: PathBuf,
    repository_path: PathBuf,
    identity: String,
    base: String,
}

fn single_agent_promotion_identity(
    connection: &Connection,
    attempt_id: &str,
    workspace_id: &str,
) -> Result<Option<WorkspacePromotionIdentity>> {
    if crate::workflow::attempt_family(connection, attempt_id)?
        != crate::domain::WorkflowFamily::SingleAgent
    {
        return Ok(None);
    }
    Ok(Some(connection.query_row(
        "SELECT w.path,p.repository_path,w.repository_identity,w.base_revision
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         JOIN workspaces w ON w.attempt_id=a.id WHERE a.id=?1 AND w.id=?2",
        params![attempt_id, workspace_id],
        |row| {
            Ok(WorkspacePromotionIdentity {
                path: row.get::<_, String>(0)?.into(),
                repository_path: row.get::<_, String>(1)?.into(),
                identity: row.get(2)?,
                base: row.get(3)?,
            })
        },
    )?))
}

struct PreparedWorkspacePromotion {
    replay: Option<successor::Verified>,
    setup_binding: Option<String>,
    policy_json: String,
    main: bool,
    single_agent_identity: Option<WorkspacePromotionIdentity>,
    lessons: Option<crate::ledger::PreparedLessons>,
}

const LOST_WORKSPACE: &str = "The registered task copy is missing. Restore the original task copy and its Git registration before retrying.";

fn lost_owned_workspace(db: &Connection, attempt: &str) -> Result<bool> {
    // Fresh planning links the parent before creating the child's first worktree.
    let fresh = crate::workspace::branch::fresh_parent(db, attempt)?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces w JOIN delivery_workspaces d ON d.workspace_id=w.id
          WHERE w.attempt_id=?1) OR EXISTS(SELECT 1 FROM task_branch_owners
          WHERE attempt_id=?1 AND (state!='reserved' OR parent IS NOT ?2))",
        params![attempt, fresh],
        |r| r.get(0),
    )?)
}

fn prepare_workspace_promotion<'a>(
    store: &'a Store,
    workspace_id: &str,
    attempt_id: &str,
    mode: &mut successor::Mode<'a>,
) -> Result<PreparedWorkspacePromotion> {
    let (policy_json, single_agent_identity) = {
        let reader = store.independent_reader()?;
        let connection = reader.lock()?;
        crate::workspace::branch::verify(&connection, attempt_id)?;
        crate::workspace::branch::verify_fresh_recovery(&connection, attempt_id)?;
        if let Some((task, base)) =
            crate::workspace::reservation::pin_binding(&connection, attempt_id)?
        {
            if connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_dependencies WHERE task_id=?1)",
                [&task],
                |r| r.get::<_, bool>(0),
            )? {
                let (repo, _) = crate::workspace::reservation::project(&connection, &task)?;
                Scheduler::validate_dependencies(&connection, &task, &repo, &base, false)?;
            }
        }
        let policy_json: String = connection.query_row(
            "SELECT policy_json FROM workspaces WHERE id=?1 AND attempt_id=?2",
            params![workspace_id, attempt_id],
            |row| row.get(0),
        )?;
        let identity = single_agent_promotion_identity(&connection, attempt_id, workspace_id)?;
        if identity.is_some() {
            crate::workflow::require_single_agent_workspace_recovery(&connection, attempt_id)?;
        }
        (policy_json, identity)
    };
    let main = crate::workspace::policy_mode(&serde_json::from_str(&policy_json)?)?
        == crate::domain::WorkspaceMode::MainCheckout;
    if main {
        validate_borrowed_reservation(store, attempt_id, &policy_json)?;
    }
    if let Some(binding) = &single_agent_identity {
        let repository = crate::workspace::inspect_for_registration(&binding.repository_path)?;
        let workspace = crate::workspace::inspect_for_registration(&binding.path)?;
        if repository.identity != binding.identity
            || (main && repository.head != binding.base)
            || workspace.identity != binding.identity
            || workspace.head != binding.base
            || workspace.root != binding.path.canonicalize()?
            || (!main && workspace.root == repository.root)
        {
            bail!("Single agent recovery requires its exact repository, starting revision and separate isolated worktree")
        }
    }
    Ok(PreparedWorkspacePromotion {
        setup_binding: crate::workspace::setup::ready_binding(store, attempt_id)?,
        policy_json,
        main,
        single_agent_identity,
        lessons: crate::ledger::prepare_lessons(
            store,
            attempt_id,
            crate::ledger::lesson_deadline(),
        ),
        replay: successor::prepare(store, attempt_id, mode)?,
    })
}

pub(crate) fn promote_workspace_reservation(
    store: &Store,
    workspace_id: &str,
    attempt_id: &str,
) -> Result<bool> {
    let prepared = prepare_workspace_promotion(
        store,
        workspace_id,
        attempt_id,
        &mut successor::Mode::Inspect,
    )?;
    let mut connection = store.admission_connection()?;
    let transaction =
        connection.transaction_with_behavior(successor::publication(prepared.replay.as_ref()))?;
    let promoted = promote_workspace_reservation_in(
        &transaction,
        workspace_id,
        attempt_id,
        prepared,
        &Utc::now().to_rfc3339(),
    )?;
    transaction.commit()?;
    Ok(promoted)
}

fn promote_workspace_reservation_in(
    transaction: &rusqlite::Transaction<'_>,
    workspace_id: &str,
    attempt_id: &str,
    prepared: PreparedWorkspacePromotion,
    now: &str,
) -> Result<bool> {
    let workspace_started = std::time::Instant::now();
    if crate::workspace::reservation::setup_binding(transaction, attempt_id)?
        != prepared.setup_binding
    {
        bail!("Workspace setup changed during recovery.");
    }
    if prepared.replay.is_none() {
        crate::workspace::branch::verify(transaction, attempt_id)?;
    }
    let (task_id, lifecycle, policy_json, workspace_state, attempt_status): (
        String,
        String,
        String,
        String,
        String,
    ) = transaction
        .query_row(
            "SELECT a.task_id,t.lifecycle,w.policy_json,w.state,a.status FROM attempts a
             JOIN tasks t ON t.id=a.task_id JOIN workspaces w ON w.attempt_id=a.id
             WHERE a.id=?1 AND w.id=?2
               AND ((a.status IN ('needs_recovery','workspace_reserved')
                       AND w.state IN ('reserved','unknown','recovery_required'))
                    OR (a.status='workspace_reserved' AND w.state='ready'))
               AND t.lifecycle NOT IN ('done','cancelled')",
            params![attempt_id, workspace_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| anyhow!("workspace recovery tuple is stale or terminal"))?;
    if policy_json != prepared.policy_json
        || single_agent_promotion_identity(transaction, attempt_id, workspace_id)?
            != prepared.single_agent_identity
    {
        bail!("workspace policy or identity changed before recovery publication")
    }
    validate_workspace_recovery_policy(transaction, attempt_id, &policy_json)?;
    if prepared.main {
        crate::workflow::validate_workspace_checkout(
            transaction,
            &task_id,
            &serde_json::from_str(&policy_json)?,
        )?;
    }
    let held = prepared.replay.is_some()
        || serde_json::from_str::<serde_json::Value>(&policy_json)
            .ok()
            .and_then(|value| value.get("validation").and_then(serde_json::Value::as_bool))
            == Some(true)
        || lifecycle == "validation"
        || !crate::workflow::workspace_automatic_dispatch_allowed(transaction, attempt_id)?
        || !task_access::dispatch_allowed_in(transaction, attempt_id)?
        || start::workspace_held(transaction, attempt_id, workspace_id)?;
    successor::publish(transaction, attempt_id, workspace_id, prepared.replay)?;
    let workspace_elapsed = workspace_started.elapsed();
    let workspace_changed = transaction.execute(
        "UPDATE workspaces SET state='ready',updated_at=?1 WHERE id=?2 AND attempt_id=?3
           AND (state IN ('reserved','unknown','recovery_required')
                OR (state='ready' AND ?4='ready' AND ?5='workspace_reserved'))",
        params![
            now,
            workspace_id,
            attempt_id,
            workspace_state,
            attempt_status
        ],
    )?;
    if workspace_changed != 1 {
        return Ok(false);
    }
    let claim_changed = transaction.execute(
        "UPDATE claims SET state='running',updated_at=?1 WHERE attempt_id=?2
           AND (state IN ('unknown','reserved')
                OR (state='running' AND ?3='ready' AND ?4='workspace_reserved'))",
        params![now, attempt_id, workspace_state, attempt_status],
    )?;
    let attempt_changed = transaction.execute(
        "UPDATE attempts SET status=?1,updated_at=?2 WHERE id=?3 AND status IN ('needs_recovery','workspace_reserved')",
        params![if held { "held" } else { "running" }, now, attempt_id],
    )?;
    let task_changed = transaction.execute(
        "UPDATE tasks SET attention=?1,version=version+CASE WHEN attention=?1 THEN 0 ELSE 1 END,updated_at=?2 WHERE id=?3",
        params![if held { "paused" } else { "none" }, now, task_id],
    )?;
    if claim_changed != 1 || attempt_changed != 1 || task_changed != 1 {
        bail!("workspace recovery tuple changed before atomic promotion")
    }
    transaction.execute(
        "UPDATE recovery_records SET state='resolved_workspace_verified',resolved_at=?1,updated_at=?1
         WHERE attempt_id=?2 AND state='attention_required'
           AND json_extract(detail_json,'$.kind')='workspace_reservation'
           AND json_extract(detail_json,'$.workspace_id')=?3",
        params![now, attempt_id, workspace_id],
    )?;
    crate::ledger::publish_workspace_lessons(
        transaction,
        attempt_id,
        prepared.lessons,
        workspace_elapsed,
    )?;
    Ok(true)
}
