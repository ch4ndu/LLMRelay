use super::access::Feature;
use super::companion::{Call, Target};
use super::summary::{self, EFFECTIVE, TASKS};
use super::transport::Failure;
use crate::store::json_hash;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::time::{Duration, Instant};

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod inbox_tests;

const PAGE: usize = 30;
const TASK_LIMIT: usize = 1000;
const EVENT_LIMIT: usize = 2000;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    Count {},
    Tasks {
        offset: usize,
        boundary: String,
    },
    Journal {
        filter: Target,
        offset: usize,
        boundary: String,
    },
    Check {
        task: String,
    },
}

pub(super) fn handle(call: &Call<'_>, request: Request) -> Result<Value> {
    ensure!(
        call.feature == Feature::History && call.target.task().is_none(),
        Failure::Invalid
    );
    call.read(|db, _, _| {
        let project = json!([call.project]).to_string();
        let boot = call.app.service_boot_id();
        match request {
            Request::Count {} => {
                let tasks = tasks(db, &project, None, boot, false)?;
                let episodes: Vec<_> = tasks.iter().filter_map(|t| t.episode.as_ref()).collect();
                Ok(json!({"count":episodes.len(),"episodes":episodes}))
            }
            Request::Tasks { offset, boundary } => {
                let mut tasks = tasks(db, &project, None, boot, true)?;
                // Stable sorting keeps the query's task ID order for exact ties.
                tasks.sort_by_key(|t| (t.wait, Reverse(t.priority), Reverse(t.updated)));
                page(&tasks, offset, &boundary, false)
            }
            Request::Check { task } => {
                ensure!(summary::id(&task), Failure::Invalid);
                let current = tasks(db, &project, Some(&task), boot, false)?.pop();
                Ok(json!({"visible":current.is_some(),"episode":current.and_then(|t| t.episode)}))
            }
            Request::Journal {
                filter,
                offset,
                boundary,
            } => {
                if let Some(task) = filter.task() {
                    ensure!(summary::id(task), Failure::Invalid);
                    ensure!(
                        summary::task_exists(db, call.project, task)?,
                        Failure::Replaced
                    );
                }
                journal(db, &project, filter.task(), offset, &boundary)
            }
        }
    })
}

