use super::*;
use crate::domain::{CurrentInputKind, NativeTurnFailureKind as Failure, ProviderFailureSource};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Guidance,
    Permission,
    Blocker,
    SignIn,
    Usage,
    Review,
    PullRequest,
    Completion,
}

#[derive(serde::Serialize)]
pub(super) struct Wait {
    id: String,
    kind: Kind,
    project_id: String,
    task_id: Option<String>,
}

struct Waits<'a> {
    instance: &'a str,
    events: BTreeMap<String, Wait>,
}

impl Waits<'_> {
    fn add(&mut self, project: &str, task: Option<&str>, kind: Kind, source: Value) {
        let id = desktop_episode_key(self.instance, &json!([project, task, source]));
        self.events.entry(id.clone()).or_insert_with(|| Wait {
            id,
            kind,
            project_id: project.to_owned(),
            task_id: task.map(str::to_owned),
        });
    }

    fn task(&mut self, task: &TaskDto, kind: Kind, source: Value) {
        self.add(&task.project_id, Some(&task.id), kind, source);
    }

    fn failure(&mut self, task: &TaskDto, generation: &str, hook: &str, failure: Failure) {
        let kind = match failure {
            Failure::AuthenticationFailed
            | Failure::OauthOrgNotAllowed
            | Failure::AccountOnHold
            | Failure::VerificationRequired
            | Failure::CloudCredentialError => Kind::SignIn,
            Failure::BillingError
            | Failure::RateLimit
            | Failure::UsageLimitExceeded
            | Failure::Overloaded => Kind::Usage,
            Failure::InvalidRequest
            | Failure::ModelNotFound
            | Failure::ServerError
            | Failure::MaxOutputTokens
            | Failure::Unknown => Kind::Blocker,
        };
        self.task(task, kind, json!(["provider", generation, hook]));
    }
}

fn available(task: &&TaskDto) -> bool {
    !task.archived && !matches!(task.lifecycle.as_str(), "done" | "cancelled")
}

pub(super) fn project(
    store: &Store,
    state: &AppStateDto,
    instance: &str,
    boot: &str,
) -> Result<Vec<Wait>> {
    let db = store.lock()?;
    check_desktop_revision(&db, &state.revision)?;
    let observations = crate::store::open_attention_observations(&db)?;
    let capacity = crate::store::current_codex_capacity(&db)?;
    let sources = AttentionSources {
        projects: &state.projects,
        tasks: &state.tasks,
        task_end: &state.task_end,
        sessions: &state.active_sessions,
        recovery: &state.recovery,
        permission_requests: &state.permission_requests,
        trip_setups: &state.trip_setups,
        decisions: &state.decisions,
        continuation_actions: &state.continuation_actions,
        coordinator_deferral: crate::coordinator::open_tick_deferral(&db)?,
        observations: &observations,
        codex_capacity: &capacity,
    };
    // The dashboard bounds history, but a cancelled task or replaced attempt
    // can retain unresolved records indefinitely. Only require current sources.
    let current_attempts = sources
        .tasks
        .iter()
        .filter(available)
        .filter_map(active_attempt_id)
        .collect::<Vec<_>>();
    // Setup and restore can hold visible work without a visible task attempt.
    let mut project_recoveries = Vec::new();
    for setup in sources.trip_setups {
        if json_text(setup, "setup_operation_id")
            .and_then(|id| sources.setup_target(id))
            .is_some()
        {
            project_recoveries.extend(
                setup["recoveries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| json_text(r, "record_id")),
            );
        }
    }
    if state.attention.iter().any(|item| {
        item.id == "restore_hold"
            && item
                .held_tasks
                .iter()
                .any(|held| sources.task(&held.task_id).filter(available).is_some())
    }) {
        project_recoveries.push("database-restore-hold");
    }
    // A held End can still own a stop on the previous attempt. When the
    // deadline row falls out of history its continuation action disappears
    // too, so check the exact stop binding in storage under the same revision.
    let held_end_tasks = sources
        .task_end
        .iter()
        .filter(|end| end.phase == crate::domain::EndPhase::Held)
        .filter_map(|end| {
            let task = sources
                .task_with_active_attempt(end.attempt_id.as_deref()?)
                .filter(available)?;
            (task.lifecycle == "ending" && task.id == end.task_id && task.version == end.version)
                .then_some(&task.id)
        })
        .collect::<Vec<_>>();
    let missing: bool = db.query_row(
        &format!(
            "WITH current_attempts(id) AS (SELECT value FROM json_each(?4))
            SELECT EXISTS(
            SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
              WHERE g.attempt_id IN (SELECT id FROM current_attempts) AND s.validation_cell IS NULL
              AND (s.status='running' OR EXISTS(
                SELECT 1 FROM provider_failure_holds h WHERE h.session_id=s.id AND {}))
              AND s.id NOT IN (SELECT value FROM json_each(?1))
            UNION ALL SELECT 1 FROM recovery_records WHERE state='attention_required'
              AND (attempt_id IN (SELECT id FROM current_attempts) OR id IN (SELECT value FROM json_each(?5)))
              AND id NOT IN (SELECT value FROM json_each(?2))
            UNION ALL SELECT 1 FROM recovery_records r
              JOIN sessions s ON s.id=r.session_id AND s.process_identity_json=r.process_identity_json
              JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=r.attempt_id
              JOIN attempts a ON a.id=g.attempt_id
              WHERE a.task_id IN (SELECT value FROM json_each(?6))
              AND r.state='attention_required' AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'
              AND s.status IN ('interrupt_requested','recovery_required') AND json_type(s.process_identity_json)='object'
              AND g.id=json_extract(r.detail_json,'$.role_generation_id')
              AND s.transcript_epoch=json_extract(r.detail_json,'$.transcript_epoch')
              AND s.interrupt_requested_at=json_extract(r.detail_json,'$.interrupt_requested_at')
              AND (r.id NOT IN (SELECT value FROM json_each(?2)) OR s.id NOT IN (SELECT value FROM json_each(?1)))
            UNION ALL SELECT 1 FROM permission_requests pr WHERE {}
              AND pr.attempt_id IN (SELECT id FROM current_attempts)
              AND pr.id NOT IN (SELECT value FROM json_each(?3)))",
            crate::store::provider_failure_hold_active("h"),
            crate::permissions::ACTIONABLE_REQUEST_SQL
        ),
        params![
            serde_json::to_string(
                &sources
                    .sessions
                    .iter()
                    .map(|s| &s["id"])
                    .collect::<Vec<_>>()
            )?,
            serde_json::to_string(
                &sources
                    .recovery
                    .iter()
                    .map(|r| &r["id"])
                    .collect::<Vec<_>>()
            )?,
            serde_json::to_string(
                &sources
                    .permission_requests
                    .iter()
                    .map(|r| &r.id)
                    .collect::<Vec<_>>()
            )?,
            serde_json::to_string(&current_attempts)?,
            serde_json::to_string(&project_recoveries)?,
            serde_json::to_string(&held_end_tasks)?,
        ],
        |row| row.get(0),
    )?;
    ensure!(!missing, "Incomplete notification sources");
    let mut waits = Waits {
        instance,
        events: BTreeMap::new(),
    };
    let mut current_permission = db.prepare(
        "SELECT EXISTS(SELECT 1 FROM permission_requests WHERE id=?1 AND service_boot_id=?2
          AND delivery_state='not_reserved' AND julianday(deadline_at)>julianday('now'))",
    )?;
    for task in &state.tasks {
        if task.archived || task.lifecycle == "cancelled" {
            continue;
        }
        ensure!(
            sources.project(&task.project_id).is_some(),
            "Missing task project"
        );
        if task.lifecycle == "done" {
            delivery(&db, state, task, &mut waits)?;
        } else if let Some(attempt) = active_attempt_id(task) {
            let reported = decision(&db, state, task, attempt, &mut waits)?;
            for session in sources.sessions.iter().filter(|s| {
                s["attempt_id"] == attempt
                    && s["task_id"] == task.id
                    && s["setup_operation_id"].is_null()
                    && s["validation_cell"].is_null()
            }) {
                session_waits(
                    &sources,
                    task,
                    session,
                    reported.as_deref(),
                    &mut waits,
                    |request| {
                        current_permission.query_row(params![request, boot], |row| row.get(0))
                    },
                )?;
            }
        }
    }
    project_blockers(state, &sources, &mut waits);
    check_desktop_revision(&db, &state.revision)?;
    ensure!(waits.events.len() <= 2048, "Too many notification waits");
    Ok(waits.events.into_values().collect())
}

