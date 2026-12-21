use super::conversation::conversation_messages_in;
use super::*;
use crate::domain::Provider;
use crate::{config::InstancePaths, database};

#[test]
fn idle_disconnect_holds_through_eof_and_settles_only_at_exact_quiescence() {
    use std::os::unix::process::CommandExt;
    let root = std::env::temp_dir().join(format!("agentpane-disconnect-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(&root.join("state.sqlite3")).unwrap();
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = child.id();
    let anchor = crate::domain::ProcessGenerationAnchor {
        pid,
        process_group_id: pid as i32,
        native_start_marker: crate::supervisor::native_start_marker(pid).unwrap(),
        boot_identity: crate::supervisor::system_boot_identity().unwrap(),
    };
    let process = serde_json::to_string(&crate::domain::ProcessIdentity {
        pid,
        process_group_id: anchor.process_group_id,
        native_start_marker: anchor.native_start_marker.clone(),
        observed_started_at: "now".into(),
    })
    .unwrap();
    store.lock().unwrap().execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','p','/synthetic/repository','repository','head','now','now');
             INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
               VALUES('e','p',1,'{}','config','now','now');
             INSERT INTO conversation_profiles(id,project_id,execution_config_revision_id,profile_json,profile_hash,created_at)
               VALUES('pr','p','e','{}','profile','now');
             INSERT INTO conversation_admissions(id,profile_revision_id,identity_json,identity_hash,state,created_at,updated_at)
               VALUES('a','pr','{}','identity','active','now','now');
             INSERT INTO conversations(id,project_id,admission_id,identity_json,identity_hash,generation,native_thread_id,state,created_at,updated_at)
               VALUES('c','p','a','{}','identity','g','thread','running','now','now');
             INSERT INTO sessions(id,conversation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
               VALUES('s','c','codex','running','{}','synthetic','g','now','now');
             INSERT INTO conversation_reservations(conversation_id,session_id,repository_identity,state,created_at,updated_at)
               VALUES('c','s','repository','running','now','now');"
        ).unwrap();
    store.lock().unwrap().execute(
            "UPDATE sessions SET process_identity_json=?1,recovery_anchor_json=?2,recovery_process_group_id=?3,launch_boot_identity=?4 WHERE id='s'",
            params![process,serde_json::to_string(&anchor).unwrap(),anchor.process_group_id,anchor.boot_identity],
        ).unwrap();
    let request = serde_json::json!({"action":"disconnect_idle"});
    let reserve = |session, generation, process: &str| {
        store.conversation_reserve_disconnect(
            "disconnect",
            &request,
            "c",
            session,
            generation,
            process,
        )
    };
    assert!(reserve("s", "g", &process).is_err(), "running is not idle");
    store
        .lock()
        .unwrap()
        .execute("UPDATE conversations SET state='idle' WHERE id='c'", [])
        .unwrap();
    assert!(reserve("wrong", "g", &process).is_err());
    assert!(reserve("s", "stale", &process).is_err());
    assert!(reserve("s", "g", "wrong-process").is_err());
    assert!(reserve("s", "g", &process).unwrap().1);
    assert!(store
        .conversation_reserve_input("submit", &request, "c", "new", None)
        .is_err());
    store.conversation_transport_closed("c", "g").unwrap();
    assert!(store
        .conversation_reconcile_quiescence("inspect-live", &request, "c")
        .is_err());
    let receipt = store
        .conversation_receipt("disconnect", &request)
        .unwrap()
        .unwrap();
    assert_eq!(receipt["delivery_state"], "sending");
    assert!(
        !reserve("s", "g", &process).unwrap().1,
        "replay cannot deliver"
    );
    let held: bool = store.lock().unwrap().query_row(
            "SELECT c.binding_valid=1 AND c.state='stopping' AND r.state='stopping'
             FROM conversations c JOIN conversation_reservations r ON r.conversation_id=c.id WHERE c.id='c'",
            [], |r|r.get(0),
        ).unwrap();
    assert!(held, "EOF is neither input uncertainty nor quiescence");
    store.reconcile_conversation_restart().unwrap();
    assert_eq!(
        store
            .conversation_receipt("disconnect", &request)
            .unwrap()
            .unwrap()["delivery_state"],
        "unknown"
    );
    assert!(!reserve("s", "g", &process).unwrap().1);
    child.kill().unwrap();
    child.wait().unwrap();
    let reconciled = store
        .conversation_reconcile_quiescence("quiet", &request, "c")
        .unwrap();
    assert_eq!(reconciled["reservation"], "released");
    assert_eq!(reconciled["unknown_delivery_preserved"], false);
    let receipt = store
        .conversation_receipt("disconnect", &request)
        .unwrap()
        .unwrap();
    assert_eq!(receipt["delivery_state"], "completed");
    assert_eq!(receipt["quiescence"], "verified");
    let preserved: bool = store.lock().unwrap().query_row(
            "SELECT binding_valid=1 AND native_thread_id='thread' AND generation='g' AND state='idle'
             FROM conversations WHERE id='c'", [], |r|r.get(0),
        ).unwrap();
    assert!(preserved);
    assert!(!reserve("s", "g", &process).unwrap().1);
    let unknown = serde_json::json!({"action":"submit","operation_id":"uncertain","conversation_id":"c","input":"unknown"});
    store.lock().unwrap().execute("INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,generation,state,input_json,result_json,created_at,updated_at) VALUES('uncertain','human_control',?1,'submit','c','g','unknown',?2,'{}','now','now')",params![json_hash(&unknown).unwrap(),unknown.to_string()]).unwrap();
    let lookup = || {
        store
            .conversation_lookup_receipt("p", "uncertain", &unknown, &json_hash(&unknown).unwrap())
            .unwrap()
    };
    assert!(lookup().retained_uncertainty_session_id.is_none());
    store
        .lock()
        .unwrap()
        .execute(
            "UPDATE conversations SET state='history_only',binding_valid=0 WHERE id='c'",
            [],
        )
        .unwrap();
    assert_eq!(
        lookup().retained_uncertainty_session_id.as_deref(),
        Some("s")
    );
    store
        .lock()
        .unwrap()
        .execute(
            "UPDATE conversation_operations SET generation='stale' WHERE operation_id='uncertain'",
            [],
        )
        .unwrap();
    assert!(lookup().retained_uncertainty_session_id.is_none());
}

#[test]
fn recorded_message_sources_require_complete_identity_and_confirmed_delivery() -> Result<()> {
    use crate::providers::codex_app_server::ConversationSourceSelection as Selection;
    let root = std::env::temp_dir().join(format!(
        "agentpane-message-sources-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root)?;
    let store = Store::open(&root.join("state.sqlite3"))?;
    store.lock()?.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','p','/synthetic/repository','repository','head','now','now');
             INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
               VALUES('e','p',1,'{}','config','now','now');
             INSERT INTO conversation_profiles(id,project_id,execution_config_revision_id,profile_json,profile_hash,created_at)
               VALUES('pr','p','e','{}','profile','now');
             INSERT INTO conversation_admissions(id,profile_revision_id,identity_json,identity_hash,state,created_at,updated_at)
               VALUES('a','pr','{}','identity','active','now','now');
             INSERT INTO conversations(id,project_id,admission_id,identity_json,identity_hash,generation,native_thread_id,state,active_turn_id,created_at,updated_at)
               VALUES('c','p','a','{}','identity','g','thread','running','turn','now','now');
             INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,generation,native_thread_id,state,input_json,created_at,updated_at)
               VALUES('input','human_control','hash','submit','c','g','thread','sending','{}','now','now');
             INSERT INTO conversation_events(conversation_id,sequence,generation,native_thread_id,operation_id,kind,payload_json,observed_at)
               VALUES('c',1,'g','thread','input','user_message','{\"text\":\"question\"}','now');"
        )?;
    let pending = store.conversation_messages("p", "c")?;
    assert!(!pending.messages[0].selectable);
    let ack = serde_json::json!({"turn":{"id":"turn"}});
    store.conversation_response("c", "g", "input", &ack, false)?;
    let event =
        |kind, payload| store.conversation_event("c", "g", "thread", Some("turn"), kind, &payload);
    event(
        "agent_message",
        serde_json::json!({"item_id":"item","delta":"first "}),
    )?;
    for _ in 0..51 {
        event("usage", serde_json::json!({}))?;
    }
    event(
        "agent_message",
        serde_json::json!({"item_id":"item","delta":"second"}),
    )?;
    event("agent_message", serde_json::json!({"delta":"missing item"}))?;
    let before = store.conversation_messages("p", "c")?;
    assert_eq!(before.messages[0].id, pending.messages[0].id);
    assert!(before.messages[0].selectable);
    assert_eq!(before.messages[1].text, "first second");
    assert!(!before.messages[1].selectable);
    assert_eq!(before.messages[1].first_sequence, 2);
    assert_eq!(before.messages[1].last_sequence, 54);
    event("turn_completed", serde_json::json!({"status":"completed"}))?;
    let complete = store.conversation_messages("p", "c")?;
    assert_eq!(complete.messages[1].id, before.messages[1].id);
    assert!(complete.messages[1].selectable);
    assert!(!complete.messages[2].selectable);
    let source = Selection {
        message_id: complete.messages[1].id.clone(),
        content_hash: complete.messages[1].content_hash.clone(),
    };
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let select = |sources: &[Selection]| conversation_messages_in(&tx, "p", "c", Some(sources));
    assert_eq!(select(&[source.clone()])?.messages[0].text, "first second");
    let invalid = Selection {
        message_id: "absent".into(),
        ..source.clone()
    };
    assert!(select(&[invalid]).is_err());
    let changed = Selection {
        content_hash: "changed".into(),
        ..source.clone()
    };
    assert!(select(&[changed]).is_err());
    assert!(conversation_messages_in(&tx, "other", "c", None).is_err());
    tx.execute("UPDATE conversation_events SET payload_json='{\"status\":\"interrupted\"}' WHERE kind='turn_completed'",[])?;
    assert!(!conversation_messages_in(&tx, "p", "c", None)?.messages[1].selectable);
    assert!(select(&[source.clone()]).is_err());
    tx.execute("UPDATE conversation_events SET payload_json='{\"status\":\"failed\"}' WHERE kind='turn_completed'",[])?;
    assert!(!conversation_messages_in(&tx, "p", "c", None)?.messages[1].selectable);
    tx.rollback()?;
    drop(connection);
    let refused = serde_json::json!({"action":"prepare","operation_id":"refused-setup","profile_revision_id":"pr"});
    store.conversation_record_pre_delivery_refusal(
        &refused,
        "Saved profile is stale; prepare current setup.",
    )?;
    let lookup =
        store.conversation_lookup_receipt("p", "refused-setup", &refused, &json_hash(&refused)?)?;
    assert!(lookup.found);
    assert_eq!(lookup.state.as_deref(), Some("refused"));
    assert_eq!(lookup.delivery_state.as_deref(), Some("failed"));
    assert_eq!(lookup.profile_revision_id.as_deref(), Some("pr"));
    assert!(store
        .conversation_receipt("refused-setup", &refused)
        .unwrap_err()
        .to_string()
        .contains("Saved profile is stale"));
    store.conversation_record_pre_delivery_refusal(&refused, "replacement message")?;
    assert!(store
        .conversation_receipt("refused-setup", &refused)
        .unwrap_err()
        .to_string()
        .contains("Saved profile is stale"));
    let mut changed = refused.clone();
    changed["profile_revision_id"] = "other".into();
    assert!(store
        .conversation_record_pre_delivery_refusal(&changed, "changed")
        .is_err());
    let unknown = serde_json::json!({"action":"submit","operation_id":"held-input","conversation_id":"c","input":"held"});
    store.lock()?.execute("INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,generation,state,input_json,result_json,created_at,updated_at) VALUES('held-input','human_control',?1,'submit','c','g','unknown',?2,'{}','now','now')",params![json_hash(&unknown)?,unknown.to_string()])?;
    store.conversation_record_pre_delivery_refusal(&unknown, "not proof of nondelivery")?;
    let held =
        store.conversation_lookup_receipt("p", "held-input", &unknown, &json_hash(&unknown)?)?;
    assert_eq!(held.delivery_state.as_deref(), Some("unknown"));
    assert_ne!(held.state.as_deref(), Some("refused"));
    let oversized = serde_json::json!({"action":"submit","operation_id":"legacy-large","conversation_id":"c","input":"\"".repeat(10000)});
    let parsed: crate::providers::codex_app_server::ConversationOperation =
        serde_json::from_value(oversized.clone())?;
    assert!(parsed.validate().is_err());
    let envelope = crate::providers::codex_app_server::ConversationOperation::Receipt {
        project_id: "p".into(),
        operation_id: "legacy-large".into(),
        original_request: oversized.clone(),
        request_hash: json_hash(&oversized)?,
    };
    envelope.validate()?;
    let mut accepted = oversized.clone();
    accepted["input"] = "\"".repeat(8000).into();
    let accepted_op: crate::providers::codex_app_server::ConversationOperation =
        serde_json::from_value(accepted.clone())?;
    accepted_op.validate()?;
    let accepted_envelope = crate::providers::codex_app_server::ConversationOperation::Receipt {
        project_id: "p".repeat(128),
        operation_id: "legacy-large".into(),
        original_request: accepted,
        request_hash: "0".repeat(64),
    };
    accepted_envelope.validate()?;
    let refused = store.conversation_lookup_receipt(
        "p",
        "legacy-large",
        &oversized,
        &json_hash(&oversized)?,
    )?;
    assert_eq!(refused.state.as_deref(), Some("refused"));
    assert!(store
        .conversation_lookup_receipt(
            "p",
            "legacy-large",
            &serde_json::to_value(envelope)?,
            &"0".repeat(64)
        )
        .is_err());
    store.lock()?.execute_batch(
            "INSERT INTO sessions(id,conversation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
               VALUES('spawn-session','c','codex','launch_reserved','{}','synthetic','g','now','now');
             INSERT INTO conversation_reservations(conversation_id,session_id,repository_identity,state,created_at,updated_at)
               VALUES('c','spawn-session','repository','reserved','now','now');"
        )?;
    store.lock()?.execute_batch("INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,generation,state,input_json,result_json,created_at,updated_at) VALUES('peer-reserved','human_control','peer','start','c','g','reserved','{}','{}','now','now'),('peer-sending','human_control','peer','submit','c','g','sending','{}','{}','now','now');")?;
    for kind in ["start", "probe", "resume"] {
        let op = format!("spawn-{kind}");
        let request = if kind == "resume" {
            serde_json::json!({"action":kind,"operation_id":op,"conversation_id":"c"})
        } else if kind == "start" {
            serde_json::json!({"action":kind,"operation_id":op,"admission_id":"a","input":"hello"})
        } else {
            serde_json::json!({"action":kind,"operation_id":op,"admission_id":"a"})
        };
        store.lock()?.execute_batch("UPDATE conversations SET state='reserved',binding_valid=1 WHERE id='c'; UPDATE sessions SET launch_state='spawning',status='launch_reserved' WHERE id='spawn-session'; UPDATE conversation_reservations SET state='reserved' WHERE conversation_id='c';")?;
        store.lock()?.execute("INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,generation,state,input_json,result_json,created_at,updated_at) VALUES(?1,'human_control',?2,?3,'c','g','reserved',?4,?5,'now','now')",params![op,json_hash(&request)?,kind,request.to_string(),serde_json::json!({"session_id":"spawn-session"}).to_string()])?;
        assert!(store
            .conversation_proven_spawn_failure("c", "stale-session")
            .is_err());
        store.conversation_proven_spawn_failure("c", "spawn-session")?;
        let receipt =
            store.conversation_lookup_receipt("p", &op, &request, &json_hash(&request)?)?;
        assert_eq!(receipt.state.as_deref(), Some("refused"));
        assert_eq!(receipt.delivery_state.as_deref(), Some("failed"));
        assert!(store.conversation_receipt(&op, &request).is_err());
        let peer_states: (String,String) = store.lock()?.query_row("SELECT (SELECT state FROM conversation_operations WHERE operation_id='peer-reserved'),(SELECT state FROM conversation_operations WHERE operation_id='peer-sending')",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
        assert_eq!(peer_states, ("reserved".into(), "sending".into()));
        assert_eq!(
            store
                .conversation_lookup_receipt("p", "held-input", &unknown, &json_hash(&unknown)?)?
                .delivery_state
                .as_deref(),
            Some("unknown")
        );
    }
    let unowned = serde_json::json!({"action":"prepare","operation_id":"no-owner","profile_revision_id":"missing"});
    store.conversation_record_pre_delivery_refusal(&unowned, "No saved owner")?;
    assert!(
        !store
            .conversation_lookup_receipt("p", "no-owner", &unowned, &json_hash(&unowned)?)?
            .found
    );
    let create = serde_json::json!({"operation_id":"refused-profile","project_id":"p","execution_config_revision_id":"missing","model":"gpt-6.1-sol","effort":"medium","instructions":"read"});
    store.conversation_record_pre_delivery_refusal(
        &create,
        "Choose a saved execution configuration",
    )?;
    let original = serde_json::json!({"action":"create_profile","input":create});
    assert!(
        store
            .conversation_lookup_receipt(
                "p",
                "refused-profile",
                &original,
                &json_hash(&original["input"])?
            )?
            .found
    );
    drop(store);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn resumed_historical_usage_is_ignored_only_for_validated_history() {
    let root =
        std::env::temp_dir().join(format!("agentpane-resume-usage-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(&root.join("state.sqlite3")).unwrap();
    store.lock().unwrap().execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','p','/synthetic/repository','repository','head','now','now');
             INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
               VALUES('e','p',1,'{}','config','now','now');
             INSERT INTO conversation_profiles(id,project_id,execution_config_revision_id,profile_json,profile_hash,created_at)
               VALUES('pr','p','e','{}','profile','now');
             INSERT INTO conversation_admissions(id,profile_revision_id,identity_json,identity_hash,state,created_at,updated_at)
               VALUES('a','pr','{}','identity','active','now','now');
             INSERT INTO conversations(id,project_id,admission_id,identity_json,identity_hash,generation,native_thread_id,state,created_at,updated_at)
               VALUES('c','p','a','{}','identity','new','thread','reserved','now','now');
             INSERT INTO sessions(id,conversation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
               VALUES('s','c','codex','running','{}','synthetic','new','now','now');
             INSERT INTO conversation_reservations(conversation_id,session_id,repository_identity,state,created_at,updated_at)
               VALUES('c','s','repository','running','now','now');
             INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,generation,native_thread_id,native_turn_id,state,input_json,result_json,created_at,updated_at)
               VALUES('first','human_control','first','start','c','old','thread','prior','completed','{}','{\"outcome\":\"completed\"}','now','now'),
                     ('resume','human_control','resume','resume','c','new','thread',NULL,'reserved','{}','{}','now','now');"
        ).unwrap();
    let history = serde_json::json!({"id":"thread","turns":[{"id":"prior","status":"completed"}]});
    let mut divergent = history.clone();
    divergent["turns"][0]["status"] = "failed".into();
    assert!(store
        .conversation_validate_history("c", &divergent)
        .is_err());
    let validated = store.conversation_validate_history("c", &history).unwrap();
    assert!(store
        .conversation_restored_usage("c", "new", "thread", Some("prior"), "usage", &validated)
        .is_err());
    store
        .conversation_bind_thread("c", "new", "thread")
        .unwrap();
    store
        .conversation_resume_bound("c", "new", "resume")
        .unwrap();
    let payload = serde_json::json!({"last":{"total_tokens":10},"cumulative":{"total_tokens":10}});
    // The original event fence rejects this legitimate post-resume snapshot.
    assert!(store
        .conversation_event("c", "new", "thread", Some("prior"), "usage", &payload)
        .is_err());
    let dispatch = |generation, thread, turn, kind, history: &[String]| -> Result<()> {
        if !store.conversation_restored_usage("c", generation, thread, Some(turn), kind, history)? {
            store.conversation_event("c", generation, thread, Some(turn), kind, &payload)?;
        }
        Ok(())
    };
    dispatch("new", "thread", "prior", "usage", &validated).unwrap();
    dispatch("new", "thread", "prior", "usage", &validated).unwrap();
    for (generation, thread, turn, kind) in [
        ("old", "thread", "prior", "usage"),
        ("new", "wrong-thread", "prior", "usage"),
        ("new", "thread", "unknown", "usage"),
        ("new", "thread", "prior", "agent_message"),
        ("new", "thread", "prior", "tool_activity"),
        ("new", "thread", "prior", "turn_completed"),
    ] {
        assert!(dispatch(generation, thread, turn, kind, &validated).is_err());
    }
    assert!(dispatch("new", "thread", "prior", "usage", &[]).is_err());
    let unchanged: bool = store
        .lock()
        .unwrap()
        .query_row(
            "SELECT state='idle' AND active_turn_id IS NULL AND binding_valid=1
             AND NOT EXISTS(SELECT 1 FROM conversation_events WHERE conversation_id='c')
             AND NOT EXISTS(SELECT 1 FROM conversation_operations WHERE state!='completed')
             FROM conversations WHERE id='c'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        unchanged,
        "restored usage must not create usage, a turn, or work"
    );
    let request = serde_json::json!({"input":"next"});
    let (_, fresh) = store
        .conversation_reserve_input("next", &request, "c", "next", None)
        .unwrap();
    assert!(fresh);
    let (_, input, kind, turn) = store.conversation_send_intent("c", "new", "next").unwrap();
    assert_eq!(
        (input.as_str(), kind.as_str(), turn),
        ("next", "submit", None)
    );
    store
        .conversation_response(
            "c",
            "new",
            "next",
            &serde_json::json!({"turn":{"id":"live"}}),
            false,
        )
        .unwrap();
    dispatch("new", "thread", "live", "usage", &validated).unwrap();
    let recorded: i64 = store
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM conversation_events WHERE kind='usage' AND generation='new'
             AND native_turn_id='live'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        recorded, 1,
        "live usage still uses the normal event projection"
    );
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn committed_role_report_replays_receipt_without_duplicate_result_or_audit() {
    let root = std::env::temp_dir().join(format!("agentpane-report-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let database = root.join("state.sqlite3");
    let store = Store::open(&database).unwrap();
    store.lock().unwrap().execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','p','/tmp/agentpane-report-fixture','report-fixture','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('t','p','t','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','t','context','planning','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
               VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
               VALUES('settings','t','manager',1,'{}','g','2026-01-01T00:00:00Z');
             INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
               VALUES('credential','g','fixture-hash','[\"report_result\"]','2026-01-01T00:00:00Z');
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
               VALUES('s','g','codex','running','{}','fixture','epoch','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
        ).unwrap();
    let context = RoleContext {
        project_id: "p".into(),
        task_id: "t".into(),
        attempt_id: "a".into(),
        role_generation_id: "g".into(),
        session_id: "s".into(),
        credential_id: "credential".into(),
        transcript_epoch: "epoch".into(),
        role: RoleKind::Manager,
        provider: Provider::Codex,
        configuration_revision: 1,
        lane_id: "default".into(),
        permissions: vec!["report_result".into()],
    };
    let report = RoleResultReport {
        operation_id: uuid::Uuid::new_v4().to_string(),
        outcome: "blocked".into(),
        summary: "fixture report".into(),
        evidence: vec![],
        metadata: serde_json::json!({"documents":[{"path":"note.md","content":"# Saved"}],"lesson":{
            "v":1,"observation":"The service starts before the readiness endpoint responds.",
            "path":"src/server.rs","check":"startup"
        }}),
    };
    TEST_INTERRUPT_ROLE_REPORT_AFTER_COMMIT.with(|armed| armed.set(true));
    let error = store.save_role_result(&context, &report).unwrap_err();
    assert!(error.to_string().contains("injected interruption"));
    drop(store);

    let reopened = Store::open_current_writable(&database).unwrap();
    let committed_json: String = reopened.lock().unwrap().query_row(
            "SELECT result_json FROM operation_receipts WHERE operation_id=?1 AND operation_kind='role_report'",
            params![report.operation_id], |row| row.get(0),
        ).unwrap();
    reopened
        .lock()
        .unwrap()
        .execute_batch(
            "UPDATE role_credentials SET revoked_at='2026-01-01T00:01:00Z' WHERE id='credential';
         INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
           VALUES('resumed','g','resumed-hash',json_array('report_result'),'2026-01-01T00:01:00Z');
         UPDATE sessions SET transcript_epoch='next',resume_count=resume_count+1 WHERE id='s';",
        )
        .unwrap();
    let resumed = RoleContext {
        credential_id: "resumed".into(),
        transcript_epoch: "next".into(),
        ..context.clone()
    };
    let queued = RoleResultReport {
        operation_id: uuid::Uuid::new_v4().to_string(),
        ..report.clone()
    };
    let before = reopened.lock().unwrap().total_changes();
    for stale in [
        context.clone(),
        RoleContext {
            transcript_epoch: resumed.transcript_epoch.clone(),
            ..context.clone()
        },
        RoleContext {
            credential_id: resumed.credential_id.clone(),
            ..context.clone()
        },
    ] {
        let error = reopened.save_role_result(&stale, &queued).unwrap_err();
        assert_eq!(
            error.to_string(),
            "role result authority was revoked, replaced, or stopped before persistence"
        );
    }
    let receipt = reopened.save_role_result(&context, &report).unwrap();
    assert_eq!(
        reopened.save_role_result(&resumed, &report).unwrap(),
        receipt
    );
    assert_eq!(
        receipt,
        serde_json::from_str::<serde_json::Value>(&committed_json).unwrap()
    );
    assert_eq!(receipt["accepted"], true);
    let saved = super::task_reports::read(
        &reopened,
        super::task_reports::Request::List {
            project_id: "p".into(),
            task_id: "t".into(),
            attempt_id: None,
            result_id: None,
            cursor: None,
        },
    )
    .unwrap();
    assert_eq!(saved["documents"].as_array().unwrap().len(), 1);
    assert_eq!(saved["documents"][0]["result_id"], receipt["result_id"]);
    let mut changed_document = report.clone();
    changed_document.metadata["documents"][0]["content"] = "changed".into();
    let mut changed_lesson = report.clone();
    changed_lesson.metadata["lesson"]["check"] = "different".into();
    let changed_summary = RoleResultReport {
        summary: "changed payload".into(),
        ..report.clone()
    };
    for changed in [changed_summary, changed_lesson, changed_document] {
        assert!(reopened
            .save_role_result(&context, &changed)
            .unwrap_err()
            .to_string()
            .contains("operation ID was already used with different input"));
    }
    let connection = reopened.lock().unwrap();
    assert_eq!(connection.total_changes(), before);
    for (table, expected) in [
        ("role_results", 1),
        ("operation_receipts", 1),
        ("audit_events", 1),
    ] {
        let count: i64 = connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE operation_id=?1"),
                params![report.operation_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, expected, "{table}");
    }
    drop(connection);
    assert_eq!(
        reopened.save_role_result(&resumed, &queued).unwrap()["accepted"],
        true
    );
    drop(reopened);
    std::fs::remove_dir_all(root).unwrap();
}

/// A stop selected for one retained turn is claimed only if that turn
/// still owns the session, so it can never reach a newer resumed turn.
#[test]
fn single_agent_stop_receipt_never_reaches_a_newer_turn() {
    let root = std::env::temp_dir().join(format!(
        "agentpane-single-agent-stop-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(&root.join("state.sqlite3")).unwrap();
    store.lock().unwrap().execute_batch(r#"
            INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
              VALUES('p','p','/tmp/agentpane-single-agent-stop','single-agent-stop','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
              VALUES('t','p','t','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
              VALUES('a','t','context','agent_execution','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO workflow_run_bindings(attempt_id,family,definition_state,evaluator_revision,selection_hash,scope_hash,created_at)
              VALUES('a','single_agent','unavailable',1,'selection','scope','2026-01-01T00:00:00Z');
            INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
              VALUES('config','p',1,'{}','config-hash','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO agent_profiles(id,project_id,display_name,created_at,updated_at)
              VALUES('profile','p','Writer','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO agent_profile_revisions(id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,
                instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,profile_hash,created_at)
              VALUES('revision','profile',1,'codex','adapter','adapter-hash','model','medium','','instructions','policy',1,
                'policy-hash','workspace_write','retained','profile-hash','2026-01-01T00:00:00Z');
            INSERT INTO profile_admissions(id,project_id,profile_revision_id,execution_config_revision_id,policy_hash,adapter_hash,
                session_contract,prepared_scope_hash,state,created_at,updated_at)
              VALUES('admission','p','revision','config','policy-hash','adapter-hash','retained','scope','pending',
                '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO workflow_run_profiles(attempt_id,slot_key,profile_revision_id,admission_id,policy_hash,session_contract,profile_hash,created_at)
              VALUES('a','single_agent','revision','admission','policy-hash','retained','profile-hash','2026-01-01T00:00:00Z');
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
              VALUES('g','a','single_agent','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO execution_bindings(role_generation_id,attempt_id,slot_key,actor,policy_hash,session_contract,channel_operations_json,created_at)
              VALUES('g','a','single_agent','single_agent','policy-hash','retained','[]','2026-01-01T00:00:00Z');
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,
                process_identity_json,created_at,updated_at)
              VALUES('s','g','codex','running','{}','fixture','first-turn',
                '{"pid":4242,"process_group_id":4242,"native_start_marker":"first","observed_started_at":"2026-01-01T00:00:00Z"}',
                '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
              VALUES('question-1','question-1','s','g','needs_input','Which file?','[]','{}','2026-01-01T00:00:01Z');"#,
        ).unwrap();
    let eligible = || eligible_single_agent_stop(&store.lock().unwrap(), "a").unwrap();
    let session =
        || -> (String, String, Option<String>) {
            store.lock().unwrap().query_row(
                "SELECT status,transcript_epoch,interrupt_requested_at FROM sessions WHERE id='s'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).unwrap()
        };
    let reservations = || -> i64 {
        store.lock().unwrap().query_row(
                "SELECT COUNT(*) FROM audit_events WHERE event_code='single_agent.report.stop_reserved'",
                [],
                |row| row.get(0),
            ).unwrap()
    };
    let obsolete = eligible().expect("the reporting turn is eligible to stop");
    assert_eq!(obsolete.transcript_epoch, "first-turn");
    assert_eq!(obsolete.role_result_id, "question-1");

    // As reserve_single_agent_resume does before the claim: the answer
    // consumes the question and a newer turn of the same session starts
    // in a new process, then asks again.
    store.lock().unwrap().execute_batch(r#"
            UPDATE role_results SET consumed_at='2026-01-01T00:00:02Z' WHERE id='question-1';
            UPDATE sessions SET transcript_epoch='second-turn',resume_count=1,
                process_identity_json='{"pid":4343,"process_group_id":4343,"native_start_marker":"second","observed_started_at":"2026-01-01T00:00:02Z"}'
              WHERE id='s';
            INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,capability_key,
                capability_identity_json,state,created_at,updated_at)
              VALUES('resume','s',1,'second-turn','{}','capability','{}','running','2026-01-01T00:00:02Z','2026-01-01T00:00:02Z');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
              VALUES('question-2','question-2','s','g','needs_input','Which file now?','[]','{}','2026-01-01T00:00:03Z');"#,
        ).unwrap();
    assert!(!store.reserve_single_agent_stop(&obsolete).unwrap());
    assert_eq!(session(), ("running".into(), "second-turn".into(), None));
    assert_eq!(reservations(), 0);

    let current = eligible().expect("the newer turn's question is eligible to stop");
    assert_eq!(current.role_result_id, "question-2");
    assert_ne!(current.process, obsolete.process);
    assert!(store.reserve_single_agent_stop(&current).unwrap());
    assert!(!store.reserve_single_agent_stop(&current).unwrap());
    assert_eq!(session().0, "interrupt_requested");
    assert_eq!(reservations(), 1);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

fn schedule_stop_fixture() -> Connection {
    let mut connection = Connection::open_in_memory().unwrap();
    let scope = serde_json::json!({"schema":1,"project_id":"p"});
    initialize_schema(&mut connection).unwrap();
    connection.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','p','/synthetic/repository','repository','base','now','now');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('t','p','t','in_progress','now','now');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','t','context','agent_execution','base',1,'running','now','now'),
                     ('child','t','context','agent_execution','base',1,'running','now','now');
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
               VALUES('g','a','implementer','codex',1,1,'running','authority','now','now'),
                     ('child-g','child','implementer','codex',1,1,'running','authority','now','now');
             INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
               VALUES('config','p',1,'{}','config','now','now');
             INSERT INTO workflow_definitions(id,family,version,content_hash,definition_text,evaluator_id,evaluator_revision,result_schema_revision,check_requirement,provenance,created_at)
               VALUES('definition','single_agent','fixture','definition','{}','single_agent',1,1,'none','fixture','now');
             INSERT INTO agent_profiles(id,project_id,display_name,created_at,updated_at)
               VALUES('profile','p','Reader','now','now');
             INSERT INTO agent_profile_revisions(id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,profile_hash,created_at,purpose)
               VALUES('profile-revision','profile',1,'codex','fixture','adapter','fixture','medium','','instructions','reader',1,'policy','read_only','retained','profile','now','repository_reader');
             INSERT INTO task_recipes(id,project_id,name,current_revision,version,created_at,updated_at)
               VALUES('recipe','p','Research',1,1,'now','now');
             INSERT INTO task_recipe_revisions(id,recipe_id,revision,title,description,acceptance_criteria_json,priority,required_check_ids_json,configuration_hash,workflow_version,workflow_hash,created_at,family,preset,definition_id,execution_config_revision_id,primary_profile_revision_id,primary_profile_hash)
               VALUES('revision','recipe',1,'Research','Inspect','[]',0,'[]','config','fixture','definition','now','single_agent','repository_research','definition','config','profile-revision','profile');
             INSERT INTO recipe_schedules(id,project_id,name,recipe_revision_id,cadence,anchor_utc,paused,version,created_at,updated_at)
               VALUES('schedule','p','Research','revision','daily','2030-01-01T00:00:00Z',1,1,'now','now');"
        ).unwrap();
    connection.execute(
            "INSERT INTO recipe_schedule_authorizations(id,project_id,schedule_id,recipe_revision_id,scope_json,scope_hash,max_occurrences,max_invocations_per_occurrence,max_runtime_seconds,start_window_seconds,created_by,created_at)
               VALUES('grant','p','schedule','revision',?1,?2,4,4,120,60,'human','now')",
            params![scope.to_string(), json_hash(&scope).unwrap()],
        ).unwrap();
    connection.execute_batch(
            "UPDATE recipe_schedules SET mode='run_authorized_research',active_authorization_id='grant' WHERE id='schedule';
             INSERT INTO task_recipe_bindings(task_id,project_id,recipe_revision_id,required_check_ids_json,configuration_hash,workflow_version,workflow_hash,schedule_id,scheduled_for_utc,created_at,family,preset,definition_id,execution_config_revision_id,primary_profile_revision_id,primary_profile_hash)
               VALUES('t','p','revision','[]','config','fixture','definition','schedule','2030-01-01T00:00:00Z','now','single_agent','repository_research','definition','config','profile-revision','profile');
             INSERT INTO recipe_schedule_fires(id,schedule_id,scheduled_for_utc,recipe_revision_id,outcome,task_id,authorization_id,attempt_id,allowance_reserved,invocations_spent,first_reserved_at,runtime_deadline_utc,created_at)
               VALUES('occurrence','schedule','2030-01-01T00:00:00Z','revision','running','t','grant','a',1,1,'2030-01-01T00:00:00Z','2030-01-01T00:02:00Z','now');
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at,schedule_occurrence_id,schedule_authorization_id)
               VALUES('s','g','codex','running','{}','fixture','epoch','now','now','occurrence','grant');
             UPDATE recipe_schedule_fires SET outcome='stop_requested',stop_requested_at='2030-01-01T00:00:30Z',stop_reason='human' WHERE id='occurrence';"
        ).unwrap();
    connection
}

#[test]
fn schedule_stop_intent_needs_no_native_reservation_or_root() {
    let connection = schedule_stop_fixture();
    connection.execute_batch(
            "UPDATE recipe_schedule_fires SET outcome='finished' WHERE id='occurrence';
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('waiting-task','p','Waiting','draft','now','now');
             INSERT INTO task_recipe_bindings(task_id,project_id,recipe_revision_id,required_check_ids_json,configuration_hash,workflow_version,workflow_hash,schedule_id,scheduled_for_utc,created_at,family,preset,definition_id,execution_config_revision_id,primary_profile_revision_id,primary_profile_hash)
               SELECT 'waiting-task',project_id,recipe_revision_id,required_check_ids_json,configuration_hash,workflow_version,workflow_hash,schedule_id,'2030-01-02T00:00:00Z',created_at,family,preset,definition_id,execution_config_revision_id,primary_profile_revision_id,primary_profile_hash
               FROM task_recipe_bindings WHERE task_id='t';
             INSERT INTO recipe_schedule_fires(id,schedule_id,scheduled_for_utc,recipe_revision_id,outcome,task_id,authorization_id,allowance_reserved,created_at)
               VALUES('unspent','schedule','2030-01-02T00:00:00Z','revision','waiting','waiting-task','grant',1,'now');
             UPDATE recipe_schedule_fires SET outcome='stop_requested',stop_requested_at='2030-01-02T00:00:00Z',stop_reason='human' WHERE id='unspent';"
        ).unwrap();
    // materialize_authorized_in commits the task and reserved occurrence together.
    let error = connection.execute(
            "INSERT INTO recipe_schedule_fires(id,schedule_id,scheduled_for_utc,recipe_revision_id,outcome,authorization_id,allowance_reserved,created_at)
               VALUES('invalid-finished','schedule','2030-01-03T00:00:00Z','revision','finished','grant',1,'now')",
            [],
        ).unwrap_err().to_string();
    assert!(error.contains("CHECK constraint failed"), "{error}");
    assert!(error.contains("task_id IS NOT NULL"), "{error}");
    let unspent: (i64, Option<String>, Option<String>, Option<String>) = connection.query_row(
            "SELECT invocations_spent,attempt_id,first_reserved_at,runtime_deadline_utc FROM recipe_schedule_fires WHERE id='unspent'", [],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        ).unwrap();
    assert_eq!(unspent, (0, None, None, None));
    assert_eq!(
        connection
            .query_row(
                "SELECT count(*) FROM recipe_schedule_stop_targets",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    let error = connection.execute("UPDATE recipe_schedule_fires SET stop_requested_at=NULL,stop_reason=NULL,outcome='held' WHERE id='unspent'", []).unwrap_err().to_string();
    assert!(error.contains("cannot be rewritten"), "{error}");
    // Readiness/spawn fencing is a later runtime obligation; storage preserves the intent.
    connection
        .execute(
            "UPDATE recipe_schedule_fires SET outcome='finished' WHERE id='unspent'",
            [],
        )
        .unwrap();
    let settled: String = connection.query_row(
            "SELECT json_array(outcome,task_id,authorization_id,allowance_reserved,invocations_spent,attempt_id,first_reserved_at,runtime_deadline_utc,stop_requested_at,stop_reason)
             FROM recipe_schedule_fires WHERE id='unspent'",
            [],
            |row| row.get(0),
        ).unwrap();
    assert_eq!(
        settled,
        r#"["finished","waiting-task","grant",1,0,null,null,null,"2030-01-02T00:00:00Z","human"]"#
    );
}

#[test]
fn schedule_stop_targets_reject_rebinding_duplicates_and_unrelated_attempts() {
    let connection = schedule_stop_fixture();
    let insert = "INSERT INTO recipe_schedule_stop_targets(id,occurrence_id,authorization_id,attempt_id,target_kind,session_id,role_generation_id,transcript_epoch,created_at,observed_at)
            VALUES(?1,'occurrence','grant',?2,'session','s',?3,?4,'now','now')";
    for (id, attempt, generation, epoch) in [
        ("child-target", "child", "child-g", "epoch"),
        ("stale-epoch", "a", "g", "stale"),
    ] {
        let error = connection
            .execute(insert, params![id, attempt, generation, epoch])
            .unwrap_err()
            .to_string();
        assert!(error.contains("exact occurrence invocation"), "{error}");
    }
    let before = read_state_revision(&connection).unwrap();
    connection
        .execute(insert, params!["target", "a", "g", "epoch"])
        .unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), before + 1);
    let error = connection
        .execute(insert, params!["duplicate", "a", "g", "epoch"])
        .unwrap_err()
        .to_string();
    assert!(error.contains("UNIQUE constraint failed"), "{error}");
    for sql in [
        "UPDATE recipe_schedule_stop_targets SET transcript_epoch='replacement' WHERE id='target'",
        "UPDATE recipe_schedule_stop_targets SET process_identity_json='{}' WHERE id='target'",
        "DELETE FROM recipe_schedule_stop_targets WHERE id='target'",
    ] {
        let error = connection.execute(sql, []).unwrap_err().to_string();
        assert!(error.contains("immutable"), "{error}");
    }
    connection.execute("UPDATE sessions SET launch_state='spawning',process_identity_json='{\"pid\":42}' WHERE id='s'", []).unwrap();
    connection
        .execute(
            "UPDATE sessions SET transcript_epoch='later' WHERE id='s'",
            [],
        )
        .unwrap();
    let bind = "UPDATE recipe_schedule_stop_targets SET process_identity_json='{\"pid\":42}',observed_at='published' WHERE id='target'";
    assert!(connection
        .execute(bind, [])
        .unwrap_err()
        .to_string()
        .contains("immutable"));
    connection
        .execute(
            "UPDATE sessions SET transcript_epoch='epoch' WHERE id='s'",
            [],
        )
        .unwrap();
    connection.execute(bind, []).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT process_identity_json FROM recipe_schedule_stop_targets WHERE id='target'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "{\"pid\":42}"
    );
    for replacement in ["NULL", "'{\"pid\":43}'"] {
        let error = connection.execute(&format!("UPDATE recipe_schedule_stop_targets SET process_identity_json={replacement} WHERE id='target'"), []).unwrap_err();
        assert!(error.to_string().contains("immutable"));
    }
    let before_status = read_state_revision(&connection).unwrap();
    connection
        .execute(
            "UPDATE recipe_schedule_stop_targets SET status='quiescent' WHERE id='target'",
            [],
        )
        .unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), before_status + 1);
    connection
        .execute(
            "UPDATE recipe_schedule_stop_targets SET status='quiescent' WHERE id='target'",
            [],
        )
        .unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), before_status + 1);
    connection.execute_batch(
            "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,capability_key,capability_identity_json,state,created_at,updated_at,schedule_occurrence_id,schedule_authorization_id)
               VALUES('resume','s',1,'resume-epoch','{}','capability','{}','running','now','now','occurrence','grant');
             INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,created_at)
               VALUES('check','a','candidate','true','[]','/synthetic/repository','launch_reserved','now');"
        ).unwrap();
    let resume_target = "INSERT INTO recipe_schedule_stop_targets(id,occurrence_id,authorization_id,attempt_id,target_kind,session_id,role_generation_id,resume_invocation_id,transcript_epoch,created_at,observed_at)
            VALUES(?1,'occurrence','grant','a','resume','s','g','resume',?2,'now','now')";
    let error = connection
        .execute(resume_target, params!["stale-resume", "epoch"])
        .unwrap_err()
        .to_string();
    assert!(error.contains("exact occurrence invocation"), "{error}");
    connection
        .execute(resume_target, params!["resume-target", "resume-epoch"])
        .unwrap();
    let check_target = "INSERT INTO recipe_schedule_stop_targets(id,occurrence_id,authorization_id,attempt_id,target_kind,check_run_id,process_identity_json,created_at,observed_at)
            VALUES(?1,'occurrence','grant','a','check','check',?2,'now','now')";
    let error = connection
        .execute(check_target, params!["wrong-process", "{}"])
        .unwrap_err()
        .to_string();
    assert!(error.contains("exact occurrence invocation"), "{error}");
    connection
        .execute(
            check_target,
            params!["check-target", Option::<String>::None],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE check_runs SET recovery_anchor_json='{\"pid\":51}' WHERE id='check'",
            [],
        )
        .unwrap();
    let check_bind = "UPDATE recipe_schedule_stop_targets SET process_identity_json='{\"pid\":51}',observed_at='published' WHERE id='check-target'";
    assert!(connection.execute("UPDATE recipe_schedule_stop_targets SET process_identity_json='{\"pid\":52}',observed_at='published' WHERE id='check-target'", []).unwrap_err().to_string().contains("immutable"));
    connection.execute("UPDATE recipe_schedule_stop_targets SET restore_invalidated_at='restored' WHERE id='check-target'", []).unwrap();
    assert!(connection
        .execute(check_bind, [])
        .unwrap_err()
        .to_string()
        .contains("immutable"));
    connection
        .execute(
            "UPDATE resume_invocations SET process_identity_json='{\"pid\":61}' WHERE id='resume'",
            [],
        )
        .unwrap();
    assert!(connection.execute("UPDATE recipe_schedule_stop_targets SET process_identity_json='{\"pid\":61}',observed_at='published' WHERE id='resume-target'", []).unwrap_err().to_string().contains("immutable"));
    connection
        .execute(
            "UPDATE sessions SET transcript_epoch='resume-epoch',resume_count=1 WHERE id='s'",
            [],
        )
        .unwrap();
    connection.execute("UPDATE recipe_schedule_authorizations SET restore_invalidated_at='restored' WHERE id='grant'", []).unwrap();
    assert!(connection.execute("UPDATE recipe_schedule_stop_targets SET process_identity_json='{\"pid\":61}',observed_at='published' WHERE id='resume-target'", []).unwrap_err().to_string().contains("immutable"));
    assert!(connection
        .execute(check_bind, [])
        .unwrap_err()
        .to_string()
        .contains("immutable"));
    let error = connection
        .execute(insert, params!["restored-target", "a", "g", "epoch"])
        .unwrap_err()
        .to_string();
    assert!(error.contains("exact occurrence invocation"), "{error}");
    let error = connection
        .execute(
            "UPDATE sessions SET role_generation_id='child-g' WHERE id='s'",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("occurrence attempt"), "{error}");
}

fn restorepoint_paths() -> InstancePaths {
    let root =
        std::env::temp_dir().join(format!("agentpane-restorepoint-{}", uuid::Uuid::new_v4()));
    let paths = InstancePaths::resolve(Some(root)).unwrap();
    paths.create().unwrap();
    paths
}

fn restorepoint_root(paths: &InstancePaths) -> std::path::PathBuf {
    paths.root.parent().unwrap().join(format!(
        "{}.backups",
        paths.root.file_name().unwrap().to_str().unwrap()
    ))
}

#[test]
fn indexes_serve_runtime_and_history_queries() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    initialize_schema(&mut connection)?;
    for (index, sql) in [
        ("tasks_project_history", "SELECT id FROM tasks WHERE project_id='p' ORDER BY id"),
        ("attempts_task_history", "SELECT id,created_at FROM attempts WHERE task_id='t' ORDER BY created_at,id"),
        ("sessions_role_generation", "SELECT id FROM sessions WHERE role_generation_id='g'"),
        ("hook_events_session_event", "SELECT COUNT(*) FROM hook_events WHERE session_id='s' AND event_name='UserPromptSubmit'"),
        ("conversation_requests_recent", "SELECT generation,native_thread_id,native_turn_id,request_id,method,state FROM conversation_requests WHERE conversation_id='c' ORDER BY created_at DESC,generation,request_id LIMIT 50"),
        ("conversation_events_turn", "SELECT payload_json FROM conversation_events WHERE conversation_id='c' AND generation='g' AND native_thread_id='thread' AND native_turn_id='turn' AND kind='turn_completed' ORDER BY sequence LIMIT 1"),
        ("permission_requests_pending_session", "SELECT id FROM permission_requests WHERE state='pending' AND session_id='s'"),
        ("role_generations_attempt_history", "SELECT id FROM role_generations WHERE attempt_id='a'"),
    ] {
        let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let plan = statement.query_map([], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(plan.iter().any(|line| line.contains(index)), "{sql}: {plan:?}");
    }
    Ok(())
}

#[test]
fn restore_holds_provider_validation_until_quiescence_is_proven() {
    let source = restorepoint_paths();
    let store = Store::open(&source.database).unwrap();
    store
        .lock()
        .unwrap()
        .execute_batch(
            "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,
         selection_json,max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
     VALUES('batch','batch','req','preview','[]',1,1,'running','now','now');
     INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,
         model,effort,evidence_key,state,created_at,updated_at)
     VALUES('invocation','batch',0,'codex','fixture','none','key','reserved','now','now');
     INSERT INTO sessions(id,provider,status,launch_config_json,executable_version,
         transcript_epoch,provider_validation_invocation_id,launch_state,created_at,updated_at)
     VALUES('provider-session','codex','launch_reserved','{}','fixture','epoch',
         'invocation','spawning','now','now');",
        )
        .unwrap();
    drop(store);
    let backup = database::backup(&source, None).unwrap();
    let snapshot = std::path::PathBuf::from(backup["backup"].as_str().unwrap());
    assert_eq!(
        database::verify(&snapshot).unwrap()["schema_version"],
        CURRENT_SCHEMA_VERSION
    );
    let target = restorepoint_paths();
    database::restore(&target, &snapshot).unwrap();
    let restored = Store::open_current_readonly(&target.database).unwrap();
    assert!(restored.restore_hold().unwrap().is_some());
    let record: String = restored
        .lock()
        .unwrap()
        .query_row(
            "SELECT id FROM recovery_records WHERE session_id='provider-session'
     AND state='attention_required'
     AND json_extract(detail_json,'$.kind')='database_restore_provider_validation'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let error = database::settle_restored_provider_validation(&target, &record).unwrap_err();
    assert!(format!("{error:#}").contains("quiescence is unknown"));
    let connection = restored.lock().unwrap();
    assert!(connection
        .query_row(
            "SELECT r.state='attention_required' AND s.status='recovery_required'
            AND s.exit_json IS NULL AND i.state='delivery_unknown'
     FROM recovery_records r JOIN sessions s ON s.id=r.session_id
     JOIN provider_validation_invocations i ON i.id=s.provider_validation_invocation_id
     WHERE r.id=?1",
            [&record],
            |row| row.get::<_, bool>(0),
        )
        .unwrap());
    drop(connection);
    drop(restored);
    std::fs::remove_dir_all(restorepoint_root(&source)).unwrap();
    std::fs::remove_dir_all(source.root).unwrap();
    std::fs::remove_dir_all(target.root).unwrap();
}

#[test]
fn initialize_schema_refuses_foreign_and_unversioned_databases() -> Result<()> {
    for (version, application) in [(CURRENT_SCHEMA_VERSION, 123), (0, 0)] {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE unrelated(id INTEGER);")?;
        db.pragma_update(None, "user_version", version)?;
        db.pragma_update(None, "application_id", application)?;
        assert!(initialize_schema(&mut db).is_err());
        let names: String =
            db.query_row("SELECT group_concat(name) FROM sqlite_schema", [], |r| {
                r.get(0)
            })?;
        assert_eq!(names, "unrelated");
    }
    Ok(())
}

#[test]
fn restorepoint_new_current_service_reopens_only_under_its_own_lock() {
    let paths = restorepoint_paths();
    assert!(Store::open_current_readonly(&paths.database).is_err());
    assert!(Store::open_current_writable(&paths.database).is_err());
    assert!(!paths.database.exists());
    let lock = database::InstanceLock::acquire(&paths).unwrap();
    let wal = paths.database.with_extension("sqlite3-wal");
    std::fs::write(&wal, b"orphaned pages").unwrap();
    assert!(database::open_service_locked(&paths, &lock).is_err());
    assert!(!paths.database.exists());
    assert_eq!(std::fs::read(&wal).unwrap(), b"orphaned pages");
    std::fs::remove_file(wal).unwrap();
    for _ in 0..2 {
        let store = database::open_service_locked(&paths, &lock).unwrap();
        require_current_schema(&store.lock().unwrap()).unwrap();
        assert!(!restorepoint_root(&paths).exists());
    }
    assert!(database::InstanceLock::acquire(&paths).is_err());
    assert!(database::backup(&paths, None)
        .unwrap_err()
        .to_string()
        .contains("another AgentPane instance owns"));
    let other = restorepoint_paths();
    assert!(database::open_service_locked(&other, &lock).is_err());
    assert!(!other.database.exists());
    drop(lock);
    std::fs::remove_dir_all(paths.root).unwrap();
    std::fs::remove_dir_all(other.root).unwrap();
}

#[test]
fn restorepoint_refuses_an_incompatible_manifest_before_replacing_live_data() {
    let paths = restorepoint_paths();
    drop(Store::open(&paths.database).unwrap());
    let backup = database::backup(&paths, None).unwrap();
    let point = Path::new(backup["backup"].as_str().unwrap());
    let manifest_path = point.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["sqlite_schema_version"] = (CURRENT_SCHEMA_VERSION + 1).into();
    std::fs::write(manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(database::verify(point).is_err());
    let before = std::fs::read(&paths.database).unwrap();
    assert!(database::restore(&paths, point).is_err());
    assert_eq!(std::fs::read(&paths.database).unwrap(), before);
    assert!(!paths.state.join("database-restore-journal.json").exists());
    std::fs::remove_dir_all(restorepoint_root(&paths)).unwrap();
    std::fs::remove_dir_all(paths.root).unwrap();
}

#[test]
fn borrowed_checkout_baseline_requires_claim_and_preserves_start_identity() {
    let paths = restorepoint_paths();
    let checkout = paths.root.join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    for args in [
        vec!["init"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(checkout.join("preexisting.txt"), b"user bytes\n").unwrap();
    let repository = crate::workspace::inspect(&checkout).unwrap();
    let store = Store::open(&paths.database).unwrap();
    let policy =
        crate::provider_compatibility::ExecutionPolicy::single_agent_writer(Provider::Codex);
    {
        let connection = store.lock().unwrap();
        connection.execute("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                VALUES('p','p',?1,?2,?3,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![repository.root.to_str().unwrap(),repository.identity,repository.head]).unwrap();
        connection.execute_batch(
                "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                   VALUES('t','p','t','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
                   VALUES('config','p',1,'{}','config-hash','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO agent_profiles(id,project_id,display_name,created_at,updated_at)
                   VALUES('profile','p','writer','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
            ).unwrap();
        connection.execute("INSERT INTO agent_profile_revisions(id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,profile_hash,created_at)
                VALUES('revision','profile',1,'codex','adapter',?1,'fixture','high','','instructions','writer',1,?2,'workspace_write','retained','profile-hash','2026-01-01T00:00:00Z')",
                params![policy.adapter_hash(),policy.content_hash()]).unwrap();
        let (definition, _) =
            crate::workflow::ensure_single_agent_definition(&connection, "2026-01-01T00:00:00Z")
                .unwrap();
        connection.execute(
                "INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,profile_revision_id,check_ids_json,selection_revision,selection_hash,admission_state,workspace_mode,created_at,updated_at)
                   VALUES('t','single_agent',?1,'config','revision','[]',1,'selection','draft','main_checkout','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![definition],
            ).unwrap();
        let scope = crate::workflow::task_checkout_scope(&connection, "t").unwrap();
        let receipt = serde_json::json!({"entity_kind":"task","entity_id":"t","state":"ready",
                "detail":{"checkout_authorization":scope}});
        connection.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                VALUES('ready','human_control','human_command','request',?1,'2026-01-01T00:00:00Z')",
                params![receipt.to_string()]).unwrap();
        let frozen = crate::workflow::workspace_policy_for_task(&connection, "t").unwrap();
        connection.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                VALUES('a','t','context','agent_execution',?1,1,'workspace_reserved','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![repository.head]).unwrap();
        connection.execute("INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                VALUES('claim','t','a',?1,'failed','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![repository.identity]).unwrap();
        connection.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                VALUES('w','a',?1,?2,?3,?3,?4,'reserved','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![repository.identity,repository.root.to_str().unwrap(),repository.head,frozen.to_string()]).unwrap();
        assert!(crate::workflow::require_workspace_execution_supported(&connection, "t").is_err());
    }
    let reviews = crate::review::ReviewService::new(store.clone(), paths.artifacts.clone());
    assert!(reviews.capture_workspace_baseline("a", "w").is_err());
    assert_eq!(
        store
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM snapshots", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        std::fs::read(checkout.join("preexisting.txt")).unwrap(),
        b"user bytes\n"
    );
    store
        .lock()
        .unwrap()
        .execute("UPDATE claims SET state='reserved' WHERE id='claim'", [])
        .unwrap();
    let first = reviews.capture_workspace_baseline("a", "w").unwrap();
    let policy_json: String = store
        .lock()
        .unwrap()
        .query_row(
            "SELECT policy_json FROM workspaces WHERE id='w'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let frozen: serde_json::Value = serde_json::from_str(&policy_json).unwrap();
    assert_eq!(frozen["workspace_mode"], "main_checkout");
    assert_eq!(frozen["workspace_ownership"], "borrowed_checkout");
    let baseline_id = frozen["baseline_snapshot_id"].as_str().unwrap();
    assert_eq!(
        std::fs::read(
            paths
                .artifacts
                .join("snapshots")
                .join(baseline_id)
                .join("preexisting.txt")
        )
        .unwrap(),
        b"user bytes\n"
    );
    let repeated = reviews.capture_workspace_baseline("a", "w").unwrap();
    crate::snapshot::require_stable_preparation(&first, &repeated).unwrap();
    store.lock().unwrap().execute_batch("UPDATE claims SET state='running' WHERE id='claim'; UPDATE workspaces SET state='ready' WHERE id='w'; UPDATE attempts SET status='running' WHERE id='a';").unwrap();
    let scope = crate::providers::checkout_launch_scope(
        &frozen,
        &paths.root,
        &paths.role_socket,
        &store.repository_inventory().unwrap(),
        &std::env::current_exe().unwrap(),
    )
    .unwrap();
    let native = crate::providers::SingleAgentNativeIdentity {
        provider: Provider::Codex,
        executable: crate::domain::ExecutableFingerprint {
            canonical_path: "/synthetic/codex".into(),
            device: 1,
            inode: 2,
            bytes: 3,
            modified_seconds: 4,
            modified_nanos: 5,
            sha256: None,
            helper_sha256: Default::default(),
        },
        executable_version: "fixture".into(),
        account_identity: None,
        config_identity: serde_json::json!({"model":"fixture","effort":"high"}),
        security_policy: serde_json::json!({"qualification_contract":"functional-v2",
                "checkout_scope":scope,"execution_actor":"single_agent","synthetic_fixture":true}),
        hook_revision: "synthetic".into(),
        policy_binding_hash: policy.content_hash(),
    };
    let native = serde_json::to_value(native).unwrap();
    let main_key =
        crate::providers::main_checkout_capability_key("single_agent", &scope, &native).unwrap();
    let proof = serde_json::json!({"authorization":frozen["checkout_authorization"],
            "scope_hash":json_hash(&scope).unwrap(),"scope":scope,"mode":"main_checkout",
            "actor":"single_agent","config_hash":main_key,"session_id":"main-proof-source",
            "qualification_contract":native["security_policy"]["qualification_contract"],"synthetic_fixture":true});
    {
        let connection = store.lock().unwrap();
        let turn = CheckoutTurn {
            session: "session",
            epoch: "epoch",
            generation: "generation",
        };
        assert!(require_checkout_reservation(
            &connection,
            "t",
            "a",
            "single_agent",
            &checkout,
            Some(&scope),
            &main_key,
            Some("prompt"),
            turn,
            false
        )
        .is_err());
        connection.execute_batch(
                "INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
                   VALUES('proof-task','p','Synthetic qualification','validation','paused','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('proof-attempt','proof-task','proof-context','agent_execution','base',1,'held','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('proof-generation','proof-attempt','single_agent','codex',1,1,'exited','proof-authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
            ).unwrap();
        connection.execute(
                "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,capability_key,capability_identity_json,exit_json,created_at,updated_at)
                   VALUES('main-proof-source','proof-generation','codex','exited',?1,'fixture','proof-epoch',?2,?3,
                     '{\"process_group_quiescent\":true}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![serde_json::json!({"native_identity":native,"synthetic_fixture":true}).to_string(),main_key,native.to_string()],
            ).unwrap();
        connection.execute("INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,evidence_reference,gaps_json,checked_at,proof_json)
                VALUES('main-proof','codex','fixture','single_agent','main_checkout',?1,'supported','synthetic-boundary-proof','[]','2026-01-01T00:00:00Z',?2)",params![main_key,proof.to_string()]).unwrap();
        assert!(!require_checkout_reservation(
            &connection,
            "t",
            "a",
            "single_agent",
            &checkout,
            Some(&scope),
            &main_key,
            Some("prompt"),
            turn,
            false
        )
        .unwrap());
        assert!(require_checkout_reservation(
            &connection,
            "t",
            "a",
            "implementer",
            &checkout,
            Some(&scope),
            &main_key,
            Some("prompt"),
            turn,
            false
        )
        .is_err());
        assert!(require_checkout_reservation(
            &connection,
            "t",
            "a",
            "single_agent",
            &checkout,
            Some(&scope),
            "worktree-key",
            Some("prompt"),
            turn,
            false
        )
        .is_err());
    }
    let alias = paths.root.join("checkout-alias");
    std::os::unix::fs::symlink(&checkout, &alias).unwrap();
    store
        .lock()
        .unwrap()
        .execute(
            "UPDATE projects SET repository_path=?1 WHERE id='p'",
            params![alias.to_str().unwrap()],
        )
        .unwrap();
    assert!(store.check_checkout_preparation(Some(&scope)).is_err());
    {
        let connection = store.lock().unwrap();
        let error = require_checkout_reservation(
            &connection,
            "t",
            "a",
            "single_agent",
            &checkout,
            Some(&scope),
            &main_key,
            Some("prompt"),
            CheckoutTurn {
                session: "session",
                epoch: "epoch",
                generation: "generation",
            },
            false,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("protection inventory changed"),
            "{error}"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM sessions WHERE id!='main-proof-source'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        connection
            .execute(
                "UPDATE projects SET repository_path=?1 WHERE id='p'",
                params![checkout.to_str().unwrap()],
            )
            .unwrap();
        connection.execute_batch("UPDATE claims SET state='reserved' WHERE id='claim'; UPDATE workspaces SET state='reserved' WHERE id='w'; UPDATE attempts SET status='workspace_reserved' WHERE id='a';").unwrap();
    }
    std::fs::write(checkout.join("preexisting.txt"), b"external edits\n").unwrap();
    let error = reviews.capture_workspace_baseline("a", "w").unwrap_err();
    assert!(error.to_string().contains("checkout changed"), "{error}");
    let connection = store.lock().unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT policy_json FROM workspaces WHERE id='w'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        policy_json
    );
    assert_eq!(connection.query_row("SELECT COUNT(*) FROM snapshots WHERE kind='baseline' AND attempt_id='a' AND workspace_id='w'", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM workflow_run_bindings WHERE source_snapshot_id IS NOT NULL",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM sessions WHERE id!='main-proof-source'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        std::fs::read(checkout.join("preexisting.txt")).unwrap(),
        b"external edits\n"
    );
    drop(connection);
    std::fs::write(checkout.join("preexisting.txt"), b"user bytes\n").unwrap();
    std::fs::write(checkout.join("task-output.txt"), b"task bytes\n").unwrap();
    let candidate_id = uuid::Uuid::new_v4().to_string();
    let (mut candidate, _) = crate::snapshot::capture(
        &repository,
        &checkout,
        &paths.artifacts.join("snapshots").join(&candidate_id),
    )
    .unwrap();
    candidate.baseline_snapshot_id = Some(baseline_id.into());
    candidate.task_changed_paths = crate::snapshot::task_changed_paths(&first, &candidate).unwrap();
    assert_eq!(candidate.task_changed_paths, vec!["task-output.txt"]);
    let candidate_hash = crate::snapshot::write_manifest(
        &candidate,
        &paths.artifacts.join("snapshots").join(&candidate_id),
    )
    .unwrap();
    {
        let connection = store.lock().unwrap();
        connection.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,workspace_id,candidate_head)
                VALUES(?1,'a','accepted',?2,?3,?4,1,'2026-01-01T00:00:00Z','w',?2)",params![candidate_id,candidate.candidate_head,candidate_hash,serde_json::to_string(&candidate).unwrap()]).unwrap();
        connection.execute("UPDATE attempts SET status='running',phase='awaiting_human',candidate_hash=?1,accepted_snapshot_id=?2 WHERE id='a'",params![candidate_hash,candidate_id]).unwrap();
        connection.execute_batch("UPDATE claims SET state='running' WHERE id='claim'; UPDATE workspaces SET state='ready' WHERE id='w'; UPDATE tasks SET lifecycle='awaiting_review',attention='none' WHERE id='t';").unwrap();
    }
    assert!(crate::workspace::check_reviewed_checkout(&store, "a")
        .unwrap()
        .is_some());
    std::fs::write(
        checkout.join("task-output.txt"),
        b"external post-review bytes\n",
    )
    .unwrap();
    let error = crate::workspace::check_reviewed_checkout(&store, "a")
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("changed after review"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(checkout.join("task-output.txt")).unwrap(),
        b"external post-review bytes\n"
    );
    let connection = store.lock().unwrap();
    assert_eq!(
        connection
            .query_row("SELECT status FROM attempts WHERE id='a'", [], |row| row
                .get::<_, String>(
                0
            ))
            .unwrap(),
        "held"
    );
    assert_eq!(
        connection
            .query_row("SELECT state FROM claims WHERE id='claim'", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
        "running"
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM snapshots WHERE kind='baseline'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    drop(connection);
    std::fs::write(checkout.join("task-output.txt"), b"task bytes\n").unwrap();
    {
        let connection = store.lock().unwrap();
        connection.execute_batch("UPDATE attempts SET status='running' WHERE id='a';
                UPDATE tasks SET attention='none' WHERE id='t';
                INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                VALUES('review-generation','a','single_agent','codex',1,1,'exited','review-authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,exit_json,created_at,updated_at)
                VALUES('review-session','review-generation','codex','exited','{}','fixture','review-epoch','{\"process_group_quiescent\":true}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
                VALUES('review-report','review-report-operation','review-session','review-generation','result_ready','Synthetic Main review','[]','{}','2026-01-01T00:00:00Z');").unwrap();
        let (definition, definition_hash) =
            crate::workflow::ensure_single_agent_definition(&connection, "2026-01-01T00:00:00Z")
                .unwrap();
        connection.execute("INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,evaluator_revision,execution_config_revision_id,execution_config_hash,selection_hash,scope_hash,created_at)
                VALUES('a','single_agent',?1,?2,'available',?3,'config','config-hash','selection','scope','2026-01-01T00:00:00Z')",
                params![definition,definition_hash,crate::workflow_resources::SINGLE_AGENT_EVALUATOR_REVISION]).unwrap();
        connection.execute("INSERT INTO workflow_result_bindings(id,attempt_id,role_result_id,role_generation_id,session_id,transcript_epoch,snapshot_id,candidate_hash,criteria_hash,evidence_hash,profile_binding_hash,selected_check_revision,state,created_at,updated_at)
                VALUES('review-result','a','review-report','review-generation','review-session','review-epoch',?1,?2,'criteria','evidence','profile',0,'awaiting_human','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",params![candidate_id,candidate_hash]).unwrap();
    }
    assert!(crate::workspace::check_reviewed_checkout(&store, "a")
        .unwrap()
        .is_some());
    std::fs::create_dir(checkout.join("module")).unwrap();
    std::fs::write(
        checkout.join("module/unreviewed.txt"),
        b"external module bytes\n",
    )
    .unwrap();
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &repository.head,
            "module"
        ])
        .status()
        .unwrap()
        .success());
    let version: i64 = store
        .lock()
        .unwrap()
        .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
            row.get(0)
        })
        .unwrap();
    let error = crate::workflow::execute_workflow_command(
        &store,
        &crate::domain::WorkflowCommand::AcceptResult {
            operation_id: "accept-main-after-staged-gitlink".into(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            expected_version: version,
            result_binding_id: "review-result".into(),
            candidate_hash: candidate_hash.clone(),
            guidance_change_hash: None,
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("changed after review"),
        "{error}"
    );
    {
        let connection = store.lock().unwrap();
        let held: (String, String, String, String, String, i64) = connection
            .query_row(
                "SELECT a.status,t.lifecycle,t.attention,c.state,r.state,t.version
                 FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN claims c ON c.attempt_id=a.id
                 JOIN workflow_result_bindings r ON r.attempt_id=a.id WHERE a.id='a'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            held,
            (
                "held".into(),
                "awaiting_review".into(),
                "needs_input".into(),
                "running".into(),
                "awaiting_human".into(),
                version + 1
            )
        );
        let reason: String = connection
            .query_row(
                "SELECT state_reason FROM workflow_result_bindings WHERE id='review-result'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            reason.contains("live Main checkout changed after review"),
            "{reason}"
        );
        assert_eq!(connection.query_row(
                "SELECT COUNT(*) FROM operation_receipts WHERE operation_id='accept-main-after-staged-gitlink'", [], |row| row.get::<_, i64>(0),
            ).unwrap(), 0);
        assert_eq!(connection.query_row(
                "SELECT COUNT(*) FROM workflow_result_acceptances WHERE result_binding_id='review-result'", [], |row| row.get::<_, i64>(0),
            ).unwrap(), 0);
    }
    let index = std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["ls-files", "--stage", "--", "module"])
        .output()
        .unwrap();
    assert!(index.status.success());
    assert!(index.stdout.starts_with(b"160000 "));
    assert_eq!(
        crate::workspace::inspect(&checkout).unwrap().head,
        repository.head
    );
    assert_eq!(
        std::fs::read(checkout.join("module/unreviewed.txt")).unwrap(),
        b"external module bytes\n"
    );
    assert_eq!(
        std::fs::read(checkout.join("task-output.txt")).unwrap(),
        b"task bytes\n"
    );
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(&checkout)
        .args(["update-index", "--force-remove", "module"])
        .status()
        .unwrap()
        .success());
    std::fs::remove_dir_all(checkout.join("module")).unwrap();
    {
        let connection = store.lock().unwrap();
        let (definition, hash) =
            crate::workflow::ensure_single_agent_definition(&connection, "2026-01-01T00:00:00Z")
                .unwrap();
        connection.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,parent_attempt_id,created_at,updated_at)
                VALUES('child','t','child-context','agent_execution',?1,1,'materialization_pending','a','2026-01-02T00:00:00Z','2026-01-02T00:00:00Z')",params![repository.head]).unwrap();
        connection.execute("INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,definition_state,evaluator_revision,
                execution_config_revision_id,execution_config_hash,selection_hash,scope_hash,parent_attempt_id,source_snapshot_id,created_at)
                VALUES('child','single_agent',?1,?2,'available',?3,'config','configuration','selection','scope','a',?4,'2026-01-02T00:00:00Z')",
                params![definition,hash,crate::workflow_resources::SINGLE_AGENT_EVALUATOR_REVISION,candidate_id]).unwrap();
        connection.execute("INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,feedback,carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at)
                VALUES('rework','rework','a','child',?1,'Improve task output',0,'scope','configuration','reserved','2026-01-02T00:00:00Z','2026-01-02T00:00:00Z')",params![candidate_id]).unwrap();
        connection.execute_batch("UPDATE attempts SET status='rework_staging' WHERE id='a'; UPDATE tasks SET lifecycle='in_progress',attention='none' WHERE id='t';").unwrap();
    }
    let app = crate::operations::Application::new(
        paths.clone(),
        store.clone(),
        std::env::current_exe().unwrap(),
    )
    .unwrap();
    assert!(app.prepare_rework("child").unwrap());
    assert!(app.prepare_rework("child").unwrap());
    assert_eq!(
        std::fs::read(checkout.join("task-output.txt")).unwrap(),
        b"task bytes\n"
    );
    assert_eq!(
        std::fs::read(checkout.join("preexisting.txt")).unwrap(),
        b"user bytes\n"
    );
    let connection = store.lock().unwrap();
    let child_policy: String = connection
        .query_row(
            "SELECT policy_json FROM workspaces WHERE attempt_id='child'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let child_policy: serde_json::Value = serde_json::from_str(&child_policy).unwrap();
    assert_eq!(child_policy["baseline_snapshot_id"], baseline_id);
    assert_eq!(child_policy["rework_start_snapshot_id"], candidate_id);
    assert_eq!(
        child_policy["checkout_authorization"],
        frozen["checkout_authorization"]
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT attempt_id FROM claims WHERE id='claim'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "child"
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT path FROM workspaces WHERE attempt_id='child'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        checkout.to_str().unwrap()
    );
    assert!(!paths.artifacts.join("worktrees/child").exists());
    drop(connection);
    drop(app);
    drop(reviews);
    drop(store);
    std::fs::remove_dir_all(paths.root).unwrap();
}

#[test]
fn provider_validation_sessions_share_capacity_but_never_touch_workflow_records() {
    let root = std::env::temp_dir().join(format!(
        "agentpane-validation-owner-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(&root.join("state.sqlite3")).unwrap();
    store
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
                   max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
                   VALUES('b','op','h','p','[]',3,1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,
                   state,created_at,updated_at) VALUES
                   ('i0','b',0,'codex','model','low','key-0','pending','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
                   ('i1','b',1,'codex','model','low','key-1','pending','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
                   ('i2','b',2,'codex','model','low','key-2','pending','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
            )
            .unwrap();
    let session_ids = [
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    ];
    let reserve = |index: usize| {
        store.reserve_provider_validation_session(&ProviderValidationSessionReservation {
            invocation_id: &format!("i{index}"),
            session_id: &session_ids[index],
            transcript_epoch: &format!("epoch-{index}"),
            provider: crate::domain::Provider::Codex,
            executable_version: "1.0",
            launch_json: "{\"kind\":\"provider_validation\"}",
            scope_root: "/tmp/agentpane-validation-scope",
            nonce_hash: "nonce",
        })
    };
    let state = |invocation: &str| -> String {
        store
            .lock()
            .unwrap()
            .query_row(
                "SELECT state FROM provider_validation_invocations WHERE id=?1",
                params![invocation],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!(reserve(0).unwrap());
    assert_eq!(
        store.session_owner(&session_ids[0]).unwrap(),
        SessionOwner::ProviderValidationInvocation("i0".into())
    );
    assert_eq!(state("i0"), "reserved");

    for refused in [
        store
            .verify_attachment_binding(&AttachmentBinding {
                session_id: session_ids[0].clone(),
                role_generation_id: uuid::Uuid::new_v4().to_string(),
                transcript_epoch: uuid::Uuid::new_v4().to_string(),
                process: crate::domain::ProcessIdentity {
                    pid: 7,
                    process_group_id: 7,
                    native_start_marker: "start".into(),
                    observed_started_at: "2026-01-01T00:00:00Z".into(),
                },
            })
            .unwrap_err(),
        store
            .acquire_input_lease_for(
                InputLeasePurpose::HumanControl,
                &session_ids[0],
                "secret",
                "human",
                "{}",
                "g",
                "2099-01-01T00:00:00Z",
            )
            .unwrap_err(),
    ] {
        assert!(
            refused
                .to_string()
                .contains("not provider validation checks"),
            "{refused:#}"
        );
    }

    store
        .mark_session_spawning(&session_ids[0], "epoch-0", "boot")
        .unwrap();
    store
        .update_session_running(&session_ids[0], "epoch-0", "{\"pid\":7}")
        .unwrap();
    assert_eq!(state("i0"), "running");
    store
        .mark_session_delivery_ambiguous(
            &session_ids[0],
            "provider root exited with live descendants",
        )
        .unwrap();
    assert_eq!(state("i0"), "delivery_unknown");

    // The uncertain call still holds one of codex's two provider slots.
    assert!(reserve(1).unwrap());
    assert!(!reserve(2).unwrap(), "both codex slots are occupied");
    assert_eq!(state("i2"), "pending");

    store
        .mark_session_spawning(&session_ids[1], "epoch-1", "boot")
        .unwrap();
    store
        .lock()
        .unwrap()
        .execute(
            "UPDATE provider_validation_batches SET state='cancel_requested' WHERE id='b'",
            [],
        )
        .unwrap();
    assert!(store
        .update_session_running(&session_ids[1], "epoch-1", "{\"pid\":8}")
        .unwrap_err()
        .to_string()
        .contains("stale"));
    store
        .lock()
        .unwrap()
        .execute(
            "UPDATE provider_validation_invocations SET state='cancel_requested' WHERE id='i1'",
            [],
        )
        .unwrap();
    store
        .update_session_launch_failed(&session_ids[1], "spawn refused before provider exec")
        .unwrap();
    assert_eq!(state("i1"), "cancelled");

    let connection = store.lock().unwrap();
    let workflow_rows: i64 = connection
            .query_row(
                "SELECT (SELECT COUNT(*) FROM projects)+(SELECT COUNT(*) FROM tasks)
                   +(SELECT COUNT(*) FROM attempts)+(SELECT COUNT(*) FROM role_generations)
                   +(SELECT COUNT(*) FROM role_credentials)+(SELECT COUNT(*) FROM recovery_records)",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(workflow_rows, 0);
    drop(connection);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn setup_first_turn_stop_binds_its_stop_and_accepts_only_a_terminal_suffix() {
    const TRUSTED: &str = "managed_process_group_untrusted_payload";
    let root = std::env::temp_dir().join(format!("agentpane-setup-stop-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let store = Store::open(&root.join("state.sqlite3")).unwrap();
    store.lock().unwrap().execute_batch(
            "PRAGMA foreign_keys=OFF;
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('t','p','t','validation','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','t','context','planning','base',1,'held','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
               VALUES('g','a','manager','claude',1,1,'running','f','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
               VALUES('rs','t','manager',1,'{}','g','2026-01-01T00:00:00Z');
             INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
               VALUES('c','g','hash','[]','2026-01-01T00:00:00Z');
             INSERT INTO trip_setup_permits(id,setup_operation_id,attempt_id,fixture_project_id,fixture_repository_identity,
                 role,profile_hash,settings_revision,purpose,approved_action,state,created_at)
               VALUES('permit','setup','a','p','identity','manager','profile',1,'profile_probe',
                 'nonce_only_profile_invocation','issued','2026-01-01T00:00:00Z');
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,
                 native_session_id,process_identity_json,readiness_state,setup_permit_id,validation_cell,created_at,updated_at)
               VALUES('s','g','claude','running','{}','fixture','e','native','{\"pid\":41}','idle_candidate','permit',
                 'trip_setup_probe','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        ).unwrap();
    let hook = |event: &str, generation: &str, native: &str, provenance: &str, payload: &str| {
        let connection = store.lock().unwrap();
        connection.execute(
                "INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
                   payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                 VALUES(?1,'s',?2,'claude',?3,?4,?5,42,42,'peer',?6,'2026-01-01T00:00:00Z')",
                params![uuid::Uuid::new_v4().to_string(), generation, event, native, payload, provenance],
            ).unwrap();
        connection.last_insert_rowid()
    };
    let eligible =
        || eligible_setup_retained_first_turn_stop(&store.lock().unwrap(), None).unwrap();
    // The observed Claude 2.1.289 order: Stop, then SubagentStop, then a notification.
    hook("PostToolUse", "g", "native", TRUSTED, "{}");
    let stop = hook("Stop", "g", "native", TRUSTED, "{}");
    hook("SubagentStop", "g", "native", TRUSTED, "{}");
    hook(
        "Notification",
        "g",
        "native",
        TRUSTED,
        r#"{"notification_type":"idle_prompt"}"#,
    );
    let receipt = eligible().unwrap();
    assert_eq!(receipt.stop_rowid, stop);

    for (event, generation, native, provenance, payload) in [
        (
            "Notification",
            "g",
            "native",
            TRUSTED,
            r#"{"notification_type":"permission_prompt"}"#,
        ),
        (
            "Notification",
            "g",
            "native",
            TRUSTED,
            r#"{"notification_type":"push_notification"}"#,
        ),
        (
            "Notification",
            "g",
            "native",
            TRUSTED,
            r#"{"notification_type":"agent_completed"}"#,
        ),
        ("Notification", "g", "native", TRUSTED, "{}"),
        (
            "StopFailure",
            "g",
            "native",
            TRUSTED,
            r#"{"error":"overloaded"}"#,
        ),
        ("UserPromptSubmit", "g", "native", TRUSTED, "{}"),
        ("PreToolUse", "g", "native", TRUSTED, "{}"),
        ("PermissionRequest", "g", "native", TRUSTED, "{}"),
        ("UntrustedNativeEvent", "g", "native", TRUSTED, "{}"),
        ("SubagentStop", "g", "other-native", TRUSTED, "{}"),
        ("SubagentStop", "other-generation", "native", TRUSTED, "{}"),
        ("SubagentStop", "g", "native", "unmanaged", "{}"),
    ] {
        let late = hook(event, generation, native, provenance, payload);
        assert_eq!(eligible(), None, "{event} {native} {provenance} {payload}");
        // The receipt selected before this hook arrived is stale at claim time.
        assert_eq!(
            store
                .claim_setup_retained_first_turn_stop(&receipt)
                .unwrap(),
            ManagerServiceStopClaim::Stale,
            "{event} {payload}"
        );
        store
            .lock()
            .unwrap()
            .execute("DELETE FROM hook_events WHERE rowid=?1", params![late])
            .unwrap();
    }
    assert_eq!(
        store
            .claim_setup_retained_first_turn_stop(&receipt)
            .unwrap(),
        ManagerServiceStopClaim::Claimed
    );
    store.lock().unwrap().execute_batch(
            "UPDATE sessions SET status='exited',exit_json='{\"process_group_quiescent\":true}' WHERE id='s';
             UPDATE role_generations SET status='exited' WHERE id='g';",
        ).unwrap();
    let authority = || {
        has_completed_setup_first_turn_stop_authority(
            &store.lock().unwrap(),
            "s",
            "g",
            Some("permit"),
        )
        .unwrap()
    };
    assert!(authority());
    // Ingestion refuses the revoked credential; a row written anyway still
    // withdraws the authority under the same suffix rule.
    hook(
        "Notification",
        "g",
        "native",
        TRUSTED,
        r#"{"notification_type":"agent_needs_input"}"#,
    );
    assert!(!authority());
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn desktop_revision_reflects_only_committed_projected_changes() {
    let root = std::env::temp_dir().join(format!("agentpane-state-wake-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let database = root.join("state.sqlite3");
    let store = Store::open(&database).unwrap();
    let writer = store.clone();
    let insert_project = |id: &str| {
        format!(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES('{id}','{id}','/tmp/{id}','{id}','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
            )
    };
    let before = store.state_revision().unwrap();

    {
        writer
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM projects", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap();
    }
    {
        writer.lock().unwrap().execute(
                "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                 VALUES('unprojected','actor','kind','hash','{}','2026-01-01T00:00:00Z')",
                [],
            ).unwrap();
    }
    {
        let mut connection = writer.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        transaction
            .execute_batch(&insert_project("rolled-back"))
            .unwrap();
    }
    {
        writer
            .lock()
            .unwrap()
            .execute_batch(&format!("BEGIN;{}", insert_project("open-transaction")))
            .unwrap();
    }
    writer.lock().unwrap().execute_batch("ROLLBACK").unwrap();
    assert_eq!(store.state_revision().unwrap(), before);

    {
        writer
            .lock()
            .unwrap()
            .execute_batch(&insert_project("committed"))
            .unwrap();
    }
    {
        assert_eq!(writer.state_revision().unwrap(), before + 1);
        writer
            .lock()
            .unwrap()
            .execute_batch(&insert_project("after-read"))
            .unwrap();
    }

    let readonly = Store::open_current_readonly(&database).unwrap();
    {
        readonly
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM projects", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap();
    }
    assert_eq!(readonly.state_revision().unwrap(), before + 2);

    writer
        .lock()
        .unwrap()
        .execute_batch("DROP TABLE state_revision")
        .unwrap();
    {
        writer
            .lock()
            .unwrap()
            .execute(
                "DELETE FROM operation_receipts WHERE operation_id='unprojected'",
                [],
            )
            .unwrap();
    }
    assert_eq!(
        writer
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM operation_receipts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0,
        "an unobservable revision must not fail or panic the committed write"
    );
    drop((store, writer, readonly));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unavailable_inventory_attributes_later_control_failure_to_its_selected_row() {
    let paths = restorepoint_paths();
    let store = Store::open(&paths.database).unwrap();
    store.lock().unwrap().execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('p','p','/tmp','fixture','base','now','now');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('t','p','t','in_progress','now','now');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
         VALUES('a','t','context','planning','base',1,'running','now','now');
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
         VALUES('g','a','manager','codex',1,1,'running','f','now','now');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
         VALUES('s','g','codex','running','{}','fixture','e','now','now');
         INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
         VALUES('waiting','a','pause_now','draining',1,'{}','2026-01-01','2026-01-01'),
               ('broken','a','unknown-control','requested',1,'{}','2026-01-02','2026-01-02');",
    ).unwrap();
    let app = crate::operations::Application::new(
        paths.clone(),
        store.clone(),
        std::env::current_exe().unwrap(),
    )
    .unwrap();
    app.supervisor
        .fail_process_inventory_for_tests(Some("injected inventory failure"));
    let outcome = crate::coordinator::tick(&app).unwrap();
    assert_eq!(outcome["action"], "control_rejected", "{outcome}");
    assert_eq!(outcome["control_id"], "broken");
    let states: String = store
        .lock()
        .unwrap()
        .query_row(
            "SELECT group_concat(state, ',') FROM (SELECT state FROM controls ORDER BY id)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(states, "rejected,draining");
    drop(app);
    drop(store);
    std::fs::remove_dir_all(paths.root).unwrap();
}

#[test]
fn memory_restore_preserves_disabled_withdrawal_and_replay_under_hold() -> Result<()> {
    use crate::ledger::{change_memory, lesson_withdrawn, memory_enabled, MemoryCommand};

    let source = restorepoint_paths();
    let store = Store::open_service(&source.database)?;
    store.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('p','Example','/synthetic/repository','repository','base','now','now');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('q','p','Queued','ready','now','now'),('t','p','Active','in_progress','now','now');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           VALUES('a','t','context','agent_execution','base',1,'running','now','now');
         INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,scope_hash,state,created_at)
           VALUES('next','q',1,'b',NULL,'/queued','scope','queued','now'),
                 ('started','t',1,'a','a','/active','scope','active','now');
         INSERT INTO project_ledger(project_id,sequence,kind,source_id,created_at)
           VALUES('p',1,'assessment','result','now');",
    )?;
    let entry: String = store.lock()?.query_row(
        "INSERT INTO lesson_proposals(project_id,entry_id,result_id,version,observation,path,content_key,
             check_id,selected_revision,transcript_epoch)
         SELECT project_id,id,source_id,1,'The service starts early.','server.rs','saved','startup',1,'e'
         FROM project_ledger WHERE kind='assessment' AND source_id='result' RETURNING entry_id",
        [],
        |r| r.get(0),
    )?;
    let command = |revision: i64, change: serde_json::Value| {
        serde_json::from_value::<MemoryCommand>(serde_json::json!({
            "project_id":"p","operation_id":uuid::Uuid::new_v4().to_string(),
            "revision":revision,"change":change
        }))
    };
    let off = command(
        0,
        serde_json::json!({"action":"set_enabled","enabled":false}),
    )?;
    change_memory(&store, &off)?;
    let clear = command(1, serde_json::json!({"action":"clear"}))?;
    let saved = change_memory(&store, &clear)?;
    drop(store);
    let backup = database::backup(&source, None)?;
    let snapshot = std::path::PathBuf::from(backup["backup"].as_str().context("backup path")?);
    let target = restorepoint_paths();
    database::restore(&target, &snapshot)?;
    let restored = Store::open_service(&target.database)?;
    assert!(restored.restore_hold()?.is_some());
    {
        let db = restored.lock()?;
        assert!(!memory_enabled(&db, "p")?);
        assert!(lesson_withdrawn(&db, "p", &entry)?);
        let expired: i64 = db.query_row(
            "SELECT count(*) FROM task_access_grants WHERE state='expired'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(expired, 2);
    }
    assert_eq!(change_memory(&restored, &clear)?, saved);
    let on = command(
        2,
        serde_json::json!({"action":"set_enabled","enabled":true}),
    )?;
    let error = change_memory(&restored, &on).expect_err("restore hold must refuse new writes");
    assert!(error.to_string().contains("database recovery"));
    drop(restored);
    std::fs::remove_dir_all(restorepoint_root(&source))?;
    std::fs::remove_dir_all(source.root)?;
    std::fs::remove_dir_all(target.root)?;
    Ok(())
}