fn page<T: Serialize>(rows: &[T], offset: usize, boundary: &str, gap: bool) -> Result<Value> {
    let digest = json_hash(&(rows, gap))?;
    ensure!(
        (offset == 0 && boundary.is_empty())
            || (offset > 0 && offset < rows.len() && boundary == digest),
        Failure::Replaced
    );
    let end = (offset + PAGE).min(rows.len());
    Ok(json!({"boundary":digest,"total":rows.len(),"offset":offset,
        "gap":gap,"rows":&rows[offset..end]}))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Wait {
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

#[derive(Serialize)]
struct Fact {
    task: String,
    title: String,
    updated: i64,
    completed: bool,
    attempts: usize,
    wait: Wait,
    #[serde(skip)]
    priority: Option<i64>,
    since: Option<i64>,
    episode: Option<String>,
    key: String,
    revision: String,
    work: String,
    gap: bool,
}

const REAL_ATTEMPT: &str = "x.setup_operation_id IS NULL AND x.status!='capability_validation'
    AND NOT EXISTS(SELECT 1 FROM trip_runtime_probes probe WHERE probe.attempt_id=x.id)";

fn tasks(
    db: &Connection,
    project: &str,
    selected: Option<&str>,
    boot: &str,
    compare: bool,
) -> Result<Vec<Fact>> {
    let start = Instant::now();
    let mut statement = db.prepare(&format!(
        "SELECT t.id,t.title,t.lifecycle,t.attention,t.version,t.updated_at,a.id,a.phase,
            a.status,a.updated_at,ending.phase,
            (SELECT pr.id FROM permission_requests pr JOIN sessions s ON s.id=pr.session_id
             JOIN role_generations g ON g.id=s.role_generation_id AND g.id=pr.role_generation_id
             WHERE pr.project_id=t.project_id AND pr.task_id=t.id AND pr.attempt_id=a.id
               AND g.attempt_id=a.id AND pr.service_boot_id=?3 AND {EFFECTIVE}
               AND {} AND julianday(pr.deadline_at)>julianday('now')
             ORDER BY pr.created_at,pr.id LIMIT 1),
            (SELECT r.id FROM recovery_records r WHERE r.attempt_id=a.id AND r.state='attention_required'
             ORDER BY r.created_at,r.id LIMIT 1),t.priority
         {TASKS} ORDER BY t.id LIMIT {}",
        crate::permissions::ACTIONABLE_REQUEST_SQL,
        TASK_LIMIT + 1
    ))?;
    let mut rows = statement.query(params![project, selected, boot])?;
    let mut facts = Vec::new();
    while let Some(row) = rows.next()? {
        ensure!(
            facts.len() < TASK_LIMIT && start.elapsed() < Duration::from_secs(3),
            Failure::Busy
        );
        let task: String = row.get(0)?;
        let lifecycle: String = row.get(2)?;
        let attention: String = row.get(3)?;
        let version: i64 = row.get(4)?;
        let changed: String = row.get(5)?;
        let current = summary::current_attempt(db, &task, row, 6)?;
        let attempt = current.id;
        let phase = current.phase.unwrap_or_default();
        let status = current.status.unwrap_or_default();
        let ending: Option<String> = row.get(10)?;
        let permission: Option<String> = row.get(11)?;
        let recovery = row
            .get::<_, Option<String>>(12)?
            .filter(|_| attempt.is_some());
        ensure!(
            summary::id(&task) && attempt.as_deref().is_none_or(summary::id),
            Failure::Blocked
        );
        let mut updated = summary::millis(&changed)?;
        if let Some(at) = row
            .get::<_, Option<String>>(9)?
            .filter(|_| attempt.is_some())
        {
            updated = updated.max(summary::millis(&at)?);
        }
        let completed = lifecycle == "done";
        let ended = completed
            || matches!(lifecycle.as_str(), "cancelled" | "ended")
            || ending.as_deref() == Some("ended");
        let active = lifecycle == "in_progress"
            && ending.is_none()
            && matches!(status.as_str(), "running" | "needs_input");
        let mut source = None;
        let mut since = None;
        let wait = if ended {
            Wait::Clear
        } else if let Some(id) = permission.filter(|_| active) {
            since = Some(db.query_row(
                "SELECT created_at FROM permission_requests WHERE id=?1",
                [&id],
                |r| r.get::<_, String>(0),
            )?);
            source = Some(id);
            Wait::Permission
        } else if let Some(id) = recovery {
            since = Some(db.query_row(
                "SELECT created_at FROM recovery_records WHERE id=?1",
                [&id],
                |r| r.get::<_, String>(0),
            )?);
            source = Some(id);
            Wait::Recovery
        } else if let Some(id) = attempt
            .as_deref()
            .filter(|_| lifecycle == "in_progress" && ending.is_none())
        {
            let hold = db.query_row(
                "SELECT id,created_at,json_extract(detail_json,'$.attention') FROM audit_events
                 WHERE entity_kind='attempt' AND entity_id=?1 AND event_code='attempt.attention.changed'
                 ORDER BY created_at DESC,rowid DESC LIMIT 1", [id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
            ).optional()?;
            if let Some((event, at, _)) =
                hold.filter(|h| attention != "none" && h.2.as_ref() == Some(&attention))
            {
                source = Some(event);
                since = Some(at);
            }
            if let Some(session) = watch(db, id)? {
                source = Some(session);
                since = None;
                Wait::Watch
            } else if active && attention == "needs_input" {
                match crate::coordinator::current_input_hold(db, id)? {
                    Some(hold)
                        if hold.source.is_ok()
                            && hold.role.as_deref() == Some("manager")
                            && matches!(hold.kind, crate::domain::CurrentInputKind::Question) =>
                    {
                        source = hold.result_id.or(source);
                        Wait::Question
                    }
                    _ => Wait::Blocked,
                }
            } else {
                reason(&phase, &attention, &status)
            }
        } else if ending.is_some() {
            Wait::Blocked
        } else {
            reason(&phase, &attention, &status)
        };
        let episode =
            if wait == Wait::Clear {
                None
            } else {
                if source.is_none() {
                    source = db.query_row(
                    "SELECT id FROM audit_events WHERE entity_kind='attempt' AND entity_id=?1
                     AND event_code IN ('attempt.phase.changed','attempt.attention.changed')
                     ORDER BY created_at DESC,rowid DESC LIMIT 1",
                    [&attempt], |r| r.get(0),
                ).optional()?;
                }
                Some(json_hash(&(&task, &attempt, wait, &source))?)
            };
        let (work, attempts) = if compare {
            attempt_facts(db, &task)?
        } else {
            (String::new(), 0)
        };
        let revision = json_hash(&(version, changed, &lifecycle, attention, ending, &episode))?;
        facts.push(Fact {
            key: json_hash(&task)?,
            task,
            title: summary::title(row.get(1)?),
            updated,
            completed,
            attempts,
            wait,
            priority: if compare && wait != Wait::Clear {
                Some(row.get(13)?)
            } else {
                None
            },
            since: since.as_deref().map(summary::millis).transpose()?,
            episode,
            revision,
            work,
            gap: attempts > 128,
        });
    }
    Ok(facts)
}

fn reason(phase: &str, attention: &str, status: &str) -> Wait {
    if matches!(attention, "paused" | "pause_requested") {
        return Wait::Paused;
    }
    match phase {
        "awaiting_plan_approval" => Wait::Plan,
        "awaiting_implementation_authorization" => Wait::Changes,
        "awaiting_human_review" | "awaiting_human" => Wait::Review,
        _ if !matches!(attention, "none" | "queued_capacity" | "run_next_requested")
            || matches!(status, "held" | "blocked" | "needs_input" | "failed") =>
        {
            Wait::Blocked
        }
        _ => Wait::Clear,
    }
}

fn watch(db: &Connection, attempt: &str) -> Result<Option<String>> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT s.id,s.transcript_epoch FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE g.attempt_id=?1 AND {EFFECTIVE} ORDER BY s.id LIMIT 65"
    ))?;
    let mut sessions = statement.query([attempt])?;
    let mut count = 0;
    while let Some(row) = sessions.next()? {
        count += 1;
        ensure!(count <= 64, Failure::Blocked);
        let session: String = row.get(0)?;
        if crate::workflow::mobile::watch_wait(db, &session)? {
            return Ok(Some(json_hash(&(session, row.get::<_, String>(1)?))?));
        }
    }
    Ok(None)
}

