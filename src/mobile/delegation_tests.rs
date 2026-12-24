use super::*;
use crate::mobile::{
    access::failure,
    companion,
    companion::Target,
    companion_tests::{call, intent},
    tests::scope,
};
use crate::server::web_operation_tests::server_test_application;

#[test]
fn draft_edit_preserves_order_and_does_not_authorize_start() -> Result<()> {
    let (root, app, ..) = server_test_application();
    app.store.lock()?.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,priority,manual_order,acceptance_criteria_json,created_at,updated_at)
         VALUES('idea','project','Original','backlog',7,42,'[\"Check result\"]','2026-01-01','2026-01-01')")?;
    let mut scope = scope();
    let read = |feature: &str| {
        serde_json::from_value(json!({
            "mode":"read","project":"project","target":{"kind":"task","task":"idea"},
            "body":{"feature":feature,"payload":{"kind":"inspect"}}
        }))
    };
    assert_eq!(
        failure(companion::dispatch(&app, &scope, &|| Ok(()), read("draft")?).unwrap_err()),
        Failure::Unauthorized
    );
    scope.config.features.push(Feature::Draft);
    let draft = companion::dispatch(&app, &scope, &|| Ok(()), read("draft")?)?;
    assert_eq!(draft["value"]["editable"], true);
    assert_eq!(
        failure(companion::dispatch(&app, &scope, &|| Ok(()), read("start")?).unwrap_err()),
        Failure::Unauthorized
    );
    let write = intent(
        &scope,
        Feature::Draft,
        Target::Task {
            task: "idea".into(),
        },
    )?;
    let output = handle(
        &call(&app, &scope, &write),
        Request::Update {
            title: "Revised".into(),
            description: "Make the list searchable".into(),
        },
    )?;
    assert_eq!(output["state"], "APPLIED");
    let kept: bool = app.store.lock()?.query_row(
        "SELECT title='Revised' AND description='Make the list searchable' AND lifecycle='backlog'
          AND priority=7 AND manual_order=42 AND acceptance_criteria_json='[\"Check result\"]'
          AND NOT EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=t.id) FROM tasks t WHERE id='idea'",
        [], |r| r.get(0))?;
    assert!(kept);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn start_preview_does_not_offer_original_folder_or_an_attempted_task() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Start);
    app.store.lock()?.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('original','project','Original folder','backlog','2026-01-01','2026-01-01');
         INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,
             admission_state,workspace_mode,created_at,updated_at)
           VALUES('original','trip',1,'fixture','draft','main_checkout','2026-01-01','2026-01-01');
         UPDATE tasks SET description='Previous instructions' WHERE id='task'",
    )?;
    let preview = |task: &str| -> Result<Value> {
        companion::dispatch(
            &app,
            &scope,
            &|| Ok(()),
            serde_json::from_value(json!({
                "mode":"read","project":"project","target":{"kind":"task","task":task},
                "body":{"feature":"start","payload":{"kind":"inspect"}}
            }))?,
        )
    };
    let original = preview("original")?;
    assert_eq!(original["value"]["isolated"], false);
    assert!(original["value"].get("scope").is_none());
    let attempted = preview("task")?;
    assert!(attempted["value"].get("scope").is_none());
    assert!(attempted["value"].get("description").is_none());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn project_queue_rechecks_affected_tasks_even_without_project_version_change() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Control);
    let read = || -> Result<Value> {
        companion::dispatch(
            &app,
            &scope,
            &|| Ok(()),
            serde_json::from_value(json!({
                "mode":"read","project":"project","target":{"kind":"project"},
                "body":{"feature":"control","payload":{"kind":"inspect"}}
            }))?,
        )
    };
    let resume = |data: Value| -> Result<Value> {
        let write = intent(&scope, Feature::Control, Target::Project {})?;
        handle(
            &call(&app, &scope, &write),
            Request::SetQueue {
                paused: false,
                impact: data["value"]["impact"].as_str().unwrap().into(),
            },
        )
    };
    let before = read()?;
    assert_eq!(before["value"]["tasks"], json!([]));
    app.store.lock()?.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('waiting','project','/private/example','ready','2026-01-01','2026-01-01')",
    )?;
    assert_eq!(failure(resume(before).unwrap_err()), Failure::Replaced);
    let current = read()?;
    assert_eq!(current["value"]["tasks"][0]["title"], "Title hidden");
    assert_eq!(resume(current)?["state"], "APPLIED");
    assert_eq!(read()?["value"]["capacity"]["paused"], false);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn schedule_pause_has_a_receipt_and_cannot_launch_or_accept_execution_fields() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Schedule);
    app.store.lock()?.execute_batch(
        "INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,preflight_json,
           verification_json,source_hash,overlay_hash,configuration_hash,created_at)
           VALUES('config','project',1,'activated','{}','{}','{}','{}','source','overlay','hash','2026-01-01');
         INSERT INTO project_profile_sets VALUES('team','project','Team',1,1,NULL,'2026-01-01','2026-01-01');
         INSERT INTO project_profile_set_revisions VALUES('profile','team',1,'{}','config','hash','2026-01-01');
         INSERT INTO task_recipes VALUES('recipe','project','Weekly',1,1,NULL,'2026-01-01','2026-01-01');
         INSERT INTO task_recipe_revisions(id,recipe_id,revision,title,description,acceptance_criteria_json,
            priority,profile_revision_id,required_check_ids_json,config_revision_id,configuration_hash,
            workflow_version,workflow_hash,created_at)
           VALUES('revision','recipe',1,'Review','','[]',0,'profile','[]','config','hash','1','workflow','2026-01-01');
         INSERT INTO recipe_schedules(id,project_id,name,recipe_revision_id,cadence,anchor_utc,next_fire_utc,
            paused,version,created_at,updated_at)
           VALUES('schedule','project','Weekly','revision','weekly','2027-01-01T00:00:00Z',
            '2027-01-01T00:00:00Z',0,1,'2026-01-01','2026-01-01')")?;
    {
        let db = app.store.lock()?;
        assert_eq!(
            configurations(&db, "project", 0)?["configurations"][0]["configuration"],
            1
        );
        let templates = recipes(&db, "project", 0)?;
        let mut pin: Template =
            serde_json::from_value(templates["recipes"][0]["template"].clone())?;
        pin.verify(&db, "project")?;
        pin.version += 1;
        assert!(
            matches!(pin.verify(&db,"project"), Err(error) if error.downcast_ref::<Failure>() == Some(&Failure::Replaced))
        );
    }
    let write = intent(&scope, Feature::Schedule, Target::Project {})?;
    let mut payload = json!({"kind":"setSchedule","schedule":"schedule","version":1,"paused":true});
    let result = handle(
        &call(&app, &scope, &write),
        serde_json::from_value(payload.clone())?,
    )?;
    assert_eq!(result["state"], "APPLIED");
    assert_eq!(result["entity"], "schedule");
    payload["mode"] = json!("run_authorized_recipe");
    assert!(serde_json::from_value::<Request>(payload).is_err());
    let db = app.store.lock()?;
    let saved = schedules(&db, "project", 0)?;
    assert_eq!(saved["schedules"][0]["paused"], true);
    assert!(saved["schedules"][0]["next"].is_null());
    assert!(db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM task_start_requests)
        AND NOT EXISTS(SELECT 1 FROM recipe_schedule_authorizations)",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn resume_cannot_convert_prepare_only_into_automatic_dispatch() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Control);
    let inspect = || -> Result<Value> {
        companion::dispatch(
            &app,
            &scope,
            &|| Ok(()),
            serde_json::from_value(json!({
                "mode":"read","project":"project","target":{"kind":"task","task":"task"},
                "body":{"feature":"control","payload":{"kind":"inspect"}}
            }))?,
        )
    };
    assert_eq!(inspect()?["value"]["canPause"], true);
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET attention='paused' WHERE id='task';
         UPDATE attempts SET status='held' WHERE id='attempt'",
    )?;
    let record = |mode, operation: &str| -> Result<()> {
        let db = app.store.lock()?;
        workflow::record_workspace_dispatch_intent(
            &db,
            "attempt",
            mode,
            operation,
            "2026-01-01T00:00:00Z",
        )
    };
    record(workflow::WorkspaceDispatchIntent::PrepareOnly, "prepare")?;
    assert_eq!(inspect()?["value"]["canResume"], false);
    record(workflow::WorkspaceDispatchIntent::Automatic, "start")?;
    assert_eq!(inspect()?["value"]["canResume"], true);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn task_controls_refuse_unrelated_recovery_and_restore_hold() -> Result<()> {
    let (root, app, manager, other) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Control);
    let write = intent(
        &scope,
        Feature::Control,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let resolve = |session: String| {
        handle(
            &call(&app, &scope, &write),
            Request::Resolve {
                attempt: "attempt".into(),
                recovery: "interruption".into(),
                session,
            },
        )
    };
    {
        let db = app.store.lock()?;
        db.execute(
            "UPDATE sessions SET status='recovery_required' WHERE id=?1",
            [&manager.session_id],
        )?;
        db.execute("INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at)
           VALUES('interruption',?1,'attempt','attention_required',?2,'2026-01-01','2026-01-01')",
           params![manager.session_id,json!({"observation":"missing","launch_state":"running",
               "replacement_allowed":false,"descendant_state":"unknown_until_explicit_reconciliation"}).to_string()])?;
    }
    let preview = companion::dispatch(
        &app,
        &scope,
        &|| Ok(()),
        serde_json::from_value(json!({
            "mode":"read","project":"project","target":{"kind":"task","task":"task"},
            "body":{"feature":"control","payload":{"kind":"inspect"}}
        }))?,
    )?;
    assert_eq!(
        preview["value"]["recoveries"][0]["session"],
        manager.session_id
    );
    assert_eq!(
        failure(resolve(other.session_id).unwrap_err()),
        Failure::Replaced
    );
    app.store.lock()?.execute_batch(
        "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
        VALUES('database-restore-hold','attention_required','{}','2026-01-01','2026-01-01')",
    )?;
    assert_eq!(
        failure(resolve(manager.session_id).unwrap_err()),
        Failure::Blocked
    );
    assert!(write.existing(&app, &scope)?.is_none());
    std::fs::remove_dir_all(root)?;
    Ok(())
}
