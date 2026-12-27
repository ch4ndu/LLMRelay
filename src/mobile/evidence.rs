use super::access::Feature;
use super::companion::{check_target, Call};
use super::summary;
use super::transport::Failure;
use crate::store::{json_hash, task_reports};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[path = "comparison.rs"]
mod comparison;
#[cfg(test)]
#[path = "evidence_tests.rs"]
mod evidence_tests;
#[path = "feedback.rs"]
mod feedback;
#[path = "watch.rs"]
mod watch;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    Reports {
        offset: u32,
    },
    Document {
        id: String,
        digest: String,
        offset: u32,
    },
    Checks {
        offset: u32,
    },
    Files {
        revision: String,
        prior: String,
        search: String,
        offset: u32,
    },
    Lines {
        file: FileRef,
        offset: u32,
    },
    Comments {
        file: FileRef,
        offset: u32,
    },
    Comment {
        file: FileRef,
        range: LineRange,
        text: String,
    },
    Roles {},
    Watch {
        role: String,
        after: u64,
        recent: bool,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileRef {
    revision: String,
    prior: String,
    index: u32,
    id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LineRange {
    hunk: String,
    side: LineSide,
    first: u64,
    last: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum LineSide {
    Old,
    New,
}

pub(super) fn handle(call: &Call<'_>, request: Request) -> Result<Value> {
    let task = call.target.task().context(Failure::Invalid)?;
    if call.feature == Feature::Feedback {
        ensure!(
            call.scope.allows(call.project, Feature::Review),
            Failure::Unauthorized
        );
    }
    match (call.feature, request) {
        (Feature::Review, Request::Reports { offset }) => {
            call.read(|db, _, _| reports(db, task, offset))
        }
        (Feature::Review, Request::Document { id, digest, offset }) => {
            document(call, task, id, digest, offset)
        }
        (Feature::Review, Request::Checks { offset }) => {
            call.read(|db, _, _| checks(db, task, offset))
        }
        (
            Feature::Review,
            Request::Files {
                revision,
                prior,
                search,
                offset,
            },
        ) => comparison::files(call, task, &revision, &prior, &search, offset),
        (Feature::Review | Feature::Feedback, Request::Lines { file, offset }) => {
            comparison::lines(call, task, &file, offset)
        }
        (Feature::Feedback, Request::Comments { file, offset }) => {
            feedback::history(call, task, &file, offset)
        }
        (Feature::Feedback, Request::Comment { file, range, text }) => {
            feedback::submit(call, task, &file, &range, &text)
        }
        (Feature::Output, Request::Roles {}) => watch::roles(call, task),
        (
            Feature::Output,
            Request::Watch {
                role,
                after,
                recent,
            },
        ) => watch::excerpt(call, task, &role, after, recent),
        _ => Err(Failure::Invalid.into()),
    }
}

// External readers lock the store themselves. Recheck the selection in call.read
// or in the command transaction before returning any data or saving a comment.
fn select<T>(call: &Call<'_>, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let db = call.app.store.lock()?;
    let _grant = call.scope.authorize()?;
    (call.check_peer)()?;
    ensure!(!call.app.is_draining(), Failure::Blocked);
    check_target(&db, call.scope, call.project, call.target, call.feature)?;
    read(&db)
}

fn latest(db: &Connection, task: &str) -> Result<Option<String>> {
    let mut query = db.prepare(
        "SELECT id,phase,status FROM attempts WHERE task_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT 1",
    )?;
    let mut rows = query.query([task])?;
    rows.next()?
        .map(|row| summary::current_attempt(db, task, row, 0))
        .transpose()
        .map(|current| current.and_then(|a| a.id))
}

fn sensitive(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    summary::private(value)
        || [
            "secret",
            "token",
            "credential",
            "authorization",
            "cookie",
            "keychain",
            "passwd",
            "private_key",
            "apikey",
            "sk-",
            "akia",
            "ssh-",
            "xox",
            "gho_",
            "-----begin",
            "://",
            "../",
            "\\",
            "/tmp/",
            "/var/",
            "/etc/",
            "/opt/",
            "/volumes/",
            ".env",
            "=/",
            ":/",
            "\"/",
            "'/",
            "(/",
            "[/",
            "-----end",
            "passphrase",
            "sessionid",
            "access_key",
        ]
        .iter()
        .any(|part| lower.contains(part))
        || value
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '+' | '='))
            .any(|word| word.len() >= 28 && word.bytes().any(|b| b.is_ascii_digit()))
        || value.contains(['\u{200b}', '\u{200e}', '\u{200f}', '\u{feff}'])
}

pub(super) fn visible_path(path: &str) -> bool {
    path.len() <= 384
        && summary::text(path)
        && !path.contains(['\n', ':', '%'])
        && !sensitive(path)
        && path.split('/').all(|part| {
            let name = part.to_ascii_lowercase();
            !name.is_empty()
                && !name.starts_with('.')
                && !name.starts_with("id_")
                && !name.contains("private")
                && !name.contains("keystore")
                && !matches!(
                    name.rsplit('.').next(),
                    Some("pem" | "key" | "env" | "p12" | "pfx" | "jks" | "der")
                )
        })
}

const HIDDEN: &str = "[Content hidden]";
pub(super) fn visible_image(text: &str) -> bool {
    !sensitive(text) && text.lines().all(|line| plain(line) != HIDDEN)
}

fn plain(line: &str) -> String {
    let line = line.trim_end_matches('\r').replace('\t', "    ");
    if line.len() > 1024
        || sensitive(&line)
        || line.contains('<')
        || (!line.trim().is_empty() && !summary::text(&line))
        || line.chars().any(char::is_control)
    {
        HIDDEN.into()
    } else {
        line
    }
}

fn excerpt_text(body: &str, limit: usize) -> String {
    if body.to_ascii_lowercase().contains("private key") || body.contains("-----BEGIN") {
        return HIDDEN.into();
    }
    let mut result = String::new();
    for line in body.lines() {
        let text = plain(line);
        if result.len() + text.len() + 1 > limit {
            result.push_str("\n[Excerpt ends]");
            break;
        }
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(&text);
    }
    result
}

const PAGE: usize = 16;

fn page(mut rows: Vec<Value>, offset: u32) -> Value {
    let more = rows.len() > PAGE;
    rows.truncate(PAGE);
    json!({"items":rows,"more":more,"offset":offset})
}

fn reports(db: &Connection, task: &str, offset: u32) -> Result<Value> {
    let Some(attempt) = latest(db, task)? else {
        return Ok(page(vec![], offset));
    };
    let mut statement = db.prepare(
        "SELECT g.role,r.outcome,substr(r.summary,1,4096),r.created_at,
         d.id,d.relative,d.sha256,length(d.content),
         g.status IN ('replaced','revoked') OR COALESCE(d.replaced,0)
         OR EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=r.id)
         OR EXISTS(SELECT 1 FROM audit_events e WHERE e.event_code='role_result.superseded' AND e.entity_id=r.id)
         OR EXISTS(SELECT 1 FROM workflow_result_bindings b WHERE b.role_result_id=r.id AND b.state IN ('superseded','changes_requested','review_changes_requested'))
         OR EXISTS(SELECT 1 FROM review_requests q WHERE q.id=json_extract(r.metadata_json,'$.review_request_id')
            AND q.attempt_id=a.id AND (q.delivery_state='superseded' OR q.candidate_hash IS NOT
             CASE q.review_kind WHEN 'plan' THEN a.plan_hash ELSE a.candidate_hash END))
         OR (d.revision IS NOT NULL AND d.revision IS NOT CASE r.outcome WHEN 'plan_ready' THEN a.plan_hash ELSE a.candidate_hash END)
         OR (r.outcome IN ('candidate_ready','plan_ready') AND EXISTS(
             SELECT 1 FROM role_results newer JOIN role_generations owner ON owner.id=newer.role_generation_id
             WHERE owner.attempt_id=a.id AND newer.outcome=r.outcome AND newer.consumed_at IS NOT NULL
               AND newer.rowid>r.rowid)),
         (SELECT group_concat(substr(e.value,1,1024),char(10)) FROM json_each(r.evidence_json) e
            WHERE e.type='text' AND e.key<3),
         length(r.summary)>4096 OR json_array_length(r.evidence_json)>3
         FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id AND s.validation_cell IS NULL
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         LEFT JOIN task_report_documents d ON d.result_id=r.id AND d.task_id=t.id AND d.project_id=t.project_id AND d.relative!=''
         WHERE a.id=?1 AND t.id=?2 ORDER BY r.rowid DESC,d.rowid DESC LIMIT ?3 OFFSET ?4")?;
    let mut rows = statement.query(params![attempt, task, PAGE + 1, offset])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let mut item = json!({"label":plain(&row.get::<_,String>(0)?),
            "status":plain(&row.get::<_,String>(1)?),"text":excerpt_text(&row.get::<_,String>(2)?,2048),
            "at":summary::millis(&row.get::<_,String>(3)?)?,"stale":row.get::<_,bool>(8)?});
        if let Some(evidence) = row.get::<_, Option<String>>(9)? {
            item["evidence"] = json!(excerpt_text(&evidence, 1024));
        }
        item["partial"] = json!(row.get::<_, bool>(10)?);
        if let Some(path) = row.get::<_, Option<String>>(5)? {
            let id: String = row.get(4)?;
            let digest: String = row.get(6)?;
            if visible_path(&path)
                && uuid::Uuid::parse_str(&id).is_ok()
                && digest.len() == 64
                && digest.bytes().all(|c| c.is_ascii_hexdigit())
            {
                item["name"] = json!(path);
                item["bytes"] = json!(row.get::<_, u64>(7)?);
                item["id"] = json!(id);
                item["digest"] = json!(digest);
            } else {
                item["name"] = json!(HIDDEN);
            }
        }
        items.push(item);
    }
    Ok(page(items, offset))
}

