use super::access::{Feature, Scope};
use super::actions;
use super::transport::{
    AccessReason, AccessState, Failure, Group, Next, Owner, Project, ReviewReason, Task,
    TaskStatus, Wait,
};
use crate::knowledge::{frozen_decisions_in, FrozenDecisionStatus, FrozenDecisions};
use crate::workflow::task_access;
use crate::{operations::Application, supervisor::ProcessSnapshot, workflow};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

mod progress;
mod queue;
#[cfg(test)]
mod tests;

pub(super) use queue::{queue, Queue};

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

// Never substitute an older real attempt for a newer excluded probe.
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

pub(super) fn check_deadline(start: Instant) -> Result<()> {
    ensure!(start.elapsed() < Duration::from_secs(3), Failure::Busy);
    Ok(())
}

// The candidate check includes retired requests and dedicated final rechecks.
// Only the workflow projection can establish that replacement is still offered.
pub(super) fn selection(extra: &str) -> String {
    format!("SELECT t.project_id,t.id AS task_id,t.rowid AS task_row,t.lifecycle,t.attention,t.updated_at,
        a.id AS attempt_id,a.phase,a.status,a.updated_at AS attempt_updated_at,ending.phase AS end_phase,
        EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=t.id) AS starting,
        (SELECT json_array(pr.id,pr.created_at,
            FIRST_VALUE(pr.created_at) OVER (ORDER BY julianday(pr.created_at) DESC))
          FROM permission_requests pr JOIN sessions s ON s.id=pr.session_id
          JOIN role_generations g ON g.id=s.role_generation_id AND g.id=pr.role_generation_id
          WHERE pr.project_id=t.project_id AND pr.task_id=t.id AND pr.attempt_id=a.id
            AND g.attempt_id=a.id AND pr.service_boot_id=?3 AND {EFFECTIVE}
            AND {} AND julianday(pr.deadline_at)>julianday('now')
          ORDER BY pr.created_at,pr.id LIMIT 1) AS permission,
        (SELECT json_array(r.id,r.created_at,
            FIRST_VALUE(r.created_at) OVER (ORDER BY julianday(r.created_at) DESC))
          FROM recovery_records r
          WHERE r.attempt_id=a.id AND r.state='attention_required'
          ORDER BY r.created_at,r.id LIMIT 1) AS recovery,
        t.priority,t.version,a.rowid AS attempt_row,
        CASE WHEN t.lifecycle='in_progress' AND ending.phase IS NULL
          AND a.status IN ('running','needs_input') AND a.phase IN ('code_review','final_review','needs_input')
          THEN EXISTS(SELECT 1 FROM review_requests r
            JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=a.id
              AND g.status='exited' AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer'
                WHEN 'final' THEN 'final_verifier' END
            JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id
              AND s.status='exited' AND s.provider=g.provider AND s.validation_cell IS NULL
            WHERE r.attempt_id=a.id AND r.review_kind IN ('code','final') AND r.verdict IS NULL
              AND r.delivery_state IN ('delivered','abandoned','failed'))
          ELSE 0 END AS possible_replacement
        {extra} {TASKS}",
        crate::permissions::ACTIONABLE_REQUEST_SQL)
}

// Polling and cleanup rewrite task_ends.updated_at, so only a matching transition dates the phase.
const END_AT: &str = "
    (SELECT CASE WHEN e.event_code=CASE ending.phase WHEN 'stopping' THEN 'task.end_requested'
          WHEN 'held' THEN 'task.end_held' WHEN 'ended' THEN 'task.ended' END THEN e.created_at END
      FROM audit_events e WHERE e.entity_kind='task' AND e.entity_id=ending.task_id
        AND e.event_code IN ('task.end_requested','task.end_held','task.ended')
        AND CASE WHEN json_valid(e.detail_json)
          THEN json_extract(e.detail_json,'$.end_id')=ending.end_id ELSE 0 END
      ORDER BY e.created_at DESC,e.rowid DESC LIMIT 1) AS end_at";