fn session_waits(
    sources: &AttentionSources<'_>,
    task: &TaskDto,
    session: &Value,
    reported_generation: Option<&str>,
    waits: &mut Waits<'_>,
    mut current_permission: impl FnMut(&str) -> rusqlite::Result<bool>,
) -> Result<()> {
    use serde::Deserialize;

    let id = json_text(session, "id").context("Missing session")?;
    let generation = json_text(session, "role_generation_id").context("Missing generation")?;
    let live = session["status"] == "running"
        && session["generation_status"] == "running"
        && session["has_newer_generation"] != 1
        && session["has_newer_generation"] != true;
    let mut provider_failed = false;
    // A held role stays blocked after exit. Match the live failure and hold
    // using the failure hook, or the accepted hook for a Codex history observation.
    for hold in session["provider_failure_holds"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let hold = ProviderFailureHoldDto::deserialize(hold)?;
        ensure!(
            hold.session_id == id
                && hold.role_generation_id == generation
                && hold.task_id == task.id
                && session["attempt_id"] == hold.attempt_id,
            "Mismatched provider hold"
        );
        let hook = match hold.failure_source {
            ProviderFailureSource::FailureHook {
                failure_hook_event_id,
            } => failure_hook_event_id,
            ProviderFailureSource::CodexHistory {
                history_observation_id,
            } => hold
                .accepted_hook_event_id
                .unwrap_or(history_observation_id),
        };
        waits.failure(task, generation, &hook, hold.kind);
        provider_failed = true;
    }
    if live {
        if let Some(failure) = session
            .pointer("/native_turn/failure")
            .filter(|v| !v.is_null())
        {
            let failure = NativeTurnFailureDto::deserialize(failure)?;
            waits.failure(task, generation, &failure.hook_event_id, failure.kind);
            provider_failed = true;
        }
        for (binding, kind) in sources.codex_capacity.iter().filter(|(binding, _)| {
            binding.session_id == id
                && binding.role_generation_id == generation
                && session["attempt_id"] == binding.attempt_id
        }) {
            waits.failure(task, generation, &binding.accepted_hook_id, *kind);
            provider_failed = true;
        }
    }
    let mut prompt_covered = reported_generation == Some(generation);
    for request in sources.permission_requests.iter().filter(|r| {
        r.actionable
            && r.state == "pending"
            && r.session_id == id
            && r.task_id == task.id
            && r.project_id == task.project_id
            && session["attempt_id"] == r.attempt_id
            && r.role_generation_id == generation
    }) {
        let exited = sources.observation(ObservationKind::PermissionOnExitedSession, &request.id);
        let kind = match exited {
            Some(o)
                if !o.uncertain
                    && o.session_id.as_deref() == Some(id)
                    && session["status"] == "exited" =>
            {
                Kind::Blocker
            }
            None if live && current_permission(&request.id)? => Kind::Permission,
            _ => continue,
        };
        waits.task(
            task,
            kind,
            json!(["permission", generation, request.id, request.revision, kind]),
        );
        prompt_covered = true;
    }
    if prompt_covered {
        return Ok(());
    }
    let prompt = &session["native_prompt"];
    if live && prompt["dismissed"] != true {
        if let Some(hook) = json_text(prompt, "hook_event_id") {
            let kind = if prompt["kind"] == "permission_prompt" {
                Kind::Permission
            } else {
                Kind::Blocker
            };
            waits.task(task, kind, json!(["prompt", generation, id, hook]));
            return Ok(());
        }
    }
    // A later prompt on the same failed turn is a separate request. The
    // failure can explain unaccepted input or an exit, not that prompt.
    if provider_failed {
        return Ok(());
    }
    if live {
        for input in session["unaccepted_inputs"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let input = UnacceptedInputDto::deserialize(input)?;
            let observation = match input.kind {
                UnacceptedInputKind::Guidance => ObservationKind::GuidanceUnaccepted,
                UnacceptedInputKind::Resume => ObservationKind::ProcessWithoutAcceptedTurn,
            };
            if !sources
                .observation(observation, &input.id)
                .is_some_and(|o| o.uncertain)
            {
                waits.task(
                    task,
                    Kind::Blocker,
                    json!(["input", generation, id, input.id]),
                );
            }
        }
    }
    for observation in sources.observations.iter().filter(|o| {
        !o.uncertain
            && o.session_id.as_deref() == Some(id)
            && o.task_id.as_deref() == Some(task.id.as_str())
            && sources.observed_session_target(o).is_some()
    }) {
        if observation.kind == ObservationKind::BusyAfterExit && session["status"] == "exited" {
            waits.task(
                task,
                Kind::Blocker,
                json!([
                    "exit",
                    generation,
                    id,
                    observation.transcript_epoch,
                    observation.id
                ]),
            );
        }
    }
    Ok(())
}