fn attempt_facts(db: &Connection, task: &str) -> Result<(String, usize)> {
    let mut statement = db.prepare_cached(&format!(
        "SELECT json_array(x.id,x.created_at,x.updated_at,x.phase,x.status,x.accepted_snapshot_id,
            x.plan_approved_at,x.human_acceptance_at,x.parent_attempt_id,x.plan_hash,x.candidate_hash,
            (SELECT rr.id FROM role_generations g JOIN role_results rr ON rr.role_generation_id=g.id
              JOIN sessions s ON s.id=rr.session_id AND s.role_generation_id=g.id
              WHERE g.attempt_id=x.id AND s.validation_cell IS NULL AND rr.consumed_at IS NOT NULL
                AND NOT EXISTS(SELECT 1 FROM role_result_supersessions z WHERE z.role_result_id=rr.id)
              ORDER BY rr.consumed_at DESC,rr.rowid DESC LIMIT 1))
         FROM attempts x WHERE x.task_id=?1 AND {REAL_ATTEMPT}
         ORDER BY x.created_at DESC,x.rowid DESC LIMIT 129"
    ))?;
    let rows = statement
        .query_map([task], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((json_hash(&rows)?, rows.len()))
}

#[derive(Serialize)]
struct Event {
    task: Option<String>,
    title: String,
    at: i64,
    outcome: &'static str,
}

