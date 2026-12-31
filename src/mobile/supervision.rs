use super::{capacity, summary, Call, Failure, HumanCommand, Marker, Request};
use crate::workflow;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(super) fn handle(call: &Call<'_>, request: Request) -> Result<Value> {
    match (call.target.task(), request) {
        (None, Request::Inspect {}) => call.read(|db, _, _| queue(db, call.project)),
        (Some(task), Request::Inspect {}) => call.read(|db, _, _| {
            task_state(
                db,
                &call.app.store.compatibility_bundles,
                call.project,
                task,
            )
        }),
        (None, Request::SetQueue { paused, impact }) => {
            let intent = call.write()?;
            let command = HumanCommand::SetQueuePaused {
                operation_id: intent.id.clone(),
                project_id: call.project.into(),
                expected_version: intent.project_version,
                paused,
            };
            call.command(command, |tx| {
                let current = queue(tx, call.project)?;
                ensure!(
                    current["impact"].as_str() == Some(impact.as_str())
                        && current["capacity"]["paused"].as_bool() == Some(!paused),
                    Failure::Replaced
                );
                Ok(Marker::Checked)
            })
        }
        (Some(task), Request::Pause { attempt }) => control(call, task, attempt, true),
        (Some(task), Request::Resume { attempt }) => control(call, task, attempt, false),
        (
            Some(task),
            Request::Resolve {
                attempt,
                recovery,
                session,
            },
        ) => {
            ensure!(
                [&attempt, &recovery, &session]
                    .iter()
                    .all(|s| summary::id(s)),
                Failure::Invalid
            );
            let intent = call.write()?;
            let verify = |db: &Connection| -> Result<Marker> {
                let current = task_state(
                    db,
                    &call.app.store.compatibility_bundles,
                    call.project,
                    task,
                )?;
                ensure!(
                    current["attempt"] == attempt
                        && current["recoveries"].as_array().is_some_and(|rows| rows
                            .iter()
                            .any(|r| r["session"] == session && r["recovery"] == recovery)),
                    Failure::Replaced
                );
                workflow::validate_recovery_identity(
                    db,
                    &recovery,
                    task,
                    &attempt,
                    Some(&session),
                )?;
                Ok(Marker::Checked)
            };
            // Reject an unrelated session before workflow process verification.
            {
                let db = call.app.store.lock()?;
                let _grant = intent.admit(call.app, call.scope, &db)?;
                verify(&db)?;
            }
            let command = HumanCommand::ResolveRecovery {
                operation_id: intent.id.clone(),
                task_id: task.into(),
                expected_version: intent.version,
                attempt_id: attempt.clone(),
                recovery_id: recovery.clone(),
                session_id: Some(session.clone()),
                decision: "confirm_quiescent".into(),
                evidence: "Phone requested Mac verification of this interrupted session.".into(),
            };
            call.command(command, |tx| verify(tx))
        }
        _ => Err(Failure::Invalid.into()),
    }
}

fn control(call: &Call<'_>, task: &str, attempt: String, pause: bool) -> Result<Value> {
    ensure!(summary::id(&attempt), Failure::Invalid);
    let intent = call.write()?;
    let command = HumanCommand::Control {
        operation_id: intent.id.clone(),
        task_id: task.into(),
        expected_version: intent.version,
        action: if pause {
            "pause_after_role"
        } else {
            "continue"
        }
        .into(),
        payload: json!({}),
    };
    call.command(command, |tx| {
        let current = task_state(
            tx,
            &call.app.store.compatibility_bundles,
            call.project,
            task,
        )?;
        ensure!(
            current["attempt"] == attempt
                && current[if pause { "canPause" } else { "canResume" }] == true,
            Failure::Replaced
        );
        Ok(Marker::Checked)
    })
}

fn queue(db: &Connection, project: &str) -> Result<Value> {
    // Explicit starts, Run next and task-specific grants bypass the automatic queue switch.
    let mut statement = db.prepare(&format!(
        "SELECT t.id,substr(t.title,1,513),t.version,
            COALESCE((SELECT workspace_mode FROM task_workflow_selections WHERE task_id=t.id),'isolated_worktree')
         {} AND t.lifecycle='ready' AND t.attention!='run_next_requested'
           AND NOT EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=t.id AND state IN ('queued','active'))
         ORDER BY t.priority DESC,t.manual_order,t.created_at,t.rowid LIMIT 101",summary::TASKS))?;
    let mut rows = statement.query(params![
        json!([project]).to_string(),
        Option::<String>::None
    ])?;
    let mut tasks = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        ensure!(summary::id(&id), Failure::Blocked);
        tasks.push(
            json!({"task":id,"title":summary::title(row.get(1)?),"version":row.get::<_,i64>(2)?,
            "isolated":row.get::<_,String>(3)? == "isolated_worktree"}),
        );
    }
    let capacity = capacity(db, project)?;
    let impact = if tasks.len() <= 100 && !workflow::start::restore_held(db)? {
        Some(crate::store::json_hash(&(project, &capacity, &tasks))?)
    } else {
        None
    };
    let more = tasks.len() > 100;
    tasks.truncate(100);
    Ok(super::present(
        json!({"capacity":capacity,"tasks":tasks,"impact":impact,"more":more}),
    ))
}

