use super::access::{Feature, Scope};
use super::actions;
use super::transport::{Failure, Page, Project, Task, Wait};
use crate::{operations::Application, supervisor::ProcessSnapshot, workflow};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Row};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Queue {
    pub offset: u32,
    pub limit: u32,
    pub needs_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Detail {
    pub project: String,
    pub task: String,
}

pub(crate) fn id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(hidden)
}

fn hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub(crate) fn text(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 8192
        && !value.chars().any(|c| hidden(c) && c != '\n')
}

pub(crate) fn private(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "bearer ",
        "password",
        "token=",
        "secret=",
        "private key",
        "api_key",
        "api-key",
        "ghp_",
        "github_pat_",
        "://",
        "/users/",
        "/private/",
        "/home/",
        "~/",
    ]
    .iter()
    .any(|token| lower.contains(token))
        || lower
            .split_whitespace()
            .any(|s| s.starts_with('/') || s.starts_with("sk-"))
        || value
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|s| s.len() >= 32)
}

pub(super) fn title(value: String) -> String {
    if value.len() > 512
        || value.trim().is_empty()
        || value.chars().any(hidden)
        || value.starts_with('/')
        || private(&value)
    {
        "Title hidden".into()
    } else {
        value
    }
}

pub(crate) fn millis(value: &str) -> Result<i64> {
    let at = chrono::DateTime::parse_from_rfc3339(value)?.timestamp_millis();
    ensure!(at >= 0, Failure::Blocked);
    Ok(at)
}

pub(super) fn projects(db: &Connection, selected: Option<&[String]>) -> Result<Vec<Project>> {
    crate::store::require_current_schema(db)?;
    let mut statement = db.prepare(
        "SELECT id,display_name FROM projects
        WHERE internal_purpose IS NULL AND (?1 IS NULL OR id IN (SELECT value FROM json_each(?1)))
        ORDER BY display_name,id",
    )?;
    let rows = statement.query_map([selected.map(serde_json::to_string).transpose()?], |row| {
        Ok(Project {
            project: row.get(0)?,
            title: title(row.get(1)?),
            setup: None,
        })
    })?;
    let projects = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(projects.iter().all(|p| id(&p.project)), Failure::Blocked);
    Ok(projects)
}

// Project status is independent of task counts. A validation session and
// its permissions never become a phone task, even for a familiar command.
fn setup_status(db: &Connection, project: &str, boot: &str) -> Result<Option<String>> {
    let level: Option<i64> = db.query_row(&format!(
        "WITH current(attempt,role,permit_id,session_id,attention) AS (
           SELECT permit.attempt_id,permit.role,permit.id,NULL,
             op.state IN ('workspace_recovery_required','recovery_required')
           FROM trip_project_state state JOIN trip_setup_operations op
             ON op.id=state.setup_operation_id AND op.project_id=state.project_id
           LEFT JOIN trip_setup_permits permit ON permit.setup_operation_id=op.id
             AND permit.fixture_project_id=op.fixture_project_id AND permit.purpose!='runtime_probe'
             AND permit.state='issued' AND permit.attempt_id=CASE WHEN op.state='discovery'
               THEN op.discovery_attempt_id ELSE op.probe_attempt_id END
           WHERE state.project_id=?1 AND op.state IN ('discovery','probing','applying',
             'workspace_recovery_required','recovery_required')
           UNION ALL
           SELECT probe.attempt_id,probe.role,permit.id,probe.session_id,probe.state='awaiting_resume'
           FROM trip_runtime_admissions a JOIN trip_runtime_probes probe ON probe.admission_id=a.id
           JOIN trip_project_state state ON state.project_id=a.project_id
             AND state.active_config_revision_id=probe.project_config_revision_id
           LEFT JOIN attempts attempt ON attempt.id=probe.attempt_id
           LEFT JOIN trip_setup_permits permit ON permit.attempt_id=probe.attempt_id
             AND permit.setup_operation_id=attempt.setup_operation_id AND permit.role=probe.role
             AND permit.purpose='runtime_probe' AND permit.state='issued'
             AND permit.fixture_project_id=probe.fixture_project_id AND permit.nonce=probe.nonce
           WHERE a.project_id=?1 AND a.state IN ('authorized','running','awaiting_publication')
             AND probe.state IN ('authorized','running','awaiting_resume','evidence_recorded')
             AND NOT EXISTS(SELECT 1 FROM trip_runtime_admissions newer
               JOIN trip_runtime_probes p ON p.admission_id=newer.id
               WHERE newer.rowid>a.rowid AND newer.project_id=a.project_id AND newer.task_id IS a.task_id
                 AND p.role=probe.role AND newer.state IN ('authorized','running','awaiting_publication','ready')
                 AND p.state IN ('authorized','running','awaiting_resume','evidence_recorded','current','published'))
         )
         SELECT MAX(attention OR EXISTS(
           SELECT 1 FROM permission_requests pr JOIN sessions s ON s.id=pr.session_id
           JOIN role_generations g ON g.id=s.role_generation_id AND g.id=pr.role_generation_id
           WHERE s.setup_permit_id=current.permit_id AND (current.session_id IS NULL OR s.id=current.session_id)
             AND g.attempt_id=current.attempt AND g.role=current.role AND pr.attempt_id=g.attempt_id
             AND pr.service_boot_id=?2 AND s.status='running' AND {}
             AND julianday(pr.deadline_at)>julianday('now'))) FROM current",
        crate::permissions::ACTIONABLE_REQUEST_SQL), params![project, boot], |r| r.get(0))?;
    Ok(level.map(|value| if value == 0 { "checking" } else { "mac" }.to_owned()))
}