// Without a current attempt only task decisions count. After Fresh plan, they start with that decision.
const DECISIONS_WITHOUT_ATTEMPT: &str = "
    unattempted(task,since) AS MATERIALIZED (
      SELECT task_id,0 FROM monitor WHERE attempt_id IS NULL
      UNION ALL
      SELECT m.task_id,MAX(julianday(p.created_at))
        FROM monitor m CROSS JOIN trip_progression_decisions p
          ON p.task_id=m.task_id AND p.attempt_id=m.attempt_id
        WHERE m.status='cancelled' AND m.lifecycle IN ('backlog','ready')
          AND p.action='fresh_plan' AND p.gate='planning'
        GROUP BY m.task_id
    ), decided(task,at,day) AS MATERIALIZED (
      SELECT u.task,e.created_at,MAX(julianday(e.created_at))
        FROM unattempted u CROSS JOIN audit_events e ON e.entity_kind='task' AND e.entity_id=u.task
        WHERE e.actor_kind='human' AND e.event_code='human.command.applied'
          AND CASE WHEN json_valid(e.detail_json)
            THEN COALESCE(json_extract(e.detail_json,'$.state'),'')!='guidance_queued' ELSE 0 END
          AND julianday(e.created_at)>=u.since
        GROUP BY u.task
    )";