fn recoveries(db: &Connection, attempt: &str) -> Result<Vec<Value>> {
    let mut query = db.prepare(
        "SELECT r.id,s.id,g.role,g.generation FROM recovery_records r
         JOIN sessions s ON s.id=r.session_id AND s.validation_cell IS NULL
         JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=r.attempt_id AND g.provider=s.provider
         WHERE r.attempt_id=?1 AND r.state='attention_required' AND s.status IN ('recovery_required','exited')
           AND COALESCE(json_extract(r.detail_json,'$.kind'),'prior_boot_process')='prior_boot_process'
           AND json_extract(r.detail_json,'$.launch_state') IS NOT NULL
           AND json_extract(r.detail_json,'$.observation') IS NOT NULL
           AND json_extract(r.detail_json,'$.replacement_allowed')=0
           AND json_extract(r.detail_json,'$.descendant_state')='unknown_until_explicit_reconciliation'
           AND NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=g.attempt_id
             AND newer.role=g.role AND newer.lane_id=g.lane_id AND newer.generation>g.generation)
         ORDER BY r.created_at DESC,r.rowid DESC LIMIT 16")?;
    let mut rows = query.query([attempt])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let recovery: String = row.get(0)?;
        let session: String = row.get(1)?;
        ensure!(
            summary::id(&recovery) && summary::id(&session),
            Failure::Blocked
        );
        items.push(
            json!({"recovery":recovery,"session":session,"role":summary::title(row.get(2)?),
            "generation":row.get::<_,i64>(3)?}),
        );
    }
    Ok(items)
}

fn task_state(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    project: &str,
    task: &str,
) -> Result<Value> {
    let mut query = db.prepare(&format!(
        "SELECT substr(t.title,1,513),t.lifecycle,t.attention,a.id,a.phase,a.status,ending.task_id IS NOT NULL,
          EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=t.id),
          EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND state IN ('requested','draining','applying')),
          EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required'),
          EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=a.id AND state NOT IN ('completed','cancelled'))
          {}",summary::TASKS))?;
    let mut rows = query.query(params![json!([project]).to_string(), task])?;
    let row = rows.next()?.context(Failure::Replaced)?;
    let lifecycle: String = row.get(1)?;
    let attention: String = row.get(2)?;
    let summary::CurrentAttempt {
        id: attempt,
        phase,
        status,
    } = summary::current_attempt(db, task, row, 3)?;
    let pending = attempt.is_some() && row.get::<_, bool>(8)?;
    let recovery = attempt.is_some() && row.get::<_, bool>(9)?;
    let isolated = workflow::checkout_authorization_problem(db, task)?.is_none();
    let mut can_pause = false;
    let mut can_resume = false;
    let mut resolutions = Vec::new();
    let mut tokens: Option<i64> = None;
    if let Some(id) = attempt.as_deref() {
        ensure!(summary::id(id), Failure::Blocked);
        tokens = db.query_row(
            "SELECT CASE WHEN max(o.invalid OR json_array_length(o.conflict_owners_json)>0)=0
                      THEN sum(o.total_tokens) END
             FROM codex_usage_observations o JOIN sessions s ON s.id=o.session_id
               AND s.validation_cell IS NULL AND s.provider='codex' AND s.transcript_epoch=o.transcript_epoch
             JOIN role_generations g ON g.id=s.role_generation_id AND g.id=o.role_generation_id
               AND g.attempt_id=o.attempt_id AND g.provider=s.provider
             WHERE o.task_id=?1 AND o.attempt_id=?2", params![task,id], |r| r.get(0))?;
        let allowed = lifecycle == "in_progress"
            && !row.get::<_, bool>(6)?
            && !row.get::<_, bool>(10)?
            && !workflow::start::restore_held(db)?
            && workflow::task_execution_retirement_problem(db, task)?.is_none();
        if allowed && recovery && matches!(status.as_deref(), Some("needs_recovery" | "running")) {
            resolutions = recoveries(db, id)?;
        } else if allowed && !pending && !recovery {
            let controls = workflow::ordinary_control_policy(db, bundles, task, Some(id))?;
            can_pause = status.as_deref() == Some("running")
                && attention == "none"
                && controls.iter().any(|action| action == "pause_after_role");
            // Continue can also release Prepare only. Only resume existing dispatch authority.
            can_resume = isolated
                && status.as_deref() == Some("held")
                && attention == "paused"
                && controls.iter().any(|action| action == "continue")
                && workflow::workspace_automatic_dispatch_allowed(db, id)?;
        }
    }
    Ok(super::present(
        json!({"capacity":capacity(db,project)?,"title":summary::title(row.get(0)?),"lifecycle":summary::title(lifecycle),
        "attention":summary::title(attention),"attempt":attempt,"status":status.map(summary::title),
        "phase":phase.map(summary::title),"startPending":row.get::<_,bool>(7)?,
        "controlPending":pending,"needsRecovery":recovery,"recoveries":resolutions,"tokens":tokens,
        "isolated":isolated,
        "canPause":can_pause,"canResume":can_resume}),
    ))
}