fn document(call: &Call<'_>, task: &str, id: String, digest: String, offset: u32) -> Result<Value> {
    ensure!(
        call.intent.is_none()
            && uuid::Uuid::parse_str(&id).is_ok()
            && digest.len() == 64
            && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        Failure::Invalid
    );
    let source = |db: &Connection| -> Result<(String, String)> {
        let attempt = latest(db, task)?.context(Failure::Replaced)?;
        let name: String = db.query_row(
            "SELECT d.relative FROM task_report_documents d JOIN role_results r ON r.id=d.result_id
             JOIN role_generations g ON g.id=r.role_generation_id JOIN sessions s ON s.id=r.session_id
             AND s.role_generation_id=g.id AND s.validation_cell IS NULL
             WHERE d.project_id=?1 AND d.task_id=?2 AND g.attempt_id=?3 AND d.id=?4 AND d.sha256=?5",
             params![call.project,task,attempt,id,digest], |r| r.get(0)).optional()?.context(Failure::Replaced)?;
        ensure!(visible_path(&name), Failure::Blocked);
        Ok((attempt, name))
    };
    let selected = select(call, source)?;
    let reply = task_reports::read(
        &call.app.store,
        task_reports::Request::Document {
            project_id: call.project.into(),
            task_id: task.into(),
            attempt_id: selected.0.clone(),
            document_id: id.clone(),
            sha256: digest.clone(),
        },
    )?;
    call.read(|db, _, _| {
        ensure!(source(db)? == selected, Failure::Replaced);
        let info = &reply["document"];
        let Some(body) = reply["content"].as_str() else {
            return Ok(json!({"notice":reply["unavailable"]}));
        };
        ensure!(
            info["id"] == id && info["attempt_id"] == selected.0 && info["sha256"] == digest,
            Failure::Replaced
        );
        if info["format"] != "markdown" || body.to_ascii_lowercase().contains("private key") {
            return Ok(json!({"notice":"restricted"}));
        }
        let items = body
            .lines()
            .skip(offset as usize)
            .take(PAGE + 1)
            .map(|s| json!({"text":plain(s)}))
            .collect();
        let mut data = page(items, offset);
        data["stale"] = info["superseded"].clone();
        data["name"] = json!(selected.1);
        Ok(data)
    })
}