// The latest attempt and task sort order match the native queue. Never
// substitute an older real attempt for a newer excluded probe.
pub(super) const TASKS: &str = "
    FROM tasks t JOIN projects p ON p.id=t.project_id
    LEFT JOIN attempts a ON a.id=(SELECT id FROM attempts WHERE task_id=t.id
        ORDER BY created_at DESC,rowid DESC LIMIT 1)
    LEFT JOIN task_ends ending ON ending.task_id=t.id
    WHERE p.internal_purpose IS NULL AND t.archived_at IS NULL AND t.lifecycle!='validation'
      AND NOT EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=t.id)
      AND a.setup_operation_id IS NULL AND COALESCE(a.status,'')!='capability_validation'
      AND NOT EXISTS(SELECT 1 FROM trip_runtime_probes probe WHERE probe.attempt_id=a.id)
      AND t.project_id IN (SELECT value FROM json_each(?1))
      AND (?2 IS NULL OR t.id=?2)";

pub(crate) const EFFECTIVE: &str = "
    g.status='running' AND s.status='running' AND s.validation_cell IS NULL AND s.provider=g.provider
    AND NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=g.attempt_id
        AND newer.role=g.role AND newer.lane_id=g.lane_id AND newer.generation>g.generation)
    AND ((g.lane_id='default' AND EXISTS(SELECT 1 FROM role_settings rs
          WHERE rs.task_id=t.id AND rs.role=g.role AND rs.revision=g.config_revision
            AND rs.effective_generation_id=g.id))
      OR (g.role='implementer' AND g.lane_id!='default' AND EXISTS(SELECT 1 FROM lane_generations l
          WHERE l.lane_id=g.lane_id AND l.effective_generation_id=g.id))
      OR (g.role IN ('single_agent','single_agent_reviewer') AND EXISTS(SELECT 1 FROM execution_bindings b
          WHERE b.role_generation_id=g.id AND b.attempt_id=g.attempt_id AND b.actor=g.role)))";

pub(crate) fn task_exists(db: &Connection, project: &str, task: &str) -> Result<bool> {
    Ok(db.query_row(
        &format!("SELECT EXISTS(SELECT 1 {TASKS})"),
        params![json!([project]).to_string(), task],
        |r| r.get(0),
    )?)
}

fn selection() -> String {
    format!("SELECT t.project_id,t.id,t.title,t.lifecycle,t.attention,t.updated_at,
        a.id,a.phase,a.status,a.updated_at,ending.phase,
        EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=t.id),
        EXISTS(SELECT 1 FROM permission_requests pr JOIN sessions s ON s.id=pr.session_id
          JOIN role_generations g ON g.id=s.role_generation_id AND g.id=pr.role_generation_id
          WHERE pr.project_id=t.project_id AND pr.task_id=t.id AND pr.attempt_id=a.id
            AND g.attempt_id=a.id AND pr.service_boot_id=?3 AND {EFFECTIVE}
            AND {} AND julianday(pr.deadline_at)>julianday('now')),
        EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id AND r.state='attention_required')
        {TASKS} ORDER BY t.priority DESC,t.manual_order,t.created_at,t.rowid",
        crate::permissions::ACTIONABLE_REQUEST_SQL)
}

// Filter after latest selection so an older attempt cannot become current.
#[derive(Default)]
pub(super) struct CurrentAttempt {
    pub id: Option<String>,
    pub phase: Option<String>,
    pub status: Option<String>,
}

