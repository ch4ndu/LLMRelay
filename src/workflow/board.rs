use super::task_access::Status;
use crate::domain::{
    AppStateDto, DecisionEvidenceState, DecisionExplanation, TaskDto, TaskProgress,
};
use crate::store::Store;
use anyhow::Context;
use rusqlite::{params, Connection};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

const PAGE_VERSION: i64 = 1;
const MAX_PAGE_TASKS: usize = 40;
const MAX_ID_BYTES: usize = 256;
const MAX_REQUEST_BYTES: usize = 32 * 1024;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const RESPONSE_ENVELOPE_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum BoardRead {
    Complete,
    Compact,
}

/// Equal stamps mean that both reads would draw the same workspace. `None` requires a full read.
pub(crate) fn display_stamp(
    incarnation: &str,
    state: &AppStateDto,
    read: BoardRead,
) -> Option<String> {
    if !stamp_is_provable(state, read) {
        return None;
    }
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &(
            "board-display-v1",
            incarnation,
            workspace_inputs(state),
            work_inputs(state),
        ),
    )
    .ok()?;
    Some(format!("v1:{}", hex::encode(digest.finalize())))
}

/// The compact read omits task access and chats, so its snapshot must show that neither has anything to draw.
pub(crate) fn compact_stamp(
    incarnation: &str,
    snapshot: &Connection,
    state: &AppStateDto,
) -> Option<String> {
    let granted: bool = snapshot
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE state IN ('queued','active'))",
            [],
            |row| row.get(0),
        )
        .ok()?;
    if granted || crate::chat::active(snapshot).ok()? != 0 {
        return None;
    }
    if omits_permissions(snapshot, state).ok()? {
        return None;
    }
    display_stamp(incarnation, state, BoardRead::Compact)
}

fn omits_permissions(snapshot: &Connection, state: &AppStateDto) -> anyhow::Result<bool> {
    let drafts: HashSet<&str> = state
        .tasks
        .iter()
        .filter(|task| task.lifecycle == "backlog" && !task.archived)
        .map(|task| task.id.as_str())
        .collect();
    let mut statement = snapshot.prepare_cached("SELECT task_id FROM task_access_choices")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if drafts.contains(row.get::<_, String>(0)?.as_str()) {
            return Ok(true);
        }
    }
    let tasks = state.tasks.iter().map(|task| task.id.as_str()).collect();
    Status::omitted(snapshot, &tasks)
}

fn stamp_is_provable(state: &AppStateDto, read: BoardRead) -> bool {
    let running: HashSet<&str> = state
        .active_sessions
        .iter()
        .filter(|session| session["status"] == "running")
        .filter_map(|session| session["id"].as_str())
        .collect();
    let permissions_settled = state.permission_requests.iter().all(|request| {
        let undelivered = request.state != "pending"
            && request.native_resolution.is_none()
            && matches!(
                request.delivery_state.as_str(),
                "not_reserved" | "reserved" | "unknown" | "deny_required"
            );
        !request.actionable && !(undelivered && running.contains(request.session_id.as_str()))
    });
    let known_tasks: HashSet<&str> = state.tasks.iter().map(|task| task.id.as_str()).collect();
    state.schema == 8
        && permissions_settled
        && state.tasks.iter().all(|task| {
            !task.permission_waiting
                && !matches!(
                    task.task_access["state"].as_str(),
                    Some("queued" | "active" | "blocked")
                )
                // The compact read has no counterpart for these, so neither read may claim a match.
                && ["status", "consent", "pending_decision"]
                    .iter()
                    .all(|fact| task.task_access[*fact].is_null())
        })
        && state.recovery.iter().all(|record| {
            let actionable = &record["actionable"];
            *actionable == 0 || *actionable == false
        })
        && state.active_sessions.iter().all(|session| {
            session_is_owned(session, &known_tasks) && session_is_settled(session, read)
        })
        // compact_stamp checks chats directly because the compact state has no chat rows.
        && (read == BoardRead::Compact
            || state.chat["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().all(|chat| chat["state"] == "closed")))
}

fn nonblank<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key].as_str().filter(|text| !text.trim().is_empty())
}