fn decision(
    db: &Connection,
    state: &AppStateDto,
    task: &TaskDto,
    attempt: &str,
    waits: &mut Waits<'_>,
) -> Result<Option<String>> {
    let Some(active) = &task.active_attempt else {
        return Ok(None);
    };
    let phase = current_task_phase(task).unwrap_or_default();
    let attention = task.attention.as_str();
    if matches!(
        attention,
        "paused" | "pause_requested" | "queued_capacity" | "run_next_requested"
    ) {
        return Ok(None);
    }
    if attention == "needs_input" {
        if let Some(hold) = crate::coordinator::current_input_hold(db, attempt)? {
            if let (Ok(()), Some(generation), Some(result)) =
                (hold.source, hold.role_generation_id, hold.result_id)
            {
                let kind = match (hold.kind, hold.role.as_deref()) {
                    (CurrentInputKind::Question, Some("manager")) => Kind::Guidance,
                    _ => Kind::Blocker,
                };
                waits.task(task, kind, json!(["report", attempt, generation, result]));
                return Ok(Some(generation));
            }
            return Ok(None);
        }
    }
    let decision = state.decisions.iter().find(|d| {
        d.subject.task_id.as_deref() == Some(&task.id)
            && d.subject.attempt_id.as_deref() == Some(attempt)
    });
    if attention == "needs_review_budget"
        || decision.is_some_and(|d| d.reason_code == "workflow.review_budget_exhausted")
    {
        let budget = task.review_budgets.iter().find(|b| {
            b["attempt_id"] == attempt
                && b["kind"]
                    == if phase == "plan_review" {
                        "plan"
                    } else {
                        "code"
                    }
        });
        let cap = &active["progression"];
        if budget.is_some() || cap["delivery_cap"].is_number() {
            waits.task(
                task,
                Kind::Review,
                json!([
                    "budget",
                    attempt,
                    phase,
                    budget.map(|b| (&b["id"], &b["version"])),
                    cap["delivery_cap"],
                    cap["spent"],
                    active["candidate_hash"],
                    active["plan_hash"]
                ]),
            );
        }
        return Ok(None);
    }
    let single = task
        .workflow
        .as_ref()
        .and_then(|w| w.run.as_ref())
        .filter(|r| r.attempt_id == attempt);
    if let Some(run) = single {
        if run.probe_admission_id.is_some() {
            return Ok(None);
        }
        let hold = current_single_agent_hold(db, attempt)?.map(|hold| hold.id);
        // A check can be preauthorized or running while the action is still available.
        let review = match phase {
            "awaiting_checks" => {
                attention == "needs_input"
                    && hold.is_some()
                    && run
                        .available_actions
                        .iter()
                        .any(|action| action == "authorize_check")
            }
            "awaiting_human" => run
                .available_actions
                .iter()
                .any(|action| matches!(action.as_str(), "accept_result" | "request_rework")),
            _ => false,
        };
        if let Some(result) = run
            .result
            .as_ref()
            .filter(|r| review && r.candidate_hash.is_some())
        {
            waits.task(
                task,
                Kind::Review,
                json!([
                    "result",
                    attempt,
                    phase,
                    result.id,
                    result.candidate_hash,
                    result.selected_check_revision,
                    hold
                ]),
            );
        } else if let Some(event) = hold {
            waits.task(task, Kind::Blocker, json!(["run_hold", attempt, event]));
        }
        return Ok(None);
    }
    if matches!(attention, "none" | "needs_human_review")
        && !decision.is_some_and(|d| {
            d.disposition == DecisionDisposition::Ready || d.reason_code == LOCAL_REVIEW
        })
    {
        let subject = match phase {
            "awaiting_plan_approval" | "awaiting_implementation_authorization" => {
                json_text(active, "plan_hash")
            }
            "awaiting_human_review" | "exception_review" => json_text(active, "candidate_hash"),
            _ => None,
        };
        if let Some(subject) = subject.filter(|s| !s.is_empty()) {
            let revision = task.reviews.iter().rev().find(|r| {
                r["attempt_id"] == attempt
                    && r["candidate_hash"] == subject
                    && r["delivery_state"] == "finished"
            });
            let transition: Option<String> = db
                .query_row(
                    "SELECT id FROM audit_events WHERE entity_kind='attempt' AND entity_id=?1
                 AND event_code='attempt.phase.changed' AND json_extract(detail_json,'$.phase')=?2
                 ORDER BY created_at DESC,rowid DESC LIMIT 1",
                    params![attempt, phase],
                    |row| row.get(0),
                )
                .optional()?;
            waits.task(
                task,
                Kind::Review,
                json!([
                    "review",
                    attempt,
                    phase,
                    subject,
                    revision.map(|r| &r["id"]),
                    transition,
                    active["plan_approved_at"]
                ]),
            );
        }
    }
    if attention == "restart_parked" {
        for restart in state.restart_candidates.iter().filter(|r| {
            r["task_id"] == task.id
                && r["attempt_id"] == attempt
                && matches!(json_text(r, "state"), Some("parked" | "blocked"))
        }) {
            waits.task(
                task,
                Kind::Blocker,
                json!([
                    "restart",
                    attempt,
                    restart["session_id"],
                    restart["created_at"]
                ]),
            );
        }
    } else if matches!(
        attention,
        "needs_input" | "blocked" | "resume_failed" | "needs_recovery"
    ) {
        if let Some(hold) = crate::coordinator::current_attention_hold(db, attempt, attention)? {
            if !matches!(hold.reason.as_str(), "role_needs_input" | "role_blocked") {
                let kind = if hold.reason == "check_needs_approval" {
                    Kind::Review
                } else {
                    Kind::Blocker
                };
                waits.task(
                    task,
                    kind,
                    json!(["hold", attempt, hold.reason, hold.event_id]),
                );
            }
        }
    }
    Ok(None)
}

