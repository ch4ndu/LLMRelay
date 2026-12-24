use super::access::{failure, Config, Feature, Scope};
use super::transport::{Action, Failure};
use super::{actions, summary};
use crate::domain::{AttachmentBinding, SessionOwner};
use crate::operations::Application;
use crate::server::web_operation_tests::{seed_binding, server_test_application};
use crate::supervisor::{LiveInvocation, ProcessSnapshot};
use anyhow::Result;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

pub(super) fn scope() -> Scope {
    Scope {
        grant: Uuid::new_v4().to_string(),
        config: Config {
            address: "192.168.1.10".parse().unwrap(),
            interface: "en0".into(),
            port: 8443,
            tailscale: None,
            projects: vec!["project".into()],
            features: vec![Feature::Monitor, Feature::Guidance, Feature::Permission],
        },
        active: Arc::new(RwLock::new(true)),
    }
}

pub(super) fn live(binding: &AttachmentBinding) -> Result<ProcessSnapshot> {
    Ok(ProcessSnapshot::Read(vec![LiveInvocation {
        session_id: binding.session_id.clone(),
        owner: SessionOwner::RoleGeneration(binding.role_generation_id.clone()),
        transcript_epoch: binding.transcript_epoch.clone(),
        process_identity_json: serde_json::to_string(&binding.process)?,
    }]))
}

pub(super) fn effective(app: &Application, binding: &AttachmentBinding) -> Result<()> {
    app.store.lock()?.execute(
        "UPDATE sessions SET launch_state='started' WHERE id=?1",
        [&binding.session_id],
    )?;
    app.store.lock()?.execute(
        "INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
        SELECT id,id,id,'[]',created_at FROM role_generations WHERE id=?1",
        [&binding.role_generation_id],
    )?;
    app.store.lock()?.execute("INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
        SELECT id,'task',role,config_revision,'{}',id,created_at FROM role_generations WHERE id=?1",
        [&binding.role_generation_id])?;
    Ok(())
}

fn action(change: Value) -> Action {
    serde_json::from_value(
        json!({"key":{"operation":Uuid::new_v4(),"task":"task","project":"project",
        "kind":change["kind"]},"change":change}),
    )
    .unwrap()
}

fn recipient(binding: &AttachmentBinding, version: i64) -> Value {
    json!({"attempt":"attempt","generation":1,"session":binding.session_id,"taskVersion":version})
}

#[test]
fn review_is_required_for_comments_and_github_but_not_for_output() {
    let mut phone = scope();
    phone.config.features = vec![Feature::Monitor, Feature::Output];
    assert!(phone.allows("project", Feature::Output));
    for feature in [Feature::Feedback, Feature::Publish, Feature::Merge] {
        phone.config.features.push(feature);
        assert!(!phone.allows("project", feature));
        phone.config.features.push(Feature::Review);
        assert!(phone.allows("project", feature));
        assert!(!phone.allows("hidden", feature));
        phone.config.features.truncate(2);
    }
}