fn journal(
    db: &Connection,
    project: &str,
    task: Option<&str>,
    offset: usize,
    boundary: &str,
) -> Result<Value> {
    // Match task_activity ownership without materializing its free-form detail.
    // Include both ends of a wait, even after the observation was resolved.
    let mut statement = db.prepare(&format!(
        "WITH visible AS (
            SELECT t.id,t.title,t.project_id {TASKS}
        ), runs AS (
            SELECT x.id,x.task_id,x.created_at,x.updated_at,x.status
            FROM visible v JOIN attempts x ON x.task_id=v.id WHERE {REAL_ATTEMPT}
        ), permissions AS (
            SELECT pr.id,pr.task_id,pr.created_at,pr.decided_at,pr.decision_kind
            FROM runs x JOIN permission_requests pr ON pr.attempt_id=x.id AND pr.task_id=x.task_id
            JOIN visible v ON v.id=x.task_id AND v.project_id=pr.project_id
            JOIN role_generations g ON g.id=pr.role_generation_id AND g.attempt_id=x.id
            JOIN sessions s ON s.id=pr.session_id AND s.role_generation_id=g.id AND s.validation_cell IS NULL
        ), owners(kind,id,task) AS (
            SELECT 'project',p.id,NULL FROM projects p WHERE ?2 IS NULL AND p.internal_purpose IS NULL
                AND p.id IN (SELECT value FROM json_each(?1))
            UNION ALL SELECT 'task',id,id FROM visible
            UNION ALL SELECT 'attempt',id,task_id FROM runs
            UNION ALL SELECT 'comment',c.id,c.task_id FROM visible v JOIN task_comments c ON c.task_id=v.id
            UNION ALL SELECT 'guidance',m.id,x.task_id FROM runs x JOIN guidance_messages m ON m.attempt_id=x.id
                JOIN role_generations g ON g.id=m.role_generation_id AND g.attempt_id=x.id
            UNION ALL SELECT 'control',c.id,x.task_id FROM runs x JOIN controls c ON c.attempt_id=x.id
        ), observations AS (
            SELECT o.task_id,o.id,o.opened_at,o.kind,o.resolved_at,o.resolution_reason
            FROM runs x JOIN attention_observations o ON o.attempt_id=x.id AND o.task_id=x.task_id
            WHERE o.opened_at IS NOT NULL AND o.uncertain=0
              AND (o.role_generation_id IS NULL OR EXISTS(
                  SELECT 1 FROM role_generations g WHERE g.id=o.role_generation_id AND g.attempt_id=x.id))
              AND (o.session_id IS NULL OR EXISTS(
                  SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                  WHERE s.id=o.session_id AND g.attempt_id=x.id AND s.validation_cell IS NULL
                    AND (o.role_generation_id IS NULL OR g.id=o.role_generation_id)))
        ), events(task,at,code,sort_id) AS (
            SELECT o.task,e.created_at,
                CASE WHEN e.event_code='attempt.attention.changed'
                     THEN 'attention:'||COALESCE(json_extract(e.detail_json,'$.attention'),'')
                     ELSE 'human:'||COALESCE(json_extract(e.detail_json,'$.state'),'') END,'audit:'||e.id
              FROM owners o JOIN audit_events e ON e.entity_kind=o.kind AND e.entity_id=o.id
              WHERE (e.actor_kind='human' AND e.event_code='human.command.applied')
                 OR (o.kind='attempt' AND e.event_code='attempt.attention.changed')
            UNION ALL SELECT task_id,created_at,'started','start:'||id FROM runs
            UNION ALL SELECT task_id,updated_at,'end:'||status,'end:'||id FROM runs
                WHERE status IN ('done','failed','cancelled')
            UNION ALL SELECT task_id,opened_at,'open:'||kind,'open:'||id FROM observations
            UNION ALL SELECT task_id,resolved_at,'resolved:'||resolution_reason,'resolved:'||id FROM observations
                WHERE resolved_at IS NOT NULL
            UNION ALL SELECT task_id,created_at,'permission','request:'||id FROM permissions
            UNION ALL SELECT task_id,decided_at,'decision:'||COALESCE(decision_kind,''),'decision:'||id
                FROM permissions WHERE decided_at IS NOT NULL
        )
        SELECT e.task,v.title,e.at,substr(e.code,1,96) FROM events e LEFT JOIN visible v ON v.id=e.task
        ORDER BY julianday(e.at) DESC,e.sort_id DESC LIMIT {}",
        EVENT_LIMIT + 1
    ))?;
    let mut rows = statement.query(params![project, task])?;
    let mut events = Vec::new();
    while let Some(row) = rows.next()? {
        let task: Option<String> = row.get(0)?;
        ensure!(task.as_deref().is_none_or(summary::id), Failure::Blocked);
        events.push(Event {
            title: if task.is_some() {
                summary::title(row.get(1)?)
            } else {
                "Project".into()
            },
            task,
            at: summary::millis(&row.get::<_, String>(2)?)?,
            outcome: outcome(&row.get::<_, String>(3)?),
        });
    }
    let gap = events.len() > EVENT_LIMIT;
    events.truncate(EVENT_LIMIT);
    page(&events, offset, boundary, gap)
}