fn project_blockers(state: &AppStateDto, sources: &AttentionSources<'_>, waits: &mut Waits<'_>) {
    if let Some(deferral) = &sources.coordinator_deferral {
        if let Some(task) = deferral
            .attempt_id
            .as_deref()
            .and_then(|id| sources.task_with_active_attempt(id))
            .filter(available)
        {
            waits.task(
                task,
                Kind::Blocker,
                json!(["deferred", deferral.since, deferral.attempt_id]),
            );
        }
    }
    let mut setup_recoveries = HashSet::new();
    for item in &state.attention {
        if item.id == "restore_hold" {
            if let Some(restore) = sources
                .recovery
                .iter()
                .find(|r| r["id"] == "database-restore-hold" && r["state"] == "attention_required")
            {
                for held in &item.held_tasks {
                    if let Some(task) = sources.task(&held.task_id).filter(available) {
                        waits.task(
                            task,
                            Kind::Blocker,
                            json!(["restore", restore["updated_at"]]),
                        );
                    }
                }
            }
            continue;
        }
        let Some(target) = &item.target else { continue };
        let task = target
            .task_id()
            .and_then(|id| sources.task(id))
            .filter(available);
        let project = match target {
            AttentionTarget::ProjectSetup { project_id, .. } => sources.project(project_id),
            _ => task.and_then(|task| sources.project(&task.project_id)),
        };
        let Some(project) = project else { continue };
        let source = if let Some(id) = item.id.strip_prefix("recovery_record:") {
            sources
                .recovery
                .iter()
                .find(|r| {
                    r["id"] == id
                        && r["state"] == "attention_required"
                        && (r["actionable"] == 1 || r["actionable"] == true)
                })
                .map(|_| {
                    if task.is_none() {
                        setup_recoveries.insert(&project.id);
                    }
                    json!(["recovery", id])
                })
        } else if item.id.starts_with("project_setup:") {
            match json_text(&project.trip, "readiness") {
                Some("not_initialized" | "setup_in_progress" | "ready") | None => None,
                Some(_) if setup_recoveries.contains(&project.id) => None,
                Some(readiness) => json_text(&project.trip, "setup_operation_id")
                    .or_else(|| json_text(&project.trip, "active_config_revision_id"))
                    .map(|setup| json!(["setup", setup, readiness])),
            }
        } else if matches!(target, AttentionTarget::RoleSettings { .. }) {
            target.desktop_episode_source()
        } else {
            None
        };
        if let Some(source) = source {
            waits.add(
                &project.id,
                task.map(|t| t.id.as_str()),
                Kind::Blocker,
                source,
            );
        }
    }
    for action in sources.continuation_actions.iter().filter(|a| {
        a.enabled
            && a.owner == "human"
            && !matches!(
                a.kind,
                ContinuationActionKind::AuthorizeImplementation
                    | ContinuationActionKind::WaitForService
                    | ContinuationActionKind::WaitForCapacity
                    | ContinuationActionKind::WaitForExit
            )
    }) {
        let binding = &action.binding;
        if binding["recovery_id"].is_string()
            || (matches!(action.kind, ContinuationActionKind::RecoverSetupApply)
                && sources.projects.iter().any(|p| {
                    binding["project_id"] == p.id
                        && p.trip["setup_operation_id"] == binding["setup_operation_id"]
                        && p.trip["readiness"] == "recovery_required"
                }))
        {
            continue;
        }
        let Some(target) = sources.continuation_target(action) else {
            continue;
        };
        let task = target
            .task_id()
            .and_then(|id| sources.task(id))
            .filter(available);
        let project = match &target {
            AttentionTarget::ProjectSetup { project_id, .. } => sources.project(project_id),
            _ => task.and_then(|t| sources.project(&t.project_id)),
        };
        let Some(project) = project else { continue };
        if task.is_some_and(|t| {
            json_text(binding, "attempt_id").is_some_and(|id| Some(id) != active_attempt_id(t))
                || matches!(
                    t.attention.as_str(),
                    "paused" | "pause_requested" | "restart_parked"
                )
        }) {
            continue;
        }
        if action.operation == "restart_resume" && binding["candidate_state"] == "failed" {
            let Some(task) = task.filter(|t| {
                t.attention == "resume_failed"
                    && binding["project_id"] == t.project_id
                    && binding["task_id"] == t.id
                    && json_text(binding, "attempt_id").is_some()
            }) else {
                continue;
            };
            let AttentionTarget::Session {
                role_generation_id, ..
            } = &target
            else {
                continue;
            };
            if binding["role_generation_id"] != *role_generation_id {
                continue;
            }
            let outcome = state
                .restart_candidates
                .iter()
                .find(|r| {
                    r["task_id"] == task.id
                        && r["attempt_id"] == binding["attempt_id"]
                        && r["session_id"] == binding["session_id"]
                        && r["state"] == "failed"
                })
                .map(|r| &r["result"]["last_resume_outcome"]);
            if let Some(admission) = outcome
                .filter(|o| {
                    o["state"] == "failed"
                        && matches!(
                            json_text(o, "delivery"),
                            Some("preflight_failure" | "proven_nondelivery")
                        )
                })
                .and_then(|o| json_text(o, "admission_id"))
                .filter(|id| !id.is_empty())
            {
                waits.task(
                    task,
                    Kind::Blocker,
                    json!([
                        "restart_failed",
                        binding["attempt_id"],
                        binding["session_id"],
                        role_generation_id,
                        admission
                    ]),
                );
            }
            continue;
        }
        let record = [
            "rejection_event_id",
            "control_id",
            "switch_intent_id",
            "admission_id",
            "runtime_admission_id",
            "setup_operation_id",
            "transcript_epoch",
            "config_revision_id",
        ]
        .into_iter()
        .find_map(|key| json_text(binding, key))
        .or(action.since.as_deref());
        if let Some(record) = record {
            let kind = if matches!(
                action.kind,
                ContinuationActionKind::AuthorizeAdditionalExplorer
            ) {
                Kind::Review
            } else {
                Kind::Blocker
            };
            waits.add(
                &project.id,
                task.map(|t| t.id.as_str()),
                kind,
                json!([
                    "continuation",
                    binding["attempt_id"],
                    binding["session_id"],
                    record
                ]),
            );
        }
    }
}

fn delivery(
    db: &Connection,
    state: &AppStateDto,
    task: &TaskDto,
    waits: &mut Waits<'_>,
) -> Result<()> {
    let Some(active) = &task.active_attempt else {
        return Ok(());
    };
    if active["status"] != "done" {
        return Ok(());
    }
    let Some(attempt) = active_attempt_id(task) else {
        return Ok(());
    };
    // Only an accepted result has a delivery summary.
    let Some(summary) = state.deliveries.iter().find(|d| {
        let target = &d["target"];
        target["task_id"] == task.id
            && target["project_id"] == task.project_id
            && target["attempt_id"] == attempt
            && target["snapshot_id"] == active["accepted_snapshot_id"]
    }) else {
        return Ok(());
    };
    waits.task(task, Kind::Completion, json!(["completed", attempt]));
    if summary["state"] == "local"
        && summary["operation_id"].is_null()
        && json_text(summary, "commit").is_some_and(|head| !head.is_empty())
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts
            WHERE actor_key=?1 AND operation_kind='pull_request_v5')",
            [&task.id],
            |row| row.get::<_, bool>(0),
        )?
    {
        if let Err(error) =
            crate::operations::Application::require_mobile_settled(db, Some(&task.id))
        {
            if error.is::<crate::delivery::service::Pending>() {
                return Ok(());
            }
            return Err(error);
        }
        waits.task(
            task,
            Kind::PullRequest,
            json!([
                "local",
                attempt,
                summary["target"]["candidate_hash"],
                summary["commit"]
            ]),
        );
    }
    Ok(())
}

#[cfg(test)]
fn store_with_attempt() -> Result<Store> {
    let store = Store::open(std::path::Path::new(":memory:"))?;
    store.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('p','Private project','/repo','repo','base','2026-01-01','2026-01-01');
         INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
           VALUES('t','p','Private task','in_progress','blocked','2026-01-01','2026-01-01');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           VALUES('a','t','context','planning','base',1,'running','2026-01-01','2026-01-01');",
    )?;
    Ok(store)
}