fn session_is_owned(session: &Value, known_tasks: &HashSet<&str>) -> bool {
    ["id", "role_generation_id", "attempt_id"]
        .iter()
        .all(|key| nonblank(session, key).is_some())
        && nonblank(session, "task_id").is_some_and(|task| {
            known_tasks.contains(task) || nonblank(session, "setup_operation_id").is_some()
        })
}

// Launching, interrupted and recovering sessions may still have a writer, so they need a full read.
fn session_is_settled(session: &Value, read: BoardRead) -> bool {
    match session["status"].as_str() {
        Some("running") => read == BoardRead::Compact || permission_coverage_is_clear(session),
        Some("exited") => session["process_group_quiescent"] == 1,
        Some("launch_failed") => session["process_identity"].is_null(),
        _ => false,
    }
}

fn permission_coverage_is_clear(session: &Value) -> bool {
    let coverage = &session["permission_coverage"];
    coverage["transcript_epoch"].is_string()
        && coverage["transcript_epoch"] == session["transcript_epoch"]
        && coverage["actionable_count"] == 0
        && coverage["pending_delivery_count"] == 0
        && coverage["unverified_ids"]
            .as_array()
            .is_some_and(Vec::is_empty)
}

fn workspace_inputs(state: &AppStateDto) -> impl Serialize + '_ {
    (
        (
            state.schema,
            &state.projects,
            &state.ideas,
            &state.start_requests,
            &state.workspace_plans,
            &state.workspace_cleanup,
            &state.capacity,
            &state.deliveries,
        ),
        (
            &state.profile_sets,
            &state.task_recipes,
            &state.recipe_schedules,
            &state.production_role_restrictions,
            &state.check_suites,
            &state.instance_settings,
            &state.provider_validation,
            &state.workflow_execution,
        ),
        // Compact setup rows omit file previews and proposal text.
        state
            .trip_setups
            .iter()
            .map(|setup| {
                (
                    &setup["setup_operation_id"],
                    &setup["project_id"],
                    &setup["state"],
                    &setup["discovery_status"],
                    &setup["probe_status"],
                    &setup["manager_control"],
                    &setup["can_cancel_preparation"],
                    &setup["proposal_hash"],
                    &setup["selected_profiles_hash"],
                )
            })
            .collect::<Vec<_>>(),
    )
}

fn work_inputs(state: &AppStateDto) -> impl Serialize + '_ {
    let finished: HashSet<&str> = state
        .tasks
        .iter()
        .filter(|task| matches!(task.lifecycle.as_str(), "done" | "cancelled" | "ended"))
        .map(|task| task.id.as_str())
        .collect();
    // Finished cards sort by session activity. On live cards this time moves with every output.
    let finished_activity = |session: &Value| {
        session["task_id"]
            .as_str()
            .filter(|task| finished.contains(task))
            .and_then(|_| session["updated_at"].as_str().map(str::to_owned))
    };
    (
        state.tasks.iter().map(task_inputs).collect::<Vec<_>>(),
        state
            .active_sessions
            .iter()
            .map(|session| {
                (
                    SessionInputs(session),
                    &session["input_control"]["owner_kind"],
                    finished_activity(session),
                )
            })
            .collect::<Vec<_>>(),
        state
            .decisions
            .iter()
            .map(decision_inputs)
            .collect::<Vec<_>>(),
        (
            &state.task_end,
            &state.controls,
            &state.guidance,
            &state.checks,
            &state.switches,
            &state.recovery,
            &state.restart_candidates,
            &state.trip_explorer,
            &state.trip_lanes,
        ),
        (
            &state.continuation_actions,
            &state.attention,
            &state.task_actions,
        ),
        // A new audit record means workflow facts may have changed outside these rows.
        state
            .history
            .iter()
            .map(|event| &event["id"])
            .collect::<Vec<_>>(),
    )
}