fn monitor_selection() -> String {
    let monitor = selection(&format!(",a.human_acceptance_at,t.ready_at,{END_AT}"));
    format!(
        "WITH monitor AS MATERIALIZED ({monitor}),
         scope(task,attempt) AS MATERIALIZED (
           SELECT task_id,attempt_id FROM monitor WHERE attempt_id IS NOT NULL
         ), {}, {DECISIONS_WITHOUT_ATTEMPT},
         possible AS (
           SELECT DISTINCT m.attempt_id
           FROM role_results rr JOIN role_generations g ON g.id=rr.role_generation_id
           JOIN monitor m ON m.attempt_id=g.attempt_id
           JOIN role_settings rs ON rs.task_id=m.task_id AND rs.role=g.role AND rs.effective_generation_id=g.id
           WHERE rr.consumed_at IS NULL AND
             ((m.phase IN ('planning','awaiting_plan_approval') AND g.role='manager' AND rr.outcome='plan_ready') OR
              (m.phase='implementation' AND g.role='implementer' AND rr.outcome='candidate_ready'))
         )
         SELECT m.*,l.at AS recorded_at,l.event AS recorded_event,d.at AS decided_at,
           p.attempt_id IS NOT NULL AS possible_report,(SELECT COUNT(*) FROM monitor) AS scope_size
         FROM monitor m LEFT JOIN latest l ON l.attempt=m.attempt_id AND l.position=1
           LEFT JOIN possible p ON p.attempt_id=m.attempt_id
           LEFT JOIN decided d ON d.task=m.task_id",
        workflow::mobile::RECORDED_PROGRESS
    )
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

#[derive(Deserialize)]
pub(super) struct OpenWait {
    pub id: String,
    pub since: String,
    latest: String,
}

pub(super) struct Current {
    pub lifecycle: String,
    pub attention: String,
    pub attempt: CurrentAttempt,
    pub ending: Option<String>,
    pub permission: Option<OpenWait>,
    pub recovery: Option<OpenWait>,
    review: Option<workflow::mobile::ReviewReplacement>,
    access: Option<task_access::Status>,
    pub updated_at: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum Reason {
    Permission,
    Question,
    Plan,
    Changes,
    Review,
    Recovery,
    Watch,
    Paused,
    Blocked,
    Clear,
}

impl Current {
    pub(super) fn read(
        app: &Application,
        db: &Connection,
        task: &str,
        row: &Row<'_>,
        start: Instant,
    ) -> Result<Self> {
        let attempt = current_attempt(db, task, row, 6)?;
        ensure!(
            id(task) && attempt.id.as_deref().is_none_or(id),
            Failure::Blocked
        );
        let mut updated_at = millis(&row.get::<_, String>(5)?)?;
        let mut review = None;
        if let Some(attempt) = &attempt.id {
            updated_at = updated_at.max(millis(&row.get::<_, String>(9)?)?);
            if row.get::<_, bool>("possible_replacement")? {
                check_deadline(start)?;
                review = workflow::mobile::review_replacement(
                    db,
                    attempt,
                    &app.store.compatibility_bundles,
                )?;
                check_deadline(start)?;
            }
        }
        let lifecycle: String = row.get(3)?;
        let mut access = None;
        if lifecycle == "awaiting_review"
            || (lifecycle == "in_progress"
                && matches!(
                    attempt.phase.as_deref(),
                    Some("awaiting_plan_approval" | "awaiting_implementation_authorization")
                ))
        {
            check_deadline(start)?;
            access = task_access::Status::saved(db, &app.store, task)?;
            check_deadline(start)?;
        }
        Ok(Self {
            lifecycle,
            attention: row.get(4)?,
            ending: row.get(10)?,
            permission: row
                .get::<_, Option<String>>("permission")?
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            recovery: row
                .get::<_, Option<String>>("recovery")?
                .filter(|_| attempt.id.is_some())
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            attempt,
            review,
            access,
            updated_at,
        })
    }

    // The Mac takes this exact step, so nobody is being asked to review it yet.
    fn service_decides(&self) -> bool {
        use task_access::State;
        self.access
            .as_ref()
            .is_some_and(|access| matches!(access.state, State::Advancing | State::Deciding))
    }

    pub(super) fn ended(&self) -> bool {
        matches!(self.lifecycle.as_str(), "done" | "cancelled" | "ended")
            || self.ending.as_deref() == Some("ended")
    }

    pub(super) fn active(&self) -> bool {
        self.ending.is_none()
            && self.lifecycle == "in_progress"
            && matches!(
                self.attempt.status.as_deref(),
                Some("running" | "needs_input")
            )
    }

    fn phase(&self, starting: bool) -> Result<&str> {
        Ok(if let Some(end) = &self.ending {
            end
        } else if starting {
            "start_requested"
        } else if self.ended() || self.attempt.id.is_none() || self.lifecycle != "in_progress" {
            &self.lifecycle
        } else if matches!(self.attention.as_str(), "paused" | "pause_requested") {
            &self.attention
        } else {
            self.attempt.phase.as_deref().context(Failure::Blocked)?
        })
    }

    pub(super) fn hold(&self, db: &Connection) -> Result<(Reason, Option<String>)> {
        if self.ending.is_some() || self.lifecycle == "ending" {
            return Ok((Reason::Blocked, None));
        }
        if self.active() && self.attention == "needs_input" {
            let attempt = self.attempt.id.as_deref().context(Failure::Blocked)?;
            if let Some(hold) = crate::coordinator::current_input_hold(db, attempt)? {
                if hold.source.is_ok()
                    && hold.role.as_deref() == Some("manager")
                    && matches!(hold.kind, crate::domain::CurrentInputKind::Question)
                {
                    return Ok((Reason::Question, hold.result_id));
                }
            }
        }
        if self.recovery.is_some() {
            return Ok((Reason::Recovery, None));
        }
        if let Some(review) = &self.review {
            return Ok((Reason::Review, Some(review.failed_request_id.clone())));
        }
        let reason = match self.attempt.phase.as_deref() {
            _ if matches!(self.attention.as_str(), "paused" | "pause_requested") => Reason::Paused,
            _ if self.active() && self.attention == "needs_input" => Reason::Blocked,
            Some(
                "awaiting_plan_approval"
                | "awaiting_implementation_authorization"
                | "awaiting_human_review",
            ) if self.service_decides() => Reason::Clear,
            Some("awaiting_plan_approval") => Reason::Plan,
            Some("awaiting_implementation_authorization") => Reason::Changes,
            Some("awaiting_human_review" | "awaiting_human") => Reason::Review,
            _ if !matches!(
                self.attention.as_str(),
                "none" | "queued_capacity" | "run_next_requested"
            ) || matches!(
                self.attempt.status.as_deref(),
                Some("held" | "blocked" | "needs_input" | "failed")
            ) =>
            {
                Reason::Blocked
            }
            _ => Reason::Clear,
        };
        Ok((reason, None))
    }

    fn decision(
        &self,
        reason: Reason,
        starting: bool,
        running_owner: Owner,
        scope: &Scope,
        project: &str,
    ) -> (Group, Option<Wait>, Owner, Next) {
        if self.ended() {
            return (Group::Done, None, Owner::None, Next::Complete);
        }
        let (wait, next) = match reason {
            Reason::Permission if scope.allows(project, Feature::Permission) => {
                (Wait::Permission, Next::ReviewPermission)
            }
            Reason::Permission => (Wait::Permission, Next::OpenMac),
            Reason::Watch => (Wait::Watch, Next::Watch),
            Reason::Question if scope.allows(project, Feature::Guidance) => {
                (Wait::Question, Next::CheckQuestion)
            }
            Reason::Question => (Wait::Question, Next::OpenMac),
            Reason::Review if self.review.is_some() => (Wait::Blocked, Next::ReviewAgain),
            Reason::Plan => (Wait::Blocked, Next::ReviewPlan),
            Reason::Review => (Wait::Blocked, Next::ReviewResult),
            Reason::Clear if self.service_decides() => {
                return (Group::Waiting, None, Owner::Mac, Next::Wait);
            }
            Reason::Clear => {
                if self.active() && !starting && self.attention == "none" {
                    return (Group::Running, None, running_owner, Next::Wait);
                }
                if starting
                    || matches!(self.lifecycle.as_str(), "backlog" | "ready")
                    || matches!(
                        self.attention.as_str(),
                        "queued_capacity" | "run_next_requested"
                    )
                {
                    return (Group::Waiting, None, Owner::Mac, Next::Wait);
                }
                return (Group::Waiting, None, Owner::Unknown, Next::Unknown);
            }
            Reason::Changes | Reason::Recovery | Reason::Paused | Reason::Blocked => {
                (Wait::Blocked, Next::OpenMac)
            }
        };
        (Group::Needs, Some(wait), Owner::User, next)
    }

    fn review_reason(&self) -> Option<ReviewReason> {
        use crate::domain::ReviewFailure;
        self.review.as_ref().map(|offer| match offer.reason {
            ReviewFailure::ReviewerExitedWithoutResult => ReviewReason::ReviewerExited,
            ReviewFailure::DeliveryFailed => ReviewReason::DeliveryFailed,
        })
    }
}

fn access_fields(status: &task_access::Status) -> (AccessState, Option<AccessReason>) {
    use task_access::{Refusal, State};
    let state = match status.state {
        State::Waiting => AccessState::Waiting,
        State::Active => AccessState::Active,
        State::Advancing => AccessState::Advancing,
        State::Paused => AccessState::Paused,
        State::Blocked => AccessState::Blocked,
        State::Deciding => AccessState::Deciding,
        State::AcceptedLocally => AccessState::AcceptedLocally,
        State::Declined => AccessState::Declined,
        State::Withdrawn => AccessState::Withdrawn,
        State::Expired => AccessState::Expired,
    };
    let reason = status.reason.map(|reason| match reason {
        Refusal::Withdrawn => AccessReason::Withdrawn,
        Refusal::Permission | Refusal::CheckPermission => AccessReason::Permission,
        Refusal::Task | Refusal::Workspace | Refusal::Files | Refusal::Setup | Refusal::Target => {
            AccessReason::Changed
        }
        Refusal::Plan | Refusal::Review | Refusal::Manager => AccessReason::Review,
        Refusal::Checks => AccessReason::Checks,
        Refusal::Hold => AccessReason::Hold,
        Refusal::Unconfirmed => AccessReason::Unconfirmed,
    });
    (state, reason)
}

struct View {
    summary: Summary,
    active: bool,
    watch_required: bool,
    recovery_required: bool,
}

// Keep the decision made in this snapshot. Only rows on the returned page
// need to retain their display text and external identifiers.
struct Summary {
    task_row: i64,
    attempt_row: Option<i64>,
    phase: String,
    updated_at: i64,
    slots: u32,
    progress: Option<String>,
    wait: Option<Wait>,
    status: TaskStatus,
    access: Option<task_access::Status>,
    awaits_start: bool,
}

impl Summary {
    // Only returned rows verify their saved permission, so ranking stays bounded.
    fn task(mut self, app: &Application, db: &Connection) -> Result<Task> {
        let mut task = db
            .prepare_cached(
                "SELECT t.project_id,t.id,t.title,a.id FROM tasks t
             LEFT JOIN attempts a ON a.rowid=?2 AND a.task_id=t.id WHERE t.rowid=?1",
            )?
            .query_row(params![self.task_row, self.attempt_row], |row| {
                Ok(Task {
                    project: row.get(0)?,
                    task: row.get(1)?,
                    title: title(row.get(2)?),
                    attempt: row.get(3)?,
                    phase: self.phase,
                    updated_at: self.updated_at,
                    slots: self.slots,
                    progress: self.progress,
                    wait: self.wait,
                    status: None,
                })
            })?;
        if self.awaits_start {
            let (access, needs_person) =
                task_access::Status::saved_ready(db, &app.store, &task.task)?;
            self.access = access;
            if needs_person {
                self.status.owner = Owner::User;
                self.status.next = Next::OpenMac;
            }
        } else if self.access.is_none() {
            self.access = task_access::Status::saved(db, &app.store, &task.task)?;
        }
        if let Some(access) = &self.access {
            let (state, reason) = access_fields(access);
            self.status.access = Some(state);
            self.status.access_reason = reason;
        }
        task.status = Some(self.status);
        Ok(task)
    }
}

fn view(
    app: &Application,
    db: &Connection,
    row: &Row<'_>,
    scope: &Scope,
    start: Instant,
    mut team: Option<&mut Vec<Value>>,
) -> Result<View> {
    let project: String = row.get(0)?;
    let task: String = row.get(1)?;
    let current = Current::read(app, db, &task, row, start)?;
    let starting = row.get("starting")?;
    let phase = current.phase(starting)?.to_owned();
    ensure!(id(&project) && id(&phase), Failure::Blocked);
    let mut updated_at = current.updated_at;
    let mut slots = 0;
    let mut running_owner = Owner::Unknown;
    let mut watch_at = None;
    if !current.ended() && current.lifecycle == "in_progress" {
        if let Some(attempt) = &current.attempt.id {
            let mut members = db.prepare_cached(&format!(
                "SELECT g.role,g.provider,s.status,s.updated_at,s.id
                FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id
                JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                WHERE g.attempt_id=?1 AND {EFFECTIVE} ORDER BY g.role,g.lane_id LIMIT 65"
            ))?;
            let mut rows = members.query([attempt])?;
            while let Some(member) = rows.next()? {
                check_deadline(start)?;
                let role: String = member.get(0)?;
                let provider: String = member.get(1)?;
                ensure!(slots < 64 && id(&role) && id(&provider), Failure::Blocked);
                let at = millis(&member.get::<_, String>(3)?)?;
                updated_at = updated_at.max(at);
                running_owner = if slots == 0 && role == "manager" {
                    Owner::Manager
                } else {
                    Owner::Agent
                };
                if current.ending.is_none() {
                    watch_at = watch_at.max(workflow::mobile::watch_since(
                        db,
                        &member.get::<_, String>(4)?,
                    )?);
                }
                slots += 1;
                if let Some(team) = &mut team {
                    team.push(
                        json!({"role":role,"provider":provider,"phase":"running","updatedAt":at}),
                    );
                }
            }
        }
    }
    let reason = if current.ended() {
        Reason::Clear
    } else if current.permission.is_some() && current.active() {
        Reason::Permission
    } else if watch_at.is_some() {
        Reason::Watch
    } else {
        current.hold(db)?.0
    };
    let (group, wait, owner, next) =
        current.decision(reason, starting, running_owner, scope, &project);
    let awaits_start =
        current.lifecycle == "ready" && matches!((&group, &owner), (Group::Waiting, Owner::Mac));
    let evidence = progress::read(db, row, &current, watch_at, start)?;
    if let Some(at) = evidence.progress_at {
        updated_at = updated_at.max(at);
    }
    let (change_at, change) = evidence.change.unzip();
    let status = TaskStatus {
        group,
        priority: row.get("priority")?,
        owner,
        next,
        review_reason: current.review_reason(),
        access: None,
        access_reason: None,
        change_at,
        change,
    };
    Ok(View {
        active: current.active(),
        watch_required: watch_at.is_some(),
        recovery_required: !current.ended() && current.recovery.is_some(),
        summary: Summary {
            task_row: row.get("task_row")?,
            attempt_row: row
                .get::<_, Option<i64>>("attempt_row")?
                .filter(|_| current.attempt.id.is_some()),
            phase,
            updated_at,
            slots,
            progress: evidence.progress,
            wait,
            status,
            access: current.access,
            awaits_start,
        },
    })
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
    let start = Instant::now();
    let mut statement = db.prepare(&monitor_selection())?;
    let mut rows = statement.query(params![
        json!([query.project]).to_string(),
        query.task,
        app.service_boot_id()
    ])?;
    let row = rows.next()?.context(Failure::Replaced)?;
    check_deadline(start)?;
    let mut team = Vec::new();
    let mut item = view(app, &db, row, scope, start, Some(&mut team))?;
    let mut data = json!({"team":team,"guidance":[],"permissions":[]});
    if item.watch_required {
        data["watchRequired"] = json!(true);
    }
    if item.recovery_required {
        data["recoveryRequired"] = json!(true);
    }
    let writable = item.active
        && !workflow::start::restore_held(&db)?
        && matches!(live, ProcessSnapshot::Read(_));
    let mut messages = Vec::new();
    let mut can_reply = false;
    if scope.allows(&query.project, Feature::Guidance) {
        let manager = if writable {
            actions::manager(&db, &query.project, &query.task, &live)?
        } else {
            None
        };
        if let Some(target) = &manager {
            data["manager"] = json!(target.recipient);
            if let Some((question, body)) = &target.question {
                can_reply = true;
                data["question"] = json!(question);
                data["questionText"] = json!(body);
            }
        }
        if item.summary.attempt_row.is_some() {
            messages =
                actions::messages(&db, scope, &query.project, &query.task, manager.as_ref())?;
        }
    }
    let mut can_decide = false;
    if writable && scope.allows(&query.project, Feature::Permission) {
        let permissions = actions::permissions(
            &db,
            &query.project,
            &query.task,
            app.service_boot_id(),
            &live,
        )?;
        can_decide = !permissions.is_empty();
        data["permissions"] = json!(permissions);
    }
    let status = &mut item.summary.status;
    match status.next {
        Next::CheckQuestion => {
            status.next = if can_reply {
                Next::Reply
            } else {
                Next::OpenMac
            }
        }
        Next::ReviewPermission if !can_decide => status.next = Next::OpenMac,
        _ => (),
    }
    let summary = item.summary.task(app, &db)?;
    if let Some(attempt) = &summary.attempt {
        check_deadline(start)?;
        if let Some(frozen) = frozen_decisions_in(&db, &summary.project, &summary.task, attempt)? {
            data["frozenDecisions"] = frozen_fields(frozen);
        }
    }
    data["summary"] = json!(summary);
    check_deadline(start)?;
    Ok((data, messages))
}

fn frozen_fields(frozen: FrozenDecisions) -> Value {
    let status = match frozen.status {
        FrozenDecisionStatus::Frozen => "FROZEN",
        FrozenDecisionStatus::Omitted => "OMITTED",
    };
    json!({"status":status,"count":frozen.count,"frozenAt":frozen.frozen_at_millis})
}
