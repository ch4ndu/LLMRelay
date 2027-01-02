use super::access::{failure, Config, Feature, Scope};
use super::transport::{Action, Failure, Group};
use super::{actions, summary};
use crate::domain::{AttachmentBinding, SessionOwner};
use crate::operations::Application;
use crate::server::web_operation_tests::{
    seed_binding, server_test_application, server_test_application_with_ready_worktree,
};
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
        links: Arc::new([super::network::Link::fixture()]),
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

pub(super) fn native_wait(app: &Application, member: &AttachmentBinding) -> Result<()> {
    let db = app.store.lock()?;
    db.execute(
        "UPDATE sessions SET native_session_id='watch-native' WHERE id=?1",
        [&member.session_id],
    )?;
    for (id, name, payload) in [
        ("watch-start", "SessionStart", json!({})),
        (
            "watch-prompt",
            "Notification",
            json!({
                "notification_type":"permission_prompt","message":"private prompt"
            }),
        ),
    ] {
        db.execute(
            "INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
               payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
             SELECT ?1,id,role_generation_id,provider,?2,native_session_id,?3,1,1,'fixture','trusted',
               '2026-01-05T00:00:00Z' FROM sessions WHERE id=?4",
            params![id, name, payload.to_string(), member.session_id],
        )?;
    }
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

fn setup_discovery(app: &Application) -> Result<()> {
    app.store.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,
            internal_purpose,queue_paused,created_at,updated_at)
         VALUES('fixture','Private setup','/fixture','internal-repo','base','trip_setup_fixture',1,'now','now');
         INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
         VALUES('validation','fixture','Private work','validation','paused','now','now');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
             setup_operation_id,legacy_migration_required,created_at,updated_at)
         VALUES('discovery','validation','context','planning','base',1,'held','setup',0,'now','now');
         INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,validation_task_id,
             discovery_attempt_id,state,target_inventory_json,proposal_json,created_at,updated_at)
         VALUES('setup','project','fixture','validation','discovery','discovery','{}','{}','now','now');
         INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,setup_operation_id,updated_at)
         VALUES('project','setup_in_progress','test','compatible','setup','now');
         INSERT INTO trip_setup_permits(id,setup_operation_id,attempt_id,fixture_project_id,
             fixture_repository_identity,role,profile_hash,settings_revision,purpose,approved_action,state,created_at)
         VALUES('permit','setup','discovery','fixture','internal-repo','manager','profile',1,
             'setup_discovery','bounded_inventory_and_contained_read','issued','now');
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
             authority_generation,created_at,updated_at)
         VALUES('discoverer','discovery','manager','codex',1,1,'running','owner','now','now');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
             transcript_epoch,setup_permit_id,launch_state,created_at,updated_at)
         VALUES('discovery-session','discoverer','codex','running','{}','test','epoch','permit','started','now','now');",
    )?;
    Ok(())
}

fn work_access_probe(app: &Application) -> Result<()> {
    app.store.lock()?.execute_batch(
        "UPDATE trip_setup_operations SET state='activated' WHERE id='setup';
         INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
             preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
         VALUES('config','project',1,'active','{}','{}','{}','{}','source','overlay','hash','now');
         UPDATE trip_project_state SET active_config_revision_id='config',readiness='ready' WHERE project_id='project';
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
             setup_operation_id,legacy_migration_required,created_at,updated_at)
         VALUES('probe','validation','work-access','implementation','base',1,'held','setup',0,'now','now');
         INSERT INTO trip_setup_permits(id,setup_operation_id,attempt_id,fixture_project_id,
             fixture_repository_identity,role,profile_hash,settings_revision,purpose,approved_action,nonce,state,created_at)
         VALUES('runtime','setup','probe','fixture','internal-repo','implementer','profile',1,
             'runtime_probe','ordinary_runtime_capability','bound','issued','now');
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
             authority_generation,created_at,updated_at)
         VALUES('validator','probe','implementer','codex',1,1,'running','validator','now','now');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
             transcript_epoch,setup_permit_id,launch_state,created_at,updated_at)
         VALUES('probe-session','validator','codex','running','{}','test','epoch','runtime','started','now','now');
         INSERT INTO trip_runtime_admissions(id,project_id,task_id,scope_hash,state,fresh_call_count,created_at,updated_at)
         VALUES('access','project','task','scope','running',1,'now','now');
         INSERT INTO trip_runtime_probes(admission_id,role,settings_revision,launch_config_json,profile_json,
             profile_hash,project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,
             capability_key,capability_identity_json,fixture_project_id,fixture_repository_identity,
             fixture_root,attempt_id,nonce,state,session_id,created_at,updated_at)
         VALUES('access','implementer',1,'{}','{}','profile','config','hash','adapter','hash',
             'policy','{}','fixture','internal-repo','/fixture','probe','bound','running','probe-session','now','now');",
    )?;
    Ok(())
}

fn setup_permission(app: &Application, session: &str, operation: &str) -> Result<()> {
    // Synthetic hook data only. Use the same command classifier as the Mac.
    let tool = "exec_command";
    let executable = "/fixture/agentpane";
    let command = match operation {
        "context" => json!([executable, "role", "context"]),
        "report" => json!([executable, "role", "report", "--json", "{}"]),
        "git status" => json!(operation),
        _ => unreachable!(),
    };
    let input = json!({"command":command,"cwd":"/fixture"});
    let db = app.store.lock()?;
    db.execute("DELETE FROM permission_requests WHERE id='private'", [])?;
    assert_eq!(db.execute(
        "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,
            task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,
            policy_fingerprint,tool_name,input_json,input_digest,created_at,deadline_at,state,updated_at)
         SELECT 'private','private-hook','private-connection',s.provider,'fixture','validation',g.attempt_id,
            s.id,g.id,g.role,?2,'native','/fixture','policy',?3,?4,?5,'2026-01-01T00:00:00Z',
            '9999-01-01T00:00:00Z','pending','2026-01-01T00:00:00Z'
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id WHERE s.id=?1",
        params![session, app.service_boot_id(), tool, input.to_string(), crate::store::json_hash(&input)?],
    )?, 1);
    let (mac, rules) = crate::permissions::state_rows(&db)?;
    let prompt = mac.iter().find(|p| p.id == "private").unwrap();
    assert!(prompt.actionable);
    assert_eq!(prompt.session_id, session);
    assert_eq!(prompt.tool_name, tool);
    assert_eq!(prompt.input, input);
    if operation == "git status" {
        assert_eq!(
            actions::command("codex", tool, &prompt.input, "/fixture").as_deref(),
            Some(operation)
        );
    } else {
        assert!(crate::permissions::is_direct_role_command(
            crate::domain::Provider::Codex,
            tool,
            &prompt.input,
            std::path::Path::new(executable),
            operation,
        ));
    }
    assert!(rules.is_empty());
    Ok(())
}