#[test]
fn mobile_is_off_and_unavailable_to_generic_desktop_dispatch() -> Result<()> {
    let (root, app, _, _) = server_test_application();
    app.mobile.start();
    let status = app.mobile.admin(&app, json!({"kind":"status"}))?;
    assert_eq!(status["enabled"], false);
    assert_eq!(
        status["features"],
        json!([
            "monitor",
            "guidance",
            "permission",
            "history",
            "review",
            "output",
            "feedback",
            "chat",
            "draft",
            "start",
            "schedule",
            "control",
            "publish",
            "merge"
        ])
    );
    let list = app.mobile.admin(&app, json!({"kind":"deliveries"}))?;
    assert_eq!(list["host"], status["host"]);
    assert_eq!(list["deliveries"], json!([]));
    assert!(status.get("offer").is_none());
    let result = crate::server::desktop::dispatch(
        &app,
        &[],
        crate::control::DesktopRequest {
            path: "/desktop/mobile".into(),
            method: "POST".into(),
            incarnation: app.service_boot_id().into(),
            body: json!({"kind":"status"}),
        },
    );
    assert_eq!(result.status(), axum::http::StatusCode::NOT_FOUND);
    for address in ["0.0.0.0", "127.0.0.1", "8.8.8.8", "100.64.1.2"] {
        let mut config = scope().config;
        config.address = address.parse()?;
        let result = app.mobile.admin(
            &app,
            json!({"kind":"enable","confirmed":true,"config":config}),
        )?;
        assert_eq!(result["error"], "INVALID");
        assert_eq!(result["enabled"], false);
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn queue_filters_before_counts_paging_and_waits() -> Result<()> {
    let (root, app, manager, _) = server_test_application();
    effective(&app, &manager)?;
    app.store.lock()?.execute_batch("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
        VALUES('hidden','Hidden','/other','hidden','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
              ('second','Second','/second','second','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
        INSERT INTO tasks(id,project_id,title,lifecycle,attention,priority,created_at,updated_at)
        SELECT 'hidden','hidden','Private','in_progress','needs_input',10,created_at,updated_at FROM tasks WHERE id='task';
        INSERT INTO tasks(id,project_id,title,lifecycle,attention,priority,created_at,updated_at)
        SELECT 'end','second','Finished','done','needs_input',0,created_at,updated_at FROM tasks WHERE id='task';
        UPDATE tasks SET attention='paused',priority=1 WHERE id='task';")?;
    app.store.lock()?.execute_batch("
        INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
          VALUES('chat','chat-epoch','Private chat','/elsewhere','elsewhere','boot','open','');
        INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
          max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
          VALUES('batch','batch','hash','preview','{}',1,1,'running','2026-01-01','2026-01-01');
        INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,state,created_at,updated_at)
          VALUES('probe','batch',0,'codex','model','high','key','running','2026-01-01','2026-01-01');
        INSERT INTO sessions(id,provider_validation_invocation_id,provider,status,launch_config_json,
          executable_version,transcript_epoch,created_at,updated_at)
          VALUES('unrelated','probe','codex','running','{}','test','epoch','2026-01-01','2026-01-01');")?;
    let mut device = scope();
    device.config.projects.push("second".into());
    let page = |device: &Scope, needs_only| {
        summary::queue(
            &app,
            device,
            summary::Queue {
                offset: 0,
                limit: 1,
                needs_only,
            },
        )
    };
    let all = page(&device, false)?;
    assert_eq!(all["total"], 2);
    assert_eq!(all["needsCount"], 1);
    assert_eq!(all["tasks"][0]["task"], "task");
    assert_eq!(all["tasks"][0]["slots"], 1);
    assert_eq!(all["tasks"][0]["phase"], "paused");
    assert!(all["tasks"][0].get("progress").is_none());
    assert!(!all.to_string().contains("hidden"));
    assert!(!all.to_string().contains("Private chat"));
    assert_eq!(page(&device, true)?["total"], 1);
    for phase in [
        "awaiting_plan_approval",
        "awaiting_implementation_authorization",
        "awaiting_human_review",
    ] {
        app.store
            .lock()?
            .execute("UPDATE attempts SET phase=?1 WHERE id='attempt'", [phase])?;
        app.store
            .lock()?
            .execute("UPDATE tasks SET attention='none' WHERE id='task'", [])?;
        let needs = page(&device, true)?;
        assert_eq!(page(&device, false)?["needsCount"], 1);
        assert_eq!(needs["total"], 1);
        assert_eq!(needs["tasks"][0]["phase"], phase);
        assert_eq!(needs["tasks"][0]["wait"], "BLOCKED");
    }
    app.store.lock()?.execute_batch(
        "UPDATE attempts SET phase='awaiting_human' WHERE id='attempt';
         UPDATE tasks SET lifecycle='awaiting_review',attention='none' WHERE id='task';",
    )?;
    assert_eq!(page(&device, false)?["needsCount"], 1);
    let needs = page(&device, true)?;
    assert_eq!(needs["needsCount"], 1);
    assert_eq!(needs["total"], 1);
    assert_eq!(needs["tasks"][0]["task"], "task");
    assert_eq!(needs["tasks"][0]["phase"], "awaiting_review");
    assert_eq!(needs["tasks"][0]["wait"], "BLOCKED");
    app.store.lock()?.execute_batch(
        "UPDATE attempts SET phase='implementation';
        UPDATE tasks SET lifecycle='ready',attention='queued_capacity' WHERE id='task';",
    )?;
    assert_eq!(page(&device, false)?["needsCount"], 0);
    assert_eq!(page(&device, true)?["tasks"], json!([]));
    assert!(summary::detail(
        &app,
        &device,
        summary::Detail {
            project: "second".into(),
            task: "hidden".into()
        }
    )
    .is_err());
    device.config.projects = vec!["second".into()];
    assert_eq!(page(&device, true)?["total"], 0);
    *device.active.write().unwrap() = false;
    assert_eq!(failure(page(&device, false).unwrap_err()), Failure::Revoked);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn guidance_replay_edit_conflict_and_ledger_are_bound_to_the_grant() -> Result<()> {
    let (root, app, manager, _) = server_test_application();
    effective(&app, &manager)?;
    let device = scope();
    let snapshot = || live(&manager);
    let mut send =
        action(json!({"kind":"guide","recipient":recipient(&manager,1),"text":"Review the tests"}));
    let mut wrong = recipient(&manager, 1);
    wrong["generation"] = json!(2);
    let changed = action(json!({"kind":"guide","recipient":wrong,"text":"Wrong generation"}));
    assert_eq!(
        failure(app.apply_mobile(&device, &changed, &snapshot).unwrap_err()),
        Failure::Replaced
    );
    assert_eq!(
        failure(
            app.apply_mobile(&device, &send, &|| Ok(ProcessSnapshot::Unavailable))
                .unwrap_err()
        ),
        Failure::Replaced
    );
    let queued = app.apply_mobile(&device, &send, &snapshot)?;
    assert_eq!(queued["state"], "QUEUED");
    let lost =
        super::transport::finish_response(queued.clone(), true, || Err(Failure::Blocked.into()));
    assert_eq!(failure(lost.unwrap_err()), Failure::Unknown);
    assert_eq!(actions::status(&app, &device, &send.key)?, queued);
    assert_eq!(app.apply_mobile(&device, &send, &snapshot)?, queued);
    assert!(actions::status(&app, &scope(), &send.key).is_err());
    {
        let db = app.store.lock()?;
        let target = actions::manager(&db, "project", "task", &snapshot()?)?.unwrap();
        let messages = actions::messages(&db, &device, "project", "task", Some(&target))?;
        assert_eq!(messages.len(), 1);
        assert!(messages[0].editable);
        assert!(actions::messages(&db, &scope(), "project", "task", Some(&target))?.is_empty());
    }
    assert_eq!(app.store.lock()?.query_row("SELECT COUNT(*) FROM project_ledger l JOIN audit_events e
        ON e.id=l.source_id WHERE l.kind='decision' AND l.task_id='task' AND e.actor_kind='human'
        AND e.event_code='human.command.applied' AND e.actor_id=?1 AND json_extract(e.detail_json,'$.detail.guidance')=?2",
        params![format!("mobile:{}",device.grant),queued["guidance"].as_str()],|r| r.get::<_,i64>(0))?,1);
    if let super::transport::Change::Guide { text, .. } = &mut send.change {
        text.push('!');
    }
    assert_eq!(
        failure(app.apply_mobile(&device, &send, &snapshot).unwrap_err()),
        Failure::Conflict
    );
    let edit = action(
        json!({"kind":"edit","recipient":recipient(&manager,2),"guidance":queued["guidance"],
        "revision":1,"text":"Check the tests first"}),
    );
    assert!(app.apply_mobile(&scope(), &edit, &snapshot).is_err());
    app.apply_mobile(&device, &edit, &snapshot)?;
    let stale = action(
        json!({"kind":"cancel","recipient":recipient(&manager,3),"guidance":queued["guidance"],"revision":1}),
    );
    assert_eq!(
        failure(app.apply_mobile(&device, &stale, &snapshot).unwrap_err()),
        Failure::Replaced
    );
    let cancel = action(
        json!({"kind":"cancel","recipient":recipient(&manager,3),"guidance":queued["guidance"],"revision":2}),
    );
    assert_eq!(
        app.apply_mobile(&device, &cancel, &snapshot)?["state"],
        "CANCELLED"
    );
    let next = action(json!({"kind":"guide","recipient":recipient(&manager,4),"text":"Read only"}));
    let next_receipt = app.apply_mobile(&device, &next, &snapshot)?;
    app.store.lock()?.execute(
        "UPDATE guidance_messages SET state='delivery_reserved',delivery_session_id=?1
        WHERE id=?2",
        params![manager.session_id, next_receipt["guidance"].as_str()],
    )?;
    let too_late = action(json!({"kind":"cancel","recipient":recipient(&manager,5),
        "guidance":next_receipt["guidance"],"revision":1}));
    assert_eq!(
        failure(app.apply_mobile(&device, &too_late, &snapshot).unwrap_err()),
        Failure::Replaced
    );
    app.store.lock()?.execute(
        "UPDATE guidance_messages SET state='delivery_unknown' WHERE id=?1",
        [next_receipt["guidance"].as_str()],
    )?;
    assert_eq!(
        actions::status(&app, &device, &next.key)?["state"],
        "UNCERTAIN"
    );
    app.store.lock()?.execute(
        "UPDATE guidance_messages SET state='abandoned' WHERE id=?1",
        [next_receipt["guidance"].as_str()],
    )?;
    let stale =
        action(json!({"kind":"guide","recipient":recipient(&manager,1),"text":"Old review"}));
    assert_eq!(
        failure(app.apply_mobile(&device, &stale, &snapshot).unwrap_err()),
        Failure::Replaced
    );
    let current =
        action(json!({"kind":"guide","recipient":recipient(&manager,5),"text":"New review"}));
    app.store.lock()?.execute(
        "UPDATE sessions SET status='exited' WHERE id=?1",
        [&manager.session_id],
    )?;
    assert_eq!(
        failure(app.apply_mobile(&device, &current, &snapshot).unwrap_err()),
        Failure::Replaced
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn switched_manager_inherits_desktop_guidance_only() -> Result<()> {
    let (root, app, old, _) = server_test_application();
    effective(&app, &old)?;
    let device = scope();
    let send = action(json!({"kind":"guide","recipient":recipient(&old,1),"text":"For A"}));
    let queued = app.apply_mobile(&device, &send, &|| live(&old))?;
    app.execute_human_command(&crate::domain::HumanCommand::Guidance {
        operation_id: "desktop".into(),
        task_id: "task".into(),
        role_generation_id: old.role_generation_id.clone(),
        expected_version: 2,
        body: "Desktop".into(),
    })?;
    app.store.lock()?.execute("INSERT INTO switch_intents(id,attempt_id,role,old_generation_id,
        requested_settings_revision,handoff_json,state,created_at,updated_at)
        VALUES('switch','attempt','manager',?1,2,'{}','ready_for_dispatch','2026-01-01','2026-01-01')",
        [&old.role_generation_id])?;
    let late = action(json!({"kind":"guide","recipient":recipient(&old,3),"text":"Late"}));
    assert_eq!(
        failure(
            app.apply_mobile(&device, &late, &|| live(&old))
                .unwrap_err()
        ),
        Failure::Replaced
    );
    let next = seed_binding(&app, "manager", 2, "replacement");
    app.store.lock()?.execute(
        "INSERT INTO launch_permits(id,attempt_id,role,settings_revision,
        switch_intent_id,state,created_at,consumed_generation_id)
        VALUES('permit','attempt','manager',2,'switch','consumed','2026-01-01',?1)",
        [&next.role_generation_id],
    )?;
    app.cancel_switched_mobile_guidance("switch")?;
    assert!(app.apply_mobile(&device, &late, &|| live(&old)).is_err());
    app.store
        .mark_switch_dispatched("switch", &next.role_generation_id)?;
    assert!(app.apply_mobile(&device, &late, &|| live(&old)).is_err());
    let status = actions::status(&app, &device, &send.key)?;
    assert_eq!(status["state"], "CANCELLED");
    assert_eq!(status["reason"], "REPLACED");
    let db = app.store.lock()?;
    assert!(db.query_row(
        "SELECT role_generation_id=?1 AND message_revision=1 AND state='cancelled'
        FROM guidance_messages WHERE id=?2",
        params![old.role_generation_id, queued["guidance"].as_str()],
        |r| r.get::<_, bool>(0)
    )?);
    assert!(db.query_row(
        "SELECT role_generation_id=?1 AND state='queued' FROM guidance_messages
        WHERE body='Desktop'",
        [&next.role_generation_id],
        |r| r.get::<_, bool>(0)
    )?);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM project_ledger WHERE kind='decision'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn acknowledgement_is_specific_to_the_authored_revision() -> Result<()> {
    let (root, app, manager, _) = server_test_application();
    effective(&app, &manager)?;
    let device = scope();
    let snapshot = || live(&manager);
    let send = action(json!({"kind":"guide","recipient":recipient(&manager,1),"text":"A"}));
    let queued = app.apply_mobile(&device, &send, &snapshot)?;
    let id = queued["guidance"].as_str().unwrap();
    let edit = action(json!({"kind":"edit","recipient":recipient(&manager,2),
        "guidance":id,"revision":1,"text":"B"}));
    app.apply_mobile(&device, &edit, &snapshot)?;
    app.store.lock()?.execute(
        "UPDATE guidance_messages SET state='acknowledged' WHERE id=?1",
        [id],
    )?;
    assert_eq!(
        actions::status(&app, &device, &send.key)?["state"],
        "UNCERTAIN"
    );
    assert_eq!(
        actions::status(&app, &device, &edit.key)?["state"],
        "ACKNOWLEDGED"
    );
    let another = action(json!({"kind":"guide","recipient":recipient(&manager,3),"text":"C"}));
    let original = app.apply_mobile(&device, &another, &snapshot)?;
    let other = original["guidance"].as_str().unwrap();
    app.execute_human_command(&crate::domain::HumanCommand::EditGuidance {
        operation_id: "desktop-edit".into(),
        task_id: "task".into(),
        guidance_id: other.into(),
        expected_version: 4,
        expected_revision: 1,
        body: "D".into(),
    })?;
    app.store.lock()?.execute(
        "UPDATE guidance_messages SET state='acknowledged' WHERE id=?1",
        [other],
    )?;
    let status = actions::status(&app, &device, &another.key)?;
    assert_eq!(status["state"], "UNCERTAIN");
    assert_eq!(status["reason"], "REPLACED");
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn interactive_codex_requires_watch_even_for_a_running_manager() -> Result<()> {
    use crate::providers::codex::{
        structured_writer::{MANAGER_TERMINAL, MODEL, TRIP_TRANSPORT},
        CATALOG_BRIDGE_VERSION,
    };
    let (root, app, manager, _) = server_test_application();
    effective(&app, &manager)?;
    let launch = json!({
        "argv":[crate::providers::CODEX_TRIP_BRIDGE],"executable_version":CATALOG_BRIDGE_VERSION,
        "provider":"codex","role":"manager","model":MODEL,"effort":"high",
        "security_policy":{"transport":TRIP_TRANSPORT,"manager_terminal":MANAGER_TERMINAL,
            "denied_read_floor":{"additional_denied_roots":[]}}
    });
    {
        let db = app.store.lock()?;
        db.execute(
            "UPDATE sessions SET executable_version=?1,launch_config_json=?2 WHERE id=?3",
            params![
                CATALOG_BRIDGE_VERSION,
                launch.to_string(),
                manager.session_id
            ],
        )?;
        assert!(crate::store::interactive_codex_manager(
            &db,
            &manager.session_id
        )?);
        assert!(actions::manager(&db, "project", "task", &live(&manager)?)?.is_none());
    }
    let send = action(json!({"kind":"guide","recipient":recipient(&manager,1),"text":"Continue"}));
    assert_eq!(
        failure(
            app.apply_mobile(&scope(), &send, &|| live(&manager))
                .unwrap_err()
        ),
        Failure::Replaced
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn reply_requires_the_exact_unsuperseded_manager_question() -> Result<()> {
    let (root, app, manager, _) = server_test_application();
    effective(&app, &manager)?;
    let device = scope();
    let snapshot = || live(&manager);
    let report = |id: &str| -> Result<()> {
        app.store.lock()?.execute("INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
            VALUES(?1,?1,?2,?3,'needs_input','Continue?','[]','{}','2026-01-02T00:00:00Z')",
            params![id,manager.session_id,manager.role_generation_id])?;
        Ok(())
    };
    report("q")?;
    {
        let db = app.store.lock()?;
        db.execute_batch(
            "UPDATE tasks SET attention='needs_input'; UPDATE attempts SET status='needs_input';",
        )?;
        db.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('hold','hold','service','attempt.attention.changed','attempt','attempt',?1,'2026-01-02T00:00:00Z')",
            [json!({"attention":"needs_input","reason":"role_needs_input","message":"Waiting","result_id":"q",
                "role_generation_id":manager.role_generation_id}).to_string()])?;
        let current = actions::manager(&db, "project", "task", &snapshot()?)?.unwrap();
        assert_eq!(current.question.unwrap().1, "Continue?");
        for mixed in [
            "Build failed with internal diagnostic details. Should I retry?",
            "Should I retry? Or should I skip the check?",
            "Continue with private context?",
        ] {
            db.execute("UPDATE role_results SET summary=?1 WHERE id='q'", [mixed])?;
            assert!(actions::manager(&db, "project", "task", &snapshot()?)?.is_none());
        }
        db.execute(
            "UPDATE role_results SET summary='Continue?' WHERE id='q'",
            [],
        )?;
    }
    let reply = |question| {
        action(
            json!({"kind":"reply","recipient":recipient(&manager,1),"question":question,"text":"Continue"}),
        )
    };
    assert!(app
        .apply_mobile(&device, &reply("wrong"), &snapshot)
        .is_err());
    let guide = action(json!({"kind":"guide","recipient":recipient(&manager,1),"text":"Continue"}));
    assert!(app.apply_mobile(&device, &guide, &snapshot).is_err());
    report("newer")?;
    assert_eq!(
        failure(
            app.apply_mobile(&device, &reply("q"), &snapshot)
                .unwrap_err()
        ),
        Failure::Replaced
    );
    app.store.lock()?.execute_batch("UPDATE role_results SET consumed_at=created_at;
        UPDATE audit_events SET detail_json=json_set(detail_json,'$.result_id','newer') WHERE id='hold';")?;
    assert_eq!(
        app.apply_mobile(&device, &reply("newer"), &snapshot)?["state"],
        "QUEUED"
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn permission_decision_rechecks_revision_boot_restore_and_delivery() -> Result<()> {
    permission_case("ALLOW_ONCE", false)?;
    permission_case("DENY", false)?;
    permission_case("ALLOW_ONCE", true)
}

fn permission_case(decision: &str, mac_first: bool) -> Result<()> {
    let (root, app, manager, _) = server_test_application();
    let writer = seed_binding(&app, "implementer", 3, "writer");
    effective(&app, &writer)?;
    let snapshot = || live(&writer);
    let device = scope();
    let boot = app.service_boot_id();
    let input = json!({"command":"git status","cwd":"/worktree"});
    let digest = crate::store::json_hash(&input)?;
    {
        let db = app.store.lock()?;
        db.execute_batch("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
            VALUES('work','attempt','server-boundary-project','/worktree','base','base','{}','ready','2026-01-01','2026-01-01');
            UPDATE sessions SET native_session_id='native',capability_key='policy';")?;
        db.execute("INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,created_at,deadline_at,state,updated_at)
            VALUES('request','hook','connection','codex','project','task','attempt',?1,?2,'implementer',?3,'native','/worktree','policy','exec_command',?4,?5,'2026-01-01T00:00:00Z','9999-01-01T00:00:00Z','pending','2026-01-01T00:00:00Z')",
            params![writer.session_id,writer.role_generation_id,boot,digest,input.to_string()])?;
        db.execute("INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('ask','hook','hook',?1,'permission.requested','permission_request','request',?2,'2026-01-01T00:00:00Z')",
            params![writer.role_generation_id,json!({"transcript_epoch":writer.transcript_epoch,"input_digest":digest}).to_string()])?;
    }
    let page = summary::queue(
        &app,
        &device,
        summary::Queue {
            offset: 0,
            limit: 1,
            needs_only: true,
        },
    )?;
    assert_eq!(page["tasks"][0]["wait"], "PERMISSION");
    {
        let db = app.store.lock()?;
        db.execute(
            "UPDATE workspaces SET policy_json=json_object('workspace_mode','unknown')",
            [],
        )?;
        assert!(actions::permissions(&db, "project", "task", boot, &snapshot()?)?.is_empty());
        if decision == "DENY" {
            db.execute_batch(
                "UPDATE projects SET repository_path='/worktree' WHERE id='project';
                UPDATE workspaces SET policy_json=json_object('workspace_mode','main_checkout');",
            )?;
        } else {
            db.execute("UPDATE workspaces SET policy_json=json_object('workspace_mode','isolated_worktree')",[])?;
        }
    }
    let requests =
        actions::permissions(&*app.store.lock()?, "project", "task", boot, &snapshot()?)?;
    let request = serde_json::to_value(&requests[0])?;
    assert_eq!(
        request["workspace"],
        if decision == "DENY" {
            "Original folder (.)"
        } else {
            "Separate copy (.)"
        }
    );
    assert!(!request.to_string().contains("/worktree"));
    assert_eq!(request["command"], "git status");
    if decision == "ALLOW_ONCE" && !mac_first {
        check_large_history(&app, &device, &manager, &writer, &request)?;
    }
    let decide = |revision, request_boot| {
        let mut target = request["target"].clone();
        target["revision"] = json!(revision);
        target["requestBoot"] = json!(request_boot);
        action(json!({"kind":"decide","decision":decision,"target":target}))
    };
    let reviewed = decide(1, boot);
    {
        let db = app.store.lock()?;
        db.execute(
            "UPDATE workspaces SET policy_json=json_object('workspace_mode',?1)",
            [if decision == "DENY" {
                "isolated_worktree"
            } else {
                "main_checkout"
            }],
        )?;
        assert!(actions::permissions(&db, "project", "task", boot, &snapshot()?)?.is_empty());
        db.execute(
            "UPDATE workspaces SET policy_json=json_object('workspace_mode',?1)",
            [if decision == "DENY" {
                "main_checkout"
            } else {
                "isolated_worktree"
            }],
        )?;
    }
    if mac_first {
        app.execute_human_command(&crate::domain::HumanCommand::DecidePermission {
            operation_id: "mac".into(),
            request_id: "request".into(),
            expected_revision: 1,
            decision: crate::domain::PermissionDecision::Deny,
            lifetime: None,
            reason: String::new(),
        })?;
        assert_eq!(
            failure(app.apply_mobile(&device, &reviewed, &snapshot).unwrap_err()),
            Failure::Replaced
        );
        assert_eq!(
            failure(actions::status(&app, &device, &reviewed.key).unwrap_err()),
            Failure::Unknown
        );
        std::fs::remove_dir_all(root)?;
        return Ok(());
    }
    assert!(app
        .apply_mobile(&device, &decide(1, "old"), &snapshot)
        .is_err());
    assert!(app
        .apply_mobile(&device, &decide(2, boot), &snapshot)
        .is_err());
    app.store.lock()?.execute(
        "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
        VALUES('database-restore-hold','attention_required','{}','2026-01-01','2026-01-01')",
        [],
    )?;
    assert_eq!(
        failure(app.apply_mobile(&device, &reviewed, &snapshot).unwrap_err()),
        Failure::Blocked
    );
    app.store.lock()?.execute(
        "DELETE FROM recovery_records WHERE id='database-restore-hold'",
        [],
    )?;
    assert_eq!(
        app.apply_mobile(&device, &reviewed, &snapshot)?["state"],
        "RECORDED"
    );
    assert_eq!(
        app.apply_mobile(&device, &reviewed, &snapshot)?["state"],
        "RECORDED"
    );
    let stored: String = app.store.lock()?.query_row(
        "SELECT state FROM permission_requests WHERE id='request'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        stored,
        if decision == "DENY" {
            "denied"
        } else {
            "approved_once"
        }
    );
    assert!(app
        .apply_mobile(&device, &decide(1, boot), &snapshot)
        .is_err());
    assert_eq!(
        app.store
            .lock()?
            .query_row("SELECT count(*) FROM permission_rules", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    if decision == "DENY" {
        app.store.lock()?.execute(
            "UPDATE permission_requests SET deadline_at='2000-01-01T00:00:00Z' WHERE id='request'",
            [],
        )?;
        crate::permissions::expire_deadlines(&app.store)?;
        assert_eq!(
            actions::status(&app, &device, &reviewed.key)?,
            json!({"key": reviewed.key, "state": "UNKNOWN"})
        );
        app.store.lock()?.execute(
            "UPDATE permission_requests SET delivery_state='reserved',reserved_behavior='deny'
            WHERE id='request' AND state='denied'",
            [],
        )?;
        crate::permissions::mark_response_delivered(&app.store, "connection")?;
        assert_eq!(
            actions::status(&app, &device, &reviewed.key)?["state"],
            "DELIVERED"
        );
    } else {
        crate::permissions::expire_connection(&app.store, "connection", "disconnected")?;
        assert_eq!(
            actions::status(&app, &device, &reviewed.key)?["state"],
            "UNKNOWN"
        );
    }
    *device.active.write().unwrap() = false;
    assert_eq!(
        failure(app.apply_mobile(&device, &reviewed, &snapshot).unwrap_err()),
        Failure::Revoked
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn check_large_history(
    app: &Application,
    device: &Scope,
    manager: &AttachmentBinding,
    writer: &AttachmentBinding,
    permission: &Value,
) -> Result<()> {
    use super::transport::{Kind, Reply, MAX_REPLY_BYTES};
    effective(app, manager)?;
    let actor = actions::actor(device, "project", Kind::Guide)?;
    let text = "\"".repeat(8192);
    {
        let mut connection = app.store.lock()?;
        let db = connection.transaction()?;
        for index in 0..=51 {
            let id = format!("message-{index}");
            let state = if index == 0 { "queued" } else { "acknowledged" };
            db.execute("INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
                VALUES(?1,'attempt',?2,?3,?4,'awaiting_supported_idle_boundary','2026-01-02T00:00:00Z')",
                params![id,manager.role_generation_id,text,state])?;
            db.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                VALUES(?1,?2,'human_command','hash',?3,'2026-01-02T00:00:00Z')",
                params![id,actor,json!({"entity_id":"task","detail":{"guidance":id,"message_revision":1}}).to_string()])?;
        }
        db.commit()?;
    }
    let detail = || {
        summary::detail_with_snapshot(
            app,
            device,
            summary::Detail {
                project: "project".into(),
                task: "task".into(),
            },
            || {
                let mut snapshot = live(writer)?;
                if let (ProcessSnapshot::Read(team), ProcessSnapshot::Read(extra)) =
                    (&mut snapshot, live(manager)?)
                {
                    team.extend(extra);
                }
                Ok(snapshot)
            },
        )
    };
    let mut data = detail()?;
    assert_eq!(data["summary"]["task"], "task");
    assert_eq!(&data["permissions"][0], permission);
    assert_eq!(data["manager"]["session"], manager.session_id);
    let messages = data["guidance"].as_array().unwrap();
    assert!((2..50).contains(&messages.len()));
    let (queued, recent) = messages.split_last().unwrap();
    assert_eq!(queued["guidance"], "message-0");
    assert_eq!(queued["editable"], true);
    for (index, message) in recent.iter().enumerate() {
        assert_eq!(message["guidance"], format!("message-{}", 51 - index));
    }
    assert!(messages
        .iter()
        .all(|m| m["text"].as_str() == Some(text.as_str())));
    let reply = Reply {
        version: 1,
        host: super::access::identity(app),
        grant: Some(device.grant.clone()),
        data: Some(&data),
        error: None,
    };
    let bytes = serde_json::to_vec(&reply)?.len();
    assert!(bytes <= MAX_REPLY_BYTES);
    assert!(bytes + serde_json::to_vec(&recent[0])?.len() >= MAX_REPLY_BYTES);
    let used = serde_json::to_vec(messages)?.len() - 2;
    data["guidance"] = json!([]);
    assert_eq!(
        super::transport::guidance_budget(app, &device.grant, &data)?,
        MAX_REPLY_BYTES - bytes + used
    );
    app.store.lock()?.execute(
        "UPDATE guidance_messages SET state='queued'
        WHERE id IN (SELECT id FROM guidance_messages ORDER BY rowid LIMIT 20)",
        [],
    )?;
    assert_eq!(failure(detail().unwrap_err()), Failure::Unknown);
    app.store
        .lock()?
        .execute("UPDATE guidance_messages SET state='queued'", [])?;
    assert_eq!(failure(detail().unwrap_err()), Failure::Blocked);
    Ok(())
}

#[test]
fn tool_display_rejects_unrepresented_effects_and_secrets() {
    for input in [
        json!({"command":"git status","env":{"TOKEN":"hidden"}}),
        json!({"command":"git status","cwd":"/other"}),
        json!({"command":"git status; echo secret"}),
        json!({"command":"git status","run_in_background":true}),
        json!({"command":"echo $TOKEN"}),
    ] {
        assert!(actions::command("claude", "Bash", &input, "/worktree").is_none());
    }
}