pub(super) fn current_attempt(
    db: &Connection,
    task: &str,
    row: &Row<'_>,
    start: usize,
) -> Result<CurrentAttempt> {
    let current = CurrentAttempt {
        id: row.get(start)?,
        phase: row.get(start + 1)?,
        status: row.get(start + 2)?,
    };
    if current.status.as_deref() == Some("cancelled")
        && crate::workspace::branch::returned_parent(db, task)? == current.id
    {
        return Ok(CurrentAttempt::default());
    }
    Ok(current)
}

struct View {
    task: Task,
    team: Vec<Value>,
    active: bool,
}

fn view(db: &Connection, row: &Row<'_>) -> Result<View> {
    let project: String = row.get(0)?;
    let task: String = row.get(1)?;
    let lifecycle: String = row.get(3)?;
    let attention: String = row.get(4)?;
    let CurrentAttempt {
        id: attempt,
        phase: attempt_phase,
        status,
    } = current_attempt(db, &task, row, 6)?;
    let ending: Option<String> = row.get(10)?;
    let starting: bool = row.get(11)?;
    let permission: bool = row.get(12)?;
    let recovery = attempt.is_some() && row.get::<_, bool>(13)?;
    let ended = matches!(lifecycle.as_str(), "done" | "cancelled" | "ended")
        || ending.as_deref() == Some("ended");
    let active = !ended
        && ending.is_none()
        && lifecycle == "in_progress"
        && matches!(status.as_deref(), Some("running" | "needs_input"));
    let phase = if let Some(end) = ending.as_deref() {
        end.to_owned()
    } else if starting {
        "start_requested".into()
    } else if ended || attempt.is_none() || lifecycle != "in_progress" {
        lifecycle.clone()
    } else if attention == "paused" || attention == "pause_requested" {
        attention.clone()
    } else {
        attempt_phase.clone().context(Failure::Blocked)?
    };
    ensure!(
        id(&task) && id(&project) && id(&phase) && attempt.as_deref().is_none_or(id),
        Failure::Blocked
    );
    let mut updated_at = millis(&row.get::<_, String>(5)?)?;
    if let Some(at) = row
        .get::<_, Option<String>>(9)?
        .filter(|_| attempt.is_some())
    {
        updated_at = updated_at.max(millis(&at)?);
    }
    let mut team = Vec::new();
    let mut watch = false;
    if !ended && lifecycle == "in_progress" {
        if let Some(attempt) = &attempt {
            let mut members = db.prepare(&format!(
                "SELECT g.role,g.provider,s.status,s.updated_at,s.id
                FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id
                JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                WHERE g.attempt_id=?1 AND {EFFECTIVE} ORDER BY g.role,g.lane_id LIMIT 65"
            ))?;
            let mut rows = members.query([attempt])?;
            while let Some(member) = rows.next()? {
                let role: String = member.get(0)?;
                let provider: String = member.get(1)?;
                ensure!(
                    team.len() < 64 && id(&role) && id(&provider),
                    Failure::Blocked
                );
                let at = millis(&member.get::<_, String>(3)?)?;
                updated_at = updated_at.max(at);
                watch |= workflow::mobile::watch_wait(db, &member.get::<_, String>(4)?)?;
                team.push(
                    json!({"role":role,"provider":provider,"phase":"running","updatedAt":at}),
                );
            }
        }
    }
    let wait = if ended {
        None
    } else if permission && active {
        Some(Wait::Permission)
    } else if watch {
        Some(Wait::Watch)
    } else if active && attention == "needs_input" {
        match crate::coordinator::current_input_hold(
            db,
            attempt.as_deref().context(Failure::Blocked)?,
        )? {
            Some(hold)
                if hold.source.is_ok()
                    && hold.role.as_deref() == Some("manager")
                    && matches!(hold.kind, crate::domain::CurrentInputKind::Question) =>
            {
                Some(Wait::Question)
            }
            _ => Some(Wait::Blocked),
        }
    } else if matches!(
        attempt_phase.as_deref(),
        Some(
            "awaiting_plan_approval"
                | "awaiting_implementation_authorization"
                | "awaiting_human_review"
                | "awaiting_human"
        )
    ) || !matches!(
        attention.as_str(),
        "none" | "queued_capacity" | "run_next_requested"
    ) || recovery
        || ending.is_some()
        || matches!(
            status.as_deref(),
            Some("held" | "blocked" | "needs_input" | "failed")
        )
    {
        Some(Wait::Blocked)
    } else {
        None
    };
    Ok(View {
        task: Task {
            project,
            task,
            title: title(row.get(2)?),
            phase,
            updated_at,
            slots: team.len() as u32,
            attempt,
            progress: None,
            wait,
        },
        team,
        active,
    })
}