const CHECK_EVIDENCE: &str = "WITH current_result AS (
            SELECT * FROM workflow_result_bindings WHERE attempt_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT 1
         ), selected AS (
            SELECT c.id,c.check_key,s.revision,s.required,c.acceptance_rows_json,c.enabled
            FROM trip_selected_checks s JOIN attempts a ON s.attempt_id=a.id AND s.revision=a.selected_checks_revision
            JOIN tasks t ON t.id=a.task_id JOIN trip_verification_checks c ON c.id=s.check_id AND c.project_id=t.project_id
            WHERE s.attempt_id=?1 AND t.id=?2 AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings WHERE attempt_id=?1 AND family='single_agent')
            UNION ALL
            SELECT c.id,c.check_key,s.revision,1,c.acceptance_rows_json,1 FROM workflow_check_selections s
            JOIN workflow_run_bindings b ON b.attempt_id=s.attempt_id AND b.family='single_agent'
            JOIN execution_verification_checks c ON c.id=s.check_id AND c.execution_config_revision_id=b.execution_config_revision_id
            WHERE s.attempt_id=?1 AND s.revision=COALESCE((SELECT selected_check_revision FROM current_result),
              (SELECT MAX(revision) FROM workflow_check_selections WHERE attempt_id=?1))
         ), latest_run AS (
            SELECT s.id,s.check_key,s.acceptance_rows_json,r.id run_id,
              s.enabled,r.status run_status,
              COALESCE(s.enabled=1 AND r.status='finished' AND r.exit_code=0 AND r.freshness_state='current'
                AND r.finished_at IS NOT NULL AND length(trim(r.inputs_hash))>0,0) passed,
              r.exit_code,r.id IS NOT NULL AND (r.candidate_hash IS NOT ?3 OR r.selected_check_revision IS NOT s.revision
              OR r.freshness_state IN ('stale','invalidated') OR r.acceptance_coverage_json IS NOT s.acceptance_rows_json
              OR EXISTS(SELECT 1 FROM freeze_intents f WHERE f.attempt_id=?1 AND f.kind='candidate'
                AND f.state='complete' AND julianday(f.updated_at)>julianday(r.created_at))
              OR EXISTS(SELECT 1 FROM current_result b WHERE b.state IN ('superseded','changes_requested','review_changes_requested')
                OR julianday(b.created_at)>julianday(r.created_at))) stale,
              s.revision,s.required,r.finished_at
            FROM selected s LEFT JOIN check_runs r ON r.rowid=(SELECT rowid FROM check_runs
              WHERE attempt_id=?1 AND check_id=s.id ORDER BY rowid DESC LIMIT 1)
         ), checked AS (
            SELECT *, CASE WHEN enabled=0 THEN 'Disabled' WHEN run_id IS NULL THEN 'Not run'
              WHEN passed THEN 'Passed' WHEN run_status='finished' AND exit_code!=0 THEN 'Failed'
              WHEN run_status IN ('finished','Passed') THEN 'Unconfirmed' ELSE run_status END status
            FROM latest_run
         )";