// Destructuring makes a new task field choose whether it affects the stamp.
fn task_inputs(task: &TaskDto) -> impl Serialize + '_ {
    let TaskDto {
        task_access: _,
        id,
        project_id,
        knowledge,
        workspace_mode,
        title,
        description,
        acceptance_criteria,
        priority,
        manual_order,
        lifecycle,
        attention,
        version,
        archived,
        can_archive,
        draft_deletion,
        recipe_provenance,
        permission_waiting: _,
        role_overrides,
        dependencies,
        active_attempt,
        role_settings,
        reviews,
        snapshots,
        review_budgets,
        legacy,
        progress,
        observed_usage,
        workflow,
    } = task;
    (
        (
            id,
            project_id,
            title,
            description,
            acceptance_criteria,
            priority,
            manual_order,
            lifecycle,
            attention,
            version,
            archived,
            can_archive,
        ),
        (
            knowledge,
            workspace_mode,
            draft_deletion,
            recipe_provenance,
            role_overrides,
            dependencies,
            active_attempt,
        ),
        (
            role_settings,
            reviews,
            snapshots,
            review_budgets,
            legacy,
            progress.as_ref().map(progress_inputs),
            observed_usage,
            workflow,
        ),
    )
}

// Every hook moves last_agent_activity_at, but the board shows only the coarse activity.
fn progress_inputs(progress: &TaskProgress) -> impl Serialize + '_ {
    let TaskProgress {
        reason_code,
        waiting_reason,
        responsible,
        responsible_role,
        next_operation,
        next_target,
        waiting_since,
        last_meaningful_at,
        last_meaningful_event,
        last_agent_activity_at: _,
        activity,
    } = progress;
    (
        reason_code,
        waiting_reason,
        responsible,
        responsible_role,
        next_operation,
        next_target,
        waiting_since,
        last_meaningful_at,
        last_meaningful_event,
        activity,
    )
}

// Transcript writes and lease renewals move only these times. Coverage exists only in full reads.
struct SessionInputs<'a>(&'a Value);

impl Serialize for SessionInputs<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut fields = serializer.serialize_map(None)?;
        for (key, value) in self.0.as_object().into_iter().flatten() {
            if !matches!(
                key.as_str(),
                "updated_at" | "input_control" | "permission_coverage"
            ) {
                fields.serialize_entry(key, value)?;
            }
        }
        fields.end()
    }
}

fn decision_inputs(decision: &DecisionExplanation) -> impl Serialize + '_ {
    // A compact read reports a passing readiness check as unknown. A failed check changes the decision.
    let prerequisites = decision
        .prerequisites
        .iter()
        .filter(|item| {
            item.code != "workflow.attempt_ready"
                || !matches!(
                    item.state,
                    DecisionEvidenceState::Satisfied | DecisionEvidenceState::Unknown
                )
        })
        .collect::<Vec<_>>();
    (
        &decision.reason_code,
        &decision.disposition,
        &decision.subject,
        &decision.observed_revision,
        &decision.primary_blocker,
        prerequisites,
        &decision.ownership,
        &decision.next_action,
        &decision.control_policy,
    )
}

#[derive(Debug, PartialEq)]
pub(crate) enum PageRefusal {
    Invalid,
    Changed,
    Unavailable,
}