fn outcome(code: &str) -> &'static str {
    match code {
        "started" => "Attempt created",
        "end:done" => "Attempt completed",
        "end:failed" => "Attempt failed",
        "end:cancelled" => "Attempt cancelled",
        "human:accepted" => "Result accepted",
        "human:plan_approved" => "Plan approved",
        "human:plan_changes_requested" => "Plan changes requested",
        "human:implementation_authorized" => "File changes authorized",
        "human:review_budget_extended" => "Review budget extended",
        "human:guidance_queued" => "Guidance queued",
        "human:guidance_edited" => "Guidance edited",
        "human:guidance_cancelled" => "Guidance cancelled",
        "human:comment_added" => "Comment saved",
        "human:created" => "Created",
        "human:paused" => "Paused",
        "human:running" | "human:continued" => "Work allowed to continue",
        "human:ready" => "Task queued",
        "human:control_requested" => "Work control requested",
        "human:recovery_cancelled" => "Recovery cancelled",
        "human:cancelled" => "Cancelled",
        "permission" => "Tool permission requested",
        "decision:approve_once" => "One use approved",
        "decision:always_approve" => "Standing permission approved",
        "decision:deny" => "Tool request denied",
        "decision:expired" => "Tool request expired",
        "decision:policy_denied" => "Mac policy denied the request",
        "decision:matching_rule" => "A saved rule approved the request",
        "decision:task_access" => "Task access approved the request",
        "attention:none" => "Hold cleared",
        "attention:paused" => "Work paused",
        "attention:needs_input" => "Waiting for input",
        "open:guidance_unaccepted" => "Guidance not accepted",
        "open:permission_on_exited_session" => "Session ended with a pending tool request",
        "open:attempt_without_live_session" => "No live session",
        "open:resume_failure_after_acceptance" => "Could not resume work",
        "open:recurring_block" => "Repeated blocker",
        "open:quiet_turn" => "No recent activity",
        "open:process_without_accepted_turn" => "Waiting for the agent to accept work",
        "open:busy_after_exit" => "Agent still marked busy after exit",
        "resolved:activity_resumed" => "Activity resumed",
        "resolved:turn_accepted" => "Agent accepted the turn",
        "resolved:turn_completed" => "Turn completed",
        "resolved:process_exited" => "Agent stopped",
        "resolved:request_settled" => "Tool request settled",
        "resolved:effective_session_live" => "Session active again",
        "resolved:invocation_replaced" | "resolved:role_replaced" => "Agent replaced",
        _ if code.starts_with("resolved:") => "Attention alert cleared",
        _ if code.starts_with("human:") => "Human change recorded",
        _ if code.starts_with("decision:") => "Tool decision recorded",
        _ => "Attention changed. Check the Mac for details.",
    }
}