#[test]
fn notification_waits_track_reported_transitions_without_replaying_edits_or_publication(
) -> Result<()> {
    let store = store_with_attempt()?;
    let hold = |id: &str| -> Result<()> {
        store.lock()?.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES(?1,?1,'service','attempt.attention.changed','attempt','a',?2,'2026-01-02')",
            params![id, json!({"attention":"blocked","reason":"missing_input","message":"Private reason"}).to_string()],
        )?;
        Ok(())
    };
    let read = || -> Result<Value> {
        let workspace = desktop_workspace(&store, "instance", "boot")?;
        let events = &workspace["notification_waits"];
        assert!(!events.to_string().contains("Private"));
        assert_eq!(events.as_array().context("missing projection")?.len(), 1);
        Ok(events[0].clone())
    };
    hold("first")?;
    let first = read()?;
    assert_eq!(first["kind"], "blocker");
    store
        .lock()?
        .execute("UPDATE tasks SET version=version+1", [])?;
    assert_eq!(read()?, first);
    store.lock()?.execute_batch(
        "UPDATE tasks SET attention='none';
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
           VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01','2026-01-01');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
           VALUES('session','g','codex','running','{}','fixture','epoch','2026-01-01','2026-01-01');
         INSERT INTO attention_observations(id,entity_kind,entity_key,kind,task_id,attempt_id,role_generation_id,session_id,transcript_epoch,
             source_id,state,evidence_fingerprint,evidence_json,first_seen_at,last_seen_at,observed_since,opened_at)
           VALUES('quiet','session','session','quiet_turn','t','a','g','session','epoch','source','open','evidence','{}',
             '2026-01-02','2026-01-02','2026-01-02','2026-01-02');",
    )?;
    let quiet = desktop_workspace(&store, "instance", "boot")?;
    assert_eq!(quiet["notification_waits"], json!([]));
    assert!(state(&store)?
        .attention
        .iter()
        .any(|item| item.id == "attention_observation:quiet"));
    store
        .lock()?
        .execute("UPDATE tasks SET attention='blocked'", [])?;
    hold("again")?;
    assert_ne!(read()?["id"], first["id"]);
    store.lock()?.execute_batch(
        "UPDATE tasks SET attention='none';
         UPDATE attempts SET phase='awaiting_plan_approval',plan_hash='Private plan';",
    )?;
    assert_eq!(read()?["kind"], "review");

    let mut accepted = state(&store)?;
    let task = &mut accepted.tasks[0];
    task.lifecycle = "done".into();
    task.active_attempt = Some(
        json!({"id":"a","status":"done","human_acceptance_at":"now","accepted_snapshot_id":"s"}),
    );
    accepted.deliveries = vec![json!({"state":"local","commit":"head","target":{
        "task_id":"t","project_id":"p","attempt_id":"a","snapshot_id":"s","candidate_hash":"candidate"}})];
    let has_prompt = |state: &AppStateDto| -> Result<bool> {
        Ok(project(&store, state, "instance", "boot")?
            .iter()
            .any(|w| w.kind == Kind::PullRequest))
    };
    assert!(has_prompt(&accepted)?);
    for (status, project_id, task_id, eligible) in [
        ("mobile_pending", "other", "unrelated", true),
        ("mobile_pending", "p", "t", false),
        ("mobile_uncertain", "p", "t", false),
        ("mobile_refused", "p", "t", true),
    ] {
        let receipt = json!({"state":status,"detail":{"mobile":{"key":{
            "feature":"publish","project":project_id,"target":{"task":task_id}
        }}}});
        store.lock()?.execute(
            "INSERT OR REPLACE INTO operation_receipts VALUES('publish','device','mobile_companion','hash',?1,'2026-01-01')",
            [receipt.to_string()],
        )?;
        accepted.revision = crate::store::read_state_revision(&*store.lock()?)?.to_string();
        assert_eq!(
            has_prompt(&accepted)?,
            eligible,
            "{status} for {project_id}"
        );
    }
    store.lock()?.execute(
        "INSERT INTO operation_receipts VALUES('prior','t','pull_request_v5','hash',?1,'2026-01-01')",
        [json!({"target":{"attempt_id":"earlier"},"state":"rework"}).to_string()],
    )?;
    accepted.revision = crate::store::read_state_revision(&*store.lock()?)?.to_string();
    assert!(!has_prompt(&accepted)?);
    Ok(())
}

#[test]
fn notification_waits_only_require_current_sources_beyond_dashboard_history() -> Result<()> {
    let store = store_with_attempt()?;
    store.lock()?.execute_batch(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
           VALUES('hold','op','service','attempt.attention.changed','attempt','a',
             json_object('attention','blocked','reason','missing_input','message','Waiting'),'2026-01-02');
         INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('other','Other','/other','other','base','2026-01-01','2026-01-01');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('ended','other','Ended','cancelled','2026-01-01','2026-01-01');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           VALUES('cancelled','ended','ctx','planning','base',1,'cancelled','2026-01-01','2026-01-01'),
                 ('prior','t','ctx','planning','base',1,'needs_recovery','2025-12-01','2025-12-01');
         WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n<202)
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
           SELECT 'g'||n,'cancelled','manager','codex',n,1,'exited','authority','2026-01-01','2026-01-01' FROM numbers;
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
           SELECT 's'||generation,id,'codex','exited','{}','fixture','epoch',
             CASE generation WHEN 1 THEN '2026-01-01' ELSE '2026-01-02' END,'2026-01-02' FROM role_generations;
         INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,payload_json,
             peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
           VALUES('failure','s1','g1','codex','StopFailure','{}',1,1,'marker','verified','2026-01-01');
         INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,transcript_epoch,
             failure_hook_event_id,failure_kind,attribution,created_at,state)
           VALUES('sign-in','cancelled','g1','s1','epoch','failure','authentication_failed','arrival_order','2026-01-01','active');
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           VALUES('old','prior','attention_required','{}','2025-12-01','2025-12-01');
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           SELECT 'resolved-'||id,'cancelled','resolved','{}',created_at,updated_at FROM sessions WHERE id!='s1';",
    )?;
    let snapshot = state(&store)?;
    assert_eq!(snapshot.active_sessions.len(), 200);
    assert!(snapshot.active_sessions.iter().all(|s| s["id"] != "s1"));
    assert_eq!(snapshot.recovery.len(), 200);
    assert!(snapshot.recovery.iter().all(|r| r["id"] != "old"));
    let waits = project(&store, &snapshot, "instance", "boot")?;
    assert_eq!(waits.len(), 1);
    assert!(waits[0].kind == Kind::Blocker && waits[0].project_id == "p");

    store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='in_progress' WHERE id='ended';
         UPDATE attempts SET status='running' WHERE id='cancelled';",
    )?;
    let mut current = state(&store)?;
    assert!(current.active_sessions.iter().any(|s| s["id"] == "s1"));
    project(&store, &current, "instance", "boot")?;
    current.active_sessions.retain(|s| s["id"] != "s1");
    assert!(project(&store, &current, "instance", "boot").is_err());

    store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='cancelled' WHERE id='ended';
         UPDATE attempts SET status='cancelled' WHERE id='cancelled';
         UPDATE recovery_records SET attempt_id='a' WHERE id='old';",
    )?;
    let mut current = state(&store)?;
    assert_eq!(
        current.recovery.iter().filter(|r| r["id"] == "old").count(),
        1
    );
    project(&store, &current, "instance", "boot")?;
    current.recovery.retain(|r| r["id"] != "old");
    assert!(project(&store, &current, "instance", "boot").is_err());
    Ok(())
}

