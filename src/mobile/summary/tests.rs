use super::*;
use crate::mobile::tests::{effective, native_wait, scope};
use crate::server::web_operation_tests::{seed_binding, server_test_application};

#[test]
fn queue_ranks_only_eligible_changes_before_filtering_and_paging() -> Result<()> {
    let (root, app, manager, _) = server_test_application();
    effective(&app, &manager)?;
    let mut phone = scope();
    phone.config.features = vec![Feature::Monitor];
    let page = |offset, group, priority| {
        queue(
            &app,
            &phone,
            Queue {
                offset,
                limit: 1,
                queue_view_version: Some(1),
                group,
                priority,
                ..Default::default()
            },
        )
    };
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET priority=-2;
         UPDATE sessions SET updated_at='2030-01-01T00:00:00Z';
         INSERT INTO tasks(id,project_id,title,lifecycle,priority,created_at,updated_at)
           SELECT 'old',project_id,title,lifecycle,7,created_at,updated_at FROM tasks;
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           SELECT 'run','old','other',phase,base_revision,1,status,created_at,updated_at FROM attempts;
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
           SELECT id,id,'service','attempt.phase.changed','attempt',id,'{}','2026-01-02T00:00:00Z' FROM attempts;
         WITH RECURSIVE n(i) AS (VALUES(128) UNION ALL SELECT i-1 FROM n WHERE i>1)
         INSERT INTO tasks(id,project_id,title,lifecycle,attention,priority,created_at,updated_at)
           SELECT printf('extra%03d',i),'project','task',CASE WHEN i<=32 THEN 'in_progress' ELSE 'ready' END,
             CASE WHEN i<=2 THEN 'paused' WHEN i<=32 THEN 'none' ELSE 'queued_capacity' END,7,
             '2026-01-01T00:00:00Z','2030-01-01T00:00:00Z' FROM n;
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           SELECT id,id,id,'implementation','base',1,'running',created_at,updated_at FROM tasks
           WHERE id LIKE 'extra%' AND lifecycle='in_progress';
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           SELECT 'resolved-'||id,id,'resolved','{}',created_at,'2026-01-01T12:00:00Z' FROM attempts;",
    )?;
    let first = page(0, None, None)?;
    assert_eq!(first["scopedTotal"], 130);
    assert_eq!(first["needsCount"], 2);
    assert_eq!(first["tasks"][0]["task"], "old");
    let second = page(1, None, None)?;
    assert_eq!(second["tasks"][0]["task"], "task");
    assert_eq!(
        second["tasks"][0]["updatedAt"],
        millis("2030-01-01T00:00:00Z")?
    );
    assert_eq!(second["tasks"][0]["change"], "attempt.phase.changed");
    app.store.lock()?.execute(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
           evidence_json,metadata_json,created_at)
         VALUES('plan','plan',?1,?2,'plan_ready','private report','[]',
           json_object('plan','private plan'),'2026-01-03T00:00:00Z')",
        params![manager.session_id, manager.role_generation_id],
    )?;
    let latest = page(0, None, None)?;
    let task = &latest["tasks"][0];
    assert_eq!(task["task"], "task");
    assert_eq!(task["change"], "report_plan_ready");
    assert_eq!(task["changeAt"], millis("2026-01-03T00:00:00Z")?);
    assert!(!latest.to_string().contains("private"));
    let detail = || {
        detail_with_snapshot(
            &app,
            &phone,
            Detail {
                project: "project".into(),
                task: "task".into(),
            },
            || Ok(ProcessSnapshot::Unavailable),
        )
    };
    assert_eq!(&detail()?["summary"], task);
    let filtered = page(0, Some(Group::Running), Some(-2))?;
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["needsCount"], 2);
    assert_eq!(&filtered["tasks"][0], task);
    let empty = page(0, Some(Group::Needs), Some(-2))?;
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["tasks"], json!([]));
    let waiting = page(0, Some(Group::Waiting), None)?;
    assert_eq!(waiting["tasks"][0]["task"], "extra033");
    assert!(waiting["tasks"][0].get("changeAt").is_none());
    assert!(waiting["tasks"][0].get("change").is_none());
    assert_eq!(page(129, None, None)?["tasks"][0]["task"], "extra128");
    assert_eq!(
        page(95, Some(Group::Waiting), None)?["tasks"][0]["task"],
        "extra128"
    );
    let beyond = page(u32::MAX, None, None)?;
    assert_eq!(beyond["total"], 130);
    assert_eq!(beyond["needsCount"], 2);
    assert_eq!(beyond["tasks"], json!([]));
    assert_eq!(page(1, None, Some(-2))?["tasks"], json!([]));
    app.store.lock()?.execute_batch(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
           delivery_state,verdict,created_at,updated_at)
         VALUES('rejected','attempt','plan','prior','prompt','handoff','finished','request_changes',
           '2026-01-01T00:00:00Z','2026-01-02T00:00:00Z');",
    )?;
    assert_eq!(page(0, None, None)?["tasks"][0]["task"], "old");
    app.store.lock()?.execute(
        "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
         VALUES('older','extra001','attention_required','{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
               ('newer','extra001','attention_required','{}','2026-01-04T00:00:00Z','2026-01-04T00:00:00Z')",
        [],
    )?;
    let needs = || page(0, Some(Group::Needs), None);
    let earlier = needs()?;
    assert_eq!(
        earlier["tasks"][0]["changeAt"],
        millis("2026-01-04T00:00:00Z")?
    );
    native_wait(&app, &manager)?;
    let watching = needs()?;
    assert_eq!(watching["needsCount"], 3);
    assert_eq!(watching["tasks"][0]["task"], "task");
    assert_eq!(watching["tasks"][0]["next"], "WATCH");
    assert_eq!(
        watching["tasks"][0]["changeAt"],
        millis("2026-01-05T00:00:00Z")?
    );
    assert_eq!(detail()?["watchRequired"], true);
    assert!(detail()?.get("recoveryRequired").is_none());
    app.store.lock()?.execute(
        "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
         VALUES('same-attempt','attempt','attention_required','{\"note\":\"private hold\"}',
           '2026-01-04T00:00:00Z','2026-01-04T00:00:00Z')",
        [],
    )?;
    assert_eq!(needs()?, watching);
    let both = detail()?;
    assert_eq!(both["summary"]["next"], "WATCH");
    assert_eq!(both["watchRequired"], true);
    assert_eq!(both["recoveryRequired"], true);
    assert!(!both.to_string().contains("private hold"));
    assert!(!both.to_string().contains("same-attempt"));
    app.store.lock()?.execute(
        "UPDATE recovery_records SET state='resolved',updated_at='2026-01-01T00:00:00Z'
         WHERE id='same-attempt'",
        [],
    )?;
    let resolved = detail()?;
    assert_eq!(resolved["watchRequired"], true);
    assert!(resolved.get("recoveryRequired").is_none());
    assert!(!watching.to_string().contains("private prompt"));
    app.execute_human_command(&crate::domain::HumanCommand::DismissNativePrompt {
        operation_id: "dismiss".into(),
        binding: crate::domain::NativePromptDismissal {
            task_id: "task".into(),
            attempt_id: "attempt".into(),
            session_id: manager.session_id.clone(),
            role_generation_id: manager.role_generation_id.clone(),
            transcript_epoch: manager.transcript_epoch.clone(),
            accepted_hook_event_id: None,
            raw_wait_start_hook_event_id: None,
            displayed_boundary_hook_event_id: "watch-prompt".into(),
        },
    })?;
    assert_eq!(needs()?, earlier);
    assert!(detail()?.get("watchRequired").is_none());
    let restored = page(1, None, None)?;
    let (at, event) = workflow::mobile::progress(&*app.store.lock()?, "attempt", "task")?
        .context("missing phase change")?;
    assert_eq!(restored["tasks"][0]["change"], event);
    assert_eq!(restored["tasks"][0]["changeAt"], millis(&at)?);
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET ready_at='2026-01-02T00:00:00Z' WHERE id='extra033';
         UPDATE tasks SET ready_at='2026-01-01T00:00:00Z' WHERE id='extra034';
         UPDATE tasks SET archived_at='2026-01-10T00:00:00Z' WHERE id='extra035';
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('queued','queued','human','human.command.applied','task','extra033','{\"state\":\"ready\"}','2026-01-02T00:00:00Z'),
           ('archived','archived','human','human.command.applied','task','extra035','{\"state\":\"ready\"}','2026-01-10T00:00:00Z'),
           ('malformed','malformed','human','human.command.applied','task','extra034','{','2026-01-09T00:00:00Z'),
           ('corrupt','corrupt','human','human.command.applied','task','task','{','2026-01-09T00:00:00Z'),
           ('guidance','guidance','human','human.command.applied','task','extra034','{\"state\":\"guidance_queued\"}','2026-01-08T00:00:00Z'),
           ('noise','noise','service','task.observed','task','extra034','{}','2026-01-07T00:00:00Z');",
    )?;
    assert_eq!(page(1, None, None)?["tasks"], restored["tasks"]);
    let waiting = |offset| page(offset, Some(Group::Waiting), None);
    let queued = waiting(0)?;
    assert_eq!(queued["total"], 95);
    assert_eq!(queued["tasks"][0]["task"], "extra033");
    assert_eq!(queued["tasks"][0]["change"], "Task queued");
    assert_eq!(waiting(1)?["tasks"][0]["change"], "Task queued");
    let unknown = waiting(2)?;
    assert_eq!(unknown["tasks"][0]["task"], "extra036");
    assert!(unknown["tasks"][0].get("changeAt").is_none());
    app.store.lock()?.execute_batch(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('start','start','human','human.command.applied','task','extra034',
           '{\"state\":\"start_requested\",\"detail\":{\"start_id\":\"private start\"}}','2026-01-05T00:00:00Z');
         INSERT INTO task_start_requests(task_id,start_id,version,scope_hash)
           SELECT id,'pending',version,'scope' FROM tasks WHERE id='extra033';",
    )?;
    let started = waiting(0)?;
    assert_eq!(started["tasks"][0]["task"], "extra034");
    assert_eq!(started["tasks"][0]["change"], "your_decision");
    assert_eq!(
        started["tasks"][0]["changeAt"],
        millis("2026-01-05T00:00:00Z")?
    );
    assert!(!started.to_string().contains("private start"));
    app.execute_human_command(&crate::domain::HumanCommand::WithdrawStart {
        operation_id: "withdraw".into(),
        task_id: "extra033".into(),
        expected_version: 1,
    })?;
    let decided: String = app.store.lock()?.query_row(
        "SELECT created_at FROM audit_events WHERE operation_id='withdraw'
           AND event_code='human.command.applied'",
        [],
        |row| row.get(0),
    )?;
    let withdrawn = waiting(0)?;
    assert_eq!(withdrawn["total"], 95);
    assert_eq!(withdrawn["tasks"][0]["task"], "extra033");
    assert_eq!(withdrawn["tasks"][0]["phase"], "backlog");
    assert_eq!(withdrawn["tasks"][0]["change"], "your_decision");
    assert_eq!(withdrawn["tasks"][0]["changeAt"], millis(&decided)?);
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='backlog',attention='none' WHERE id='extra036';
         INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,
             admission_state,created_at,updated_at)
           SELECT id,'trip',1,'selection','draft',created_at,updated_at FROM tasks WHERE id='extra036';
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           VALUES('returned','extra036','returned','awaiting_plan_approval','base',1,'cancelled',
             '2026-01-01T00:00:00Z','2026-01-06T00:00:00Z');
         INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
           VALUES('fresh','extra036','returned','fresh_plan','planning','{}','2026-01-06T00:00:00Z');
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
           VALUES('observed','observed','service','attempt.phase.changed','attempt','returned','{}','2026-01-09T00:00:00Z');",
    )?;
    let decide = |state, at| -> Result<()> {
        app.store.lock()?.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES(?1,?1,'human','human.command.applied','task','extra036',json_object('state',?1),?2)",
            params![state, at],
        )?;
        Ok(())
    };
    decide("capacity_updated", "2026-01-05T12:00:00Z")?;
    assert_eq!(waiting(1)?["tasks"][0]["task"], "extra034");
    decide(
        "queue_required_without_file_carryover",
        "2026-01-06T00:00:00Z",
    )?;
    let returned = |change: &str, at| -> Result<()> {
        let page = waiting(1)?;
        let task = &page["tasks"][0];
        assert_eq!(task["task"], "extra036");
        assert_eq!(task["change"], change);
        assert_eq!(task["changeAt"], millis(at)?);
        assert!(task["attempt"].is_null() && task["progress"].is_null());
        Ok(())
    };
    returned("your_decision", "2026-01-06T00:00:00Z")?;
    app.store.lock()?.execute(
        "UPDATE tasks SET lifecycle='ready',ready_at='2026-01-07T00:00:00Z' WHERE id='extra036'",
        [],
    )?;
    decide("ready", "2026-01-07T00:00:00Z")?;
    returned("Task queued", "2026-01-07T00:00:00Z")?;
    decide("start_requested", "2026-01-08T00:00:00Z")?;
    returned("your_decision", "2026-01-08T00:00:00Z")?;
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn ready_task_names_the_person_only_when_its_start_needs_one() -> Result<()> {
    let (root, app, ..) = server_test_application();
    app.store.lock()?.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,priority,created_at,updated_at)
           VALUES('next','project','Next','ready',5,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO project_run_controls(project_id,started_at,paused,start_limit,failure_limit,
           concurrency_limit,hold_checks) VALUES('project','2026-01-01T00:00:00Z',0,10,3,1,0);
         INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
           SELECT 'busy','task','attempt','server-boundary-project','running','2026-01-01T00:00:00Z',
             '2026-01-01T00:00:00Z' WHERE NOT EXISTS(SELECT 1 FROM occupied_claims);",
    )?;
    let mut phone = scope();
    phone.config.features = vec![Feature::Monitor];
    let mut needs_count = None;
    let step = "run_next_requested";
    let delivery = |repository: &str| {
        format!(
            "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
             VALUES('publication','published','pull_request_v5','hash',json_object('state','interrupted',
               'sequence',1,'repository_identity','{repository}'),'2026-01-01T00:00:00Z');"
        )
    };
    let released = "DELETE FROM operation_receipts WHERE operation_id='publication';";
    let restore = "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
        VALUES('database-restore-hold','attention_required',
          '{\"operation_id\":\"00000000-0000-4000-8000-000000000001\"}',
          '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');";
    // Each change stays in place for the rows after it.
    for (change, manual, stopped, attention, group, owner, next) in [
        ("", true, false, "none", "WAITING", "USER", "OPEN_MAC"),
        ("", true, false, step, "WAITING", "MAC", "WAIT"),
        ("", false, false, "none", "WAITING", "MAC", "WAIT"),
        (
            "",
            false,
            false,
            "queued_capacity",
            "WAITING",
            "MAC",
            "WAIT",
        ),
        ("", false, true, "none", "WAITING", "USER", "OPEN_MAC"),
        ("", false, false, "paused", "NEEDS", "USER", "OPEN_MAC"),
        (
            delivery("other").as_str(),
            true,
            false,
            step,
            "WAITING",
            "MAC",
            "WAIT",
        ),
        (released, true, false, step, "WAITING", "MAC", "WAIT"),
        (
            delivery("server-boundary-project").as_str(),
            true,
            false,
            step,
            "WAITING",
            "USER",
            "OPEN_MAC",
        ),
        (
            "UPDATE task_capacity SET global_limit=1;",
            true,
            false,
            step,
            "WAITING",
            "MAC",
            "WAIT",
        ),
        (restore, true, false, step, "WAITING", "USER", "OPEN_MAC"),
        (
            "UPDATE recovery_records SET state='resolved_quiescent',resolved_at='2026-01-01T00:00:00Z'
             WHERE id='database-restore-hold' AND state='attention_required';",
            true,
            false,
            step,
            "WAITING",
            "MAC",
            "WAIT",
        ),
        (
            "INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,
               admission_state,workspace_mode,created_at,updated_at)
             VALUES('next','trip',1,'selection','draft','main_checkout','2026-01-01T00:00:00Z',
               '2026-01-01T00:00:00Z');",
            true,
            false,
            step,
            "WAITING",
            "USER",
            "OPEN_MAC",
        ),
    ] {
        let case = format!("{manual} {stopped} {attention} {change}");
        {
            let db = app.store.lock()?;
            db.execute_batch(change)?;
            db.execute("UPDATE projects SET queue_paused=?1", [manual])?;
            db.execute("UPDATE project_run_controls SET paused=?1", [stopped])?;
            db.execute("UPDATE tasks SET attention=?1 WHERE id='next'", [attention])?;
        }
        let page = queue(
            &app,
            &phone,
            Queue {
                limit: 1,
                queue_view_version: Some(1),
                priority: Some(5),
                ..Default::default()
            },
        )?;
        let task = &page["tasks"][0];
        assert_eq!(task["task"], "next", "{case}");
        assert_eq!(task["group"], group, "{case}");
        assert_eq!(task["owner"], owner, "{case}");
        assert_eq!(task["next"], next, "{case}");
        let needs = page["needsCount"].as_u64().context("missing count")?;
        if group == "WAITING" {
            assert!(task["wait"].is_null(), "{case}");
            assert_eq!(*needs_count.get_or_insert(needs), needs, "{case}");
        } else {
            assert_eq!(Some(needs), needs_count.map(|count| count + 1), "{case}");
        }
        let detail = detail_with_snapshot(
            &app,
            &phone,
            Detail {
                project: "project".into(),
                task: "next".into(),
            },
            || Ok(ProcessSnapshot::Unavailable),
        )?;
        assert_eq!(&detail["summary"], task, "{case}");
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn exited_review_is_only_a_candidate_until_the_host_offers_replacement() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let reviewer = seed_binding(&app, "code_reviewer", 3, "reviewer");
    {
        let db = app.store.lock()?;
        db.execute(
            "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
                session_id,prompt_hash,handoff_hash,delivery_state,created_at,updated_at)
             VALUES('failed','attempt','code','candidate',?1,?2,'prompt','handoff','delivered',
               '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            params![reviewer.role_generation_id, reviewer.session_id],
        )?;
        db.execute_batch(
            "UPDATE attempts SET phase='code_review';
             UPDATE sessions SET status='exited';
             UPDATE role_generations SET status='exited';",
        )?;
        let mut selection = db.prepare(&monitor_selection())?;
        let mut candidate = |start| {
            let mut rows =
                selection.query(params![r#"["project"]"#, "task", app.service_boot_id()])?;
            let row = rows.next()?.context("missing task")?;
            Ok::<_, anyhow::Error>((
                row.get::<_, bool>("possible_replacement")?,
                Current::read(&app, &db, "task", row, start)?,
            ))
        };
        assert!(matches!(
            candidate(Instant::now() - Duration::from_secs(4)),
            Err(error) if error.downcast_ref::<Failure>() == Some(&Failure::Busy)
        ));
        for state in ["delivered", "abandoned", "failed"] {
            if state == "failed" {
                db.execute_batch(
                    "UPDATE attempts SET phase='needs_input',status='needs_input';
                     UPDATE tasks SET attention='needs_input';",
                )?;
            }
            db.execute("UPDATE review_requests SET delivery_state=?1", [state])?;
            let (possible, current) = candidate(Instant::now())?;
            assert!(possible);
            let existing = if state == "failed" {
                Reason::Blocked
            } else {
                Reason::Clear
            };
            assert!(current.hold(&db)?.0 == existing);
            assert!(current.review_reason().is_none());
        }
        db.execute("UPDATE review_requests SET verdict='approved'", [])?;
        let (possible, mut current) = candidate(Instant::now())?;
        assert!(!possible);
        current.lifecycle = "awaiting_review".into();
        current.attention = "needs_human_review".into();
        current.attempt.status = Some("running".into());
        current.attempt.phase = Some("awaiting_human_review".into());
        assert!(current.hold(&db)?.0 == Reason::Review);
        let status = |state| {
            Some(task_access::Status {
                state,
                reason: None,
                decided_at: None,
            })
        };
        let service_waits = |current: &Current| -> Result<()> {
            let reason = current.hold(&db)?.0;
            assert!(reason == Reason::Clear);
            assert!(matches!(
                current.decision(reason, false, Owner::Unknown, &scope(), "project"),
                (Group::Waiting, None, Owner::Mac, Next::Wait)
            ));
            Ok(())
        };
        current.access = status(task_access::State::Deciding);
        service_waits(&current)?;
        current.lifecycle = "in_progress".into();
        current.attention = "none".into();
        for (phase, reason) in [
            ("awaiting_plan_approval", Reason::Plan),
            ("awaiting_implementation_authorization", Reason::Changes),
        ] {
            current.attempt.phase = Some(phase.into());
            for state in [task_access::State::Active, task_access::State::Blocked] {
                current.access = status(state);
                assert!(current.hold(&db)?.0 == reason);
            }
            current.access = status(task_access::State::Advancing);
            service_waits(&current)?;
        }
        current.attention = "paused".into();
        assert!(current.hold(&db)?.0 == Reason::Paused);
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}
