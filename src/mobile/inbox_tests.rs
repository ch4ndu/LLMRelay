use super::*;
use crate::mobile::access::{failure, Scope};
use crate::mobile::companion::dispatch;
use crate::operations::Application;
use crate::server::web_operation_tests::server_test_application;

fn read(app: &Application, scope: &Scope, payload: Value) -> Result<Value> {
    let input = serde_json::from_value(json!({
        "mode":"read", "project":"project", "target":{"kind":"project"},
        "body":{"feature":"history","payload":payload}
    }))?;
    Ok(dispatch(app, scope, &|| Ok(()), input)?["value"].take())
}

#[test]
fn fresh_plan_hides_only_the_returned_attempt_from_current_waits() -> Result<()> {
    for phase in [
        "awaiting_plan_approval",
        "awaiting_implementation_authorization",
    ] {
        let (root, app, ..) = server_test_application();
        let mut scope = crate::mobile::tests::scope();
        scope
            .config
            .features
            .extend([Feature::History, Feature::Control, Feature::Review]);
        let inspect = |feature: &str, payload: Value| -> Result<Value> {
            let request = serde_json::from_value(json!({
                "mode":"read","project":"project","target":{"kind":"task","task":"task"},
                "body":{"feature":feature,"payload":payload}
            }))?;
            Ok(dispatch(&app, &scope, &|| Ok(()), request)?["value"].take())
        };
        let queue = |needs_only| {
            summary::queue(
                &app,
                &scope,
                summary::Queue {
                    offset: 0,
                    limit: 1,
                    needs_only,
                },
            )
        };
        let check = || read(&app, &scope, json!({"kind":"check","task":"task"}));
        let count = || read(&app, &scope, json!({"kind":"count"}));
        let tasks = || {
            read(
                &app,
                &scope,
                json!({"kind":"tasks","offset":0,"boundary":""}),
            )
        };
        app.store
            .lock()?
            .execute("UPDATE attempts SET phase=?1", [phase])?;
        let episode = check()?["episode"].take();
        assert!(episode.is_string());
        assert_eq!(queue(true)?["needsCount"], 1);
        app.store.lock()?.execute_batch(
            "INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,
                admission_state,created_at,updated_at)
             SELECT id,'trip',1,'selection','draft',created_at,updated_at FROM tasks;
             UPDATE attempts SET status='cancelled',updated_at='2026-02-01T00:00:00Z';
             UPDATE tasks SET lifecycle='backlog',attention='none';",
        )?;
        assert_eq!(queue(false)?["tasks"][0]["attempt"], "attempt");
        app.store.lock()?.execute_batch(
            "INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
             SELECT 'fresh',task_id,id,'fresh_plan','planning','{}',updated_at FROM attempts;",
        )?;
        for lifecycle in ["backlog", "ready"] {
            app.store
                .lock()?
                .execute("UPDATE tasks SET lifecycle=?1", [lifecycle])?;
            let page = queue(false)?;
            let task = &page["tasks"][0];
            assert_eq!(task["phase"], lifecycle);
            assert!(task["attempt"].is_null() && task["progress"].is_null());
            assert_eq!(task["updatedAt"], summary::millis("2026-01-01T00:00:00Z")?);
            assert_eq!(queue(true)?["total"], 0);
            assert_eq!(count()?["count"], 0);
            assert!(check()?["episode"].is_null());
            assert_eq!(tasks()?["rows"][0]["attempts"], 1);
            let control = inspect("control", json!({"kind":"inspect"}))?;
            assert!(control["attempt"].is_null() && control["phase"].is_null());
            assert_eq!(control["canPause"], false);
            assert_eq!(control["canResume"], false);
            assert_eq!(
                inspect("review", json!({"kind":"reports","offset":0}))?["items"],
                json!([])
            );
            assert_eq!(
                inspect(
                    "review",
                    json!({"kind":"files","revision":"","prior":"",
                "search":"","offset":0})
                )?["notice"],
                "missing"
            );
        }
        app.store.lock()?.execute_batch(
            "UPDATE tasks SET lifecycle='in_progress';
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
             VALUES('child','task','new-context','planning','base',1,'running','2026-03-01T00:00:00Z','2026-03-01T00:00:00Z');",
        )?;
        assert_eq!(queue(false)?["tasks"][0]["attempt"], "child");
        assert_eq!(tasks()?["rows"][0]["attempts"], 2);
        assert_eq!(count()?["count"], 0);
        app.store
            .lock()?
            .execute("UPDATE attempts SET phase=?1 WHERE id='child'", [phase])?;
        let replacement = check()?["episode"].take();
        assert!(replacement.is_string());
        assert_ne!(replacement, episode);
        assert_eq!(count()?["count"], 1);
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[test]
fn scoped_waits_require_history_and_recheck_the_episode() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = crate::mobile::tests::scope();
    let count = || json!({"kind":"count"});
    assert_eq!(
        failure(read(&app, &scope, count()).unwrap_err()),
        Failure::Unauthorized
    );
    scope.config.features.push(Feature::History);
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET attention='paused' WHERE id='task';
         INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         SELECT 'hidden','hidden','/tmp/hidden','hidden',base_revision,created_at,updated_at FROM projects WHERE id='project';
         INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
         SELECT 'other','hidden','private','in_progress','paused',created_at,updated_at FROM tasks WHERE id='task';
         INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
         SELECT 'probe','project','private','validation','paused',created_at,updated_at FROM tasks WHERE id='task';
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         SELECT id,id,'human','human.command.applied','task',id,'{\"state\":\"accepted\"}',created_at
           FROM tasks WHERE id IN ('other','probe');",
    )?;
    let current = read(&app, &scope, count())?;
    assert_eq!(current["count"], 1);
    let journal = read(
        &app,
        &scope,
        json!({
            "kind":"journal","filter":{"kind":"project"},"offset":0,"boundary":""
        }),
    )?;
    assert_eq!(journal["total"], 1);
    assert_eq!(journal["rows"][0]["outcome"], "Attempt created");
    let check = || json!({"kind":"check","task":"task"});
    let status = read(&app, &scope, check())?;
    assert_eq!(current["episodes"][0], status["episode"]);
    assert!(status["episode"].as_str().is_some_and(|s| s.len() == 64));
    assert_eq!(
        read(&app, &scope, json!({"kind":"check","task":"other"}))?["visible"],
        false
    );
    app.store
        .lock()?
        .execute("UPDATE tasks SET lifecycle='done' WHERE id='task'", [])?;
    assert_eq!(
        read(&app, &scope, check())?,
        json!({"visible":true,"episode":null})
    );
    assert_eq!(read(&app, &scope, count())?["count"], 0);
    assert!(serde_json::from_value::<Request>(json!({"kind":"count","task":"other"})).is_err());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn prior_attempt_changes_break_the_page_boundary_and_history_masks_detail() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = crate::mobile::tests::scope();
    scope.config.features.push(Feature::History);
    app.store.lock()?.execute_batch(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
         VALUES('prior','task','previous','planning','base',1,'failed','2025-01-01T00:00:00Z','2025-01-02T00:00:00Z');
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('decision','op','human','human.command.applied','attempt','prior',
             '{\"state\":\"plan_approved\",\"message\":\"private\"}','2025-01-01T03:00:00Z');
         WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<30)
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         SELECT 'draft'||i,'project','draft','backlog','2024-01-01T00:00:00Z','2024-01-01T00:00:00Z' FROM n;",
    )?;
    let first = read(
        &app,
        &scope,
        json!({"kind":"tasks","offset":0,"boundary":""}),
    )?;
    assert_eq!(first["total"], 31);
    assert_eq!(first["rows"][0]["attempts"], 2);
    let next = || json!({"kind":"tasks","offset":30,"boundary":first["boundary"]});
    assert_eq!(read(&app, &scope, next())?["rows"][0]["attempts"], 0);
    app.store.lock()?.execute(
        "UPDATE attempts SET status='cancelled' WHERE id='prior'",
        [],
    )?;
    assert_eq!(
        failure(read(&app, &scope, next()).unwrap_err()),
        Failure::Replaced
    );
    let history = |task| json!({"kind":"journal","filter":{"kind":"task","task":task},"offset":0,"boundary":""});
    let events = read(&app, &scope, history("task"))?;
    let serialized = events.to_string();
    assert!(serialized.contains("Plan approved") && serialized.contains("Attempt cancelled"));
    assert!(!serialized.contains("private"));
    assert_eq!(read(&app, &scope, history("draft1"))?["total"], 0);
    assert_eq!(
        failure(read(&app, &scope, history("other")).unwrap_err()),
        Failure::Replaced
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}