#[test]
fn notification_waits_preserve_a_held_end_stop_beyond_recovery_history() -> Result<()> {
    let store = store_with_attempt()?;
    store.lock()?.execute_batch(
        "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
           VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01','2026-01-01');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
             transcript_epoch,process_identity_json,created_at,updated_at)
           VALUES('s','g','codex','running','{}','fixture','epoch',
             json_object('pid',42,'process_group_id',42,'native_start_marker','fixture','observed_started_at','2026-01-01'),
             '2026-01-01','2026-01-01');
         UPDATE attempts SET status='rework_staging' WHERE id='a';
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
             parent_attempt_id,created_at,updated_at)
           VALUES('child','t','ctx','planning','base',1,'materialization_pending','a','2026-01-02','2026-01-02');
         UPDATE tasks SET lifecycle='ending',attention='none' WHERE id='t';
         INSERT INTO task_ends(task_id,end_id,version,choice,phase,reason,scope_hash,review_key,updated_at)
           VALUES('t','end',1,'keep','held','Waiting for stop','scope','key','2026-01-03');
         UPDATE sessions SET status='recovery_required',interrupt_requested_at='2026-01-02',
             updated_at='2026-01-03' WHERE id='s';
         INSERT INTO recovery_records(id,session_id,attempt_id,state,process_identity_json,detail_json,created_at,updated_at)
           SELECT 'stop',id,'a','attention_required',process_identity_json,
             json_object('kind','graceful_stop_deadline','role_generation_id',role_generation_id,
               'transcript_epoch',transcript_epoch,'interrupt_requested_at',interrupt_requested_at),
             '2026-01-03','2026-01-03' FROM sessions WHERE id='s';",
    )?;
    let read = || desktop_workspace(&store, "instance", "boot");
    let stop = desktop_episode_key("instance", &json!(["p", "t", ["recovery", "stop"]]));
    assert!(read()?["notification_waits"]
        .as_array()
        .context("missing projection")?
        .iter()
        .any(|wait| wait["id"] == stop && wait["kind"] == "blocker"));

    store.lock()?.execute_batch(
        "WITH RECURSIVE newer(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM newer WHERE n<200)
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           SELECT 'resolved-'||n,'child','resolved','{}','2026-01-04','2026-01-04' FROM newer;",
    )?;
    assert!(read()?["notification_waits"]
        .as_array()
        .context("missing held End")?
        .iter()
        .any(|wait| wait["id"] == stop));

    store.lock()?.execute(
        "UPDATE sessions SET interrupt_requested_at='2026-01-05' WHERE id='s'",
        [],
    )?;
    assert!(read()?["notification_waits"]
        .as_array()
        .context("missing projection after a new stop request")?
        .iter()
        .all(|wait| wait["id"] != stop));
    Ok(())
}