fn progress(db: &Connection, task: &mut Task) -> Result<()> {
    if let Some(attempt) = &task.attempt {
        if let Some((at, event)) = workflow::mobile::progress(db, attempt, &task.task)? {
            task.updated_at = task.updated_at.max(millis(&at)?);
            if id(&event)
                && event
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
            {
                task.progress = Some(event);
            }
        }
    }
    Ok(())
}

pub(super) fn queue(app: &Application, scope: &Scope, query: Queue) -> Result<Value> {
    drop(scope.authorize()?);
    ensure!((1..=50).contains(&query.limit), Failure::Invalid);
    ensure!(
        scope.config.features.contains(&Feature::Monitor),
        Failure::Unauthorized
    );
    let mut connection = app.store.lock()?;
    let db = connection.transaction()?;
    let mut projects = projects(&db, Some(&scope.config.projects))?;
    for project in &mut projects {
        project.setup = setup_status(&db, &project.project, app.service_boot_id())?;
    }
    let mut statement = db.prepare(&selection())?;
    let mut rows = statement.query(params![
        serde_json::to_string(&scope.config.projects)?,
        Option::<String>::None,
        app.service_boot_id()
    ])?;
    let mut total = 0_u32;
    let mut needs_count = 0_u32;
    let started = std::time::Instant::now();
    let mut tasks = Vec::new();
    while let Some(row) = rows.next()? {
        ensure!(
            started.elapsed() < std::time::Duration::from_secs(3),
            Failure::Busy
        );
        let mut item = view(&db, row)?.task;
        if item.wait.is_some() {
            needs_count = needs_count.checked_add(1).context(Failure::Blocked)?;
        } else if query.needs_only {
            continue;
        }
        if total >= query.offset && tasks.len() < query.limit as usize {
            progress(&db, &mut item)?;
            tasks.push(item);
        }
        total = total.checked_add(1).context(Failure::Blocked)?;
    }
    let features = serde_json::from_value(serde_json::to_value(&scope.config.features)?)?;
    Ok(serde_json::to_value(Page {
        features,
        projects,
        total,
        needs_count,
        offset: query.offset,
        tasks,
    })?)
}

pub(super) fn detail(app: &Application, scope: &Scope, query: Detail) -> Result<Value> {
    detail_with_snapshot(app, scope, query, || app.supervisor.process_snapshot())
}

pub(super) fn detail_with_snapshot(
    app: &Application,
    scope: &Scope,
    query: Detail,
    snapshot: impl FnOnce() -> Result<ProcessSnapshot>,
) -> Result<Value> {
    drop(scope.authorize()?);
    ensure!(id(&query.project) && id(&query.task), Failure::Invalid);
    ensure!(
        scope.allows(&query.project, Feature::Monitor),
        Failure::Unauthorized
    );
    let (mut data, messages) = read_detail(app, scope, query, snapshot()?)?;
    if !messages.is_empty() {
        let budget = super::transport::guidance_budget(app, &scope.grant, &data)?;
        data["guidance"] = serde_json::to_value(actions::fit_history(messages, budget)?)?;
    }
    Ok(data)
}

fn read_detail(
    app: &Application,
    scope: &Scope,
    query: Detail,
    live: ProcessSnapshot,
) -> Result<(Value, Vec<actions::Message>)> {
    let mut connection = app.store.lock()?;
    let db = connection.transaction()?;
    crate::store::require_current_schema(&db)?;
    let mut statement = db.prepare(&selection())?;
    let mut rows = statement.query(params![
        json!([query.project]).to_string(),
        query.task,
        app.service_boot_id()
    ])?;
    let mut item = view(&db, rows.next()?.context(Failure::Replaced)?)?;
    progress(&db, &mut item.task)?;
    let mut data = json!({"summary":item.task,"team":item.team,"guidance":[],"permissions":[]});
    let writable = item.active
        && !workflow::start::restore_held(&db)?
        && matches!(live, ProcessSnapshot::Read(_));
    let mut messages = Vec::new();
    if scope.allows(&query.project, Feature::Guidance) {
        let manager = if writable {
            actions::manager(&db, &query.project, &query.task, &live)?
        } else {
            None
        };
        if let Some(target) = &manager {
            data["manager"] = json!(target.recipient);
            if let Some((question, body)) = &target.question {
                data["question"] = json!(question);
                data["questionText"] = json!(body);
            }
        }
        if item.task.attempt.is_some() {
            messages =
                actions::messages(&db, scope, &query.project, &query.task, manager.as_ref())?;
        }
    }
    if writable && scope.allows(&query.project, Feature::Permission) {
        data["permissions"] = json!(actions::permissions(
            &db,
            &query.project,
            &query.task,
            app.service_boot_id(),
            &live
        )?);
    }
    Ok((data, messages))
}