#[test]
fn setup_projects_only_current_owner_status_and_keeps_permissions_on_mac() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let device = scope();
    let page = || {
        summary::queue(
            &app,
            &device,
            summary::Queue {
                offset: 0,
                limit: 1,
                needs_only: true,
                ..Default::default()
            },
        )
    };
    setup_discovery(&app)?;
    app.store
        .lock()?
        .execute("UPDATE tasks SET archived_at='now' WHERE id='task'", [])?;
    assert_eq!(
        summary::queue(
            &app,
            &device,
            summary::Queue {
                offset: 0,
                limit: 1,
                needs_only: false,
                ..Default::default()
            }
        )?["total"],
        0
    );
    let mut unshared = scope();
    unshared.config.projects = vec!["fixture".into()];
    for session in ["discovery-session", "probe-session"] {
        if session == "probe-session" {
            work_access_probe(&app)?;
        }
        assert_eq!(page()?["projects"][0]["setup"], "checking");
        for operation in ["context", "report", "git status"] {
            setup_permission(&app, session, operation)?;
            let value = page()?;
            assert_eq!(value["projects"][0]["project"], "project");
            assert_eq!(value["projects"][0]["setup"], "mac");
            assert_eq!(value["needsCount"], 0);
            assert_eq!(value["tasks"], json!([]));
            for private in [
                operation,
                "exec_command",
                "fixture",
                "validation",
                "private",
                session,
            ] {
                assert!(!value.to_string().contains(private));
            }
            let hidden = summary::queue(
                &app,
                &unshared,
                summary::Queue {
                    offset: 0,
                    limit: 1,
                    needs_only: false,
                    ..Default::default()
                },
            )?;
            assert_eq!(hidden["projects"], json!([]));
            assert_eq!(hidden["tasks"], json!([]));
        }
        let revoked = scope();
        let read = || {
            summary::queue(
                &app,
                &revoked,
                summary::Queue {
                    offset: 0,
                    limit: 1,
                    needs_only: false,
                    ..Default::default()
                },
            )
        };
        assert_eq!(read()?["projects"][0]["setup"], "mac");
        *revoked.active.write().unwrap() = false;
        assert_eq!(failure(read().unwrap_err()), Failure::Revoked);
        if session == "discovery-session" {
            app.store
                .lock()?
                .execute("UPDATE trip_setup_operations SET state='activated'", [])?;
            assert!(page()?["projects"][0].get("setup").is_none());
        }
    }
    // Leave the original probe and its Mac wait active. A more recent
    // admission for the same owner, task and role must supersede both.
    app.store.lock()?.execute_batch(
        "INSERT INTO trip_runtime_admissions(id,project_id,task_id,scope_hash,state,fresh_call_count,created_at,updated_at)
         VALUES('next','project','task','new','authorized',1,'now','now');
         INSERT INTO trip_runtime_probes(admission_id,role,settings_revision,launch_config_json,profile_json,
             profile_hash,project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,
             capability_key,capability_identity_json,fixture_project_id,fixture_repository_identity,
             fixture_root,nonce,state,created_at,updated_at)
         VALUES('next','implementer',2,'{}','{}','new','config','hash','adapter','hash',
             'policy','{}','fixture','internal-repo','/fixture','next','authorized','now','now');",
    )?;
    assert_eq!(page()?["projects"][0]["setup"], "checking");
    app.store.lock()?.execute_batch(
        "UPDATE trip_runtime_probes SET state='published' WHERE admission_id='next';
         UPDATE trip_runtime_admissions SET state='ready' WHERE id='next';",
    )?;
    assert!(page()?["projects"][0].get("setup").is_none());
    *device.active.write().unwrap() = false;
    assert_eq!(failure(page().unwrap_err()), Failure::Revoked);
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
                ..Default::default()
            },
        )
    };
    let all = page(&device, false)?;
    assert_eq!(all["queueViewVersion"], 1);
    assert_eq!(all["scopedTotal"], 2);
    assert_eq!(all["total"], 2);
    assert_eq!(all["needsCount"], 1);
    assert_eq!(all["tasks"][0]["task"], "task");
    assert_eq!(all["tasks"][0]["slots"], 1);
    assert_eq!(all["tasks"][0]["phase"], "paused");
    assert_eq!(all["tasks"][0]["group"], "NEEDS");
    assert_eq!(all["tasks"][0]["next"], "OPEN_MAC");
    assert!(all["tasks"][0].get("progress").is_none());
    assert!(!all.to_string().contains("hidden"));
    assert!(!all.to_string().contains("Private chat"));
    assert_eq!(page(&device, true)?["total"], 1);
    for (queue_view_version, group, priority, expected) in [
        (None, Some(Group::Needs), None, Failure::Invalid),
        (None, None, Some(1), Failure::Invalid),
        (Some(1), Some(Group::Done), None, Failure::Invalid),
        (Some(2), None, None, Failure::Unsupported),
    ] {
        let input = summary::Queue {
            offset: 0,
            limit: 1,
            needs_only: true,
            queue_view_version,
            group,
            priority,
        };
        let result = summary::queue(&app, &device, input);
        assert_eq!(failure(result.unwrap_err()), expected);
    }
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
fn frozen_decisions_follow_the_shown_attempt_and_require_valid_evidence() -> Result<()> {
    let (root, app, ..) = server_test_application();
    app.store.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('p','Decisions','/decisions','decisions','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('t','p','Choose','backlog','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
             legacy_migration_required,created_at,updated_at)
           VALUES('a','t','context','planning','base',1,'held',0,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
    )?;
    let mut device = scope();
    device.config.projects = vec!["p".into()];
    device.config.features = vec![Feature::Monitor];
    let read = |device: &Scope, task: &str| {
        summary::detail_with_snapshot(
            &app,
            device,
            summary::Detail {
                project: "p".into(),
                task: task.into(),
            },
            || Ok(ProcessSnapshot::Unavailable),
        )
    };
    assert!(read(&device, "t")?.get("frozenDecisions").is_none());
    let (entry, manifest) = crate::knowledge::freeze_decision_fixture(&app.store)?;
    let expected = json!({"status":"FROZEN","count":1,
        "frozenAt":summary::millis(&manifest.created_at)?});
    let shown = read(&device, "t")?;
    assert_eq!(shown["summary"]["attempt"], "a");
    assert_eq!(shown["frozenDecisions"], expected);
    for private in [
        manifest.id.as_str(),
        entry.id.as_str(),
        "ChosenPolicy",
        "OmittedPolicy",
    ] {
        assert!(!shown.to_string().contains(private));
    }
    let page = summary::queue(
        &app,
        &device,
        summary::Queue {
            limit: 5,
            ..Default::default()
        },
    )?;
    assert_eq!(page["tasks"][0]["task"], "t");
    assert!(!page.to_string().contains("frozenDecisions"));

    let mut withdrawn = scope();
    withdrawn.config.projects = vec!["p".into()];
    withdrawn.config.features = vec![Feature::Guidance];
    for refused in [&withdrawn, &scope()] {
        assert_eq!(
            failure(read(refused, "t").unwrap_err()),
            Failure::Unauthorized
        );
    }
    assert_eq!(
        failure(read(&device, "task").unwrap_err()),
        Failure::Replaced
    );

    let rewrite = |column: &str, value: &str| -> Result<()> {
        let db = app.store.lock()?;
        let guard: String = db.query_row(
            "SELECT sql FROM sqlite_master WHERE type='trigger' AND name='knowledge_manifest_immutable_update'",
            [],
            |row| row.get(0),
        )?;
        db.execute_batch(&format!(
            "DROP TRIGGER knowledge_manifest_immutable_update;
             UPDATE knowledge_manifests SET {column}={value};
             {guard};"
        ))?;
        Ok(())
    };
    for (column, invalid) in [
        ("manifest_hash", "'changed'"),
        ("created_at", "'missing'"),
        ("manifest_json", "json_set(manifest_json,'$.unsupported',1)"),
    ] {
        let original: String = app.store.lock()?.query_row(
            &format!("SELECT quote({column}) FROM knowledge_manifests"),
            [],
            |row| row.get(0),
        )?;
        rewrite(column, invalid)?;
        let hidden = read(&device, "t")?;
        assert!(hidden.get("frozenDecisions").is_none(), "{column}");
        assert_eq!(hidden["summary"], shown["summary"]);
        rewrite(column, &original)?;
        assert_eq!(read(&device, "t")?["frozenDecisions"], expected);
    }

    app.store.lock()?.execute_batch(
        "INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,
             admission_state,workspace_mode,created_at,updated_at)
           VALUES('t','trip',1,'selection','draft','isolated_worktree','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         UPDATE attempts SET status='cancelled' WHERE id='a';
         INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
           VALUES('fresh','t','a','fresh_plan','planning','{}','2026-01-01T00:00:00Z');",
    )?;
    for (lifecycle, returned) in [
        ("in_progress", false),
        ("backlog", true),
        ("in_progress", false),
    ] {
        app.store
            .lock()?
            .execute("UPDATE tasks SET lifecycle=?1 WHERE id='t'", [lifecycle])?;
        let current = read(&device, "t")?;
        if returned {
            assert!(current["summary"]["attempt"].is_null());
            assert!(current.get("frozenDecisions").is_none());
        } else {
            assert_eq!(current["summary"]["attempt"], "a");
            assert_eq!(current["frozenDecisions"], expected);
        }
    }

    app.store.lock()?.execute_batch(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
             legacy_migration_required,created_at,updated_at)
         VALUES('b','t','next-context','planning','base',1,'held',0,'2026-01-02T00:00:00Z','2026-01-02T00:00:00Z')",
    )?;
    let replaced = read(&device, "t")?;
    assert_eq!(replaced["summary"]["attempt"], "b");
    assert!(replaced.get("frozenDecisions").is_none());
    *device.active.write().unwrap() = false;
    assert_eq!(failure(read(&device, "t").unwrap_err()), Failure::Revoked);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn guidance_replay_edit_conflict_and_ledger_are_bound_to_the_grant() -> Result<()> {
    let (root, app, manager, _) = server_test_application_with_ready_worktree();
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
    let (root, app, old, _) = server_test_application_with_ready_worktree();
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
    let (root, app, manager, _) = server_test_application_with_ready_worktree();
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
    let (root, app, manager, _) = server_test_application_with_ready_worktree();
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
            "UPDATE sessions SET executable_version=?1,launch_config_json=json_patch(launch_config_json,?2) WHERE id=?3",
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

// Model a resumed provider after the real interrupt/exit transaction. Keep
// the native thread and generation, rotate the process, epoch and credential.
fn resumed_phone_manager(
    app: &Application,
    previous: &AttachmentBinding,
    context: &crate::domain::RoleContext,
) -> Result<(AttachmentBinding, crate::domain::RoleContext)> {
    let mut manager = previous.clone();
    manager.transcript_epoch = Uuid::new_v4().to_string();
    manager.process.pid += 100;
    manager.process.process_group_id += 100;
    manager.process.native_start_marker = "resumed-fixture".into();
    let resumed = crate::domain::RoleContext {
        credential_id: Uuid::new_v4().to_string(),
        transcript_epoch: manager.transcript_epoch.clone(),
        ..context.clone()
    };
    let mut db = app.store.lock()?;
    let tx = db.transaction()?;
    tx.execute(
        "UPDATE role_credentials SET revoked_at=COALESCE(revoked_at,'now')
        WHERE role_generation_id=?1",
        [&manager.role_generation_id],
    )?;
    tx.execute(
        "INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
        VALUES(?1,?2,?1,?3,'now')",
        params![
            resumed.credential_id,
            manager.role_generation_id,
            json!(resumed.permissions).to_string()
        ],
    )?;
    assert_eq!(
        tx.execute(
            "UPDATE sessions SET status='running',launch_state='started',resume_count=1,
        capability_key='fixture',transcript_epoch=?1,process_identity_json=?2,exit_json=NULL,
        readiness_state='unknown' WHERE id=?3 AND status='exited' AND transcript_epoch=?4",
            params![
                manager.transcript_epoch,
                serde_json::to_string(&manager.process)?,
                manager.session_id,
                previous.transcript_epoch
            ]
        )?,
        1
    );
    tx.execute(
        "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,
        launch_config_json,capability_key,capability_identity_json,state,process_identity_json,
        prior_transcript_epoch,hook_event_boundary_rowid,created_at,updated_at)
        SELECT 'resume',id,1,transcript_epoch,launch_config_json,capability_key,'{}','running',
          process_identity_json,?2,(SELECT MAX(rowid) FROM hook_events WHERE session_id=?1),
          '2026-01-03T00:00:00Z','2026-01-03T00:00:00Z' FROM sessions WHERE id=?1",
        params![manager.session_id, previous.transcript_epoch],
    )?;
    tx.execute(
        "UPDATE role_generations SET status='running' WHERE id=?1",
        [&manager.role_generation_id],
    )?;
    tx.commit()?;
    Ok((manager, resumed))
}