#[test]
fn setup_report_and_current_permission_are_separate() -> Result<()> {
    let store = store_with_attempt()?;
    store.lock()?.execute_batch(
        "UPDATE tasks SET attention='needs_recovery';
         UPDATE attempts SET status='needs_recovery';
         INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('b','Beta','/beta','beta','base','2026-01-01','2026-01-01');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('work','b','Private work','in_progress','2026-01-01','2026-01-01');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           VALUES('run','work','ctx','planning','base',1,'running','2026-01-01','2026-01-01');
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           VALUES('old','a','attention_required','{}','2025-01-01','2025-01-01');
         WITH RECURSIVE newer(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM newer WHERE n<200)
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           SELECT 'resolved-'||n,'run','resolved','{}','2026-01-04','2026-01-04' FROM newer;
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
           VALUES('reviewer','a','plan_reviewer','codex',1,1,'running','one','2026-01-01','2026-01-01'),
                 ('worker','run','manager','codex',1,1,'running','two','2026-01-01','2026-01-01');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,validation_cell,created_at,updated_at)
           SELECT 's-'||id,id,provider,status,'{}','fixture','epoch',CASE WHEN id='reviewer' THEN 'trip_setup_probe' END,
                  created_at,updated_at FROM role_generations;")?;
    let insert = |id: &str, generation: &str| -> Result<()> {
        store.lock()?.execute(
            "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,task_id,
             attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,policy_fingerprint,
             tool_name,input_digest,input_json,reason,created_at,deadline_at,state,updated_at)
             SELECT ?1,?1,'connection',g.provider,t.project_id,t.id,g.attempt_id,'s-'||g.id,g.id,g.role,
             'boot','native','/private','policy','report','digest','{}','private validation token',
             '2026-01-01','2099-01-01','pending','2026-01-01'
             FROM role_generations g JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id WHERE g.id=?2",
            params![id,generation])?;
        Ok(())
    };
    let permissions = |boot| -> Result<Vec<Value>> {
        Ok(project(&store, &state(&store)?, "instance", boot)?
            .into_iter()
            .filter(|wait| wait.kind == Kind::Permission)
            .map(|wait| json!(wait))
            .collect())
    };
    insert("setup", "reviewer")?;
    assert!(state(&store)?
        .permission_requests
        .iter()
        .any(|p| p.id == "setup" && p.actionable));
    assert!(permissions("boot")?.is_empty());
    insert("live", "worker")?;
    let snapshot = state(&store)?;
    let oldest = snapshot.recovery.iter().filter(|r| r["id"] == "old");
    assert_eq!(oldest.count(), 1);
    let mut events = project(&store, &snapshot, "instance", "boot")?
        .into_iter()
        .map(|event| json!(event))
        .collect::<Vec<_>>();
    events.sort_by_key(|event| event["kind"] == "permission");
    let fixture: Value =
        serde_json::from_str(include_str!("../../tests/support/slack_waits.json"))?;
    let sources = [
        json!(["p", "t", ["recovery", "old"]]),
        json!([
            "b",
            "work",
            ["permission", "worker", "live", 1, "permission"]
        ]),
    ];
    assert_eq!(events.len(), sources.len());
    for (index, source) in sources.iter().enumerate() {
        assert_eq!(events[index]["id"], desktop_episode_key("instance", source));
        events[index]["id"] = fixture["notification_waits"][index]["id"].clone();
    }
    assert_eq!(json!(events), fixture["notification_waits"]);
    assert!(permissions("wrong")?.is_empty());
    store.lock()?.execute(
        "UPDATE permission_requests SET deadline_at='2000-01-01' WHERE id='live'",
        [],
    )?;
    assert!(permissions("boot")?.is_empty());
    for n in 0..199 {
        insert(&format!("other-{n}"), "worker")?;
    }
    let incomplete = desktop_workspace(&store, "instance", "boot")?;
    assert_eq!(incomplete["notification_delay"], "sources");
    assert!(incomplete.get("notification_waits").is_none());

    for n in 199..2247 {
        insert(&format!("other-{n}"), "worker")?;
    }
    insert("denial", "reviewer")?;
    store.lock()?.execute_batch(
        "UPDATE projects SET internal_purpose='trip_setup_fixture' WHERE id='p';
         INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,validation_task_id,probe_attempt_id,
            state,target_inventory_json,proposal_json,created_at,updated_at) VALUES('check','b','p','t','a','probing','{}','{}','now','now');
         INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,setup_operation_id,updated_at)
            VALUES('b','setup_in_progress','checking','unknown','check','now');
         UPDATE attempts SET setup_operation_id='check' WHERE id='a';
         UPDATE attempts SET phase='implementation' WHERE id='run';
         UPDATE role_generations SET role='implementer' WHERE id='worker';
         UPDATE permission_requests SET role='implementer',tool_name='exec_command' WHERE role_generation_id='worker';
         INSERT INTO role_settings SELECT g.id,a.task_id,g.role,1,'{}',g.id,g.created_at FROM role_generations g JOIN attempts a ON a.id=g.attempt_id;
         UPDATE sessions SET native_session_id='native',launch_state='started',launch_config_json=json_object('provider',provider,'cwd','/private');
         UPDATE permission_requests SET state='denied',delivery_state='unknown',created_at='2026-01-02'
            WHERE id LIKE 'other-%' AND CAST(substr(id,7) AS INTEGER)<201;
         INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,entity_kind,entity_id,detail_json,created_at)
            SELECT id,hook_invocation_nonce,'hook',role_generation_id,'permission.requested','permission_request',id,
              json_object('provider',provider,'role',role,'role_generation_id',role_generation_id,'tool_name',tool_name,
                'input_digest',input_digest,'request_hook_event_id',NULL,'transcript_epoch','epoch','origin','owned',
                'invocation_binding',lower(hex(zeroblob(32)))),created_at FROM permission_requests;
         UPDATE audit_events SET event_code='permission.policy_denied',
            detail_json=json_remove(json_set(detail_json,'$.invocation_binding',NULL),'$.origin') WHERE id='denial';")?;
    let read = || state_with_chat(&store, None).map(|s| s.0);
    let coverage = |s: &AppStateDto, id: &str| {
        s.active_sessions.iter().find(|r| r["id"] == id).unwrap()["permission_coverage"].clone()
    };
    let setup = json!({"transcript_epoch":"epoch","actionable_count":1,
                       "pending_delivery_count":1,"unverified_ids":[]});
    for (native, delivery) in [("", "reserved"), ("different", "unknown")] {
        store.lock()?.execute(
            "UPDATE permission_requests SET state='policy_denied',native_session_id=?1,delivery_state=?2 WHERE id='denial'",
            params![native, delivery])?;
        let state = read()?;
        let rows = &state.permission_requests;
        let ids: HashSet<_> = rows.iter().map(|r| &r.id).collect();
        assert_eq!(ids.len(), 2248);
        let (decisions, receipts) = rows.split_at(2048);
        assert!(decisions.iter().all(|r| r.actionable));
        assert!(receipts.iter().any(|r| r.id == "denial" && !r.actionable));
        assert_eq!(coverage(&state, "s-worker")["pending_delivery_count"], 201);
        assert_eq!(coverage(&state, "s-reviewer"), setup);
        assert!(state.attention.iter().any(|i| i.id == "permission_request:setup"
            && matches!(&i.target, Some(AttentionTarget::Session { project_id, .. }) if project_id == "b")));
    }
    insert("overflow", "worker")?;
    let error = read().unwrap_err();
    assert!(error.to_string().contains("Too many open permission"));
    store.lock()?.execute_batch(
        "UPDATE sessions SET transcript_epoch='next-'||id,resume_count=1;
         INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,capability_key,
            capability_identity_json,state,created_at,updated_at,prior_transcript_epoch)
            SELECT 'resume-'||id,id,1,transcript_epoch,'{}','key','{}','running','now','now','epoch' FROM sessions;
         UPDATE audit_events SET detail_json=json_set(detail_json,'$.transcript_epoch','next-s-worker')
            WHERE id IN ('live','other-201');
         UPDATE permission_requests SET created_at='2026-01-03' WHERE id='other-201';
         UPDATE permission_requests SET native_session_id='wrong' WHERE id='live';")?;
    let resumed = read()?;
    let rows = &resumed.permission_requests;
    assert!(rows.iter().all(|r| r.session_id == "s-worker"));
    let worker = coverage(&resumed, "s-worker");
    assert!(worker["actionable_count"].is_null());
    assert_eq!(worker["unverified_ids"], json!(["overflow", "live"]));
    let task = &resumed.tasks[0];
    assert!(task.permission_waiting);
    let progress = task.progress.as_ref().unwrap();
    assert_eq!(progress.waiting_since.as_deref(), Some("2026-01-03"));
    store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='validation',attention='paused' WHERE id='work';
         UPDATE attempts SET status='held' WHERE id='run';
         UPDATE sessions SET validation_cell='L05' WHERE id='s-worker';",
    )?;
    let validation = read()?;
    assert!(validation.tasks[0].permission_waiting);
    assert_eq!(coverage(&validation, "s-worker"), worker);
    assert!(validation
        .attention
        .iter()
        .any(|i| i.id == "permission_request:other-201"
            && matches!(&i.target, Some(AttentionTarget::PermissionRequest { .. }))));
    store.lock()?.execute_batch(
        "UPDATE permission_requests SET state='denied',delivery_state='delivered' WHERE id IN ('overflow','other-201');")?;
    let settled = read()?;
    assert!(!settled.tasks[0].permission_waiting);
    let rows = &settled.permission_requests;
    let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["live", "other-201"]);
    Ok(())
}

