use super::{
    require_isolated_policy, require_recovery_policy, run_controls, DispatchPlan, RuntimeAdmission,
    Scheduler, SchedulerClaimOutcome,
};
use crate::domain::{
    DecisionActionBinding, DecisionControlPolicy, DecisionDisposition, DecisionEvidenceState,
    DecisionExplanation, DecisionNextAction, DecisionObservedRevision, DecisionOwner,
    DecisionOwnership, DecisionPrerequisite, DecisionSubject, StartRequestDto, DECISION_SCHEMA_V1,
};
use crate::workflow::{start, task_access};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::HashMap;
use std::path::Path;

const RUN_ALONE_WAIT: &str = "An earlier task has Run alone turned on. Wait for it to finish or leave the queue for this repository.";

#[derive(Clone)]
struct ReadyTask {
    task_id: String,
    order: (String, i64),
    allow_parallel: bool,
    project_id: String,
    repository_identity: String,
    repository_path: String,
    base_revision: String,
    single_step: bool,
    has_task_access: bool,
    checked_grant: Option<task_access::CheckedGrant>,
    start: Option<start::Request>,
    task_version: i64,
    project_version: i64,
    queue_paused: bool,
    controls_enabled: bool,
}

impl ReadyTask {
    fn automatic_start(&self) -> bool {
        self.start.is_none()
            && !self.single_step
            && (!self.queue_paused
                || self
                    .checked_grant
                    .as_ref()
                    .is_some_and(task_access::CheckedGrant::bypasses_manual))
    }

    fn explicit_start(&self) -> Option<(String, String)> {
        self.start
            .as_ref()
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

impl SchedulerEvaluation {
    fn competes_for_place(&self) -> bool {
        self.eligible || self.decision.reason_code == "scheduler.awaiting_admission"
    }
}

struct RunAloneWaiter {
    order: (String, i64),
    binding: DecisionActionBinding,
}

impl RunAloneWaiter {
    fn blocker(&self) -> DecisionPrerequisite {
        scheduler_prerequisite(
            "scheduler.run_alone_wait",
            DecisionEvidenceState::Pending,
            DecisionOwner::Service,
            serde_json::json!({
                "task_id":self.binding.task_id,"project_id":self.binding.project_id,
                "attempt_id":self.binding.attempt_id,"ready_at":self.order.0,
            }),
            Some(RUN_ALONE_WAIT.into()),
        )
    }
}

#[derive(Default)]
struct RepositoryQueue {
    ready: Vec<usize>,
    first: Option<RunAloneWaiter>,
}

// A parked claim enters queue order only when a runnable repair needs its place back.
fn include_parked_waiters(
    db: &Connection,
    waiters: &mut HashMap<String, RepositoryQueue>,
    runtime: Option<&RuntimeAdmission>,
) -> Result<()> {
    let mut statement = db.prepare(
        "SELECT p.repository_identity,t.id,t.project_id,t.version,i.created_at,t.rowid,
                i.parent_attempt_id,i.new_attempt_id,w.policy_json
         FROM rework_intents i JOIN parked_claims pc ON pc.attempt_id=i.parent_attempt_id
         JOIN workspaces w ON w.attempt_id=pc.attempt_id
         JOIN attempts child ON child.id=i.new_attempt_id AND child.task_id=pc.task_id
              AND child.parent_attempt_id=i.parent_attempt_id
         JOIN tasks t ON t.id=pc.task_id JOIN projects p ON p.id=t.project_id
         LEFT JOIN task_workflow_selections s ON s.task_id=t.id
         WHERE i.state='reserved' AND child.status='materialization_pending'
           AND t.lifecycle='in_progress' AND t.attention='none' AND t.archived_at IS NULL
           AND coalesce(s.allow_parallel,0)=0
           AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=child.id AND
             ((c.kind IN ('pause_now','pause_after_role','cancel') AND c.state IN ('requested','draining'))
              OR (c.kind IN ('manager_stop','manager_change')
                  AND c.state NOT IN ('finished','cancelled','superseded','rejected'))))
           AND (SELECT count(*) FROM occupied_claims c JOIN tasks other ON other.id=c.task_id
                WHERE other.project_id=t.project_id)
                < coalesce((SELECT task_limit FROM project_capacity WHERE project_id=t.project_id),2)
         ORDER BY i.created_at,t.rowid",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let repository: String = row.get(0)?;
        let waiting = waiters.entry(repository).or_default();
        if waiting.first.is_some() {
            continue;
        }
        let task: String = row.get(1)?;
        let project: String = row.get(2)?;
        let parent: String = row.get(6)?;
        let child: String = row.get(7)?;
        if crate::coordinator::coordinator_hold_open(db, &child)?
            || crate::workflow::task_execution_retirement_problem(db, &task)?.is_some()
            || crate::operations::rework_parent_blocker(db, &parent)?.is_some()
            || crate::workspace::cleanup::replacement_protected(db, &task)?
            || !run_controls::sources_parked(db, &task)?
        {
            continue;
        }
        let policy: String = row.get(8)?;
        let eligible = (|| -> Result<()> {
            require_recovery_policy(db, &task, &policy)?;
            use crate::workflow::target_admission::{rework_authority, ReworkAuthority};
            anyhow::ensure!(
                rework_authority(db, &child)? != ReworkAuthority::Changed,
                crate::workflow::target_admission::PUBLICATION_CHANGED
            );
            if crate::workflow::attempt_family(db, &child)? == crate::domain::WorkflowFamily::Trip {
                crate::trip::require_project_ready(db, &project)?;
            }
            if let Some(runtime) = runtime {
                crate::workflow::require_attempt_writer(
                    db,
                    &runtime.compatibility_bundles,
                    &child,
                    None,
                )?;
            }
            Ok(())
        })();
        if let Err(error) = eligible {
            if error.is::<rusqlite::Error>() {
                return Err(error);
            }
            continue;
        }
        waiting.first = Some(RunAloneWaiter {
            order: (row.get(4)?, row.get(5)?),
            binding: DecisionActionBinding {
                task_id: Some(task),
                project_id: Some(project),
                attempt_id: Some(child),
                expected_task_version: Some(row.get(3)?),
                ..DecisionActionBinding::default()
            },
        });
    }
    Ok(())
}

struct ReadyQueue<'a> {
    connection: &'a Connection,
    bundles: &'a crate::provider_compatibility::BundleSet,
    cleanup: Option<&'a crate::workspace::cleanup::Runtime>,
    runtime: Option<&'a RuntimeAdmission>,
    global_active: i64,
    active_claims: Vec<serde_json::Value>,
    tasks: Vec<ReadyTask>,
    waiters: HashMap<String, RepositoryQueue>,
}