impl From<rusqlite::Error> for PageRefusal {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

impl From<anyhow::Error> for PageRefusal {
    fn from(_: anyhow::Error) -> Self {
        Self::Unavailable
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PageRequest {
    version: i64,
    incarnation: String,
    project_id: String,
    project_version: i64,
    minimum_revision: String,
    token: String,
    task_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Page {
    #[serde(flatten)]
    request: PageRequest,
    revision: String,
    task_count: i64,
    ready_count: i64,
    rows: Vec<PageRow>,
}

#[derive(Debug, Serialize)]
struct PageRow {
    id: String,
    version: i64,
    title: String,
    priority: i64,
    lifecycle: String,
    attention: String,
    attempt: Option<PageAttempt>,
}

#[derive(Debug, Serialize)]
struct PageAttempt {
    id: String,
    status: String,
    phase: String,
}

impl PageRequest {
    fn parse(body: Value) -> Result<(Self, i64), PageRefusal> {
        let encoded = serde_json::to_vec(&body).map_err(|_| PageRefusal::Invalid)?;
        if encoded.len() > MAX_REQUEST_BYTES {
            return Err(PageRefusal::Invalid);
        }
        let request: Self = serde_json::from_value(body).map_err(|_| PageRefusal::Invalid)?;
        let minimum = request
            .minimum_revision
            .parse::<i64>()
            .ok()
            .filter(|value| *value >= 0 && value.to_string() == request.minimum_revision)
            .ok_or(PageRefusal::Invalid)?;
        let valid_id = |id: &String| !id.trim().is_empty() && id.len() <= MAX_ID_BYTES;
        let canonical_token = uuid::Uuid::parse_str(&request.token)
            .is_ok_and(|token| token.hyphenated().to_string() == request.token);
        let distinct: HashSet<&String> = request.task_ids.iter().collect();
        if request.version != PAGE_VERSION
            || request.project_version < 0
            || !canonical_token
            || !valid_id(&request.incarnation)
            || !valid_id(&request.project_id)
            || request.task_ids.len() > MAX_PAGE_TASKS
            || distinct.len() != request.task_ids.len()
            || !request.task_ids.iter().all(valid_id)
        {
            return Err(PageRefusal::Invalid);
        }
        Ok((request, minimum))
    }
}

pub(crate) fn page(store: &Store, incarnation: &str, body: Value) -> Result<Page, PageRefusal> {
    let (request, minimum_revision) = PageRequest::parse(body)?;
    if request.incarnation != incarnation {
        return Err(PageRefusal::Changed);
    }
    let reader = super::desktop_reader(store)?;
    let mut connection = reader.lock()?;
    let snapshot = connection.savepoint()?;
    let revision = crate::store::read_state_revision(&snapshot)?;
    if revision < minimum_revision {
        return Err(PageRefusal::Changed);
    }
    let selected: bool = snapshot.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND version=?2 AND internal_purpose IS NULL)",
        params![request.project_id, request.project_version],
        |row| row.get(0),
    )?;
    if !selected {
        return Err(PageRefusal::Changed);
    }
    let (task_count, ready_count) = snapshot.query_row(
        &format!(
            "{VISIBLE_TASKS} SELECT count(*),count(*) FILTER (WHERE lifecycle='ready') FROM visible"
        ),
        [&request.project_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let rows = if request.task_ids.is_empty() {
        Vec::new()
    } else {
        page_rows(&snapshot, &request)?
    };
    snapshot.commit()?;
    let page = Page {
        request,
        revision: revision.to_string(),
        task_count,
        ready_count,
        rows,
    };
    let encoded = serde_json::to_vec(&page).context("encode board page")?;
    if encoded.len() > MAX_RESPONSE_BYTES - RESPONSE_ENVELOPE_BYTES {
        return Err(PageRefusal::Unavailable);
    }
    Ok(page)
}

// Must hide the same archived tasks and agent checks as the full projection.
pub(crate) const VISIBLE_TASKS: &str = "WITH listed_checks AS MATERIALIZED (
        SELECT probe_task_id AS id FROM profile_admissions
        WHERE project_id=?1 AND probe_task_id IS NOT NULL AND (state='activated'
          OR id IN (SELECT id FROM profile_admissions WHERE project_id=?1
            ORDER BY updated_at DESC,state='activated' DESC,rowid DESC LIMIT 50))
    ), recorded_checks AS MATERIALIZED (
        SELECT probe_task_id AS id FROM profile_admissions WHERE probe_task_id IS NOT NULL
        UNION SELECT json_extract(detail_json,'$.probe_task_id') FROM audit_events
          WHERE event_code='single_agent.probe.queued' AND entity_kind='profile_admission'
            AND json_extract(detail_json,'$.probe_task_id') IS NOT NULL
    ), visible AS (
        SELECT t.id,t.version,t.title,t.priority,t.lifecycle,t.attention FROM tasks t
        WHERE t.project_id=?1 AND t.archived_at IS NULL
          AND t.id NOT IN (SELECT id FROM listed_checks)
          AND NOT (t.id IN (SELECT id FROM recorded_checks)
            AND EXISTS(SELECT 1 FROM task_workflow_selections s WHERE s.task_id=t.id
              AND (s.family='single_agent' OR EXISTS(SELECT 1 FROM attempts a
                JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
                WHERE a.task_id=t.id))))
    )";

fn page_rows(connection: &Connection, request: &PageRequest) -> Result<Vec<PageRow>, PageRefusal> {
    let ids = serde_json::to_string(&request.task_ids).context("encode board selection")?;
    let mut statement = connection.prepare(&format!(
        "{VISIBLE_TASKS}
         SELECT t.id,t.version,t.title,t.priority,t.lifecycle,t.attention,a.id,a.status,a.phase
         FROM json_each(?2) picked JOIN visible t ON t.id=picked.value
         LEFT JOIN attempts a ON a.rowid=(SELECT latest.rowid FROM attempts latest
           WHERE latest.task_id=t.id ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)
         ORDER BY picked.key"
    ))?;
    let mut selected = statement.query(params![request.project_id, ids])?;
    let mut remaining = MAX_RESPONSE_BYTES - RESPONSE_ENVELOPE_BYTES;
    let mut rows = Vec::with_capacity(request.task_ids.len());
    while let Some(row) = selected.next()? {
        let mut text = |column| bounded_text(row, column, &mut remaining);
        let attempt = match row.get_ref(6)? {
            rusqlite::types::ValueRef::Null => None,
            _ => Some(PageAttempt {
                id: text(6)?,
                status: text(7)?,
                phase: text(8)?,
            }),
        };
        rows.push(PageRow {
            id: text(0)?,
            version: row.get(1)?,
            title: text(2)?,
            priority: row.get(3)?,
            lifecycle: text(4)?,
            attention: text(5)?,
            attempt,
        });
    }
    if !rows.iter().map(|row| &row.id).eq(&request.task_ids) {
        return Err(PageRefusal::Changed);
    }
    clear_returned_attempts(connection, &mut rows)?;
    Ok(rows)
}

fn bounded_text(
    row: &rusqlite::Row<'_>,
    column: usize,
    remaining: &mut usize,
) -> Result<String, PageRefusal> {
    let text = row
        .get_ref(column)?
        .as_str()
        .map_err(|_| PageRefusal::Unavailable)?;
    *remaining = remaining
        .checked_sub(text.len())
        .ok_or(PageRefusal::Unavailable)?;
    Ok(text.to_owned())
}

// Must match workspace::branch::returned_parent, batched to avoid a read for each task.
fn clear_returned_attempts(
    connection: &Connection,
    rows: &mut [PageRow],
) -> Result<(), PageRefusal> {
    let cancelled: Vec<&str> = rows
        .iter()
        .filter(|row| matches!(row.lifecycle.as_str(), "backlog" | "ready"))
        .filter_map(|row| row.attempt.as_ref())
        .filter(|attempt| attempt.status == "cancelled")
        .map(|attempt| attempt.id.as_str())
        .collect();
    if cancelled.is_empty() {
        return Ok(());
    }
    let cancelled = serde_json::to_string(&cancelled).context("encode cancelled attempts")?;
    let returned = connection
        .prepare(
            "SELECT a.id FROM json_each(?1) picked JOIN attempts a ON a.id=picked.value
             JOIN task_workflow_selections s ON s.task_id=a.task_id
             WHERE s.family='trip' AND s.workspace_mode='isolated_worktree'
               AND NOT EXISTS(SELECT 1 FROM attempts later
                 WHERE later.task_id=a.task_id AND later.rowid>a.rowid)
               AND EXISTS(SELECT 1 FROM trip_progression_decisions d
                 WHERE d.task_id=a.task_id AND d.attempt_id=a.id
                   AND d.action='fresh_plan' AND d.gate='planning')",
        )?
        .query_map([cancelled], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    for row in rows {
        if row
            .attempt
            .as_ref()
            .is_some_and(|attempt| returned.contains(&attempt.id))
        {
            row.attempt = None;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use serde_json::json;

    fn board_store() -> Result<Store> {
        let store = Store::open(std::path::Path::new(":memory:"))?;
        store.lock()?.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','Project','/repo','repo','base','2026-01-01','2026-01-01'),
                     ('q','Other','/other','other','base','2026-01-01','2026-01-01');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at,archived_at)
               VALUES('one','p','One','in_progress','2026-01-01','2026-01-01',NULL),
                     ('two','p','Two','ready','2026-01-01','2026-01-01',NULL),
                     ('probe','p','Probe','ready','2026-01-01','2026-01-01',NULL),
                     ('old','p','Old','done','2026-01-01','2026-01-01','2026-01-02'),
                     ('foreign','q','Foreign','ready','2026-01-01','2026-01-01',NULL);
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','one','context','planning','base',1,'running','2026-01-01','2026-01-01');",
        )?;
        Ok(store)
    }

    fn board_stamps(store: &Store) -> Result<(Option<String>, Option<String>)> {
        let full = super::super::state_with_chat(store, Some((Ok(()), &[])))?.0;
        let compact = super::super::stamped_desktop_attention(store, "instance", Some("boot"))?;
        Ok((display_stamp("boot", &full, BoardRead::Complete), compact.2))
    }

    #[test]
    fn display_stamps_are_withheld_while_only_the_full_read_shows_permissions() -> Result<()> {
        let store = board_store()?;
        let state = super::super::state_with_chat(&store, Some((Ok(()), &[])))?.0;
        {
            let mut connection = store.lock()?;
            for table in ["task_access_choices", "task_access_terms"] {
                let change = connection.savepoint()?;
                assert!(compact_stamp("boot", &change, &state).is_some());
                change.execute_batch(&format!("DROP TABLE {table}"))?;
                assert_eq!(compact_stamp("boot", &change, &state), None, "{table}");
            }
        }
        let apply = |sql: &str| -> Result<_> {
            store.lock()?.execute_batch(sql)?;
            board_stamps(&store)
        };
        let matching = |case: &str, sql: &str| -> Result<String> {
            let (complete, compact) = apply(sql)?;
            assert_eq!(complete, compact, "{case}");
            complete.with_context(|| format!("The stamp was withheld: {case}"))
        };
        let withheld = |case: &str, sql: &str| -> Result<()> {
            assert_eq!(apply(sql)?, (None, None), "{case}");
            Ok(())
        };

        let draft = matching(
            "draft without choices",
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
             VALUES('draft','p','Draft','backlog','2026-01-01','2026-01-01')",
        )?;
        withheld(
            "saved choices",
            "INSERT INTO task_access_choices(task_id,choices_json) VALUES('draft','{}')",
        )?;
        withheld(
            "unreadable choices",
            "UPDATE task_access_choices SET choices_json='{\"unknown\":true}'",
        )?;
        assert_eq!(
            matching("removed choices", "DELETE FROM task_access_choices")?,
            draft
        );
        let defaults = matching(
            "project preferences",
            "INSERT INTO project_task_access_defaults(project_id,choices_json) VALUES('p','{}')",
        )?;
        assert_ne!(defaults, draft);

        matching(
            "returned draft and superseded attempt",
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('again','p','Again','in_progress','2026-01-01','2026-01-01');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('first','again','context','planning','base',1,'reworked','2026-01-01','2026-01-01'),
                     ('second','again','context','planning','base',1,'running','2026-01-02','2026-01-02');
             INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,scope_hash,state,created_at)
               VALUES('returned','draft',1,'unused',NULL,'/repo','scope','expired','2026-01-01'),
                     ('superseded','again',1,'first','first','/repo','scope','expired','2026-01-01');
             INSERT INTO task_access_terms(grant_id,terms_version,choices_json,request_hash)
               VALUES('returned',3,'{}',printf('%064d',0)),('superseded',3,'{}',printf('%064d',0));",
        )?;
        withheld(
            "ended before starting",
            "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,folder,scope_hash,state,created_at)
               VALUES('unstarted','two',1,'never','/repo','scope','expired','2026-01-01');
             INSERT INTO task_access_terms(grant_id,terms_version,choices_json,request_hash)
               VALUES('unstarted',3,'{}',printf('%064d',0));",
        )?;

        // Readiness evidence differs between these reads, so only availability is comparable.
        let (complete, compact) = apply(
            "DELETE FROM task_access_grants WHERE id='unstarted';
             INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
               VALUES('result','a','accepted','base','candidate','{}',1,'2026-01-01');
             UPDATE attempts SET phase='awaiting_human_review',accepted_snapshot_id='result',
               candidate_hash='candidate' WHERE id='a';
             INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,scope_hash,state,created_at)
               VALUES('limited','one',1,'a','a','/repo','scope','expired','2026-01-01');
             UPDATE tasks SET lifecycle='awaiting_review',attention='needs_human_review',version=2 WHERE id='one';",
        )?;
        assert!(complete.is_some() && compact.is_some());
        withheld(
            "decision pending after expiry",
            "INSERT INTO task_access_terms(grant_id,terms_version,choices_json,request_hash)
               VALUES('limited',3,'{}',printf('%064d',0));
             INSERT INTO task_local_acceptance(grant_id,task_id,reserved_attempt,task_version,disposition)
               VALUES('limited','one','a',1,'reserved');
             UPDATE task_local_acceptance SET disposition='pending',task_version=2,snapshot_id='result',
               candidate_hash='candidate',evidence_hash=printf('%064d',0);",
        )?;
        withheld(
            "accepted locally",
            "INSERT INTO task_local_acceptance_receipts
               SELECT 'accepted',grant_id,task_id,reserved_attempt,snapshot_id,candidate_hash,evidence_hash,
                 'service',task_version,task_version+1,'2026-01-02' FROM task_local_acceptance;
             UPDATE task_local_acceptance SET disposition='retired';
             UPDATE tasks SET lifecycle='done',attention='none',version=3 WHERE id='one';
             UPDATE attempts SET status='done' WHERE id='a';
             INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,
                 old_version,new_version,detail_json,created_at)
               SELECT operation_id,operation_id,'service','task_access.local_accepted','task',task_id,
                 reviewed_version,accepted_version,json_object('grant_id',grant_id,'attempt_id',attempt_id,
                   'snapshot_id',snapshot_id,'candidate_hash',candidate_hash,'evidence_hash',evidence_hash),'2026-01-02'
               FROM task_local_acceptance_receipts;",
        )?;
        withheld(
            "archived after local acceptance",
            "UPDATE tasks SET archived_at='2026-01-03' WHERE id='one'",
        )?;
        matching(
            "accepted by a person",
            "UPDATE attempts SET human_acceptance_at='2026-01-04' WHERE id='a'",
        )?;
        Ok(())
    }