#[test]
fn structured_phone_answer_needs_the_original_turn_and_explicit_ack() -> Result<()> {
    use crate::domain::{HookEnvelope, Provider, RoleContext, RoleKind, RolePeerProvenance};
    use crate::provider_compatibility::{AuthorityBinding, BundleSet};
    use crate::providers::codex::{
        structured_writer::{MANAGER_TERMINAL, MODEL, TRIP_TRANSPORT, ULTRA_VERSION},
        CATALOG_BRIDGE_VERSION,
    };
    use futures_util::FutureExt;
    enum Event {
        Immediate,
        Keyboard,
        Unavailable,
        Permission,
        Switch,
        Revoked,
        Interrupted,
        Exited,
        ListenerLost,
        ClaimedThenInterrupted,
        ClaimedThenRevoked,
        SwitchingInterrupt,
        MismatchedReceipt,
    }
    for (effort, event) in [
        ("medium", Event::Immediate),
        ("high", Event::Immediate),
        ("ultra", Event::Immediate),
        ("high", Event::Keyboard),
        ("high", Event::Switch),
        ("high", Event::Revoked),
        ("high", Event::Interrupted),
        ("high", Event::Unavailable),
        ("high", Event::Permission),
        ("high", Event::Exited),
        ("high", Event::ListenerLost),
        ("high", Event::ClaimedThenInterrupted),
        ("high", Event::ClaimedThenRevoked),
        ("high", Event::SwitchingInterrupt),
        ("high", Event::MismatchedReceipt),
    ] {
        let (root, app, manager, other) = server_test_application_with_ready_worktree();
        effective(&app, &manager)?;
        let device = app.mobile.pair_fixture(&app)?;
        let snapshot = || live(&manager);
        let thread = Uuid::new_v4().to_string();
        let version = if effort == "ultra" {
            ULTRA_VERSION
        } else {
            CATALOG_BRIDGE_VERSION
        };
        let cwd = root
            .join("artifacts/worktrees")
            .join(Uuid::new_v4().to_string());
        std::fs::create_dir_all(&cwd)?;
        let mut launch = json!({
            "argv":[crate::providers::CODEX_TRIP_BRIDGE],"executable_version":version,
            "provider":"codex","role":"manager","model":MODEL,"effort":effort,"cwd":cwd,
            "security_policy":{"transport":TRIP_TRANSPORT,"instance_root":root,
                "denied_read_floor":{"additional_denied_roots":[]}}
        });
        if effort == "ultra" {
            let catalog = crate::catalog::Catalog::for_tests(
                Provider::Codex,
                version,
                CATALOG_BRIDGE_VERSION,
                "trip:manager",
            );
            let mapping = BundleSet::embedded().with_catalog(catalog).resolve(
                Provider::Codex,
                version,
                RoleKind::Manager,
            )?;
            launch["compatibility"] = json!(AuthorityBinding::from(&mapping));
        }
        let context = RoleContext {
            project_id: "project".into(),
            task_id: "task".into(),
            attempt_id: "attempt".into(),
            role_generation_id: manager.role_generation_id.clone(),
            session_id: manager.session_id.clone(),
            credential_id: manager.role_generation_id.clone(),
            transcript_epoch: manager.transcript_epoch.clone(),
            configuration_revision: 1,
            role: RoleKind::Manager,
            provider: Provider::Codex,
            lane_id: "default".into(),
            permissions: crate::store::role_permissions(RoleKind::Manager),
        };
        let record_hook = |owner: &RoleContext,
                           binding: &AttachmentBinding,
                           name: &str,
                           turn: &str,
                           proof: Option<Value>| {
            let peer = RolePeerProvenance {
                peer_pid: binding.process.pid,
                managed_root_pid: binding.process.pid,
                peer_process_group_id: binding.process.process_group_id,
                peer_start_marker: binding.process.native_start_marker.clone(),
                managed_root_start_marker: binding.process.native_start_marker.clone(),
                state: "managed_process_group_untrusted_payload".into(),
            };
            let mut payload = json!({"transport":TRIP_TRANSPORT,"model":MODEL,"effort":effort,
                "hook_event_name":name,"session_id":thread,"turn_id":turn,"cwd":cwd});
            if let Some(proof) = proof {
                payload["phone_reply"] = proof;
            }
            app.store.save_hook_event(
                owner,
                &HookEnvelope {
                    provider: Provider::Codex,
                    payload,
                },
                &peer,
            )
        };
        let hook = |name: &str, turn: &str, proof: Option<Value>| {
            record_hook(&context, &manager, name, turn, proof)
        };
        {
            let db = app.store.lock()?;
            db.execute(
                "UPDATE workspaces SET path=?1 WHERE attempt_id='attempt'",
                [cwd.to_str().unwrap()],
            )?;
            db.execute(
                "UPDATE sessions SET launch_config_json=json_set(launch_config_json,'$.cwd',?1) WHERE id=?2",
                params![cwd.to_str(), other.session_id],
            )?;
            db.execute(
                "UPDATE role_credentials SET permissions_json=?1",
                [json!(context.permissions).to_string()],
            )?;
            db.execute(
                "UPDATE sessions SET launch_config_json=?1,executable_version=?2 WHERE id=?3",
                params![launch.to_string(), version, manager.session_id],
            )?;
            assert!(!crate::store::terminal_input_supported(
                &db,
                &manager.session_id
            )?);
            launch["security_policy"]["manager_terminal"] = json!(MANAGER_TERMINAL);
            db.execute(
                "UPDATE sessions SET launch_config_json=?1 WHERE id=?2",
                params![launch.to_string(), manager.session_id],
            )?;
        }
        let question = |id: &str| -> Result<()> {
            let db = app.store.lock()?;
            db.execute_batch(
                "UPDATE tasks SET attention='needs_input';
                UPDATE attempts SET status='needs_input',legacy_migration_required=0;",
            )?;
            db.execute(
                "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,
                summary,evidence_json,metadata_json,created_at)
                VALUES(?3,?3,?1,?2,'needs_input','Continue?','[]','{}','2026-01-02T00:00:00Z')",
                params![manager.session_id, manager.role_generation_id, id],
            )?;
            db.execute("INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,
                entity_kind,entity_id,detail_json,created_at)
                VALUES(?4,?4,'role',?1,'role.result.recorded','session',?2,?3,'2026-01-02T00:00:00Z')",
                params![manager.role_generation_id, manager.session_id, json!({"result_id":id}).to_string(), id])?;
            db.execute("INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,
                entity_id,detail_json,created_at)
                VALUES(?2,?2,'service','attempt.attention.changed','attempt','attempt',?1,'2026-01-02T00:00:00Z')",
                params![json!({"attention":"needs_input","reason":"role_needs_input","message":"Waiting",
                    "result_id":id,"role_generation_id":manager.role_generation_id}).to_string(), format!("hold-{id}")])?;
            assert!(actions::manager(&db, "project", "task", &snapshot()?)?.is_none());
            Ok(())
        };
        hook("SessionStart", "first", None)?;
        hook("UserPromptSubmit", "first", None)?;
        question("q")?;
        hook("Stop", "first", None)?;
        let current =
            actions::manager(&*app.store.lock()?, "project", "task", &snapshot()?)?.unwrap();
        assert!(current.recipient.binding.is_some());
        for change in [
            "UPDATE sessions SET launch_config_json=json_remove(launch_config_json,'$.security_policy.manager_terminal')",
            "UPDATE sessions SET launch_config_json=json_set(launch_config_json,
                '$.security_policy.denied_read_floor.additional_denied_roots',json_array('fixture'))",
            "UPDATE sessions SET executable_version='unsupported'",
            "UPDATE sessions SET resume_count=1",
            "UPDATE role_results SET summary='Private text. Continue?'",
            "UPDATE role_credentials SET revoked_at='now'",
        ] {
            let mut db = app.store.lock()?;
            let tx = db.transaction()?;
            tx.execute(change, [])?;
            assert!(actions::manager(&tx, "project", "task", &snapshot()?)?.is_none(), "{change}");
            tx.rollback()?;
        }
        let body = format!(" {}\n", "é".repeat(4095));
        let reply = || {
            action(json!({"kind":"reply","recipient":current.recipient,
            "question":"q","text":body}))
        };
        app.store.lock()?.execute(
            "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
             VALUES('other','attempt',?1,'waiting','queued','engine_role_report_reminder','now')",
            [&other.role_generation_id],
        )?;
        assert!(actions::manager(&*app.store.lock()?, "project", "task", &snapshot()?)?.is_none());
        assert!(app.apply_mobile(&device, &reply(), &snapshot).is_err());
        app.store
            .lock()?
            .execute("DELETE FROM guidance_messages WHERE id='other'", [])?;
        for invalid in ["  ".to_owned(), "x".repeat(8193)] {
            let bad = action(json!({"kind":"reply","recipient":current.recipient,
                "question":"q","text":invalid}));
            assert!(app.apply_mobile(&device, &bad, &snapshot).is_err());
        }
        // A detached process can exit without receiving even the initial wake.
        if !matches!(event, Event::Exited) {
            app.supervisor.attach_manager_notice_fixture(&manager)?;
        }
        let wait = || {
            app.supervisor.wait_for_manager_notice(
                &manager.session_id,
                &manager.role_generation_id,
                &manager.transcript_epoch,
            )
        };
        let mut wake = std::pin::pin!(wait());
        if !matches!(event, Event::Exited) {
            assert!(wake.as_mut().now_or_never().is_none());
        }
        let request = reply();
        let queued = app.apply_mobile(&device, &request, &snapshot)?;
        assert_eq!(queued["state"], "QUEUED");
        let id = queued["guidance"].as_str().unwrap();
        assert!(app.roles.deliver_guidance(id).is_err());
        assert!(app.store.acknowledge_guidance(&context, id).is_err());
        let claim = |grant: &Scope| {
            app.store
                .claim_phone_reply(&context, grant, app.service_boot_id(), &snapshot()?)
        };
        let keyboard = || {
            app.store.acquire_input_lease(
                &manager.session_id,
                "fixture",
                "owner",
                &serde_json::to_string(&manager.process)?,
                &manager.role_generation_id,
                "2999-01-01T00:00:00Z",
            )
        };
        if matches!(event, Event::Keyboard) {
            keyboard()?;
        }
        if !matches!(
            event,
            Event::Exited | Event::Interrupted | Event::Revoked | Event::ListenerLost
        ) {
            wake.now_or_never()
                .expect("queue commit must wake this invocation")?;
        }
        if matches!(
            event,
            Event::Keyboard | Event::Unavailable | Event::Permission
        ) {
            if matches!(event, Event::Permission) {
                app.store.lock()?.execute(
                    "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,
                       project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,
                       native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,
                       created_at,deadline_at,state,updated_at)
                     VALUES('competing','hook','connection','codex','project','task','attempt',?1,?2,
                       'explorer',?3,'other','/fixture','policy','exec_command','digest','{}',
                       '2026-01-01T00:00:00Z','2999-01-01T00:00:00Z','pending','now')",
                    params![other.session_id, other.role_generation_id, app.service_boot_id()],
                )?;
            }
            // One real wake, one claim. Only the claim sees the interruption.
            let observed = if matches!(event, Event::Unavailable) {
                ProcessSnapshot::Unavailable
            } else {
                snapshot()?
            };
            assert!(app
                .store
                .claim_phone_reply(&context, &device, app.service_boot_id(), &observed,)?
                .is_none());
            if matches!(event, Event::Keyboard) {
                app.store
                    .release_input_lease(&manager.session_id, "fixture")?;
            } else if matches!(event, Event::Permission) {
                app.store
                    .lock()?
                    .execute("DELETE FROM permission_requests WHERE id='competing'", [])?;
            }
            let restored = snapshot()?;
            assert!(actions::manager(&*app.store.lock()?, "project", "task", &restored)?.is_none());
            let receipt = actions::status(&app, &device, &request.key)?;
            assert_eq!(receipt["state"], "CANCELLED");
            assert_eq!(receipt["reason"], "WATCH");
            assert_eq!(receipt["guidance"], id);
            assert!(app.store.lock()?.query_row(
                "SELECT state='cancelled' AND written_at IS NULL AND delivery_session_id IS NULL
                    AND submitted_text IS NULL AND submitted_digest IS NULL
                 FROM guidance_messages WHERE id=?1",
                [id],
                |row| row.get::<_, bool>(0),
            )?);
            assert!(wait().now_or_never().is_none());
            // A later turn can ask the same words as a distinct question.
            app.store
                .lock()?
                .execute("UPDATE role_results SET consumed_at='now' WHERE id='q'", [])?;
            hook("UserPromptSubmit", "next", None)?;
            question("next-question")?;
            hook("Stop", "next", None)?;
            let next =
                actions::manager(&*app.store.lock()?, "project", "task", &restored)?.unwrap();
            assert_eq!(next.question.unwrap().0, "next-question");
            assert_ne!(next.recipient.binding, current.recipient.binding);
            assert_eq!(actions::status(&app, &device, &request.key)?, receipt);
            std::fs::remove_dir_all(root)?;
            continue;
        }
        if matches!(event, Event::MismatchedReceipt) {
            // The right grant and session alone cannot authorize cancellation.
            assert_eq!(
                app.store.lock()?.execute(
                    "UPDATE operation_receipts SET request_hash='different' WHERE operation_id=?1",
                    [request.key.operation.to_string()],
                )?,
                1
            );
            app.mobile.revoke_fixture(&device.grant)?;
            app.store.mark_interrupt_requested(&manager.session_id)?;
            assert!(app.store.lock()?.query_row(
                "SELECT state='queued' AND reason='mobile_manager_reply' FROM guidance_messages WHERE id=?1",
                [id], |row| row.get::<_, bool>(0),
            )?);
            std::fs::remove_dir_all(root)?;
            continue;
        }
        if matches!(
            event,
            Event::Revoked
                | Event::Interrupted
                | Event::Exited
                | Event::ListenerLost
                | Event::ClaimedThenInterrupted
                | Event::ClaimedThenRevoked
        ) {
            let claimed = matches!(
                event,
                Event::ClaimedThenInterrupted | Event::ClaimedThenRevoked
            );
            if claimed {
                assert_eq!(claim(&device)?.unwrap()["id"], id);
                assert_eq!(
                    actions::status(&app, &device, &request.key)?["state"],
                    "UNCERTAIN"
                );
            }
            // No bridge claim after the authority disappears, even if the
            // process exits before handling its notification.
            let revoked = matches!(
                event,
                Event::Revoked | Event::ListenerLost | Event::ClaimedThenRevoked
            );
            let expected = if claimed { "UNCERTAIN" } else { "CANCELLED" };
            let next_device = if revoked {
                if matches!(event, Event::ListenerLost) {
                    app.mobile.failed(&device.links)?;
                } else {
                    app.mobile.revoke_fixture(&device.grant)?;
                }
                assert!(app.mobile.guidance_scope("project")?.is_none());
                assert_eq!(
                    failure(actions::status(&app, &device, &request.key).unwrap_err()),
                    Failure::Revoked
                );
                // Retirement must already be durable before another pairing.
                assert_eq!(
                    app.store.lock()?.query_row(
                        "SELECT state FROM guidance_messages WHERE id=?1",
                        [id],
                        |r| r.get::<_, String>(0),
                    )?,
                    if claimed {
                        "delivery_unknown"
                    } else {
                        "cancelled"
                    }
                );
                let fresh = app.mobile.pair_fixture(&app)?;
                assert_ne!(fresh.grant, device.grant);
                assert_eq!(
                    failure(actions::status(&app, &fresh, &request.key).unwrap_err()),
                    Failure::Unknown
                );
                assert!(
                    actions::messages(&*app.store.lock()?, &fresh, "project", "task", None)?
                        .is_empty()
                );
                fresh
            } else {
                if !matches!(event, Event::Exited) {
                    app.store.mark_interrupt_requested(&manager.session_id)?;
                    assert_eq!(
                        actions::status(&app, &device, &request.key)?["state"],
                        expected
                    );
                }
                assert!(app.store.update_session_exit(
                    &manager.session_id,
                    &manager.transcript_epoch,
                    &serde_json::to_string(&manager.process)?,
                    r#"{"process_group_quiescent":true}"#,
                )?);
                let receipt = actions::status(&app, &device, &request.key)?;
                assert_eq!(receipt["state"], expected);
                assert_eq!(receipt["reason"], if claimed { "UNKNOWN" } else { "WATCH" });
                device.clone()
            };
            if claimed {
                assert!(app.store.lock()?.query_row(
                    "SELECT state='delivery_unknown' AND reason GLOB 'phone_claim:*'
                     AND delivery_session_id=?2 AND submitted_at IS NULL AND acknowledged_at IS NULL
                     FROM guidance_messages WHERE id=?1",
                    params![id, manager.session_id],
                    |row| row.get::<_, bool>(0),
                )?);
                std::fs::remove_dir_all(root)?;
                continue;
            }
            assert!(app.store.lock()?.query_row(
                "SELECT state='cancelled' AND reason=?2 AND message_revision=1
                    AND delivery_session_id IS NULL AND delivery_transcript_epoch IS NULL
                    AND delivery_resume_invocation_id IS NULL AND written_at IS NULL
                    AND submitted_at IS NULL AND submitted_text IS NULL AND submitted_digest IS NULL
                    AND acknowledged_at IS NULL FROM guidance_messages WHERE id=?1",
                params![id, actions::MAC_REPLY],
                |row| row.get::<_, bool>(0),
            )?);
            app.store
                .lock()?
                .execute("UPDATE role_results SET consumed_at='now' WHERE id='q'", [])?;
            let (active, owner) = if revoked {
                (manager.clone(), context.clone())
            } else {
                let (resumed, owner) = resumed_phone_manager(&app, &manager, &context)?;
                app.supervisor.attach_manager_notice_fixture(&resumed)?;
                record_hook(&owner, &resumed, "SessionStart", "resumed", None)?;
                (resumed, owner)
            };
            record_hook(&owner, &active, "UserPromptSubmit", "resumed", None)?;
            question("another")?;
            record_hook(&owner, &active, "Stop", "resumed", None)?;
            let active_snapshot = || live(&active);
            let next =
                actions::manager(&*app.store.lock()?, "project", "task", &active_snapshot()?)?
                    .unwrap();
            assert_eq!(next.question.unwrap().0, "another");
            assert_ne!(next.recipient.binding, current.recipient.binding);
            let fresh_reply = || {
                action(json!({"kind":"reply","recipient":next.recipient,
                "question":"another","text":"New answer"}))
            };
            let fresh = app.apply_mobile(&next_device, &fresh_reply(), &active_snapshot)?;
            assert_eq!(fresh["state"], "QUEUED");
            assert_ne!(fresh["guidance"], id);
            assert!(app
                .apply_mobile(&next_device, &fresh_reply(), &active_snapshot)
                .is_err());
            let next_claim = || {
                app.store.claim_phone_reply(
                    &owner,
                    &next_device,
                    app.service_boot_id(),
                    &active_snapshot()?,
                )
            };
            let payload = next_claim()?.unwrap();
            assert_eq!(payload["id"], fresh["guidance"]);
            assert_eq!(payload["text"], "New answer");
            assert!(next_claim()?.is_none());
            std::fs::remove_dir_all(root)?;
            continue;
        }
        if matches!(event, Event::Switch | Event::SwitchingInterrupt) {
            let stopping = matches!(event, Event::SwitchingInterrupt);
            app.store.lock()?.execute(
                "INSERT INTO switch_intents(id,attempt_id,role,old_generation_id,
                requested_settings_revision,handoff_json,state,created_at,updated_at)
                VALUES('switch','attempt','manager',?1,2,'{}',?2,'now','now')",
                params![
                    manager.role_generation_id,
                    if stopping {
                        "stopping_old"
                    } else {
                        "ready_for_dispatch"
                    }
                ],
            )?;
            if stopping {
                app.store.mark_interrupt_requested(&manager.session_id)?;
                assert_eq!(
                    actions::status(&app, &device, &request.key)?["reason"],
                    "REPLACED"
                );
                app.store.lock()?.execute(
                    "UPDATE switch_intents SET state='ready_for_dispatch' WHERE id='switch'",
                    [],
                )?;
            } else {
                assert!(claim(&device)?.is_none());
            }
            let next = seed_binding(&app, "manager", 2, "replacement");
            app.store.lock()?.execute(
                "INSERT INTO launch_permits(id,attempt_id,role,settings_revision,
                switch_intent_id,state,created_at,consumed_generation_id)
                VALUES('permit','attempt','manager',2,'switch','consumed','now',?1)",
                [&next.role_generation_id],
            )?;
            app.cancel_switched_mobile_guidance("switch")?;
            app.store
                .mark_switch_dispatched("switch", &next.role_generation_id)?;
            let receipt = actions::status(&app, &device, &request.key)?;
            assert_eq!(receipt["state"], "CANCELLED");
            assert_eq!(receipt["reason"], "REPLACED");
            assert!(claim(&device)?.is_none());
            assert!(!app.store.lock()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM guidance_messages WHERE role_generation_id=?1)",
                [&next.role_generation_id],
                |r| r.get::<_, bool>(0),
            )?);
            std::fs::remove_dir_all(root)?;
            continue;
        }
        assert_eq!(queued, app.apply_mobile(&device, &request, &snapshot)?);
        assert!(app.apply_mobile(&device, &reply(), &snapshot).is_err());
        let unrelated = scope();
        app.store.retire_phone_grant(&unrelated.grant)?;
        app.store.retire_prior_phone_boots(app.service_boot_id())?;
        assert_eq!(actions::status(&app, &device, &request.key)?, queued);
        assert!(claim(&unrelated)?.is_none());
        // A stale waiter cannot settle a different invocation's queue.
        for stale in [
            RoleContext {
                credential_id: "expired".into(),
                ..context.clone()
            },
            RoleContext {
                transcript_epoch: "previous".into(),
                ..context.clone()
            },
        ] {
            assert!(app
                .store
                .claim_phone_reply(
                    &stale,
                    &device,
                    app.service_boot_id(),
                    &ProcessSnapshot::Unavailable,
                )?
                .is_none());
            assert_eq!(actions::status(&app, &device, &request.key)?, queued);
        }
        let claimed = claim(&device)?.unwrap();
        assert!(keyboard().is_err());
        assert!(app
            .store
            .claim_phone_reply(
                &context,
                &device,
                app.service_boot_id(),
                &ProcessSnapshot::Unavailable,
            )?
            .is_none());
        assert_eq!(
            actions::status(&app, &device, &request.key)?["state"],
            "UNCERTAIN"
        );
        assert_eq!(claimed["thread"], thread);
        assert_eq!(claimed["prior"], "first");
        assert_eq!(claimed["id"], id);
        assert!(claim(&device)?.is_none());
        assert!(app.store.acknowledge_guidance(&context, id).is_err());
        let (params, proof) = crate::providers::codex::structured_writer::phone_turn_fixture(
            &claimed, &thread, "first", effort,
        )?;
        assert_eq!(params["input"][0]["text"], body);
        assert_eq!(params["effort"], effort);
        let mut wrong = proof.clone();
        wrong["digest"] = json!("wrong");
        assert!(hook("UserPromptSubmit", "second", Some(wrong)).is_err());
        assert!(hook("UserPromptSubmit", "first", Some(proof.clone())).is_err());
        hook("UserPromptSubmit", "second", Some(proof))?;
        assert_eq!(
            actions::status(&app, &device, &request.key)?["state"],
            "SUBMITTED"
        );
        assert_eq!(
            app.store.acknowledge_guidance(&context, id)?["state"],
            "acknowledged"
        );
        assert_eq!(
            actions::status(&app, &device, &request.key)?["state"],
            "ACKNOWLEDGED"
        );
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[test]
fn reply_requires_the_exact_unsuperseded_manager_question() -> Result<()> {
    let (root, app, manager, worker) = server_test_application_with_ready_worktree();
    effective(&app, &manager)?;
    effective(&app, &worker)?;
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
    }
    let detail = |live| {
        summary::detail_with_snapshot(
            &app,
            &device,
            summary::Detail {
                project: "project".into(),
                task: "task".into(),
            },
            || Ok(live),
        )
    };
    let needs = || {
        summary::queue(
            &app,
            &device,
            summary::Queue {
                limit: 1,
                needs_only: true,
                ..Default::default()
            },
        )
    };
    let next = || -> Result<Value> { Ok(needs()?["tasks"][0]["next"].clone()) };
    assert_eq!(next()?, "CHECK_QUESTION");
    let mixed = detail(snapshot()?)?;
    assert_eq!(mixed["summary"]["next"], "OPEN_MAC");
    assert!(mixed.get("question").is_none());
    app.store.lock()?.execute(
        "UPDATE role_results SET summary='Continue?' WHERE id='q'",
        [],
    )?;
    assert_eq!(next()?, "CHECK_QUESTION");
    let available = detail(snapshot()?)?;
    assert_eq!(available["summary"]["next"], "REPLY");
    assert_eq!(available["question"], "q");
    let unavailable = detail(ProcessSnapshot::Unavailable)?;
    assert_eq!(unavailable["summary"]["next"], "OPEN_MAC");
    assert!(unavailable.get("question").is_none());
    native_wait(&app, &worker)?;
    let page = needs()?;
    assert_eq!(page["needsCount"], 1);
    assert_eq!(page["total"], 1);
    assert_eq!(page["tasks"][0]["wait"], "WATCH");
    assert_eq!(page["tasks"][0]["next"], "WATCH");
    let watching = detail(snapshot()?)?;
    assert_eq!(watching["summary"], page["tasks"][0]);
    assert_eq!(watching["watchRequired"], true);
    assert_eq!(watching["manager"], recipient(&manager, 1));
    assert_eq!(watching["question"], "q");
    assert_eq!(watching["questionText"], "Continue?");
    let unverified = detail(ProcessSnapshot::Unavailable)?;
    assert_eq!(unverified["summary"]["next"], "WATCH");
    assert!(unverified.get("manager").is_none());
    assert!(unverified.get("question").is_none());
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
    assert_eq!(next()?, "WATCH");
    app.store.lock()?.execute(
        "UPDATE sessions SET status='exited' WHERE id=?1",
        [&worker.session_id],
    )?;
    assert_eq!(next()?, "CHECK_QUESTION");
    let queued = detail(snapshot()?)?;
    assert_eq!(queued["summary"]["next"], "OPEN_MAC");
    assert!(queued.get("question").is_none());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn permission_decision_rechecks_revision_boot_restore_and_delivery() -> Result<()> {
    permission_case("ALLOW_ONCE", false, false)?;
    permission_case("DENY", false, false)?;
    permission_case("DENY", true, false)?;
    permission_case("ALLOW_ONCE", false, true)
}