impl<'a> ReadyQueue<'a> {
    fn load(
        connection: &'a Connection,
        bundles: &'a crate::provider_compatibility::BundleSet,
        cleanup: Option<&'a crate::workspace::cleanup::Runtime>,
        runtime: Option<&'a RuntimeAdmission>,
    ) -> Result<Self> {
        let (global_active, active_claims) = scheduler_capacity(connection)?;
        let tasks = load_ready_tasks(connection)?;
        let mut waiters: HashMap<String, RepositoryQueue> = HashMap::new();
        for (index, task) in tasks.iter().enumerate() {
            if !task.allow_parallel {
                waiters
                    .entry(task.repository_identity.clone())
                    .or_default()
                    .ready
                    .push(index);
            }
        }
        for waiting in waiters.values_mut() {
            waiting
                .ready
                .sort_unstable_by(|&a, &b| tasks[b].order.cmp(&tasks[a].order));
        }
        include_parked_waiters(connection, &mut waiters, runtime)?;
        Ok(Self {
            connection,
            bundles,
            cleanup,
            runtime,
            global_active,
            active_claims,
            tasks,
            waiters,
        })
    }

    fn evaluate(&self, index: usize, checking_waiter: bool) -> Result<SchedulerEvaluation> {
        let mut evaluation = evaluate_ready_task(self, self.tasks[index].clone(), checking_waiter)?;
        if evaluation.decision.reason_code == "scheduler.awaiting_admission" {
            if let Some(recorded) =
                recorded_admission_hold(self.connection, &evaluation.task.task_id)?
            {
                evaluation.decision = recorded;
            }
        }
        Ok(evaluation)
    }