#[test]
fn notification_waits_separate_prompts_and_repeated_failed_admissions() -> Result<()> {
    let store = store_with_attempt()?;
    let mut snapshot = state(&store)?;
    snapshot.tasks[0].attention = "none".into();
    snapshot.active_sessions = vec![json!({
        "id":"s","task_id":"t","attempt_id":"a","role_generation_id":"g",
        "status":"running","generation_status":"running",
        "native_turn":{"failure":{"hook_event_id":"failure","kind":"rate_limit",
            "provider_error":"rate_limit","observed_at":"now"}},
        "provider_failure_holds":[{"id":"hold","task_id":"t","task_version":1,
            "attempt_id":"a","session_id":"s","role_generation_id":"g","transcript_epoch":"epoch",
            "source":"failure_hook","failure_hook_event_id":"failure","kind":"rate_limit",
            "attribution":"prompt_id_matched","cause":"error","remedy":"wait","created_at":"now"}]
    })];
    let read = |snapshot: &AppStateDto| project(&store, snapshot, "instance", "boot");
    let failure = read(&snapshot)?;
    assert_eq!(failure.len(), 1);
    assert!(failure[0].kind == Kind::Usage);
    snapshot.active_sessions[0]["native_prompt"] =
        json!({"hook_event_id":"prompt","kind":"agent_needs_input","dismissed":false});
    let both = read(&snapshot)?;
    assert_eq!(both.len(), 2);
    assert!(both
        .iter()
        .any(|w| w.kind == Kind::Usage && w.id == failure[0].id));
    assert!(both
        .iter()
        .any(|w| w.kind == Kind::Blocker && w.id != failure[0].id));

    snapshot.active_sessions[0] = json!({"id":"s","task_id":"t","attempt_id":"a",
        "role_generation_id":"g","status":"exited","generation_status":"exited"});
    snapshot.tasks[0].attention = "resume_failed".into();
    snapshot.continuation_actions = vec![continuation(
        ContinuationActionKind::ExactResume,
        true,
        "Retry",
        "human",
        None,
        None,
        None,
        "restart_resume",
        json!({"task_id":"t","project_id":"p","attempt_id":"a",
            "session_id":"s","role_generation_id":"g","candidate_state":"failed"}),
        None,
    )];
    snapshot.restart_candidates = vec![json!({"task_id":"t","attempt_id":"a","session_id":"s",
        "state":"failed","result":{"last_resume_outcome":{
            "state":"failed","delivery":"preflight_failure","admission_id":"one"}}})];
    let first = read(&snapshot)?;
    assert_eq!(first.len(), 1);
    assert!(first[0].kind == Kind::Blocker);
    let outcome = &mut snapshot.restart_candidates[0]["result"]["last_resume_outcome"];
    outcome["delivery"] = "proven_nondelivery".into();
    outcome["admission_id"] = "two".into();
    let second = read(&snapshot)?;
    assert_eq!(second.len(), 1);
    assert_ne!(first[0].id, second[0].id);
    snapshot.restart_candidates[0]["state"] = "queued_capacity".into();
    snapshot.continuation_actions[0].enabled = false;
    snapshot.tasks[0].attention = "restart_parked".into();
    assert!(read(&snapshot)?.is_empty());
    Ok(())
}

#[test]
fn notification_waits_only_review_checks_on_a_current_human_hold() -> Result<()> {
    let store = store_with_attempt()?;
    store.lock()?.execute_batch(
        "UPDATE tasks SET attention='needs_input';
         UPDATE attempts SET status='needs_input',phase='awaiting_checks';
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('hold','op','service','single_agent.attempt.held','attempt','a','{}','2026-01-02');",
    )?;
    let mut snapshot = state(&store)?;
    let mut workflow = json!({
        "family":"single_agent","check_ids":["check"],"selection_revision":1,"admission_state":"ready",
        "run":{"preset":"single_agent","attempt_id":"a","definition_state":"ready","stage":"needs_action",
            "stage_reason":"Held","selected_check_ids":["check"],"guidance_changes":[],"integration_recorded":false,
            "available_actions":["authorize_check"],"checks":[{"check_id":"check","check_key":"check",
                "original_text":"check","command_kind":"exact_shell","arguments":[],"cwd":".",
                "exact_command_hash":"command","scope_hash":"scope","authorization":"missing"}],
            "result":{"id":"result","candidate_hash":"candidate","selected_check_revision":1,
                "state":"awaiting_checks","summary":"result","acceptance_rows":[],"created_at":"now"}}
    });
    let read = |snapshot: &mut AppStateDto, workflow: &Value| -> Result<Vec<Wait>> {
        snapshot.tasks[0].workflow = Some(serde_json::from_value(workflow.clone())?);
        project(&store, snapshot, "instance", "boot")
    };
    let held = read(&mut snapshot, &workflow)?;
    assert_eq!(held.len(), 1);
    assert!(held[0].kind == Kind::Review);
    assert_eq!(read(&mut snapshot, &workflow)?[0].id, held[0].id);
    store.lock()?.execute_batch(
        "UPDATE attempts SET status='running';
         UPDATE tasks SET attention='none';
         UPDATE audit_events SET created_at='2099-01-01' WHERE id='hold';",
    )?;
    assert!(read(&mut snapshot, &workflow).is_err());
    snapshot = state(&store)?;
    assert!(read(&mut snapshot, &workflow)?.is_empty());
    store.lock()?.execute_batch(
        "UPDATE attempts SET status='needs_input',updated_at='2026-01-02';
         UPDATE tasks SET attention='needs_input';
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('again','again','service','single_agent.attempt.held','attempt','a',
                json_object('reason','second hold'),'2026-01-02');",
    )?;
    snapshot = state(&store)?;
    let again = read(&mut snapshot, &workflow)?;
    assert_eq!(again.len(), 1);
    assert_ne!(again[0].id, held[0].id);
    assert_eq!(
        current_single_agent_hold(&*store.lock()?, "a")?
            .unwrap()
            .reason
            .as_deref(),
        Some("second hold")
    );
    store.lock()?.execute(
        "UPDATE audit_events SET created_at='2099-01-01' WHERE id='again'",
        [],
    )?;
    snapshot = state(&store)?;
    assert_eq!(read(&mut snapshot, &workflow)?[0].id, again[0].id);
    store.lock()?.execute(
        "UPDATE audit_events SET created_at='2026-01-01' WHERE id='again'",
        [],
    )?;
    snapshot = state(&store)?;
    assert!(read(&mut snapshot, &workflow)?.is_empty());
    assert!(current_single_agent_hold(&*store.lock()?, "a")?.is_none());
    store.lock()?.execute_batch(
        "UPDATE tasks SET attention='none';
         UPDATE attempts SET status='running',updated_at='2026-01-03';",
    )?;
    snapshot = state(&store)?;
    workflow["run"]["stage"] = "awaiting_selected_checks".into();
    workflow["run"]["checks"][0]["authorization"] = "authorized".into();
    assert!(read(&mut snapshot, &workflow)?.is_empty());
    workflow["run"]["checks"][0]["latest_run_status"] = "running".into();
    assert!(read(&mut snapshot, &workflow)?.is_empty());
    snapshot.tasks[0].active_attempt.as_mut().unwrap()["phase"] = "awaiting_human".into();
    workflow["run"]["stage"] = "awaiting_human".into();
    workflow["run"]["result"]["state"] = "awaiting_human".into();
    workflow["run"]["checks"][0]["latest_run_status"] = "finished".into();
    workflow["run"]["available_actions"] = json!(["accept_result"]);
    let result = read(&mut snapshot, &workflow)?;
    assert_eq!(result.len(), 1);
    assert!(result[0].kind == Kind::Review);
    assert_ne!(held[0].id, result[0].id);
    Ok(())
}
