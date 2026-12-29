use super::*;

fn drain_fixture() -> (InstancePaths, Store) {
    let root = std::env::temp_dir().join(format!("agentpane-drain-{}", uuid::Uuid::new_v4()));
    let paths = InstancePaths::resolve(Some(root)).unwrap();
    paths.create().unwrap();
    let store = Store::open(&paths.database).unwrap();
    store.lock().unwrap().execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','p','/tmp/agentpane-drain-fixture','drain-fixture','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('t','p','t','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','t','context','implementation','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
               VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
               VALUES('settings','t','manager',1,'{}','g','2026-01-01T00:00:00Z');
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,desired_running,created_at,updated_at)
               VALUES('s','g','codex','running','{}','fixture','epoch',0,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
        ).unwrap();
    (paths, store)
}

#[test]
fn interrupted_restart_settles_only_its_receipt_and_preserves_a_newer_pause() -> Result<()> {
    check_interrupted_restart(None)?;
    let request = serde_json::from_value(serde_json::json!({
        "operation_id":"retry","session_ids":["s"],
        "reviews":[{"session_id":"s","review_digest":"a".repeat(64)}]
    }))?;
    check_interrupted_restart(Some(request))
}

fn check_interrupted_restart(request: Option<RestartReceiptRequest>) -> Result<()> {
    let (paths, store) = drain_fixture();
    let hash = json_hash(&serde_json::json!({"mode":"selected","selected":["s"]}))?;
    {
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        tx.execute_batch(
            "UPDATE sessions SET status='exited',launch_state='finished',desired_running=1;
             UPDATE role_generations SET status='exited';
             UPDATE tasks SET attention='pause_requested',version=2;",
        )?;
        let mut candidate = RestartCandidateResult::parse("{}")?;
        candidate.restart.admission = Some(RestartAdmissionV1 {
            id: "current".into(),
            attempt_id: "a".into(),
            role_generation_id: "g".into(),
            expected_task_version: 1,
            prior_candidate_state: "parked".into(),
            prior_transcript_epoch: "epoch".into(),
            expected_resume_ordinal: 1,
            requested_by: "human".into(),
        });
        if let Some(req) = &request {
            let last = serde_json::json!({"id":"current","expected_resume_ordinal":1});
            candidate.set("last_admission", last);
            candidate.restart.batch = serde_json::from_value(serde_json::json!({
                "operation_id":req.operation_id,"ordinal":1,"members":req.session_ids,"membership":"admitting"
            }))?;
        }
        tx.execute(
            "INSERT INTO restart_candidates(session_id,attempt_id,task_id,source,state,reason,
                requested_by,result_json,created_at,updated_at)
             VALUES('s','a','t','planned_shutdown','admitting','fixture','human',?1,'now','now')",
            [candidate.encode()?],
        )?;
        for (operation, admission) in [("retry", "current"), ("other", "previous")] {
            let mut pending = restart_operation_result(
                Some(operation),
                "selected",
                &["s".into()],
                &[],
                &[],
                vec![serde_json::json!({
                    "session_id":"s","state":"admitting","admission_id":admission
                })],
            );
            let mut hash = hash.clone();
            if let Some(req) = request.as_ref().filter(|r| r.operation_id == operation) {
                let (ids, reviews) = (&req.session_ids, &req.reviews);
                pending["outcomes"][0]["review_digest"] = reviews[0].review_digest.as_str().into();
                hash = Application::restart_request(operation, Some(ids), Some(reviews))?.1;
            }
            insert_restart_receipt_in(&tx, operation, &hash, &pending, "now")?;
        }
        tx.commit()?;
    }
    drop(store);
    let store = Store::open_current_writable(&paths.database)?;
    crate::recovery::reconcile_prior_boot(&store)?;
    assert!(crate::recovery::reconcile_prior_boot(&store)?.is_empty());
    let app = Application::new(paths.clone(), store, std::env::current_exe()?)?;
    let replay = if let Some(req) = request {
        let result =
            app.resume_reviewed_restart_sessions("retry", &req.session_ids, &req.reviews)?;
        assert_eq!(app.restart_receipt_page(req)?["result"], result);
        result
    } else {
        app.resume_restart_sessions("retry", Some(&["s".into()]))?
    };
    assert_eq!(replay["outcomes"][0]["admission_id"], "current");
    assert_eq!(replay["state"], "completed");
    assert_eq!(replay["omitted_ids"], serde_json::json!(["s"]));
    assert_eq!(replay["outcomes"][0]["state"], "blocked");
    assert_eq!(
        replay["outcomes"][0]["delivery"],
        "proven_nondelivery_or_preflight"
    );
    assert_eq!(replay["outcomes"][0]["replacement_failures"], 1);
    let other = app.resume_restart_sessions("other", Some(&["s".into()]))?;
    assert_eq!(other["state"], "admitting");
    assert!(app.store.lock()?.query_row(
        "SELECT t.attention='pause_requested' AND a.status='running' AND r.state='blocked'
         FROM tasks t JOIN attempts a ON a.task_id=t.id JOIN restart_candidates r ON r.attempt_id=a.id
         WHERE r.session_id='s'",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    drop(app);
    std::fs::remove_dir_all(paths.root)?;
    Ok(())
}

#[test]
fn interrupted_drain_preserves_capture_without_signalling_or_relaunching() {
    let (paths, store) = drain_fixture();
    let root = paths.root.clone();
    let app = Application::new(paths.clone(), store, std::env::current_exe().unwrap()).unwrap();
    TEST_INTERRUPT_DRAIN_AFTER_CAPTURE.with(|armed| armed.set(true));
    let error = app.begin_drain().unwrap_err();
    assert!(error
        .to_string()
        .contains("injected interruption after desired-running capture: 1"));
    assert!(!app.dispatch_enabled());
    assert!(app.draining.load(Ordering::SeqCst));
    let connection = app.store.lock().unwrap();
    let captured: i64 = connection
        .query_row(
            "SELECT desired_running FROM sessions WHERE id='s'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(captured, 1);
    let capture_events: i64 = connection.query_row("SELECT COUNT(*) FROM audit_events WHERE event_code='restart.desired_running.captured' AND json_extract(detail_json,'$.sessions[0]')='s'", [], |row| row.get(0)).unwrap();
    assert_eq!(capture_events, 1);
    let interrupt_events: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM audit_events WHERE event_code LIKE '%interrupt%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(interrupt_events, 0);
    drop(connection);
    let _ = app.begin_drain();
    assert_eq!(app.store.lock().unwrap().query_row("SELECT COUNT(*) FROM audit_events WHERE event_code='restart.desired_running.captured'", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    crate::checks::assert_partial_drain_interrupt_progress();
    drop(app);

    let reopened = Store::open_current_writable(&paths.database).unwrap();
    let candidates = crate::recovery::prepare_restart_candidates(&reopened).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["source"], "planned_shutdown");
    assert_eq!(candidates[0]["state"], "skipped");
    let reason: String = reopened
        .lock()
        .unwrap()
        .query_row(
            "SELECT reason FROM restart_candidates WHERE session_id='s'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(reason, "same-generation native history is unavailable");
    let status: String = reopened
        .lock()
        .unwrap()
        .query_row("SELECT status FROM sessions WHERE id='s'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(status, "running");
    let quiescent: i64 = reopened.lock().unwrap().query_row(
            "SELECT COALESCE(json_extract(exit_json,'$.process_group_quiescent'),0) FROM sessions WHERE id='s'",
            [], |row| row.get(0),
        ).unwrap();
    assert_eq!(quiescent, 0);
    drop(reopened);
    let check_root = root.join("held-check");
    let (store, checks) = crate::checks::seeded_drain_service(&check_root, "held-check");
    let paths = InstancePaths::resolve(Some(check_root.clone())).unwrap();
    paths.create().unwrap();
    let mut held = Application::new(paths, store, std::env::current_exe().unwrap()).unwrap();
    held.checks = checks.clone();
    let coordinator = held.coordinator_lock.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _guard = coordinator.lock().unwrap();
        let result = crate::checks::run_interruptible_drain_check(checks, check_root, ready_tx);
        done_tx.send(result).unwrap();
        release_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
    });
    ready_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(held.checks.active_status().unwrap().len(), 1);
    let waiting = held.begin_drain().unwrap_err();
    assert!(waiting
        .to_string()
        .contains("waiting for the current coordinator operation"));
    assert!(!held.dispatch_enabled());
    assert!(held.drain_progress.lock().unwrap().captured.is_none());
    let receipts = held.drain_progress.lock().unwrap().checks.snapshot();
    assert!(receipts.iter().any(|value| {
        value["check_id"] == "held-check" && value["outcome"]["state"] == "issued"
    }));
    let completed = done_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap()
        .unwrap();
    release_tx.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(completed["timed_out"], false);
    assert_eq!(completed["recovery_required"], false);
    assert!(completed["exit_code"].is_null());
    held.begin_drain().unwrap();
    assert_eq!(held.drain_status().unwrap()["quiescent"], true);
    let poisoned = held.coordinator_lock.clone();
    assert!(std::thread::spawn(move || {
        let _guard = poisoned.lock().unwrap();
        panic!("injected coordinator poison after owned check exit");
    })
    .join()
    .is_err());
    assert!(held.coordinator_tick().is_err());
    held.begin_drain().unwrap();
    assert_eq!(held.store.lock().unwrap().query_row("SELECT COUNT(*) FROM audit_events WHERE event_code='restart.desired_running.captured'", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    drop(held);
    std::fs::remove_dir_all(root).unwrap();
}