    // Start priority and project rotation can visit a later request first. Probe each
    // older waiter at most once per snapshot, ignoring only the occupied repository.
    fn predecessor(
        &mut self,
        repository: &str,
        order: &(String, i64),
    ) -> Result<Option<&RunAloneWaiter>> {
        self.waiter_before(repository, Some(order))
    }

    fn waiter_before(
        &mut self,
        repository: &str,
        order: Option<&(String, i64)>,
    ) -> Result<Option<&RunAloneWaiter>> {
        while let Some(waiting) = self.waiters.get(repository) {
            let Some(&index) = waiting.ready.last() else {
                break;
            };
            let task = &self.tasks[index];
            if order.is_some_and(|limit| &task.order >= limit)
                || waiting
                    .first
                    .as_ref()
                    .is_some_and(|first| first.order <= task.order)
            {
                break;
            }
            let eligible = self.evaluate(index, true)?.competes_for_place();
            if let Some(waiting) = self.waiters.get_mut(repository) {
                waiting.ready.pop();
                if eligible {
                    waiting.first = Some(RunAloneWaiter {
                        order: task.order.clone(),
                        binding: scheduler_binding(task),
                    });
                    break;
                }
            }
        }
        Ok(self
            .waiters
            .get(repository)
            .and_then(|waiting| waiting.first.as_ref())
            .filter(|first| order.is_none_or(|limit| &first.order < limit)))
    }

    fn admission(&mut self, index: usize) -> Result<SchedulerEvaluation> {
        let evaluation = self.evaluate(index, false)?;
        if !evaluation.competes_for_place() {
            return Ok(evaluation);
        }
        let task = &evaluation.task;
        let Some(first) = self.predecessor(&task.repository_identity, &task.order)? else {
            return Ok(evaluation);
        };
        let blocker = first.blocker();
        let mut wait = blocked_scheduler_evaluation(
            task,
            &blocker.code,
            blocker.state,
            blocker.owner,
            blocker.evidence,
            blocker.message,
            evaluation.decision.prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        );
        wait.decision.ownership.binding = first.binding.clone();
        Ok(wait)
    }
}

pub(crate) struct ReworkAdmission<'a> {
    connection: &'a Connection,
    bundles: &'a crate::provider_compatibility::BundleSet,
    scheduler: Option<&'a Scheduler>,
    queue: Option<ReadyQueue<'a>>,
}

impl<'a> ReworkAdmission<'a> {
    pub(crate) fn read_only(
        connection: &'a Connection,
        bundles: &'a crate::provider_compatibility::BundleSet,
    ) -> Self {
        Self {
            connection,
            bundles,
            scheduler: None,
            queue: None,
        }
    }