    #[test]
    fn board_page_and_display_stamp_follow_the_full_projection() -> Result<()> {
        let store = board_store()?;
        let full = || super::super::state_with_chat(&store, Some((Ok(()), &[])));
        let stamps = || board_stamps(&store);
        let (primed, matching) = stamps()?;
        assert!(primed.is_some());
        assert_eq!(primed, matching);
        store
            .lock()?
            .execute("UPDATE tasks SET title='Changed' WHERE id='one'", [])?;
        let (complete, compact) = stamps()?;
        assert_ne!(primed, compact);
        assert_eq!(complete, compact);

        let mut state = full()?.0;
        {
            let mut connection = store.lock()?;
            for live in [
                "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,folder,scope_hash,state,created_at)
                 VALUES('grant','two',1,'reserved','/repo','scope','queued','2026-01-01')",
                "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
                 VALUES('chat','epoch','Chat','/repo','key','boot','open','')",
            ] {
                let change = connection.savepoint()?;
                assert!(compact_stamp("boot", &change, &state).is_some());
                change.execute(live, [])?;
                assert_eq!(compact_stamp("boot", &change, &state), None);
            }
        }
        let mut stamp_progress = |activity: &str, hook_at: &str, event: &str| -> Result<_> {
            let progress = state
                .tasks
                .iter_mut()
                .find(|task| task.id == "one")
                .and_then(|task| task.progress.as_mut())
                .context("The running task has no progress")?;
            progress.activity = activity.into();
            progress.last_agent_activity_at = Some(hook_at.into());
            progress.last_meaningful_event = Some(event.into());
            display_stamp("boot", &state, BoardRead::Complete).context("The stamp was withheld")
        };
        let idle = stamp_progress("agent_live_idle", "2026-01-02", "report")?;
        let active = stamp_progress("agent_active_without_progress", "2026-01-03", "report")?;
        assert_ne!(idle, active);
        let later = stamp_progress("agent_active_without_progress", "2026-01-04", "report")?;
        assert_eq!(active, later);
        let advanced = stamp_progress("agent_active_without_progress", "2026-01-04", "review")?;
        assert_ne!(later, advanced);
        state.tasks[0].task_access = json!({"state":"active"});
        assert_eq!(display_stamp("boot", &state, BoardRead::Complete), None);

        let connection = store.lock()?;
        let (definition, _) = super::super::ensure_preset_definition(
            &connection,
            crate::domain::SingleAgentPreset::SingleAgent,
            "2026-01-01",
        )?;
        connection.execute(
            "INSERT INTO task_workflow_selections(task_id,family,definition_id,selection_revision,
                 selection_hash,admission_state,created_at,updated_at)
             VALUES('probe','single_agent',?1,1,'hash','draft','2026-01-01','2026-01-01')",
            [definition],
        )?;
        connection.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES('queued','queued','service','single_agent.probe.queued','profile_admission','admission',
                 '{\"probe_task_id\":\"probe\"}','2026-01-01')",
            [],
        )?;
        let revision = crate::store::read_state_revision(&connection)?;
        drop(connection);
        let request = json!({"version":1,"incarnation":"boot","project_id":"p","project_version":1,
            "minimum_revision":revision.to_string(),"token":"6757c44c-3773-422a-a057-d674ef40eb17",
            "task_ids":["two","one"]});
        let mut expected = request.clone();
        expected["revision"] = revision.to_string().into();
        expected["task_count"] = 2.into();
        expected["ready_count"] = 1.into();
        expected["rows"] = json!([
            {"id":"two","version":1,"title":"Two","priority":0,"lifecycle":"ready","attention":"none","attempt":null},
            {"id":"one","version":1,"title":"Changed","priority":0,"lifecycle":"in_progress","attention":"none",
             "attempt":{"id":"a","status":"running","phase":"planning"}},
        ]);
        let result = page(&store, "boot", request.clone()).unwrap();
        assert_eq!(serde_json::to_value(result)?, expected);

        use PageRefusal::{Changed, Invalid};
        for (field, value, refusal) in [
            ("version", json!(2), Invalid),
            ("minimum_revision", json!("01"), Invalid),
            (
                "minimum_revision",
                json!((revision + 1).to_string()),
                Changed,
            ),
            (
                "token",
                json!("6757C44C-3773-422A-A057-D674EF40EB17"),
                Invalid,
            ),
            ("extra", json!(true), Invalid),
            ("incarnation", json!("restarted"), Changed),
            ("project_version", json!(-1), Invalid),
            ("project_version", json!(2), Changed),
            ("project_id", json!(" "), Invalid),
            ("task_ids", json!(["one", "one"]), Invalid),
            ("task_ids", json!(["x".repeat(MAX_ID_BYTES + 1)]), Invalid),
            ("task_ids", json!(["one", "foreign"]), Changed),
            ("task_ids", json!(["old"]), Changed),
            ("task_ids", json!(["probe"]), Changed),
        ] {
            let mut changed = request.clone();
            changed[field] = value;
            assert_eq!(
                page(&store, "boot", changed).unwrap_err(),
                refusal,
                "{field}"
            );
        }
        Ok(())
    }
}