fn permission_case(decision: &str, original_folder: bool, mac_first: bool) -> Result<()> {
    let (root, app, manager, _) = server_test_application_with_ready_worktree();
    let writer = seed_binding(&app, "implementer", 3, "writer");
    effective(&app, &writer)?;
    let snapshot = || live(&writer);
    let device = scope();
    let boot = app.service_boot_id();
    let input = json!({"command":"git status","cwd":"/worktree"});
    let digest = crate::store::json_hash(&input)?;
    {
        let db = app.store.lock()?;
        let created = "2026-01-01T00:00:00+00:00";
        db.execute(
            "UPDATE sessions SET native_session_id='native',capability_key='policy'",
            [],
        )?;
        db.execute("INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,created_at,deadline_at,state,updated_at)
            VALUES('request','hook','connection','codex','project','task','attempt',?1,?2,'implementer',?3,'native','/worktree','policy','exec_command',?4,?5,?6,'9999-01-01T00:00:00+00:00','pending',?6)",
            params![writer.session_id,writer.role_generation_id,boot,digest,input.to_string(),created])?;
        let detail = json!({
            "origin": "synchronous",
            "provider": "codex",
            "role": "implementer",
            "tool_name": "exec_command",
            "input_digest": digest,
            "request_hook_event_id": null,
            "invocation_binding": "ab".repeat(32),
            "transcript_epoch": writer.transcript_epoch,
            "role_generation_id": writer.role_generation_id,
            "occurrence_id": null,
            "authorization_id": null,
        });
        db.execute("INSERT INTO audit_events(id,operation_id,actor_kind,actor_id,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('ask','hook','hook',?1,'permission.requested','permission_request','request',?2,?3)",
            params![writer.role_generation_id, detail.to_string(), created])?;
    }
    setup_discovery(&app)?;
    work_access_probe(&app)?;
    setup_permission(&app, "probe-session", "git status")?;
    let page = summary::queue(
        &app,
        &device,
        summary::Queue {
            offset: 0,
            limit: 1,
            needs_only: true,
            ..Default::default()
        },
    )?;
    assert_eq!(page["tasks"][0]["wait"], "PERMISSION");
    assert_eq!(page["tasks"][0]["group"], "NEEDS");
    assert_eq!(page["tasks"][0]["next"], "REVIEW_PERMISSION");
    assert_eq!(page["tasks"][0]["change"], "Tool permission requested");
    assert!(page["tasks"][0].get("command").is_none());
    assert_eq!(page["projects"][0]["setup"], "mac");
    assert_eq!(page["needsCount"], 1);
    assert_eq!(page["tasks"][0]["task"], "task");
    assert!(!page.to_string().contains("fixture"));
    if mac_first {
        let mut monitor = scope();
        monitor.config.features = vec![Feature::Monitor];
        app.store
            .lock()?
            .execute("UPDATE tasks SET attention='paused' WHERE id='task'", [])?;
        let open = summary::queue(
            &app,
            &monitor,
            summary::Queue {
                limit: 5,
                needs_only: true,
                ..Default::default()
            },
        )?;
        assert_eq!(open["needsCount"], 1);
        assert_eq!(open["total"], 1);
        assert_eq!(open["tasks"][0]["wait"], "PERMISSION");
        assert_eq!(open["tasks"][0]["next"], "OPEN_MAC");
        assert!(!open.to_string().contains("git status"));
        app.store
            .lock()?
            .execute("UPDATE tasks SET attention='none' WHERE id='task'", [])?;
    }
    {
        let mut db = app.store.lock()?;
        for (policy, repository) in [
            (
                json!({"workspace_ownership":"owned_worktree"}),
                "/tmp/project",
            ),
            (
                json!({"workspace_mode":"unknown","workspace_ownership":"owned_worktree"}),
                "/tmp/project",
            ),
            (
                json!({"workspace_mode":"main_checkout","workspace_ownership":"borrowed_checkout"}),
                "/tmp/project",
            ),
            (
                json!({"workspace_mode":"main_checkout","workspace_ownership":"owned_worktree"}),
                "/worktree",
            ),
            (
                json!({"workspace_mode":"isolated_worktree","workspace_ownership":"borrowed_checkout"}),
                "/worktree",
            ),
        ] {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE workspaces SET policy_json=?1 WHERE attempt_id='attempt'",
                [policy.to_string()],
            )?;
            tx.execute(
                "UPDATE projects SET repository_path=?1 WHERE id='project'",
                [repository],
            )?;
            assert!(
                actions::permissions(&tx, "project", "task", boot, &snapshot()?)?.is_empty(),
                "{policy} {repository}"
            );
            tx.rollback()?;
        }
        if original_folder {
            db.execute_batch(
                "UPDATE projects SET repository_path='/worktree' WHERE id='project';
                 UPDATE workspaces SET policy_json=json_object('workspace_mode','main_checkout',
                     'workspace_ownership','borrowed_checkout') WHERE attempt_id='attempt';",
            )?;
        }
    }
    let requests =
        actions::permissions(&*app.store.lock()?, "project", "task", boot, &snapshot()?)?;
    assert_eq!(requests.len(), 1);
    let request = serde_json::to_value(&requests[0])?;
    assert_eq!(request["target"]["request"], "request");
    assert_eq!(
        request["workspace"],
        if original_folder {
            "Original folder (.)"
        } else {
            "Separate copy (.)"
        }
    );
    assert_eq!(
        request.get("denyOnly"),
        original_folder.then_some(&json!(true))
    );
    assert!(!request.to_string().contains("/worktree"));
    assert_eq!(request["command"], "git status");
    if mac_first {
        effective(&app, &manager)?;
        native_wait(&app, &manager)?;
        let page = summary::queue(
            &app,
            &device,
            summary::Queue {
                limit: 5,
                needs_only: true,
                ..Default::default()
            },
        )?;
        assert_eq!(page["needsCount"], 1);
        assert_eq!(page["total"], 1);
        assert_eq!(page["tasks"][0]["wait"], "PERMISSION");
        let detail = summary::detail_with_snapshot(
            &app,
            &device,
            summary::Detail {
                project: "project".into(),
                task: "task".into(),
            },
            snapshot,
        )?;
        assert_eq!(detail["watchRequired"], true);
        assert_eq!(detail["summary"]["next"], "REVIEW_PERMISSION");
        assert_eq!(detail["permissions"], json!([request]));
        assert!(!detail.to_string().contains("private prompt"));
    }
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
    let mut private_target = request["target"].clone();
    private_target["request"] = json!("private");
    let private = action(json!({"kind":"decide","decision":decision,"target":private_target}));
    assert!(app.apply_mobile(&device, &private, &snapshot).is_err());
    {
        let mut db = app.store.lock()?;
        let tx = db.transaction()?;
        if original_folder {
            tx.execute("UPDATE workspaces SET policy_json=json_set(policy_json,'$.workspace_mode','isolated_worktree') WHERE attempt_id='attempt'", [])?;
        } else if decision == "DENY" {
            tx.execute(
                "UPDATE projects SET repository_path='/worktree' WHERE id='project'",
                [],
            )?;
        } else {
            tx.execute("UPDATE workspaces SET policy_json=json_set(policy_json,'$.workspace_mode','main_checkout') WHERE attempt_id='attempt'", [])?;
        }
        assert!(actions::permissions(&tx, "project", "task", boot, &snapshot()?)?.is_empty());
        tx.rollback()?;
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
    for stale in [decide(1, "old"), decide(2, boot)] {
        assert_eq!(
            failure(app.apply_mobile(&device, &stale, &snapshot).unwrap_err()),
            Failure::Replaced
        );
    }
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
    if decision == "ALLOW_ONCE" {
        app.store.lock()?.execute(
            "UPDATE audit_events SET detail_json=json_remove(detail_json,'$.origin') WHERE id='ask'",
            [],
        )?;
        assert_eq!(
            failure(app.apply_mobile(&device, &reviewed, &snapshot).unwrap_err()),
            Failure::Blocked
        );
        assert_eq!(
            failure(actions::status(&app, &device, &reviewed.key).unwrap_err()),
            Failure::Unknown
        );
        app.store.lock()?.execute(
            "UPDATE audit_events SET detail_json=json_set(detail_json,'$.origin','synchronous') WHERE id='ask'",
            [],
        )?;
    }
    if original_folder {
        let allow = action(
            json!({"kind":"decide","decision":"ALLOW_ONCE","target":request["target"].clone()}),
        );
        assert_eq!(
            failure(app.apply_mobile(&device, &allow, &snapshot).unwrap_err()),
            Failure::Unsupported
        );
        assert_eq!(
            failure(actions::status(&app, &device, &allow.key).unwrap_err()),
            Failure::Unknown
        );
        let unchanged: bool = app.store.lock()?.query_row(
            "SELECT state='pending' AND revision=1 AND delivery_state='not_reserved'
             FROM permission_requests WHERE id='request'",
            [],
            |row| row.get(0),
        )?;
        assert!(unchanged);
    }
    let recorded = json!({"key":reviewed.key,"state":"RECORDED"});
    let committed = app.apply_mobile(&device, &reviewed, &snapshot)?;
    assert_eq!(committed, recorded);
    let lost = super::transport::finish_response(committed, true, || Err(Failure::Blocked.into()));
    assert_eq!(failure(lost.unwrap_err()), Failure::Unknown);
    assert_eq!(actions::status(&app, &device, &reviewed.key)?, recorded);
    assert_eq!(app.apply_mobile(&device, &reviewed, &snapshot)?, recorded);
    assert_eq!(
        failure(actions::status(&app, &scope(), &reviewed.key).unwrap_err()),
        Failure::Unknown
    );
    let mut opposite = json!(reviewed);
    opposite["change"]["decision"] = json!(if decision == "DENY" {
        "ALLOW_ONCE"
    } else {
        "DENY"
    });
    let opposite = serde_json::from_value(opposite)?;
    assert_eq!(
        failure(app.apply_mobile(&device, &opposite, &snapshot).unwrap_err()),
        Failure::Conflict
    );
    let (stored, revision): (String, i64) = app.store.lock()?.query_row(
        "SELECT state,revision FROM permission_requests WHERE id='request'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(revision, 2);
    let applied: i64 = app.store.lock()?.query_row(
        "SELECT count(*) FROM audit_events WHERE event_code='human.command.applied'
         AND entity_kind='permission_request' AND entity_id='request'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(applied, 1);
    assert_eq!(
        stored,
        if decision == "DENY" {
            "denied"
        } else {
            "approved_once"
        }
    );
    let (mac, rules) = crate::permissions::state_rows(&*app.store.lock()?)?;
    assert!(mac.iter().any(|row| row.id == "private" && row.actionable));
    assert!(rules.is_empty());
    assert_eq!(
        failure(
            app.apply_mobile(&device, &decide(1, boot), &snapshot)
                .unwrap_err()
        ),
        Failure::Replaced
    );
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
            json!({"key": reviewed.key, "state": "UNKNOWN", "decisionRecorded": true})
        );
        assert_eq!(
            crate::permissions::reserve_connection_denial(&app.store, "connection", "expired")?,
            1
        );
        assert_eq!(actions::status(&app, &device, &reviewed.key)?, recorded);
        assert_eq!(
            crate::permissions::mark_response_delivered(&app.store, "connection")?,
            1
        );
        let delivered = json!({"key":reviewed.key,"state":"DELIVERED"});
        assert_eq!(actions::status(&app, &device, &reviewed.key)?, delivered);
        assert_eq!(app.apply_mobile(&device, &reviewed, &snapshot)?, delivered);

        let operation = reviewed.key.operation.to_string();
        let original: String = app.store.lock()?.query_row(
            "SELECT result_json FROM operation_receipts WHERE operation_id=?1",
            [&operation],
            |row| row.get(0),
        )?;
        for invalid in [
            json!({"state":"unexpected"}),
            json!({"state":"approved_once"}),
            json!({"operation_id":"other"}),
            json!({"entity_kind":"task"}),
            json!({"entity_id":"private"}),
            json!({"version":1}),
            json!({"version":99}),
            json!({"detail":{"human_only":false}}),
            json!({"detail":{"matching_rule_id":"unexpected"}}),
            json!([]),
        ] {
            app.store.lock()?.execute(
                "UPDATE operation_receipts SET result_json=json_patch(?1,?2) WHERE operation_id=?3",
                params![original, invalid.to_string(), operation],
            )?;
            assert_eq!(
                failure(actions::status(&app, &device, &reviewed.key).unwrap_err()),
                Failure::Unknown,
                "{invalid}"
            );
        }
        app.store.lock()?.execute(
            "UPDATE operation_receipts SET result_json=?1 WHERE operation_id=?2",
            params![original, operation],
        )?;
    } else {
        crate::permissions::expire_connection(&app.store, "connection", "disconnected")?;
        assert_eq!(
            actions::status(&app, &device, &reviewed.key)?["state"],
            "UNKNOWN"
        );
        // Restored snapshots expire the approval but retain the response sent before restore.
        for (behavior, expected) in [
            ("allow", json!({"key":reviewed.key,"state":"DELIVERED"})),
            (
                "deny",
                json!({"key":reviewed.key,"state":"REFUSED","reason":"REPLACED"}),
            ),
        ] {
            app.store.lock()?.execute(
                "UPDATE permission_requests SET state='expired',revision=revision+1,
                 delivery_state='delivered',reserved_behavior=?1 WHERE id='request'",
                [behavior],
            )?;
            assert_eq!(actions::status(&app, &device, &reviewed.key)?, expected);
        }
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
    assert_eq!(data["summary"]["next"], "REVIEW_PERMISSION");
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