    pub(crate) fn wait(&mut self, child: &str) -> Result<Option<DecisionPrerequisite>> {
        // Use the repair request's age. An occupied parent already owns its place.
        let request = self
            .connection
            .query_row(
                "SELECT p.repository_identity,i.created_at,t.rowid,w.policy_json,t.id,
                EXISTS(SELECT 1 FROM parked_claims pc WHERE pc.attempt_id=i.parent_attempt_id)
             FROM rework_intents i JOIN attempts a ON a.id=i.new_attempt_id
             JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN workspaces w ON w.attempt_id=i.parent_attempt_id
             WHERE i.new_attempt_id=?1 AND i.state IN ('reserved','materializing')",
                [child],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        (row.get::<_, String>(1)?, row.get::<_, i64>(2)?),
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, bool>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((repository, order, policy, task, parked)) = request else {
            return Ok(None);
        };
        if let Err(error) = require_recovery_policy(self.connection, &task, &policy) {
            if error.is::<rusqlite::Error>() {
                return Err(error);
            }
            return Ok(Some(scheduler_prerequisite(
                "scheduler.rework_workspace_held",
                DecisionEvidenceState::Stale,
                DecisionOwner::Human,
                serde_json::json!({"task_id":task}),
                Some(error.to_string()),
            )));
        }
        if !parked {
            return Ok(None);
        }
        if let Some(reason) = run_controls::wait_reason(self.connection, &task)? {
            // The coordinator already explains this wait to readers. Scheduling must skip it.
            return Ok(self.scheduler.map(|_| {
                scheduler_prerequisite(
                    "scheduler.rework_place_wait",
                    DecisionEvidenceState::Pending,
                    DecisionOwner::Service,
                    serde_json::json!({"task_id":task}),
                    Some(reason),
                )
            }));
        }
        let queue = match self.queue {
            Some(ref mut queue) => queue,
            None => self.queue.insert(ReadyQueue::load(
                self.connection,
                self.bundles,
                self.scheduler.map(|s| s.store.cleanup.as_ref()),
                self.scheduler.and_then(|s| s.runtime.as_ref()),
            )?),
        };
        Ok(queue
            .predecessor(&repository, &order)?
            .map(RunAloneWaiter::blocker))
    }
}

pub(crate) fn read_only_decisions(
    connection: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    cleanup: &crate::workspace::cleanup::Runtime,
) -> Result<(Vec<DecisionExplanation>, Vec<StartRequestDto>)> {
    let generation = cleanup.generation()?;
    let mut queue = ReadyQueue::load(connection, bundles, Some(cleanup), None)?;
    let mut decisions = Vec::new();
    let mut starts = Vec::new();
    for index in 0..queue.tasks.len() {
        let SchedulerEvaluation { task, decision, .. } = queue.admission(index)?;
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
            && explanation.disposition == DecisionDisposition::Held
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

/// Global task limit, project task limit and the project's occupied places.
fn project_places(connection: &Connection, project: &str) -> Result<(i64, i64, i64)> {
    Ok(connection.query_row(
        "SELECT global_limit,coalesce((SELECT task_limit FROM project_capacity WHERE project_id=?1),2),
         (SELECT count(*) FROM occupied_claims c JOIN tasks t ON t.id=c.task_id WHERE t.project_id=?1)
         FROM task_capacity",
        [project],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

fn delivery_pending(connection: &Connection, repository: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity=?1 OR repository_identity IS NULL)",
        [repository],
        |row| row.get(0),
    )?)
}

/// Owner of the first closed queue gate, from run controls through delivery in
/// `evaluate_ready_task` order. It reads saved rows only and admits nothing.
pub(crate) fn saved_queue_owner(
    connection: &Connection,
    project: &str,
    repository: &str,
    automatic: bool,
    requested: bool,
) -> Result<Option<DecisionOwner>> {
    let controls = run_controls::load(connection, project)?;
    if controls.settings.enabled {
        if let Some((_, owner)) = run_controls::hold(&controls, automatic) {
            return Ok(Some(owner));
        }
    }
    let (global_active, _) = scheduler_capacity(connection)?;
    let (global_limit, project_limit, project_active) = project_places(connection, project)?;
    if global_active >= global_limit || project_active >= project_limit {
        return Ok(Some(DecisionOwner::Service));
    }
    if !automatic && !requested {
        return Ok(Some(DecisionOwner::Human));
    }
    Ok(delivery_pending(connection, repository)?.then_some(DecisionOwner::Human))
}

fn load_ready_tasks(connection: &Connection) -> Result<Vec<ReadyTask>> {
    // Keep explicit requests first. New projects join the rotation at creation
    // so a stream of arrivals cannot outrank a project already waiting its turn.
    let mut statement = connection.prepare(
        "SELECT t.id,p.id,p.repository_identity,p.repository_path,p.base_revision,
                t.attention='run_next_requested',t.version,p.version,p.queue_paused,
                controls.started_at IS NOT NULL,request.start_id,request.version,request.scope_hash,request.branch,
                t.id IN (SELECT task_id FROM task_access_grants),
                coalesce(t.ready_at,t.created_at),t.rowid,coalesce(s.allow_parallel,0)
         FROM tasks t JOIN projects p ON p.id=t.project_id
         LEFT JOIN task_workflow_selections s ON s.task_id=t.id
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
            let task_id: String = row.get(0)?;
            Ok(ReadyTask {
                has_task_access: row.get::<_, bool>(14)?
                    && task_access::requires_grant(connection, &task_id)?,
                task_id,
                order: (row.get(15)?, row.get(16)?),
                allow_parallel: row.get(17)?,
                project_id: row.get(1)?,
                repository_identity: row.get(2)?,
                repository_path: row.get(3)?,
                base_revision: row.get(4)?,
                single_step: row.get(5)?,
                task_version: row.get(6)?,
                project_version: row.get(7)?,
                queue_paused: row.get(8)?,
                checked_grant: None,
                controls_enabled: row.get(9)?,
                start: match row.get(10)? {
                    Some(id) => Some(start::Request {
                        id,
                        version: row.get(11)?,
                        scope_hash: row.get(12)?,
                        branch: row.get(13)?,
                    }),
                    None => None,
                },
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(tasks)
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
    queue: &ReadyQueue<'_>,
    mut task: ReadyTask,
    checking_waiter: bool,
) -> Result<SchedulerEvaluation> {
    let connection = queue.connection;
    let bundles = queue.bundles;
    let runtime = queue.runtime;
    let global_active = queue.global_active;
    let active_claims = &queue.active_claims;
    if let Some(reason) =
        crate::workflow::checkout_authorization_problem(connection, &task.task_id)?
    {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.main_checkout_retired",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"task_id":task.task_id}),
            Some(reason),
            Vec::new(),
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    if let Some(cleanup) = queue.cleanup {
        if cleanup.removing(&task.repository_identity)? {
            return Ok(cleanup_wait(&task));
        }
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
        if !task.has_task_access
            && !request.current(connection, &task.task_id, task.task_version)?
        {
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
    if task.has_task_access && !task.single_step {
        task.checked_grant =
            task_access::checked_grant(connection, bundles, &task.task_id, task.start.as_ref())?;
    }
    if task.has_task_access && task.checked_grant.is_none() {
        return Ok(blocked_scheduler_evaluation(
            &task,
            "scheduler.task_access_stale",
            DecisionEvidenceState::Stale,
            DecisionOwner::Human,
            serde_json::json!({"task_id":task.task_id}),
            Some("The saved permissions no longer match this task. Revoke access and review the task settings before starting.".into()),
            prerequisites,
            SchedulerMutation::None,
            None,
            Vec::new(),
        ));
    }
    let knowledge =
        match crate::knowledge::task_knowledge_for_admission_in(connection, &task.task_id) {
            Ok(knowledge) => knowledge,
            Err(error) => return Ok(knowledge_hold(&task, prerequisites, error)),
        };
    if task.controls_enabled {
        let controls = run_controls::load(connection, &task.project_id)?;
        if let Some((reason, owner)) = run_controls::hold(&controls, task.automatic_start()) {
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
    let (global_limit, project_limit, project_active) =
        project_places(connection, &task.project_id)?;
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
    if !task.automatic_start() && !task.single_step && task.start.is_none() {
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
            vec!["set_queue_paused".into()],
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
            "starts_in_manual":task.checked_grant.as_ref().is_some_and(task_access::CheckedGrant::bypasses_manual),
        }),
        None,
    ));
    if delivery_pending(connection, &task.repository_identity)? {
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
    let repository_claim: Option<(String, String, String, String, String, i64)> = if checking_waiter
    {
        None
    } else {
        connection
            .query_row(
                &format!(
                    "SELECT claim.id,claim.task_id,claim.attempt_id,claim.state,owner.project_id,owner.version
                     FROM occupied_claims claim JOIN tasks owner ON owner.id=claim.task_id
                     WHERE claim.repository_identity=?1
                       AND (?2=0 OR claim.task_id=?3 OR NOT {})
                     ORDER BY claim.created_at,claim.id LIMIT 1",
                    run_controls::CLAIM_PERMITS_OVERLAP
                ),
                params![task.repository_identity, task.allow_parallel, task.task_id],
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
            .optional()?
    };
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
            Some("Wait for the current work to finish. Run alone needs an idle repository.".into()),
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
                    if (checking_waiter
                        || task.has_task_access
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
    if let Some((_, preview)) = knowledge {
        if let Err(error) =
            crate::knowledge::require_decision_admission(&preview, &task.base_revision)
        {
            return Ok(knowledge_hold(&task, prerequisites, error));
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
    let (provider, writer): (String, bool) = connection.query_row(
        "SELECT r.provider,r.purpose='workspace_writer'
         FROM task_workflow_selections s JOIN agent_profile_revisions r ON r.id=s.profile_revision_id
         WHERE s.task_id=?1",
        params![task.task_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if runtime_available && writer && provider == "codex" {
        if let Err(error) =
            crate::workflow::require_queued_probe_writer(connection, bundles, &task.task_id)
        {
            if error.is::<rusqlite::Error>() {
                return Err(error);
            }
            // The probe must remain queued so its original request can still be cancelled.
            return Ok(blocked_scheduler_evaluation(
                &task,
                "scheduler.single_agent_admission_stale",
                DecisionEvidenceState::Stale,
                DecisionOwner::Human,
                serde_json::json!({"task_id":task.task_id}),
                Some(error.to_string()),
                prerequisites,
                SchedulerMutation::NeedsInput,
                Some(inspect_project()),
                vec!["inspect_project".into()],
            ));
        }
    }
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

fn knowledge_hold(
    task: &ReadyTask,
    prerequisites: Vec<DecisionPrerequisite>,
    error: anyhow::Error,
) -> SchedulerEvaluation {
    blocked_scheduler_evaluation(
        task,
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
    )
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
    if reason_code != "scheduler.main_checkout_retired"
        && task.start.is_none()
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

pub(super) fn reservation_contention(error: &anyhow::Error) -> bool {
    error.is::<crate::workspace::branch::TaskBranchOccupied>()
        || (error.is::<crate::workspace::reservation::ReservationWrite>()
            && error
                .downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code())
                == Some(rusqlite::ErrorCode::DatabaseBusy))
}

pub(super) fn start_was_claimed(db: &Connection, task: &str, operation: &str) -> Result<bool> {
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

impl Scheduler {
    pub(crate) fn require_validation_turn(
        &self,
        tx: &Transaction<'_>,
        task: &str,
        repository: &str,
    ) -> Result<()> {
        let runtime = self
            .runtime
            .as_ref()
            .context("scheduler admission requires the effective runtime capability policy")?;
        let mut queue = ReadyQueue::load(
            tx,
            &runtime.compatibility_bundles,
            Some(&self.store.cleanup),
            Some(runtime),
        )?;
        // Only a task still in Ready owns a queue position. A refill follows every waiter.
        let order = queue
            .tasks
            .iter()
            .find(|row| row.task_id == task)
            .map(|row| row.order.clone());
        if queue.waiter_before(repository, order.as_ref())?.is_some() {
            bail!(RUN_ALONE_WAIT)
        }
        Ok(())
    }

    pub(crate) fn rework_admission<'a>(
        &'a self,
        connection: &'a Connection,
    ) -> ReworkAdmission<'a> {
        ReworkAdmission {
            scheduler: Some(self),
            ..ReworkAdmission::read_only(connection, &self.store.compatibility_bundles)
        }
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
    pub(super) fn admission_step<T>(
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
        let mut queue = ReadyQueue::load(
            transaction,
            &runtime.compatibility_bundles,
            Some(&self.store.cleanup),
            Some(runtime),
        )?;
        let mut first_decision = None;
        let mut candidate = None;
        let mut blocked = Vec::new();
        for index in 0..queue.tasks.len() {
            let mut evaluation = queue.admission(index)?;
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
            checked_grant,
            start,
            controls_enabled,
            ..
        } = candidate;
        let knowledge = crate::knowledge::task_knowledge_confirmation_in(transaction, &task_id)?;
        let attempt_id = if let Some(grant) = &checked_grant {
            uuid::Uuid::parse_str(grant.attempt())
                .context("Invalid reserved workspace identifier")?
        } else {
            uuid::Uuid::new_v4()
        }
        .to_string();
        let workspace_id = uuid::Uuid::new_v4().to_string();
        let claim_id = uuid::Uuid::new_v4().to_string();
        let (workspace_policy, profiles) = preparation.context("Missing workspace admission.")?;
        require_isolated_policy(&workspace_policy)?;
        let workspace_path = self.worktrees.join(&attempt_id);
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
            crate::trip::require_attempt_writer(
                transaction,
                &runtime.compatibility_bundles,
                &attempt_id,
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
        if let Some(grant) = &checked_grant {
            task_access::bind_attempt_in(
                transaction,
                &runtime.compatibility_bundles,
                &task_id,
                &attempt_id,
                grant,
            )?;
        }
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
}
