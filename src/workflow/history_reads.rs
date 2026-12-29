use super::{fold_observed_usage, history_kind_name, HISTORY_SOURCES_SQL};
use crate::store::Store;
use anyhow::{anyhow, bail, ensure, Result};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use rusqlite::{params, Connection};
use std::collections::HashSet;

/// Durable task history uses exact entity ownership, including prior attempts.
pub fn task_activity(
    store: &Store,
    task_id: &str,
    cursor: Option<&str>,
) -> Result<crate::domain::TaskActivityPage> {
    let connection = store.lock()?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
        params![task_id],
        |r| r.get(0),
    )?;
    if !exists {
        bail!("task not found")
    }
    let before = if let Some(cursor) = cursor {
        let (owner, sequence) = cursor
            .rsplit_once(':')
            .ok_or_else(|| anyhow!("malformed activity cursor"))?;
        let sequence: i64 = sequence
            .parse()
            .map_err(|_| anyhow!("malformed activity cursor"))?;
        if owner != task_id || sequence <= 0 {
            bail!("activity cursor belongs to another task or is invalid")
        }
        sequence
    } else {
        i64::MAX
    };
    let mut statement = connection.prepare("SELECT e.rowid,e.id,e.actor_kind,e.actor_id,e.event_code,e.entity_kind,e.entity_id,e.created_at,e.detail_json,
        CASE WHEN e.entity_kind='attempt' THEN e.entity_id
        WHEN e.entity_kind='session' THEN (SELECT rg.attempt_id FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id WHERE s.id=e.entity_id)
        WHEN e.entity_kind IN ('generation','role_generation') THEN (SELECT attempt_id FROM role_generations WHERE id=e.entity_id)
        WHEN e.entity_kind='role_result' THEN (SELECT rg.attempt_id FROM role_results x JOIN role_generations rg ON rg.id=x.role_generation_id WHERE x.id=e.entity_id)
        WHEN e.entity_kind='guidance' THEN (SELECT attempt_id FROM guidance_messages WHERE id=e.entity_id)
        WHEN e.entity_kind='check_run' THEN (SELECT attempt_id FROM check_runs WHERE id=e.entity_id)
        WHEN e.entity_kind='review_request' THEN (SELECT attempt_id FROM review_requests WHERE id=e.entity_id) END,
        CASE WHEN e.entity_kind='comment' THEN (SELECT body FROM task_comments WHERE id=e.entity_id) END
        FROM audit_events e WHERE e.rowid<=?2 AND (
        (e.entity_kind='task' AND e.entity_id=?1) OR
        (e.entity_kind='attempt' AND EXISTS(SELECT 1 FROM attempts a WHERE a.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='session' AND EXISTS(SELECT 1 FROM sessions x JOIN role_generations rg ON rg.id=x.role_generation_id JOIN attempts a ON a.id=rg.attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind IN ('generation','role_generation') AND EXISTS(SELECT 1 FROM role_generations x JOIN attempts a ON a.id=x.attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='permission_request' AND EXISTS(SELECT 1 FROM permission_requests x WHERE x.id=e.entity_id AND x.task_id=?1)) OR
        (e.entity_kind='review_request' AND EXISTS(SELECT 1 FROM review_requests x JOIN attempts a ON a.id=x.attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='check_run' AND EXISTS(SELECT 1 FROM check_runs x JOIN attempts a ON a.id=x.attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='guidance' AND EXISTS(SELECT 1 FROM guidance_messages x JOIN attempts a ON a.id=x.attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='role_result' AND EXISTS(SELECT 1 FROM role_results x JOIN role_generations rg ON rg.id=x.role_generation_id JOIN attempts a ON a.id=rg.attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='explorer_decision' AND EXISTS(SELECT 1 FROM trip_explorer_decisions x JOIN attempts a ON a.id=x.attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='rework_intent' AND EXISTS(SELECT 1 FROM rework_intents x JOIN attempts a ON a.id=x.parent_attempt_id WHERE x.id=e.entity_id AND a.task_id=?1)) OR
        (e.entity_kind='comment' AND EXISTS(SELECT 1 FROM task_comments x WHERE x.id=e.entity_id AND x.task_id=?1))) ORDER BY e.rowid DESC LIMIT 42")?;
    let rows = statement.query_map(params![task_id,before],|r| Ok((r.get::<_,i64>(0)?,serde_json::json!({
        "id":r.get::<_,String>(1)?,"actor_kind":r.get::<_,String>(2)?,"actor_id":r.get::<_,Option<String>>(3)?,
        "event_code":r.get::<_,String>(4)?,"entity_kind":r.get::<_,String>(5)?,"entity_id":r.get::<_,String>(6)?,
        "created_at":r.get::<_,String>(7)?,"detail":r.get::<_,String>(8)?,"attempt_id":r.get::<_,Option<String>>(9)?,"body":r.get::<_,Option<String>>(10)?
    }))))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if cursor.is_some() && rows.first().map(|(sequence, _)| *sequence) != Some(before) {
        bail!("activity cursor does not identify an event belonging to this task")
    }
    let mut events = Vec::new();
    let mut bytes = 0;
    let mut last = None;
    let mut more = false;
    for (sequence, event) in rows {
        if cursor.is_some() && sequence == before {
            continue;
        }
        let size = serde_json::to_vec(&event)?.len();
        if events.len() == 40 || (!events.is_empty() && bytes + size > 128 * 1024) {
            more = true;
            break;
        }
        // Bound oversized legacy details independently from the persisted record.
        let mut event = event;
        if size > 32 * 1024 {
            event["detail"] = serde_json::Value::Null;
            event["detail_truncated"] = serde_json::json!(true);
        }
        bytes += serde_json::to_vec(&event)?.len();
        last = Some(sequence);
        events.push(event);
    }
    Ok(crate::domain::TaskActivityPage {
        events,
        next_cursor: if more {
            last.map(|n| format!("{task_id}:{n}"))
        } else {
            None
        },
        historical_associations_incomplete: true,
    })
}

const HISTORY_RESPONSE_LIMIT: usize = 128 * 1024;

const ACTIVE_GUIDANCE: &str =
    "('queued','delivery_reserved','written_awaiting_submit','delivery_unknown','submitted')";

pub(super) fn guidance_rows(
    db: &Connection,
    ids: Option<&[String]>,
    compact: bool,
) -> Result<Vec<serde_json::Value>> {
    let mut statement = db.prepare(&format!(
        "SELECT json_object('id',id,'attempt_id',attempt_id,'role_generation_id',role_generation_id,'body',body,'state',state,'reason',reason,'message_revision',message_revision,'delivery_session_id',delivery_session_id,'unsubmitted',json(CASE WHEN submitted_text IS NULL AND submitted_digest IS NULL THEN 'true' ELSE 'false' END),'created_at',created_at,'acknowledged_at',acknowledged_at)
         FROM guidance_messages WHERE
           (?1 IS NOT NULL AND id IN (SELECT value FROM json_each(?1))) OR
           (?1 IS NULL AND (state IN {ACTIVE_GUIDANCE} OR id IN
             (SELECT id FROM guidance_messages WHERE state NOT IN {ACTIVE_GUIDANCE} ORDER BY created_at DESC,id DESC LIMIT 200)))
         ORDER BY CASE WHEN ?1 IS NULL AND state IN {ACTIVE_GUIDANCE} THEN 0 ELSE 1 END,created_at DESC,id DESC
         LIMIT CASE WHEN ?2 THEN 200 ELSE -1 END"))?;
    let mut rows = Vec::new();
    let mut size = 0;
    let mut cursor = statement.query(params![
        ids.map(serde_json::to_string).transpose()?,
        compact
    ])?;
    while let Some(row) = cursor.next()? {
        let encoded = row.get::<_, String>(0)?;
        size += encoded.len();
        if compact && size > 1024 * 1024 {
            break;
        }
        rows.push(serde_json::from_str::<serde_json::Value>(&encoded)?);
    }
    for message in &mut rows {
        if let Some(id) = message.get("id").and_then(serde_json::Value::as_str) {
            if let Some(reminder) = crate::store::report_reminder_display(db, id)? {
                let body = message
                    .get("body")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                message["body"] = serde_json::Value::String(format!(
                    "Report reminder {} of {}. {} of {} reservations spent for this agent generation. {body}",
                    reminder["ordinal"], reminder["generation_limit"],
                    reminder["reservations_spent"], reminder["generation_limit"],
                ));
                message["report_reminder"] = reminder;
            }
        }
    }
    Ok(rows)
}

fn evidence_reader(store: &Store) -> Result<Store> {
    let memory = store.lock()?.path().is_none_or(str::is_empty);
    if memory {
        Ok(store.clone())
    } else {
        store.independent_reader()
    }
}

pub(super) fn guidance_counts(db: &Connection) -> Result<serde_json::Value> {
    let encoded: String = db.query_row(
        &format!(
        "SELECT json_group_object(attempt_id,json_object('active',active,'completed',total-active))
           FROM (SELECT attempt_id,sum(state IN {ACTIVE_GUIDANCE}) active,count(*) total
             FROM guidance_messages GROUP BY attempt_id)"),
        [],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&encoded)?)
}

pub(crate) fn evidence_page(
    store: &Store,
    boot: &str,
    mut request: crate::domain::EvidencePageRequest,
) -> Result<serde_json::Value> {
    let cursor = request.cursor.take();
    let reader = evidence_reader(store)?;
    let db = reader.lock()?;
    super::check_desktop_revision(&db, &request.revision)?;
    let revision = request.revision.parse::<i64>()?;
    ensure!(
        !request.project_id.is_empty() && request.project_id.len() <= 256,
        "Invalid project"
    );
    let filters = serde_json::to_value(&request)?;
    let position = history_read_position(cursor.as_deref(), boot, revision, &filters)?;
    let (offset, previous) = match position.as_slice() {
        [] if cursor.is_none() => (0, None),
        [count, id] if count.parse::<i64>()? > 0 => (count.parse::<i64>()?, Some(id)),
        _ => bail!("Invalid page"),
    };
    let verification = request.kind == "verification";
    let query = if verification {
        ensure!(
            request.task_id.is_none() && request.attempt_id.is_none(),
            "Invalid verification scope"
        );
        "SELECT id,created_at FROM trip_runtime_admissions WHERE project_id=?1".to_owned()
    } else {
        ensure!(
            matches!(request.kind.as_str(), "active" | "completed"),
            "Invalid page"
        );
        let owned: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
            WHERE t.project_id=?1 AND t.id=?2 AND a.id=?3)",
            params![request.project_id, request.task_id, request.attempt_id],
            |r| r.get(0),
        )?;
        ensure!(owned, "Invalid task or attempt");
        format!(
            "SELECT id,created_at FROM guidance_messages WHERE attempt_id=?1 AND
            (state IN {ACTIVE_GUIDANCE})={}",
            i32::from(request.kind == "active")
        )
    };
    let owner = request.attempt_id.as_ref().unwrap_or(&request.project_id);
    let mut page = db.prepare(&format!(
        "SELECT id,count(*) OVER () FROM ({query})
        ORDER BY created_at DESC,id DESC LIMIT 42 OFFSET ?2"
    ))?;
    let mut keys = page
        .query_map(params![owner, (offset - 1).max(0)], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(previous) = previous {
        ensure!(
            keys.first().is_some_and(|(key, _)| key == previous) && keys.len() > 1,
            "Invalid page boundary"
        );
        keys.remove(0);
    }
    let total = keys.first().map_or(0, |(_, count)| *count);
    let ids = keys
        .into_iter()
        .take(40)
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    let records = if verification {
        crate::trip::runtime_admission_rows(&db, owner, Some(&ids))?
    } else {
        guidance_rows(&db, Some(&ids), false)?
    };
    ensure!(records.len() == ids.len(), "Evidence changed");
    let mut bytes = 0;
    let mut rows = Vec::new();
    for (row, key) in records.into_iter().zip(&ids) {
        ensure!(row["id"] == key.as_str(), "Evidence changed");
        bytes += serde_json::to_vec(&row)?.len();
        if bytes > 2 * 1024 * 1024 {
            break;
        }
        rows.push(row);
    }
    ensure!(
        ids.is_empty() || !rows.is_empty(),
        "This record exceeds the page limit"
    );
    let seen = offset + rows.len() as i64;
    let next = if total > seen {
        Some(history_cursor(
            boot,
            revision,
            &filters,
            vec![seen.to_string(), ids[rows.len() - 1].clone()],
        )?)
    } else {
        None
    };
    super::check_desktop_revision(&db, &request.revision)?;
    Ok(
        serde_json::json!({"scope":filters,"cursor":cursor,"rows":rows,"total":total,"remaining":total-seen,"next_cursor":next}),
    )
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum RestartStream {
    Candidates,
    Refusals,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestartHistoryRequest {
    revision: String,
    stream: RestartStream,
    all_projects: bool,
    project_id: Option<String>,
    task_id: Option<String>,
    session_id: Option<String>,
    search: String,
    cursor: Option<String>,
}

impl RestartHistoryRequest {
    fn check_scope(&self, db: &Connection) -> Result<()> {
        ensure!(
            self.all_projects == self.project_id.is_none()
                && self.search.len() <= 256
                && !self.search.contains('\0')
                && [&self.project_id, &self.task_id, &self.session_id]
                    .into_iter()
                    .flatten()
                    .all(|id| !id.trim().is_empty() && !id.contains('\0') && id.len() <= 512),
            "Select the project and restart filters again."
        );
        if self.all_projects && self.task_id.is_none() && self.session_id.is_none() {
            return Ok(());
        }
        let owned: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects p
             LEFT JOIN tasks t ON t.project_id=p.id
             WHERE p.internal_purpose IS NULL AND (?1 IS NULL OR p.id=?1)
               AND (?2 IS NULL OR t.id=?2)
               AND (?3 IS NULL OR EXISTS(
                 SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                 JOIN attempts a ON a.id=g.attempt_id WHERE s.id=?3 AND a.task_id=t.id)))",
            params![self.project_id, self.task_id, self.session_id],
            |r| r.get(0),
        )?;
        ensure!(
            owned,
            "The selected project, task or session changed. Refresh the list."
        );
        Ok(())
    }
}

pub(crate) fn restart_history_page(
    store: &Store,
    instance: &str,
    boot: &str,
    mut request: RestartHistoryRequest,
) -> Result<serde_json::Value> {
    let reader = evidence_reader(store)?;
    let mut connection = reader.lock()?;
    let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
    super::check_desktop_revision(&db, &request.revision)?;
    request.check_scope(&db)?;
    let revision = request.revision.parse::<i64>()?;
    let cursor = request.cursor.take();
    let filters = serde_json::to_value(&request)?;
    let last = history_read_position(cursor.as_deref(), boot, revision, &filters)?;
    if let Some(raw) = &cursor {
        ensure!(
            raw == &history_cursor(boot, revision, &filters, last.clone())?,
            "Invalid restart page. Refresh the list."
        );
    }
    let (stamp, key) = match last.as_slice() {
        [] if cursor.is_none() => (None, None),
        [stamp, id] if !stamp.is_empty() && !id.is_empty() => (Some(stamp), Some(id)),
        _ => bail!("Invalid restart page. Refresh the list."),
    };
    // Only allowlisted summaries leave this reader. A stored rejection or launch
    // reason can contain arbitrary provider output.
    let (prefix, source) = match request.stream {
        RestartStream::Candidates => (crate::recovery::RESTART_WINDOW,
            "SELECT c.session_id AS id,c.session_id,c.updated_at AS stamp,c.state AS kind,
                CASE WHEN length(CAST(c.reason AS BLOB))>1024 THEN 'Earlier details are too long to display.'
                     WHEN c.state='resumed' THEN 'The session resumed.'
                     WHEN c.state='released_fresh_dispatch' THEN 'The session was released for a fresh start.'
                     WHEN c.state='cancelled' THEN 'The restart was cancelled.'
                     ELSE 'The task ended and the session was skipped.' END AS summary
             FROM settled_restart old JOIN restart_candidates c ON c.session_id=old.session_id"),
        RestartStream::Refusals => ("",
            "SELECT e.id,e.entity_id AS session_id,e.created_at AS stamp,e.event_code AS kind,
                CASE WHEN length(CAST(e.detail_json AS BLOB))>8192 THEN 'Earlier details are too long to display.'
                     WHEN e.event_code='session.resume.fresh_route.reserved' THEN 'A fresh session was reserved.'
                     WHEN NOT json_valid(e.detail_json) THEN 'Earlier refusal details are unavailable.'
                     WHEN json_extract(e.detail_json,'$.category')='native_history_unavailable' THEN 'Session history was unavailable.'
                     WHEN json_extract(e.detail_json,'$.category')='frozen_runtime_identity_changed' THEN 'The saved agent configuration changed.'
                     WHEN json_extract(e.detail_json,'$.category') IN ('provider_compatibility_unsupported',
                         'provider_compatibility_contract_changed','provider_compatibility_invalid_manifest')
                         THEN 'The provider compatibility check failed.'
                     ELSE 'The session could not resume.' END AS summary
             FROM audit_events e WHERE e.entity_kind='session'
               AND e.event_code IN ('session.resume.rejected','session.resume.fresh_route.reserved')"),
    };
    let scope = format!(
        "FROM ({source}) h JOIN sessions s ON s.id=h.session_id
         JOIN role_generations g ON g.id=s.role_generation_id JOIN attempts a ON a.id=g.attempt_id
         JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         WHERE p.internal_purpose IS NULL AND (:project IS NULL OR p.id=:project)
           AND (:task IS NULL OR t.id=:task) AND (:session IS NULL OR s.id=:session)
           AND (:search='' OR instr(lower(replace(g.role,'_',' ')),lower(:search))>0
             OR instr(lower(p.display_name||' '||t.title||' '||g.role||' '||s.provider||' '||
                COALESCE(s.executable_version,'')||' '||p.repository_path||' '||s.id||' '||h.kind||' '||h.summary),lower(:search))>0)"
    );
    let mut bindings: Vec<(&str, &dyn rusqlite::ToSql)> = vec![
        (":project", &request.project_id),
        (":task", &request.task_id),
        (":session", &request.session_id),
        (":search", &request.search),
        (":stamp", &stamp),
        (":key", &key),
    ];
    let excluded;
    if matches!(request.stream, RestartStream::Candidates) {
        excluded = serde_json::to_string(&crate::recovery::unproved_restart_ids(&db)?)?;
        bindings.push((":unproved", &excluded));
    }
    let bindings = bindings.as_slice();
    if cursor.is_some() {
        let valid: bool = db.query_row(
            &format!("{prefix} SELECT EXISTS(SELECT 1 {scope} AND (h.stamp,h.id)=(:stamp,:key))"),
            bindings,
            |r| r.get(0),
        )?;
        ensure!(
            valid,
            "The previous restart record changed. Refresh the list."
        );
    }
    let mut statement = db.prepare(&format!(
        "{prefix} SELECT json_object('id',substr(h.id,1,513),'recorded_at',substr(h.stamp,1,129),
            'project_id',substr(p.id,1,513),'project_name',substr(p.display_name,1,256),
            'task_id',substr(t.id,1,513),'task_title',substr(t.title,1,512),
            'attempt_id',substr(a.id,1,513),'session_id',substr(s.id,1,513),
            'role',substr(g.role,1,64),'provider',substr(s.provider,1,64),
            'executable_version',substr(COALESCE(s.executable_version,''),1,128),
            'kind',substr(h.kind,1,64),'summary',h.summary)
         {scope} AND (:stamp IS NULL OR (h.stamp,h.id)<(:stamp,:key))
         ORDER BY h.stamp DESC,h.id DESC LIMIT 41"
    ))?;
    let mut records = statement.query(bindings)?;
    let mut rows = Vec::new();
    let mut bytes = 0;
    let mut more = false;
    const LIMIT: usize = 128 * 1024;
    while let Some(record) = records.next()? {
        let encoded: String = record.get(0)?;
        bytes += encoded.len() + 1;
        if rows.len() == 40 || bytes > LIMIT {
            more = true;
            break;
        }
        let row: serde_json::Value = serde_json::from_str(&encoded)?;
        ensure!(
            [
                "id",
                "project_id",
                "task_id",
                "attempt_id",
                "session_id",
                "recorded_at"
            ]
            .iter()
            .all(|&field| row[field].as_str().is_some_and(
                |s| !s.is_empty() && s.len() <= if field == "recorded_at" { 128 } else { 512 }
            )),
            "An earlier restart record has an invalid identifier or date."
        );
        rows.push(row);
    }
    drop(records);
    drop(statement);
    db.commit()?;
    ensure!(
        cursor.is_none() || !rows.is_empty(),
        "Restart history changed. Refresh the list."
    );
    loop {
        let next = if more {
            let row = rows
                .last()
                .ok_or_else(|| anyhow!("This restart record exceeds the page limit."))?;
            let next = history_cursor(
                boot,
                revision,
                &filters,
                vec![
                    row["recorded_at"].as_str().unwrap_or_default().into(),
                    row["id"].as_str().unwrap_or_default().into(),
                ],
            )?;
            ensure!(
                next.len() <= 8192 && Some(&next) != cursor.as_ref(),
                "Invalid restart page boundary."
            );
            Some(next)
        } else {
            None
        };
        let page = serde_json::json!({
            "instance_key":instance,"incarnation":boot,"scope":filters,"cursor":cursor,
            "next_cursor":next,"rows":rows
        });
        if serde_json::to_vec(&page)?.len() <= LIMIT {
            return Ok(page);
        }
        rows.pop();
        more = true;
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HistoryReadCursor {
    incarnation: String,
    revision: i64,
    filters: serde_json::Value,
    last: Vec<String>,
}

pub(crate) fn history_read_position(
    cursor: Option<&str>,
    incarnation: &str,
    revision: i64,
    filters: &serde_json::Value,
) -> Result<Vec<String>> {
    let Some(cursor) = cursor else {
        return Ok(Vec::new());
    };
    if cursor.len() > 8192 {
        bail!("Results changed or the page is invalid. Refresh these results.")
    }
    let cursor: HistoryReadCursor = serde_json::from_str(cursor)
        .map_err(|_| anyhow!("This page is invalid. Refresh these results."))?;
    if cursor.incarnation != incarnation
        || cursor.revision != revision
        || &cursor.filters != filters
    {
        bail!("Results changed. Refresh these results before loading another page.")
    }
    Ok(cursor.last)
}

pub(crate) fn history_cursor(
    incarnation: &str,
    revision: i64,
    filters: &serde_json::Value,
    last: Vec<String>,
) -> Result<String> {
    Ok(serde_json::to_string(&HistoryReadCursor {
        incarnation: incarnation.into(),
        revision,
        filters: filters.clone(),
        last,
    })?)
}

fn history_hit(row: &rusqlite::Row<'_>) -> Result<crate::domain::HistorySearchHit> {
    let kind: String = row.get(0)?;
    let kind = match kind.as_str() {
        "task" => crate::domain::HistorySourceKind::Task,
        "comment" => crate::domain::HistorySourceKind::Comment,
        "report" => crate::domain::HistorySourceKind::Report,
        "review" => crate::domain::HistorySourceKind::Review,
        "explorer_decision" => crate::domain::HistorySourceKind::ExplorerDecision,
        "result_acceptance" => crate::domain::HistorySourceKind::ResultAcceptance,
        "rework" => crate::domain::HistorySourceKind::Rework,
        _ => bail!("This saved source has an unrecognized kind and is unavailable."),
    };
    let hit = crate::domain::HistorySearchHit {
        source: crate::domain::HistoricalSourceKey {
            kind,
            id: row.get(1)?,
            task_id: row.get(2)?,
            attempt_id: row.get(3)?,
        },
        created_at: row.get(4)?,
        snippet: row.get(5)?,
        project_id: row.get(6)?,
        project_name: row.get(7)?,
        task_title: row.get(8)?,
        archived: row.get(9)?,
    };
    if [&hit.source.id, &hit.source.task_id, &hit.project_id]
        .into_iter()
        .chain(hit.source.attempt_id.as_ref())
        .any(|id| id.len() > 256)
        || hit.created_at.len() > 128
    {
        bail!("This saved source has oversized identifiers or a date and is unavailable.")
    }
    Ok(hit)
}

pub fn history_search(
    store: &Store,
    mut query: crate::domain::HistorySearchQuery,
    incarnation: &str,
) -> Result<crate::domain::HistorySearchPage> {
    query.query = query.query.trim().to_owned();
    if query.query.is_empty() || query.query.len() > 256 {
        bail!("Enter a search between 1 and 256 UTF-8 bytes.")
    }
    if query.project_id.as_ref().is_some_and(|id| id.len() > 256)
        || query
            .task_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256)
    {
        bail!("Invalid project or ticket filter.")
    }
    let cursor = query.cursor.take();
    let filters = serde_json::to_value(&query)?;
    let connection = store.lock()?;
    let revision = crate::store::read_state_revision(&connection)?;
    let last = history_read_position(cursor.as_deref(), incarnation, revision, &filters)?;
    if cursor.is_some() && last.len() != 3 {
        bail!("Invalid search page. Refresh these results.")
    }
    let mut statement = connection.prepare(&format!(
        "{HISTORY_SOURCES_SQL}
      SELECT kind,id,task_id,attempt_id,created_at,
        substr(text,MAX(1,instr(lower(text),lower(?1))-80),320),project_id,
        substr(display_name,1,256),substr(title,1,256),archived
      FROM visible WHERE instr(lower(text),lower(?1))>0
        AND (?2 IS NULL OR project_id=?2) AND (?3 IS NULL OR kind=?3)
        AND (?4=0 OR archived=0) AND (?8 IS NULL OR task_id=?8)
        AND (?5 IS NULL OR (created_at,kind,id)>(?5,?6,?7))
      ORDER BY created_at,kind,id LIMIT 41"
    ))?;
    let mut rows = statement.query(params![
        query.query,
        query.project_id,
        query.kind.map(history_kind_name),
        query.exclude_archived,
        last.first(),
        last.get(1),
        last.get(2),
        query.task_id
    ])?;
    let mut page = crate::domain::HistorySearchPage {
        task_id: query.task_id,
        results: vec![],
        next_cursor: None,
    };
    while let Some(row) = rows.next()? {
        if page.results.len() == 40 {
            return Ok(page);
        }
        let hit = history_hit(row)?;
        let next = history_cursor(
            incarnation,
            revision,
            &filters,
            vec![
                hit.created_at.clone(),
                history_kind_name(hit.source.kind).into(),
                hit.source.id.clone(),
            ],
        )?;
        page.results.push(hit);
        let previous_cursor = page.next_cursor.replace(next);
        // Include the escaped cursor in the byte cap and resume after the last
        // emitted row if this row needs another page.
        if serde_json::to_vec(&page)?.len() > HISTORY_RESPONSE_LIMIT {
            page.results.pop();
            if page.results.is_empty() {
                bail!("This saved source is too large to display in search results.")
            }
            page.next_cursor = previous_cursor;
            return Ok(page);
        }
    }
    page.next_cursor = None;
    Ok(page)
}

pub fn historical_source(
    store: &Store,
    key: &crate::domain::HistoricalSourceKey,
) -> Result<Option<crate::domain::HistoricalSource>> {
    let connection = store.lock()?;
    // SQLite substr stops at NUL. Keep short sources verbatim and compare the
    // original byte length before declaring that a longer excerpt is complete.
    let mut statement = connection.prepare(&format!(
        "{HISTORY_SOURCES_SQL}
      SELECT kind,id,task_id,attempt_id,created_at,'',project_id,
        substr(display_name,1,256),substr(title,1,256),archived,
        CASE WHEN length(CAST(text AS BLOB))<=131072 THEN text ELSE substr(text,1,131073) END,
        length(CAST(text AS BLOB))
      FROM visible WHERE kind=?1 AND id=?2 AND task_id=?3 AND attempt_id IS ?4"
    ))?;
    let mut rows = statement.query(params![
        history_kind_name(key.kind),
        key.id,
        key.task_id,
        key.attempt_id
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let text: String = row.get(10)?;
    let truncated = row.get::<_, usize>(11)? > text.len();
    let mut source = crate::domain::HistoricalSource {
        hit: history_hit(row)?,
        truncated,
        text,
    };
    // Bound serialized bytes, including JSON escapes and all display fields.
    while serde_json::to_vec(&source)?.len() > HISTORY_RESPONSE_LIMIT {
        if source.text.is_empty() {
            bail!("This source has oversized identifiers and is unavailable.")
        }
        let keep = source.text.chars().count() * 3 / 4;
        source.text = source.text.chars().take(keep).collect();
        source.truncated = true;
    }
    Ok(Some(source))
}

struct UsageScopeSession {
    task_id: String,
    attempt_id: String,
    generation_id: String,
    project_id: String,
    project_name: String,
    workflow: String,
    role: String,
    provider: String,
    created_at: String,
    visible: bool,
}

pub(crate) fn usage_workflow_family(binding: Option<String>, identity: &str) -> String {
    match binding.as_deref() {
        Some("trip") => "trip",
        Some("single_agent") => "single_agent",
        Some(_) => "unknown",
        None => match identity {
            crate::trip::WORKFLOW_ID
            | "trip-explorer-0.17.0-agentpane-1"
            | "trip-explorer-0.16.0-agentpane-1"
            | "trip-explorer-0.15.3-agentpane-1"
            | "trip-explorer-0.12.0-agentpane-1"
            | "trip-explorer-0.11.0-agentpane-1"
            | "trip-explorer-0.9.0-agentpane-1"
            | "trip-v1" => "trip",
            _ => "unknown",
        },
    }
    .into()
}

enum UsageDate {
    Day(NaiveDate),
    Instant(DateTime<Utc>),
}

fn usage_date(value: &str) -> Result<UsageDate> {
    if matches!(value.as_bytes().get(10), Some(b'T' | b't')) {
        let instant = DateTime::parse_from_rfc3339(value)
            .map_err(|_| anyhow!("Choose a valid date and time with a time zone."))?;
        return Ok(UsageDate::Instant(instant.with_timezone(&Utc)));
    }
    let invalid_date = || anyhow!("Choose a valid UTC date in YYYY-MM-DD form.");
    if value.len() != 10 {
        return Err(invalid_date());
    }
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| invalid_date())?;
    if date.format("%Y-%m-%d").to_string() != value {
        return Err(invalid_date());
    }
    Ok(UsageDate::Day(date))
}

pub(crate) struct HistoryDateRange {
    start: Option<DateTime<Utc>>,
    end_exclusive: Option<DateTime<Utc>>,
}

impl HistoryDateRange {
    pub(crate) fn parse(start: Option<&str>, end: Option<&str>) -> Result<Self> {
        use UsageDate::{Day, Instant};
        let start = start.map(usage_date).transpose()?;
        let end = end.map(usage_date).transpose()?;
        if let (Some(start), Some(end)) = (&start, &end) {
            match (start, end) {
                (Day(start), Day(end)) => {
                    ensure!(
                        start <= end,
                        "The end date must be on or after the start date."
                    )
                }
                (Instant(start), Instant(end)) => {
                    ensure!(start < end, "The end time must be after the start time.")
                }
                (Day(_), Instant(_)) | (Instant(_), Day(_)) => {
                    bail!("Use the same date format for both limits.")
                }
            }
        }
        // Only legacy UTC days include the end date. Native callers supply the next local midnight.
        let midnight = |day: NaiveDate| day.and_time(NaiveTime::MIN).and_utc();
        let start = start.map(|value| match value {
            Day(day) => midnight(day),
            Instant(time) => time,
        });
        let end_exclusive = match end {
            Some(Day(day)) => {
                let next = day
                    .succ_opt()
                    .ok_or_else(|| anyhow!("The end date is outside the supported range."))?;
                Some(midnight(next))
            }
            Some(Instant(time)) => Some(time),
            None => None,
        };
        Ok(Self {
            start,
            end_exclusive,
        })
    }

    pub(crate) fn contains(&self, created_at: &str) -> Result<bool> {
        if self.start.is_none() && self.end_exclusive.is_none() {
            return Ok(true);
        }
        let created = DateTime::parse_from_rfc3339(created_at)?.with_timezone(&Utc);
        Ok(self.start.is_none_or(|start| created >= start)
            && self.end_exclusive.is_none_or(|end| created < end))
    }
}

struct UsageBucket {
    group: crate::domain::UsageComparisonGroup,
    sum: Option<crate::domain::ObservedUsageCounters>,
    observed_sessions: HashSet<String>,
}

pub fn usage_comparisons(
    store: &Store,
    mut query: crate::domain::UsageComparisonQuery,
    incarnation: &str,
) -> Result<crate::domain::UsageComparisonPage> {
    use crate::domain::{
        ObservedUsage, ObservedUsageStatus, UsageComparisonGroup, UsageComparisonPage, UsageGroupBy,
    };
    use std::collections::{BTreeMap, HashMap};
    if query.project_id.as_ref().is_some_and(|id| id.len() > 256)
        || query
            .task_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256)
        || query.role.as_ref().is_some_and(|role| role.len() > 256)
        || query
            .workflow
            .as_deref()
            .is_some_and(|family| !["trip", "single_agent", "unknown"].contains(&family))
    {
        bail!("Choose valid project, ticket, workflow and role filters.")
    }
    let dates = HistoryDateRange::parse(query.start_date.as_deref(), query.end_date.as_deref())?;
    let cursor = query.cursor.take();
    let filters = serde_json::to_value(&query)?;
    let connection = store.lock()?;
    let revision = crate::store::read_state_revision(&connection)?;
    let last = history_read_position(cursor.as_deref(), incarnation, revision, &filters)?;
    if cursor.is_some() && last.len() != 1 {
        bail!("Invalid usage page. Apply the filters again.")
    }
    let mut statement = connection.prepare("SELECT s.id,a.task_id,a.id,g.id,t.project_id,p.display_name,b.family,a.workflow_version,g.role,s.provider,s.created_at,p.internal_purpose IS NULL
      FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
      JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
      LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id")?;
    let sessions = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                UsageScopeSession {
                    task_id: row.get(1)?,
                    attempt_id: row.get(2)?,
                    generation_id: row.get(3)?,
                    project_id: row.get(4)?,
                    project_name: row.get(5)?,
                    workflow: usage_workflow_family(row.get(6)?, &row.get::<_, String>(7)?),
                    role: row.get(8)?,
                    provider: row.get(9)?,
                    created_at: row.get(10)?,
                    visible: row.get(11)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let mut selected = HashMap::<String, String>::new();
    let mut buckets = BTreeMap::<String, UsageBucket>::new();
    for (id, session) in &sessions {
        if !session.visible
            || query
                .task_id
                .as_ref()
                .is_some_and(|ticket| ticket != &session.task_id)
            || query
                .project_id
                .as_ref()
                .is_some_and(|project| project != &session.project_id)
            || query
                .workflow
                .as_ref()
                .is_some_and(|workflow| workflow != &session.workflow)
            || query
                .role
                .as_ref()
                .is_some_and(|role| role != &session.role)
        {
            continue;
        }
        if !dates.contains(&session.created_at).map_err(|_| {
            anyhow!("Usage comparisons are unavailable: a saved session has an invalid start date.")
        })? {
            continue;
        }
        let (key, label) = match query.group_by {
            UsageGroupBy::Project => (&session.project_id, &session.project_name),
            UsageGroupBy::Workflow => (&session.workflow, &session.workflow),
            UsageGroupBy::Role => (&session.role, &session.role),
        };
        if key.len() > 256 {
            bail!("Usage comparisons are unavailable: a saved group identifier is too long.")
        }
        selected.insert(id.clone(), key.clone());
        let bucket = buckets.entry(key.clone()).or_insert_with(|| UsageBucket {
            group: UsageComparisonGroup {
                key: key.clone(),
                label: label.chars().take(256).collect(),
                sessions: 0,
                codex_sessions: 0,
                claude_sessions: 0,
                unknown_provider_sessions: 0,
                sessions_with_observations: 0,
                sessions_without_observations: 0,
                usage: ObservedUsage::unavailable(
                    "No response usage has been observed for these sessions.",
                ),
            },
            sum: None,
            observed_sessions: HashSet::new(),
        });
        bucket.group.sessions += 1;
        match session.provider.as_str() {
            "codex" => bucket.group.codex_sessions += 1,
            "claude" => bucket.group.claude_sessions += 1,
            _ => bucket.group.unknown_provider_sessions += 1,
        }
    }
    let mut statement = connection.prepare("SELECT input_tokens,cached_input_tokens,cache_write_input_tokens,output_tokens,
      reasoning_output_tokens,total_tokens,invalid,received_at,source_version,contract_revision,
      task_id,attempt_id,role_generation_id,session_id,conflict_owners_json FROM codex_usage_observations ORDER BY rowid")?;
    let mut rows = statement.query([])?;
    let mut unresolved = false;
    while let Some(row) = rows.next()? {
        let original: String = row.get(13)?;
        let task: String = row.get(10)?;
        let attempt: String = row.get(11)?;
        let generation: String = row.get(12)?;
        let mut owners = HashSet::new();
        match sessions.get(&original) {
            Some(session)
                if session.task_id == task
                    && session.attempt_id == attempt
                    && session.generation_id == generation =>
            {
                owners.insert(original);
            }
            _ => unresolved = true,
        }
        let conflicts = serde_json::from_str::<serde_json::Value>(&row.get::<_, String>(14)?).ok();
        let conflicts = conflicts.as_ref().and_then(|value| value.as_array());
        if let Some(conflicts) = conflicts {
            for owner in conflicts {
                let resolved = owner
                    .get("session_id")
                    .and_then(|id| id.as_str())
                    .and_then(|id| sessions.get(id).map(|session| (id, session)))
                    .filter(|(_, session)| {
                        owner.get("task_id").and_then(|id| id.as_str())
                            == Some(session.task_id.as_str())
                    });
                match resolved {
                    Some((id, _)) => {
                        owners.insert(id.to_owned());
                    }
                    None => unresolved = true,
                }
            }
        } else {
            unresolved = true
        }
        // One observation can poison several buckets but is folded once in each.
        let mut affected = HashSet::new();
        for owner in owners {
            if let Some(key) = selected.get(&owner) {
                if let Some(bucket) = buckets.get_mut(key) {
                    bucket.observed_sessions.insert(owner);
                    affected.insert(key.clone());
                }
            }
        }
        for key in affected {
            if let Some(bucket) = buckets.get_mut(&key) {
                fold_observed_usage(&mut bucket.group.usage, &mut bucket.sum, row)?;
                if conflicts.is_some_and(|owners| !owners.is_empty()) {
                    bucket.group.usage.status = ObservedUsageStatus::Invalid;
                    bucket.group.usage.counters = None;
                    bucket.group.usage.reason =
                        Some("Conflicting response ownership; usage is unavailable.".into());
                }
            }
        }
    }
    // An unresolved owner could belong to any selected bucket. Suppress the
    // entire comparison rather than publish guessed coverage or valid totals.
    if unresolved {
        bail!("Usage comparisons are unavailable: a saved response cannot be linked to its sessions. Inspect the saved usage ownership records before comparing usage.")
    }
    let mut page = UsageComparisonPage {
        task_id: query.task_id,
        groups: vec![],
        next_cursor: None,
    };
    for (key, mut bucket) in buckets {
        if last.first().is_some_and(|last| &key <= last) {
            continue;
        }
        if page.groups.len() == 100 {
            return Ok(page);
        }
        let group = &mut bucket.group;
        group.sessions_with_observations = bucket.observed_sessions.len();
        group.sessions_without_observations = group.sessions - group.sessions_with_observations;
        if group.usage.status == ObservedUsageStatus::Observed {
            group.usage.counters = bucket.sum;
            if group.sessions_without_observations > 0
                || group.claude_sessions > 0
                || group.unknown_provider_sessions > 0
            {
                group.usage.reason = Some("Partial observations: some selected sessions have no supported response records.".into());
            }
        }
        let next = history_cursor(incarnation, revision, &filters, vec![key])?;
        page.groups.push(bucket.group);
        let previous_cursor = page.next_cursor.replace(next);
        if serde_json::to_vec(&page)?.len() > HISTORY_RESPONSE_LIMIT {
            page.groups.pop();
            if page.groups.is_empty() {
                bail!("Usage comparisons are unavailable: a saved group is too large to display.")
            }
            page.next_cursor = previous_cursor;
            return Ok(page);
        }
    }
    page.next_cursor = None;
    Ok(page)
}

pub(crate) fn comparison_observed_usage(
    connection: &Connection,
    executions: &[(String, String)],
    ownership_checked: &mut bool,
) -> Result<crate::domain::ObservedUsage> {
    use crate::domain::{ObservedUsage, ObservedUsageStatus};
    // The caller keeps this flag within the same comparison read transaction.
    if !*ownership_checked {
        let unresolved: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM codex_usage_observations o
             LEFT JOIN sessions s ON s.id=o.session_id
             LEFT JOIN role_generations g ON g.id=s.role_generation_id
             LEFT JOIN attempts a ON a.id=g.attempt_id
             WHERE a.task_id IS NOT o.task_id OR g.attempt_id IS NOT o.attempt_id
               OR g.id IS NOT o.role_generation_id OR json_type(o.conflict_owners_json)!='array'
               OR EXISTS(SELECT 1 FROM json_each(o.conflict_owners_json) owner
                   WHERE NOT EXISTS(SELECT 1 FROM sessions cs JOIN role_generations cg ON cg.id=cs.role_generation_id
                       JOIN attempts ca ON ca.id=cg.attempt_id
                       WHERE cs.id=json_extract(owner.value,'$.session_id')
                         AND ca.task_id=json_extract(owner.value,'$.task_id'))))",
            [],
            |row| row.get(0),
        )?;
        if unresolved {
            bail!("Comparison usage is unavailable because saved response ownership cannot be resolved. Inspect the saved ownership records.");
        }
        *ownership_checked = true;
    }
    let mut usage = ObservedUsage::unavailable(
        "No supported response usage was recorded for the matching executions.",
    );
    if executions.is_empty() {
        return Ok(usage);
    }
    let selected = serde_json::to_string(executions)?;
    let mut statement = connection.prepare(
        "SELECT input_tokens,cached_input_tokens,cache_write_input_tokens,output_tokens,
          reasoning_output_tokens,total_tokens,(invalid OR json_array_length(conflict_owners_json)>0),received_at,source_version,contract_revision
         FROM codex_usage_observations o
         WHERE EXISTS(SELECT 1 FROM json_each(?1) selected
             WHERE json_extract(selected.value,'$[0]')=o.session_id
               AND json_extract(selected.value,'$[1]')=o.transcript_epoch)
            OR EXISTS(SELECT 1 FROM json_each(o.conflict_owners_json) owner JOIN json_each(?1) selected
               ON json_extract(owner.value,'$.session_id')=json_extract(selected.value,'$[0]')
               WHERE json_extract(owner.value,'$.transcript_epoch') IS NULL
                  OR json_extract(owner.value,'$.transcript_epoch')=json_extract(selected.value,'$[1]'))
         ORDER BY o.rowid",
    )?;
    let mut rows = statement.query([selected])?;
    let mut sum = None;
    while let Some(row) = rows.next()? {
        fold_observed_usage(&mut usage, &mut sum, row)?;
    }
    if usage.status == ObservedUsageStatus::Observed {
        usage.counters = sum;
    }
    Ok(usage)
}
