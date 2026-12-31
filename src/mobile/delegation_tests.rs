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
    {
        let db = app.store.lock()?;
        assert!(start_text_visible(&db, "original")?);
        db.execute(
            "UPDATE tasks SET acceptance_criteria_json=json_array('password') WHERE id='original'",
            [],
        )?;
        assert!(!start_text_visible(&db, "original")?);
    }
    assert!(preview("original")?["value"].get("finish").is_none());
    let attempted = preview("task")?;
    assert!(attempted["value"].get("scope").is_none());
    assert!(attempted["value"].get("description").is_none());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn selected_start_rejects_an_advanced_saved_branch_without_pinning_the_scheduler() -> Result<()> {
    use crate::domain::{
        DecisionUse, KnowledgeConsumer, KnowledgeDraftBody, KnowledgeMutation,
        KnowledgeMutationRequest, KnowledgePreviewRequest, KnowledgeSelection,
        KnowledgeSourceSelector, KnowledgeUserActor,
    };
    use crate::knowledge::{
        knowledge_preview_in, task_knowledge_input_in, TaskKnowledgeConfirmation,
    };
    use crate::snapshot::gitlink_tests::git;
    use crate::workspace::{branch, reservation};

    let (root, app, ..) = server_test_application();
    let repo = root.canonicalize()?.join("source");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "-q", "-b", "main"]);
    for key in ["user.name", "user.email"] {
        let value = git(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
            &["config", key],
        );
        git(&repo, &["config", key, &value]);
    }
    let advance = |message: &str| {
        git(
            &repo,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                message,
            ],
        );
        assert_eq!(git(&repo, &["log", "-1", "--format=%B"]), message);
    };
    advance("Create the original baseline");
    let source = crate::workspace::inspect_for_registration(&repo)?;
    let mut db = app.store.admission_connection()?;
    db.execute("UPDATE projects SET repository_path=?1,repository_identity=?2,base_revision=?3 WHERE id='project'",
        params![repo.to_str(), source.identity, source.head])?;
    branch::register(&db, "project", branch::registration_input(&source)?)?;
    db.execute(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
        VALUES('draft','project','Review','backlog','now','now')",
        [],
    )?;
    let tx = db.transaction()?;
    reservation::queue(&tx, "draft")?;
    tx.commit()?;
    let before = workflow::delegation::review_start(&db, "draft", 1)?;
    assert_eq!(before.starting_branch, "main");
    assert_eq!(before.starting_commit, source.head);
    assert_eq!(before.task_branch, branch::task_name("draft"));
    let queued = workflow::task_access::start_scope_hash(&db, "draft", 2)?;
    advance("Advance the reviewed branch");
    let mut current = workflow::delegation::review_start(&db, "draft", 1)?;
    assert_ne!(current.starting_commit, before.starting_commit);
    assert_eq!(
        failure(workflow::mobile::confirm_start(&current, &before.scope).unwrap_err()),
        Failure::Replaced
    );
    workflow::mobile::confirm_start(&current, &current.scope)?;
    assert_eq!(
        workflow::task_access::start_scope_hash(&db, "draft", 2)?,
        queued
    );
    let mut monitor = scope();
    monitor.config.features = vec![Feature::Monitor];
    let refused = companion::dispatch(
        &app,
        &monitor,
        &|| Ok(()),
        serde_json::from_value(json!({
            "mode":"read","project":"project","target":{"kind":"task","task":"draft"},
            "body":{"feature":"start","payload":{"kind":"inspect"}}
        }))?,
    );
    assert_eq!(failure(refused.unwrap_err()), Failure::Unauthorized);
    let mutate = |operation: &str, mutation| {
        app.store.knowledge_mutate(
            &KnowledgeUserActor {
                user_id: "user".into(),
            },
            &KnowledgeMutationRequest {
                operation_id: operation.into(),
                project_id: "project".into(),
                mutation,
            },
        )
    };
    let note = mutate(
        "note",
        KnowledgeMutation::Draft {
            entry_id: None,
            expected_version: None,
            body: KnowledgeDraftBody {
                title: "Storage".into(),
                statement: "Keep state in SQLite".into(),
                category: "design".into(),
                tags: vec![],
                sources: vec![KnowledgeSourceSelector::UserAssertion],
            },
        },
    )?;
    let note = mutate(
        "approve",
        KnowledgeMutation::Approve {
            entry_id: note.id.clone(),
            expected_version: note.version,
            revision_id: note.latest_draft_id.clone().context("draft")?,
            replaces_revision_id: None,
        },
    )?;
    let revision = note.approved_revision_id.clone().context("revision")?;
    let observation = app
        .store
        .knowledge_freshness("project", &note.id, &revision)?;
    let mut request = KnowledgePreviewRequest {
        project_id: "project".into(),
        consumer: KnowledgeConsumer::Task {
            task_id: "draft".into(),
            parent_attempt_id: None,
            continuation: None,
            parent_binding_id: None,
        },
        expected_consumer_version: 1,
        user_text: task_knowledge_input_in(&db, "draft")?,
        selection: vec![KnowledgeSelection {
            decision: DecisionUse::Ordinary,
            entry_id: note.id,
            revision_id: revision,
            expected_entry_version: note.version,
            observation_fingerprint: observation.fingerprint,
            acknowledged_warning: false,
        }],
    };
    let mut record = |decision| -> Result<String> {
        request.selection[0].decision = decision;
        Ok(serde_json::to_string(&TaskKnowledgeConfirmation {
            preview_fingerprint: app.store.knowledge_preview(&request)?.fingerprint,
            request: request.clone(),
        })?)
    };
    let ordinary = record(DecisionUse::Ordinary)?;
    let marked = record(DecisionUse::V1)?;
    let mut stale = vec![current.scope.clone()];
    for (selected, version) in [(Some(&ordinary), 1), (Some(&marked), 1), (None, 2)] {
        let tx = db.transaction()?;
        if let Some(selected) = selected {
            tx.execute(
                "UPDATE tasks SET knowledge_selection_json=?1 WHERE id='draft'",
                [selected],
            )?;
            let saved: String = tx.query_row(
                "SELECT knowledge_selection_json FROM tasks WHERE id='draft'",
                [],
                |row| row.get(0),
            )?;
            let saved: TaskKnowledgeConfirmation = serde_json::from_str(&saved)?;
            assert_eq!(
                knowledge_preview_in(&tx, &saved.request)?.fingerprint,
                saved.preview_fingerprint
            );
        } else {
            tx.execute("UPDATE tasks SET version=version+1 WHERE id='draft'", [])?;
        }
        let saved: i64 = tx.query_row("SELECT version FROM tasks WHERE id='draft'", [], |row| {
            row.get(0)
        })?;
        assert_eq!(saved, version);
        let changed = workflow::delegation::review_start(&tx, "draft", saved)?;
        assert_eq!(changed.starting_branch, current.starting_branch);
        assert_eq!(changed.starting_commit, current.starting_commit);
        assert_eq!(changed.task_branch, current.task_branch);
        for scope in &stale {
            assert_eq!(
                failure(workflow::mobile::confirm_start(&changed, scope).unwrap_err()),
                Failure::Replaced
            );
        }
        workflow::mobile::confirm_start(&changed, &changed.scope)?;
        stale.push(changed.scope);
        tx.rollback()?;
    }
    let confirmed = &current.starting_commit;
    let tx = db.transaction()?;
    let queue = reservation::prepare_reviewed_start(&tx, "draft")?;
    let reviewed = queue.scope()?;
    assert_eq!(
        queue.persist(&tx, &app.store.compatibility_bundles, "draft")?,
        "main"
    );
    tx.commit()?;
    assert_eq!(reservation::scope(&db, "draft", true)?.0, reviewed);
    assert!(db.query_row(
        "SELECT p.reviewed_base=?1 AND b.selected_tip=?1 AND b.branch=p.branch
            AND p.explicit_review=0 AND p.reserved_base IS NULL
         FROM task_workspace_plans p JOIN task_starting_branches b USING(task_id)
         WHERE p.task_id='draft'",
        [confirmed],
        |row| row.get::<_, bool>(0),
    )?);
    let admitted = workflow::task_access::start_scope_hash(&db, "draft", 2)?;
    assert_ne!(admitted, queued);
    assert_eq!(
        workflow::delegation::review_start(&db, "draft", 1)?.scope,
        current.scope
    );

    let assert_history_hold = || {
        let error = reservation::selected_base(&db, "draft").unwrap_err();
        assert!(
            error.to_string().contains("branch or history changed"),
            "{error:#}"
        );
    };
    git(
        &repo,
        &["update-ref", "refs/heads/main", &source.head, confirmed],
    );
    assert_history_hold();
    advance("Create a sibling without the confirmed commit");
    assert_history_hold();
    git(&repo, &["update-ref", "refs/heads/main", confirmed]);
    advance("Advance beyond the confirmed commit");
    let descendant = crate::workspace::head(&repo)?;
    assert_eq!(
        workflow::task_access::start_scope_hash(&db, "draft", 2)?,
        admitted
    );
    let tx = db.transaction()?;
    assert_eq!(reservation::reserve(&tx, "draft", &descendant)?, descendant);
    tx.commit()?;
    assert!(reservation::prepare_reviewed_start(&db, "draft").is_err());
    let tx = db.transaction()?;
    tx.execute(
        "UPDATE tasks SET lifecycle='in_progress' WHERE id='draft'",
        [],
    )?;
    assert_eq!(reservation::selected_base(&tx, "draft")?, Some(descendant));
    tx.rollback()?;
    current.starting_branch = "feature/password".into();
    assert!(!workflow::mobile::visible_start(&current));
    assert_eq!(
        failure(workflow::mobile::confirm_start(&current, &current.scope).unwrap_err()),
        Failure::Replaced
    );

    // Seed only the accepted dependency boundary. No merge receipt is supplied:
    // live admission must still demand it, while a pending Start compares stored inputs.
    db.execute_batch(
        "UPDATE tasks SET lifecycle='done' WHERE id='task';
         UPDATE attempts SET status='done',human_acceptance_at='now',accepted_snapshot_id='accepted'
            WHERE id='attempt';
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
            SELECT 'w','attempt',repository_identity,repository_path,base_revision,base_revision,'{}','ready','now','now'
            FROM projects WHERE id='project';
         INSERT INTO delivery_workspaces(workspace_id,generation) VALUES('w','generation');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES
            ('pending','project','Pending','ready','now','now'),('other','project','Other','ready','now','now');",
    )?;
    let manifest = crate::snapshot::SnapshotManifest {
        schema: 2,
        original_base: source.head.clone(),
        snapshot_base: source.head.clone(),
        candidate_head: source.head.clone(),
        repository_identity: source.identity.clone(),
        entries: vec![],
        total_bytes: 0,
        baseline_snapshot_id: None,
        task_changed_paths: vec![],
    };
    let digest = crate::store::json_hash(&manifest)?;
    db.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,workspace_id)
        VALUES('accepted','attempt','accepted',?1,?2,?3,1,'now','w')",
        params![source.head, digest, serde_json::to_string(&manifest)?])?;
    let tx = db.transaction()?;
    reservation::queue(&tx, "pending")?;
    tx.commit()?;
    let independent = workflow::task_access::start_scope_hash(&db, "pending", 1)?;
    db.execute("INSERT INTO task_dependencies(task_id,depends_on_task_id,integration_commit,integration_manifest_hash,created_at)
        VALUES('pending','task',?1,?2,'now')", params![source.head, digest])?;
    assert!(crate::delivery::dependencies::required(&db, "pending")?);
    let error = workflow::delegation::review_start(&db, "pending", 1)
        .err()
        .expect("live preview requires merge evidence");
    assert!(
        error
            .to_string()
            .contains("Confirm integration of the accepted dependency"),
        "{error:#}"
    );
    let hash = workflow::task_access::start_scope_hash(&db, "pending", 1)?;
    assert_ne!(independent, hash);
    db.execute(
        "INSERT INTO task_start_requests(task_id,start_id,version,branch,scope_hash)
        VALUES('pending','selected',1,'main',?1)",
        [&hash],
    )?;
    git(&repo, &["update-ref", "refs/heads/main", confirmed]);
    assert_eq!(
        workflow::task_access::start_scope_hash(&db, "pending", 1)?,
        hash
    );
    let state = workflow::state(&app.store)?;
    assert!(state.start_requests.iter().any(|s| s.task_id == "pending"));
    assert!(state
        .decisions
        .iter()
        .any(|d| d.subject.task_id.as_deref() == Some("other")
            && d.reason_code == "scheduler.queue_paused"));
    let outcome = app.scheduler.claim_next_with_decision()?;
    assert!(outcome.plan.is_none());
    let decision = outcome.decision.unwrap();
    assert_eq!(decision.subject.task_id.as_deref(), Some("pending"));
    assert_eq!(decision.reason_code, "scheduler.start_baseline_stale");
    assert!(decision
        .primary_blocker
        .unwrap()
        .message
        .unwrap()
        .contains("branch or history changed"));
    assert!(db.query_row("SELECT lifecycle='backlog' AND attention='needs_input'
        AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id='pending') FROM tasks WHERE id='pending'",
        [], |row| row.get::<_, bool>(0))?);
    assert!(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_events WHERE entity_id='other'
        AND event_code='decision.explanation.changed'
        AND json_extract(detail_json,'$.explanation.reason_code')='scheduler.queue_paused')",
        [],
        |row| row.get::<_, bool>(0)
    )?);
    std::fs::write(repo.join("selected.txt"), "local edit\n")?;
    git(&repo, &["add", "--", "selected.txt"]);
    let edits = vec![crate::domain::WorkspaceEdit {
        path: "selected.txt".into(),
        source: crate::domain::EditSource::Index,
    }];
    let preview = reservation::preview(
        &app.store,
        reservation::Request {
            task_id: "other".into(),
            expected_version: 1,
            starting_branch: Some("main".into()),
            edits: edits.clone(),
            files: vec![],
            commands: vec![],
        },
    )?;
    assert_eq!(preview["eligible"], true, "{preview}");
    let tx = db.transaction()?;
    reservation::approve(
        &tx,
        "other",
        1,
        preview["review_key"].as_str().unwrap(),
        &edits,
        &[],
        &[],
        Some("main"),
        false,
    )?;
    assert!(reservation::input(&tx, "other")?.is_some());
    let desktop = reservation::prepare_queue(&tx, "other")?.unwrap();
    assert!(desktop.plain_branch().is_none());
    let error = workflow::delegation::review_start(&tx, "other", 1)
        .err()
        .unwrap();
    assert_eq!(
        error.to_string(),
        "Review workspace setup before queuing this task."
    );
    tx.rollback()?;
    drop(db);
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
    let resumed = read()?;
    let capacity = &resumed["value"]["capacity"];
    assert_eq!(capacity["paused"], false);
    assert_eq!(capacity["limit"], 2);
    assert_eq!(capacity["active"], 0);
    app.store.lock()?.execute_batch(
        "INSERT INTO project_run_controls(project_id,started_at,paused,start_limit,failure_limit,concurrency_limit,hold_checks)
         VALUES('project','2026-01-01',1,10,2,1,1);
         INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
         VALUES('claim','task','attempt','server-boundary-project','running','now','now');",
    )?;
    let automatic = read()?;
    assert_eq!(automatic["value"]["capacity"]["active"], 1);
    assert_eq!(automatic["value"]["capacity"]["limit"], 2);
    assert_eq!(automatic["value"]["capacity"]["automaticHeld"], true);
    assert_eq!(automatic["value"]["capacity"]["checksHeld"], true);
    app.store.lock()?.execute(
        "INSERT INTO project_capacity(project_id,task_limit) VALUES('project',3)
         ON CONFLICT(project_id) DO UPDATE SET task_limit=excluded.task_limit",
        [],
    )?;
    let changed = read()?;
    assert_eq!(changed["value"]["capacity"]["limit"], 3);
    assert_eq!(changed["value"]["capacity"]["active"], 1);
    assert_ne!(automatic["value"]["impact"], changed["value"]["impact"]);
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
fn workspace_recovery_cannot_clear_a_pause_or_an_independent_hold() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut db = app.store.lock()?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
         VALUES('w','attempt','server-boundary-project','workspace','base','base','{}','reserved','now','now');
         INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
         VALUES('claim','task','attempt','server-boundary-project','unknown','now','now');
         UPDATE tasks SET attention='pause_requested',version=3 WHERE id='task';
         INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
         VALUES('cancel','attempt','cancel','recovery_required',1,'{}','now','now'),
               ('pause','attempt','pause_now','requested',2,'{}','now','now');",
    )?;
    crate::scheduler::record_workspace_reservation_recovery_in(
        &tx,
        "attempt",
        Some("task"),
        "w",
        "uncertain workspace",
        json!({}),
    )?;
    assert!(tx.query_row(
        "SELECT attention='pause_requested' AND version=3 FROM tasks WHERE id='task'",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    tx.rollback()?;
    let held = || workflow::start::workspace_held(&db, "attempt", "w");
    db.execute_batch(
        "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
        VALUES('reservation','attempt','attention_required',
        json_object('kind','workspace_reservation','workspace_id','w'),'now','now')",
    )?;
    assert!(!held()?);
    assert!(workflow::start::workspace_held(&db, "attempt", "other")?);
    db.execute("UPDATE tasks SET attention='paused' WHERE id='task'", [])?;
    assert!(held()?);
    db.execute_batch(
        "UPDATE tasks SET attention='none' WHERE id='task';
        INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
        VALUES('database-restore-hold','attention_required','{}','now','now')",
    )?;
    assert!(held()?);
    drop(db);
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