pub(super) fn required_checks(
    db: &Connection,
    attempt: &str,
    task: &str,
    hash: &str,
) -> Result<Vec<(String, String)>> {
    let mut statement = db.prepare(&format!("{CHECK_EVIDENCE}
        SELECT run_id,check_key,passed AND stale=0 FROM checked WHERE required=1 ORDER BY id LIMIT 33"))?;
    let mut rows = statement.query(params![attempt, task, hash])?;
    let mut checks = Vec::new();
    while let Some(row) = rows.next()? {
        ensure!(
            row.get::<_, bool>(2)? && checks.len() < 32,
            Failure::Blocked
        );
        checks.push((row.get(0)?, plain(&row.get::<_, String>(1)?)));
    }
    let count: usize = db.query_row(
        "SELECT count(*) FROM trip_selected_checks s JOIN attempts a ON a.id=s.attempt_id
         WHERE a.id=?1 AND s.revision=a.selected_checks_revision AND s.required=1",
        [attempt],
        |r| r.get(0),
    )?;
    ensure!(
        !checks.is_empty() && checks.len() == count,
        Failure::Blocked
    );
    Ok(checks)
}

fn checks(db: &Connection, task: &str, offset: u32) -> Result<Value> {
    let attempt = latest(db, task)?;
    let hash: Option<String> = db
        .query_row(
            "SELECT candidate_hash FROM attempts WHERE id=?1",
            [&attempt],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let waived = match (&attempt, &hash) {
        (Some(id), Some(hash)) => crate::workflow::progression::waived(db, id, "checks", hash)?,
        _ => false,
    };
    // A successful older run is never a substitute for the latest selection.
    let mut statement = db.prepare(&format!(
        "{CHECK_EVIDENCE}, evidence AS (
            SELECT 0 section,j.key ordinal,'Requirement '||(j.key+1) label,j.value description,
             CASE WHEN json_extract(rr.metadata_json,'$.acceptance_rows['||j.key||'].criterion')=j.value
               AND json_extract(rr.metadata_json,'$.acceptance_rows['||j.key||'].status')='met' THEN 'Reported met'
               ELSE 'No matching result' END status,
             NULL code,0 stale,NULL revision,NULL required,NULL finished
            FROM tasks t JOIN json_each(t.acceptance_criteria_json) j
            LEFT JOIN current_result b ON b.candidate_hash=?3 AND b.state NOT IN ('superseded','changes_requested','review_changes_requested')
            LEFT JOIN role_results rr ON rr.id=b.role_result_id AND rr.role_generation_id=b.role_generation_id AND rr.session_id=b.session_id
            WHERE t.id=?2
            UNION ALL
            SELECT 1,id,check_key,acceptance_rows_json,status,exit_code,stale,revision,required,finished_at
            FROM checked
            UNION ALL
            SELECT 2,-r.rowid,r.suite_name,r.acceptance_coverage_json,r.status,r.exit_code,1,
              r.selected_check_revision,NULL,r.finished_at FROM check_runs r WHERE r.attempt_id=?1
              AND NOT EXISTS(SELECT 1 FROM selected s WHERE s.id=r.check_id)
         ) SELECT label,description,status,code,stale,revision,required,finished,section FROM evidence
           ORDER BY section,ordinal LIMIT ?4 OFFSET ?5"))?;
    let mut rows = statement.query(params![attempt, task, hash, PAGE + 1, offset])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let stale = row.get::<_, bool>(4)?;
        let label = plain(&row.get::<_, String>(0)?);
        let status = plain(&row.get::<_, String>(2)?);
        let at = row
            .get::<_, Option<String>>(7)?
            .as_deref()
            .map(summary::millis)
            .transpose()?;
        items.push(json!({"label":if label.is_empty() {"Earlier check"} else {&label},
            "text":excerpt_text(&row.get::<_,String>(1)?,1024),
            "status":if stale {"Earlier evidence"} else if waived && status=="Not run" {"Skipped"} else {&status},"stale":stale,
            "code":row.get::<_,Option<i64>>(3)?,"selection":row.get::<_,Option<i64>>(5)?,
            "required":row.get::<_,Option<bool>>(6)?,"at":at,"check":row.get::<_,i64>(8)?!=0}));
    }
    let mut data = page(items, offset);
    data["waived"] = json!(waived);
    Ok(data)
}
