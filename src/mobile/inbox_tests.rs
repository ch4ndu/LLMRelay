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
                    ..Default::default()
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
            assert_eq!(task["group"], "WAITING");
            assert!(task.get("changeAt").is_none());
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
    let monitor = |needs_only| {
        summary::queue(
            &app,
            &scope,
            summary::Queue {
                limit: 5,
                needs_only,
                ..Default::default()
            },
        )
    };
    let page = monitor(true)?;
    assert_eq!(page["total"], current["count"]);
    assert_eq!(page["tasks"][0]["task"], "task");
    let recover = |id, at| -> Result<Value> {
        app.store.lock()?.execute(
            "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
             VALUES(?1,'attempt','attention_required','{}',?2,?2)",
            params![id, at],
        )?;
        read(&app, &scope, count())
    };
    let first = recover("first", "2026-01-02T00:00:00Z")?;
    assert_ne!(first["episodes"], current["episodes"]);
    assert_eq!(recover("later", "2026-01-03T00:00:00Z")?, first);
    assert_eq!(
        monitor(true)?["tasks"][0]["changeAt"],
        summary::millis("2026-01-03T00:00:00Z")?
    );
    app.store
        .lock()?
        .execute("UPDATE recovery_records SET state='resolved'", [])?;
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
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='ending',attention='none' WHERE id='task';
         INSERT INTO task_ends(task_id,end_id,version,choice,phase,reason,scope_hash,review_key,updated_at)
           VALUES('task','end',1,'keep','stopping','private','scope','key','2026-01-05T00:00:00Z');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           SELECT 'peer',project_id,'peer','in_progress',created_at,updated_at FROM tasks WHERE id='task';
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           VALUES('peer','peer','peer','implementation','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           VALUES('peer','peer','attention_required','{}','2026-01-06T00:00:00Z','2026-01-06T00:00:00Z');",
    )?;
    let transition = |code, end, at| -> Result<()> {
        app.store.lock()?.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES(?1||?2,?2,'service',?1,'task','task',json_object('end_id',?2),?3)",
            params![code, end, at],
        )?;
        Ok(())
    };
    transition("task.end_requested", "end", "2026-01-05T00:00:00Z")?;
    transition("task.end_held", "unrelated", "2026-01-09T00:00:00Z")?;
    let stopping = monitor(true)?;
    assert_eq!(stopping["tasks"][0]["task"], "peer");
    assert_eq!(stopping["tasks"][1]["change"], "Ending requested");
    assert_eq!(
        stopping["tasks"][1]["changeAt"],
        summary::millis("2026-01-05T00:00:00Z")?
    );
    app.store.lock()?.execute(
        "UPDATE task_ends SET stop_started_at='2026-01-05T00:00:01Z',updated_at='2026-01-08T00:00:00Z'",
        [],
    )?;
    assert_eq!(monitor(true)?, stopping);
    app.store
        .lock()?
        .execute("UPDATE task_ends SET phase='held'", [])?;
    let unmatched = monitor(true)?;
    assert_eq!(unmatched["tasks"][1]["task"], "task");
    assert!(unmatched["tasks"][1].get("change").is_none());
    assert!(unmatched["tasks"][1].get("changeAt").is_none());
    transition("task.end_held", "end", "2026-01-07T00:00:00Z")?;
    let held = monitor(true)?;
    assert_eq!(held["needsCount"], 2);
    assert_eq!(held["total"], read(&app, &scope, count())?["count"]);
    assert_eq!(held["tasks"][0]["task"], "task");
    assert_eq!(held["tasks"][0]["next"], "OPEN_MAC");
    assert_eq!(held["tasks"][0]["change"], "Ending needs attention");
    assert_eq!(
        held["tasks"][0]["changeAt"],
        summary::millis("2026-01-07T00:00:00Z")?
    );
    transition("task.ended", "end", "2026-01-08T00:00:00Z")?;
    app.store.lock()?.execute(
        "UPDATE task_ends SET phase='ended',version=2,updated_at='2026-01-10T00:00:00Z'",
        [],
    )?;
    let ended = monitor(false)?;
    assert_eq!(ended["tasks"][1]["group"], "DONE");
    assert_eq!(ended["tasks"][1]["change"], "Task ended");
    assert_eq!(
        ended["tasks"][1]["changeAt"],
        summary::millis("2026-01-08T00:00:00Z")?
    );
    assert_eq!(ended["needsCount"], 1);
    assert!(read(&app, &scope, check())?["episode"].is_null());
    assert!(serde_json::from_value::<Request>(json!({"kind":"count","task":"other"})).is_err());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn task_pages_rank_waits_by_priority_and_keep_clear_tasks_chronological() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = crate::mobile::tests::scope();
    scope.config.features.push(Feature::History);
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='done' WHERE id='task';
         WITH RECURSIVE n(i) AS (VALUES(29) UNION ALL SELECT i-1 FROM n WHERE i>1)
         INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
         SELECT printf('tie%02d',i),'project','Tie','in_progress','paused',
                '2024-01-01T00:00:00Z','2024-01-01T00:00:00Z' FROM n;",
    )?;
    app.store.lock()?.execute(
        "WITH extra(id,lifecycle,attention,priority,updated) AS (VALUES
            ('old-high','in_progress','paused',7,'2023-01-01T00:00:00Z'),
            ('z-new','in_progress','paused',0,'2025-01-01T00:00:00Z'),
            ('low','in_progress','paused',?1,'2026-01-01T00:00:00Z'),
            ('blocked','in_progress','needs_input',?2,'2026-01-01T00:00:00Z'),
            ('done-high','done','none',1,'2025-01-01T00:00:00Z'))
         INSERT INTO tasks(id,project_id,title,lifecycle,attention,priority,created_at,updated_at)
         SELECT id,'project',id,lifecycle,attention,priority,updated,updated FROM extra",
        params![i64::MIN, i64::MAX],
    )?;
    let first = read(
        &app,
        &scope,
        json!({"kind":"tasks","offset":0,"boundary":""}),
    )?;
    assert_eq!(first["total"], 35);
    let rows = first["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 30);
    assert_eq!(rows[0]["task"], "old-high");
    assert!(rows[0].get("priority").is_none());
    assert_eq!(rows[1]["task"], "z-new");
    for i in 1usize..=28 {
        assert_eq!(rows[i + 1]["task"], format!("tie{i:02}"));
    }
    let next = || json!({"kind":"tasks","offset":30,"boundary":first["boundary"]});
    let second = read(&app, &scope, next())?;
    assert_eq!(second["rows"][0]["task"], "tie29");
    assert_eq!(second["rows"][1]["task"], "low");
    assert_eq!(second["rows"][2]["task"], "blocked");
    assert_eq!(second["rows"][3]["task"], "task");
    assert_eq!(second["rows"][4]["task"], "done-high");

    app.store
        .lock()?
        .execute("UPDATE tasks SET priority=?1 WHERE id='low'", [i64::MAX])?;
    assert_eq!(
        failure(read(&app, &scope, next()).unwrap_err()),
        Failure::Replaced
    );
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
    let needs = || {
        summary::queue(
            &app,
            &scope,
            summary::Queue {
                limit: 1,
                needs_only: true,
                ..Default::default()
            },
        )
    };
    app.store.lock()?.execute_batch(
        "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
         VALUES('result','attempt','accepted','base','candidate','{}',1,'2026-01-01T00:00:00Z');
         UPDATE attempts SET phase='awaiting_human_review',accepted_snapshot_id='result',
           candidate_hash='candidate' WHERE id='attempt';
         INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,scope_hash,state,created_at)
         VALUES('limited','task',1,'attempt','attempt','/private/folder','scope','active','2026-01-01T00:00:00Z');
         UPDATE tasks SET lifecycle='awaiting_review',attention='needs_human_review' WHERE id='task';",
    )?;
    let ordinary = needs()?;
    assert_eq!(ordinary["tasks"][0]["next"], "REVIEW_RESULT");
    assert!(ordinary["tasks"][0].get("access").is_none());
    app.store.lock()?.execute_batch(
        "INSERT INTO task_access_terms(grant_id,terms_version,choices_json,request_hash)
         VALUES('limited',3,'{}',printf('%064d',0));
         INSERT INTO task_local_acceptance(grant_id,task_id,reserved_attempt,task_version,disposition)
         SELECT 'limited',id,'attempt',version,'reserved' FROM tasks WHERE id='task';
         UPDATE task_local_acceptance SET disposition='retired';
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,
           old_version,new_version,detail_json,created_at)
         SELECT 'refused','refused','service','task_access.local_declined','task',id,version,version,
           json_object('stage','decision','reason','files','message','private','grant_id','limited',
             'attempt_id','attempt','snapshot_id','result','candidate_hash','candidate'),
           '2026-02-01T00:00:00Z' FROM tasks WHERE id='task';",
    )?;
    let declined = needs()?;
    let task = &declined["tasks"][0];
    assert_eq!(declined["needsCount"], ordinary["needsCount"]);
    assert_eq!(task["access"], "DECLINED");
    assert_eq!(task["accessReason"], "CHANGED");
    assert_eq!(task["next"], "REVIEW_RESULT");
    assert_eq!(task["change"], "Local acceptance declined");
    let events = read(&app, &scope, history("task"))?.to_string();
    assert!(events.contains("Local acceptance declined"));
    for reply in [declined.to_string(), events] {
        assert!(!reply.contains("limited") && !reply.contains("private"));
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}
