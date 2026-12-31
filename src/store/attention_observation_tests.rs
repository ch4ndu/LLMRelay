use super::*;
use crate::supervisor::{LiveInvocation, ProcessSnapshot};

#[path = "../../tests/support/empty_store.rs"]
mod empty_store;

const PROCESS: &str = r#"{"pid":4242,"process_group_id":4242,"native_start_marker":"root","observed_started_at":"2026-01-01T00:00:00Z"}"#;
const CAPACITY_NATIVE: &str = "01a0fad1-a051-7941-84b4-e64979f74d26";
const CAPACITY_TURN: &str = "01a0fad1-a06e-7da3-8bfc-1a96b443ad5d";

struct ObservedSession {
    root: std::path::PathBuf,
    store: Store,
    base: chrono::DateTime<Utc>,
}

impl ObservedSession {
    fn codex_capacity() -> Self {
        use crate::domain::{CapabilityStatus, Provider};
        let mut session = Self::new("codex-capacity");
        session.root = session.root.canonicalize().unwrap();
        session.base = Utc::now();
        let launch = LaunchConfig {
            provider: Provider::Codex,
            role: RoleKind::Implementer,
            executable: "/unused/codex".into(),
            executable_version: crate::providers::codex::EXACT_CODEX_VERSION.into(),
            model: "fixture".into(),
            effort: "max".into(),
            cwd: session.root.clone(),
            argv: Vec::new(),
            environment_keys: Vec::new(),
            permission_policy: "workspace-write".into(),
            security_policy: serde_json::json!({}),
            hook_revision: crate::providers::CODEX_HOOK_REVISION.into(),
            capability_status: CapabilityStatus::Supported,
            compatibility: Some(
                crate::provider_compatibility::BundleSet::embedded()
                    .resolve(
                        Provider::Codex,
                        crate::providers::codex::EXACT_CODEX_VERSION,
                        RoleKind::Implementer,
                    )
                    .unwrap(),
            ),
        };
        {
            let connection = session.store.lock().unwrap();
            connection
                .execute(
                    "UPDATE projects SET repository_path=?1",
                    params![session.root.to_str().unwrap()],
                )
                .unwrap();
            connection
                .execute("UPDATE role_generations SET provider='codex'", [])
                .unwrap();
            connection.execute("UPDATE sessions SET provider='codex',native_session_id=NULL,launch_config_json=?1,executable_version=?2",
                    params![serde_json::to_string(&launch).unwrap(), launch.executable_version]).unwrap();
            connection.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                    VALUES('capacity-credential','g',?1,'[\"report_hook\"]','2026-01-01T00:00:00Z')",
                    params![auth::hash_secret("capacity-token")]).unwrap();
        }
        std::fs::create_dir_all(session.root.join("sessions/day")).unwrap();
        let records = [
            serde_json::json!({"type":"session_meta","payload":{"id":CAPACITY_NATIVE,"session_id":CAPACITY_NATIVE,
                    "cwd":session.root,"cli_version":"0.162.1","source":"cli","originator":"codex-tui","thread_source":"user"}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":CAPACITY_TURN}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":CAPACITY_TURN,
                    "error":{"codex_error_info":"server_overloaded","message":"private provider text"}}}),
        ];
        std::fs::write(
            session.root.join("sessions/day/turn.jsonl"),
            records
                .iter()
                .map(|record| format!("{record}\n"))
                .collect::<String>(),
        )
        .unwrap();
        session.capacity_hook("SessionStart", serde_json::json!({}));
        session.capacity_hook(
            "UserPromptSubmit",
            serde_json::json!({"turn_id":CAPACITY_TURN,
                "transcript_path":session.root.join("sessions/day/turn.jsonl")}),
        );
        session
    }

    fn capacity_hook(&self, event: &str, mut payload: serde_json::Value) {
        let context = self.store.role_context("capacity-token").unwrap();
        payload["hook_event_name"] = serde_json::json!(event);
        payload["session_id"] = serde_json::json!(CAPACITY_NATIVE);
        payload["cwd"] = serde_json::json!(self.root);
        self.store
            .save_hook_event(
                &context,
                &HookEnvelope {
                    provider: context.provider,
                    payload,
                },
                &RolePeerProvenance {
                    peer_pid: 4242,
                    peer_process_group_id: 4242,
                    peer_start_marker: "peer".into(),
                    managed_root_pid: 4242,
                    managed_root_start_marker: "root".into(),
                    state: "managed_process_group_untrusted_payload".into(),
                },
            )
            .unwrap();
    }

    fn configure_report_reminders(&self) {
        {
            let connection = self.store.lock().unwrap();
            connection.execute("INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
                    detected_json,workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
                    VALUES('p','ready','fixture','compatible','{}',?1,?2,?3,?4,'2026-01-01T00:00:00Z')",
                    params![crate::trip::WORKFLOW_ID, crate::trip::PACKAGE_VERSION,
                        crate::trip::source_hash(), crate::trip::overlay_hash()]).unwrap();
            connection
                .execute(
                    "UPDATE attempts SET workflow_version=?1,workflow_hash=?2",
                    params![
                        crate::trip::WORKFLOW_ID,
                        crate::workflow_resources::workflow_hash()
                    ],
                )
                .unwrap();
        }
        self.execute("UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('true'));
                UPDATE attempts SET plan_hash='approved-plan',plan_approved_at='2026-01-01T00:00:00Z',legacy_migration_required=0;
                UPDATE sessions SET launch_state='started';
                UPDATE role_credentials SET permissions_json='[\"report_hook\",\"report_result\"]';");
    }

    fn enable_report_reminders(&self) {
        self.configure_report_reminders();
        self.capacity_hook(
            "Stop",
            serde_json::json!({"background_tasks":[],"session_crons":[]}),
        );
    }

    fn read_capacity(
        &self,
    ) -> Vec<(
        CodexCapacityCandidate,
        crate::providers::codex::CapacityHistoryFailure,
    )> {
        self.store
            .read_codex_capacity(&self.root.join("sessions"), &live())
            .unwrap()
    }

    fn write_capacity_failure(&self, tag: &str) {
        let path = self.root.join("sessions/day/turn.jsonl");
        let records: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                let mut record: serde_json::Value = serde_json::from_str(line).unwrap();
                if record["payload"]["type"] == "task_complete" {
                    record["payload"]["error"]["codex_error_info"] = serde_json::json!(tag);
                }
                record
            })
            .collect();
        std::fs::write(
            path,
            records
                .iter()
                .map(|record| format!("{record}\n"))
                .collect::<String>(),
        )
        .unwrap();
    }

    fn write_usage(&self, turn: &str, responses: &[serde_json::Value]) {
        let mut records = vec![
            serde_json::json!({"type":"session_meta","payload":{"id":CAPACITY_NATIVE,"session_id":CAPACITY_NATIVE,
                    "cwd":self.root,"cli_version":"0.162.1","source":"cli","originator":"codex-tui","thread_source":"user"}}),
            serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
        ];
        records.extend(responses.iter().cloned().map(|mut record| {
            let usage = record["payload"]["usage"].clone();
            let payload = record["payload"].as_object_mut().unwrap();
            payload
                .entry("turn_token_usage")
                .or_insert_with(|| usage.clone());
            payload.entry("thread_token_usage").or_insert(usage);
            record
        }));
        std::fs::write(
            self.root.join("sessions/day/turn.jsonl"),
            records
                .iter()
                .map(|record| format!("{record}\n"))
                .collect::<String>(),
        )
        .unwrap();
    }

    fn read_usage(
        &self,
    ) -> Vec<(
        CodexUsageCandidate,
        crate::providers::codex::UsageHistoryRead,
    )> {
        self.store
            .read_codex_usage(&self.root.join("sessions"), &live())
            .unwrap()
    }

    fn record_usage(
        &self,
        observation: &(
            CodexUsageCandidate,
            crate::providers::codex::UsageHistoryRead,
        ),
    ) -> Result<()> {
        self.store.record_codex_usage(
            &self.root.join("sessions"),
            &observation.0,
            &observation.1,
            &live(),
        )
    }

    fn capacity_items(&self) -> Vec<crate::domain::AttentionItem> {
        crate::workflow::state(&self.store)
            .unwrap()
            .attention
            .into_iter()
            .filter(|item| item.id.starts_with("codex_capacity:"))
            .collect()
    }

    fn new(name: &str) -> Self {
        let session = Self::without_session(name);
        session.execute(&format!(
            "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,
                 native_session_id,process_identity_json,readiness_state,created_at,updated_at)
               VALUES('s','g','claude','running','{{}}','fixture','e','native','{PROCESS}','busy',
                 '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
        ));
        session
    }

    fn without_session(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentpane-attention-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = empty_store::open(&root.join("state.sqlite3")).unwrap();
        store.lock().unwrap().execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','p','/tmp/agentpane-attention','attention-fixture','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                   VALUES('t','p','t','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','implementation','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('g','a','implementer','claude',1,1,'running','f','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
                   VALUES('rs','t','implementer',1,'{}','g','2026-01-01T00:00:00Z');"
            )
            .unwrap();
        let base = chrono::DateTime::parse_from_rfc3339("2026-03-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        Self { root, store, base }
    }

    fn at(&self, milliseconds: i64) -> chrono::DateTime<Utc> {
        self.base + chrono::Duration::milliseconds(milliseconds)
    }

    fn hook(&self, id: &str, event: &str, payload: &str, milliseconds: i64) {
        self.store
                .lock()
                .unwrap()
                .execute(
                    "INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
                         payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                     VALUES(?1,'s','g','claude',?2,'native',?3,42,42,'peer','managed_process_group_untrusted_payload',?4)",
                    params![id, event, payload, self.at(milliseconds).to_rfc3339()],
                )
                .unwrap();
    }

    fn observe(&self, milliseconds: i64, processes: &ProcessSnapshot, fresh_boot: bool) {
        self.store
            .observe_attention(self.at(milliseconds), processes, fresh_boot)
            .unwrap();
    }

    fn state(&self, kind: &str) -> String {
        self.store
            .lock()
            .unwrap()
            .query_row(
                "SELECT COALESCE((SELECT state||':'||confirmations||':'||uncertain||':'
                              ||COALESCE(resolution_reason,'-')
                            FROM attention_observations WHERE kind=?1),'none')",
                params![kind],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn revision(&self) -> i64 {
        read_state_revision(&self.store.lock().unwrap()).unwrap()
    }

    fn execute(&self, sql: &str) {
        self.store.lock().unwrap().execute_batch(sql).unwrap();
    }

    fn scalar<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        self.store
            .lock()
            .unwrap()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }

    fn permission(&self) {
        self.execute(
            "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,
                project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,
                native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,
                created_at,deadline_at,state,updated_at)
                VALUES('permission','nonce','connection','claude','p','t','a','s','g','implementer',
                'boot','native','/tmp','policy','Read','digest','{}','2026-03-01T00:00:00Z',
                '2999-01-01T00:00:00Z','pending','2026-03-01T00:00:00Z');",
        );
    }

    fn business_rows(&self) -> Vec<(String, Vec<Vec<rusqlite::types::Value>>)> {
        let connection = self.store.lock().unwrap();
        let tables = connection
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type='table'
                AND name NOT IN ('attention_observations','codex_usage_observations','audit_events','state_revision')
                AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
        tables
            .into_iter()
            .map(|table| {
                let mut statement = connection
                    .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
                    .unwrap();
                let columns = statement.column_count();
                let rows = statement
                    .query_map([], |row| (0..columns).map(|i| row.get(i)).collect())
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                (table, rows)
            })
            .collect()
    }
}

impl Drop for ObservedSession {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn original_folder_keyboard() -> Result<(ObservedSession, AttachmentBinding)> {
    let session = ObservedSession::new("keyboard");
    session.execute(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,
            worktree_head,policy_json,state,created_at,updated_at)
         VALUES('w','a','attention-fixture','/tmp/agentpane-worktrees/a','base','base',
            json_object('workspace_mode','isolated_worktree','workspace_ownership','owned_worktree'),
            'ready','now','now');
         UPDATE sessions SET launch_config_json=json_object('cwd','/tmp/agentpane-worktrees/a') WHERE id='s';
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('b','p','other','in_progress','now','now');",
    );
    session.store.acquire_input_lease(
        "s",
        "lease",
        "viewer",
        PROCESS,
        "g",
        "9999-01-01T00:00:00Z",
    )?;
    let binding = AttachmentBinding {
        session_id: "s".into(),
        role_generation_id: "g".into(),
        transcript_epoch: "e".into(),
        process: serde_json::from_str(PROCESS)?,
    };
    Ok((session, binding))
}

fn advance_other_task(store: &Store) {
    let other = store.clone();
    AFTER_INPUT_INSPECTION.set(Some(Box::new(move || {
        let changed = other
            .lock()
            .unwrap()
            .execute("UPDATE tasks SET version=version+1 WHERE id='b'", [])
            .unwrap();
        assert_eq!(changed, 1);
    })));
}

#[test]
fn original_folder_keyboard_read_allows_unrelated_progress() -> Result<()> {
    let (session, _) = original_folder_keyboard()?;
    advance_other_task(&session.store);
    session
        .store
        .verify_input_lease("s", "lease", PROCESS, "g")?;
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    Ok(())
}

#[test]
fn original_folder_keyboard_return_allows_unrelated_progress() -> Result<()> {
    let (session, binding) = original_folder_keyboard()?;
    advance_other_task(&session.store);
    let mut sent = 0;
    session
        .store
        .write_keyboard_submission(&binding, "lease", || {
            sent += 1;
            Ok(())
        })?;
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    assert_eq!(sent, 1);
    Ok(())
}

#[test]
fn original_folder_keyboard_refuses_stale_input_but_allows_handback() -> Result<()> {
    for change in [
        "UPDATE workspaces SET policy_json=json_set(policy_json,'$.workspace_ownership','borrowed_checkout')",
        "UPDATE sessions SET launch_config_json=json_set(launch_config_json,'$.security_policy.checkout_scope',json('{}'))",
    ] {
        let (session, binding) = original_folder_keyboard()?;
        session.execute(change);
        let store = &session.store;
        let error = store
            .write_keyboard_submission(&binding, "lease", || {
                panic!("sent input to a retired workspace")
            })
            .unwrap_err();
        assert_eq!(error.to_string(), crate::domain::ORIGINAL_FOLDER_RETIRED);
        store.return_helper_input(&binding, "lease", None)?;
        assert!(store.active_input_lease_owner("s")?.is_none());
        let error = store
            .acquire_input_lease("s", "new", "viewer", PROCESS, "g", "9999-01-01T00:00:00Z")
            .unwrap_err();
        assert_eq!(error.to_string(), crate::domain::ORIGINAL_FOLDER_RETIRED);
    }
    Ok(())
}

#[test]
fn original_folder_keyboard_refuses_exit_during_inspection() -> Result<()> {
    for submit in [false, true] {
        let (session, binding) = original_folder_keyboard()?;
        let other = session.store.clone();
        AFTER_INPUT_INSPECTION.set(Some(Box::new(move || {
            assert!(other.update_session_exit("s", "e", PROCESS, "{}").unwrap());
        })));
        let result = if submit {
            session
                .store
                .write_keyboard_submission(&binding, "lease", || {
                    panic!("sent input after session exit")
                })
        } else {
            session.store.verify_input_lease("s", "lease", PROCESS, "g")
        };
        assert!(AFTER_INPUT_INSPECTION.take().is_none());
        let error = result.unwrap_err();
        assert!(error.to_string().contains("no longer current"), "{error:#}");
        assert!(session.store.active_input_lease_owner("s")?.is_none());
    }
    Ok(())
}

#[test]
fn original_folder_keyboard_rechecks_grant_and_helper_lease() -> Result<()> {
    let (session, binding) = original_folder_keyboard()?;
    session.execute(
        "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,
           folder,scope_hash,state,created_at)
         VALUES('grant','t',1,'a','a','/tmp/agentpane-worktrees/a','scope','active','now');",
    );
    let other = session.store.clone();
    AFTER_INPUT_INSPECTION.set(Some(Box::new(move || {
        let changed = other
            .lock()
            .unwrap()
            .execute(
                "UPDATE task_access_grants SET state='revoked' WHERE id='grant'",
                [],
            )
            .unwrap();
        assert_eq!(changed, 1);
    })));
    let error = session
        .store
        .verify_attachment_input(&binding, "lease")
        .unwrap_err();
    assert!(error.to_string().contains("workspace changed"), "{error:#}");

    let other = session.store.clone();
    AFTER_INPUT_INSPECTION.set(Some(Box::new(move || {
        other.revoke_input_lease_for_session("s").unwrap();
    })));
    let error = session
        .store
        .return_helper_input(&binding, "lease", None)
        .unwrap_err();
    assert!(error.to_string().contains("owner changed"), "{error:#}");
    session.store.release_input_lease("s", "lease")?;
    Ok(())
}

fn agy_turn(
    fixture: &ObservedSession,
) -> Result<(crate::domain::HookInvocation, RolePeerProvenance)> {
    let store = &fixture.store;
    let epoch: String = {
        let conn = store.lock()?;
        conn.execute_batch("UPDATE role_generations SET provider='agy'; UPDATE sessions SET provider='agy',native_session_id=NULL;")?;
        conn.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at) VALUES('credential','g',?1,'[]','now')", [auth::hash_secret("turn-fixture")])?;
        conn.query_row(
            "SELECT transcript_epoch FROM sessions WHERE id='s'",
            [],
            |r| r.get(0),
        )?
    };
    let bound = crate::domain::HookInvocation {
        project_id: "p".into(),
        attempt_id: "a".into(),
        role_generation_id: "g".into(),
        session_id: "s".into(),
        credential_id: "credential".into(),
        transcript_epoch: epoch.clone(),
        provider: crate::domain::Provider::Agy,
    };
    let peer = RolePeerProvenance {
        peer_pid: 4242,
        peer_process_group_id: 4242,
        peer_start_marker: "peer".into(),
        managed_root_pid: 4242,
        managed_root_start_marker: "root".into(),
        state: "managed_process_group_untrusted_payload".into(),
    };
    Ok((bound, peer))
}

#[test]
fn first_use_claude_reminder_keeps_the_initial_submission_for_delivery() -> Result<()> {
    use crate::supervisor::{InputOutcome, TerminalEffectUncertain};
    use crate::transcript::{self, TranscriptSink};
    use crate::trip::first_use;
    use serde_json::json;
    use std::io::Write;

    for case in [
        "reminder",
        "guidance",
        "unrelated",
        "unknown",
        "duplicate",
        "keyboard",
        "inspection_loss",
        "reserved_loss",
        "racing_submit",
        "failed_submit",
        "released",
        "stale",
        "guidance_lease",
    ] {
        let session = ObservedSession::without_session("claude-reminder");
        let root = session.root.canonicalize()?;
        let store = &session.store;
        let version = crate::providers::claude::WRITER_VERSION_351;
        let compatibility = crate::provider_compatibility::BundleSet::embedded().resolve(
            Provider::Claude,
            version,
            RoleKind::Manager,
        )?;
        let hash = json_hash(&"fixture")?;
        let identity = json!({"provider":"claude","executable_version":version,
            "executable":{"sha256":hash},"hook_revision":"fixture","compatibility":compatibility});
        let body = if case == "guidance" {
            "Please report the current plan."
        } else {
            REPORT_REMINDER_PROMPT
        };
        let prompt =
            crate::roles::guidance_submission("claude", Some(&identity.to_string()), body)?;
        let policy = json!({"kind":"setup_fixture","target_files_copied":false,
            "workflow_id":crate::trip::WORKFLOW_ID,"upstream_source_hash":crate::trip::source_hash(),
            "overlay_hash":crate::trip::overlay_hash(),"files":{"fixture":hash}});
        fs::write(root.join("fixture"), serde_json::to_vec("fixture")?)?;
        session.execute("UPDATE role_generations SET role='manager';
            UPDATE role_settings SET role='manager';
            INSERT INTO trip_setup_operations(id,project_id,state,target_inventory_json,proposal_json,created_at,updated_at)
              VALUES('setup','p','draft_saved','{}','{}','now','now');");
        {
            let db = store.lock()?;
            let scope = first_use::Scope {
                project: "p",
                task: None,
                setup: Some("setup"),
                configuration: None,
                execution: None,
                configuration_hash: &hash,
                profile: &hash,
                adapter: &hash,
                revision: None,
            };
            let binding = first_use::record(&db, &scope, "manager", &hash, &identity, "now")?;
            db.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,
                worktree_head,policy_json,state,created_at,updated_at)
                VALUES('workspace','a','attention-fixture',?1,'base','base',?2,'ready','now','now')",
                params![root.to_str(),policy.to_string()])?;
            db.execute(
                "INSERT INTO sessions(id,role_generation_id,provider,status,first_use_id,executable_version,
                    launch_config_json,capability_key,capability_identity_json,transcript_epoch,
                    process_identity_json,readiness_state,created_at,updated_at)
                 VALUES(?1,'g','claude','running',?2,?3,?4,?5,?6,'e',?7,'busy',
                    '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![
                    CAPACITY_NATIVE,
                    binding,
                    version,
                    json!({"cwd":root,"provider":"claude","role":"manager","executable_version":version}).to_string(),
                    hash,
                    identity.to_string(),
                    PROCESS
                ],
            )?;
            db.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                VALUES('credential','g',?1,'[]','now')", [auth::hash_secret("turn-fixture")])?;
        }
        session.configure_report_reminders();
        session
            .execute("UPDATE attempts SET phase='planning',plan_hash=NULL,plan_approved_at=NULL");
        let context = crate::domain::HookInvocation {
            project_id: "p".into(),
            attempt_id: "a".into(),
            role_generation_id: "g".into(),
            session_id: CAPACITY_NATIVE.into(),
            credential_id: "credential".into(),
            transcript_epoch: "e".into(),
            provider: Provider::Claude,
        };
        let hook = |event: &str, mut payload: serde_json::Value| {
            payload["hook_event_name"] = event.into();
            payload["session_id"] = CAPACITY_NATIVE.into();
            payload["cwd"] = json!(root);
            store.save_invocation_hook_event(
                &context,
                &HookEnvelope {
                    provider: Provider::Claude,
                    payload,
                },
                &RolePeerProvenance {
                    peer_pid: 4243,
                    peer_process_group_id: 4242,
                    peer_start_marker: "peer".into(),
                    managed_root_pid: 4242,
                    managed_root_start_marker: "root".into(),
                    state: "managed_process_group_untrusted_payload".into(),
                },
            )
        };
        let start = hook("SessionStart", json!({"source":"startup"}))?;
        let terminal = AttachmentBinding {
            session_id: context.session_id.clone(),
            role_generation_id: context.role_generation_id.clone(),
            transcript_epoch: context.transcript_epoch.clone(),
            process: serde_json::from_str(PROCESS)?,
        };
        let take_keyboard = |owner: &str| {
            store.acquire_input_lease(
                CAPACITY_NATIVE,
                "lease",
                owner,
                PROCESS,
                "g",
                &(Utc::now() + chrono::Duration::seconds(30)).to_rfc3339(),
            )
        };
        let type_reply = |owner: &str| -> Result<()> {
            take_keyboard(owner)?;
            store.write_keyboard_submission(&terminal, "lease", || Ok(()))
        };
        if case == "stale" {
            type_reply("operator")?;
        }
        let initial = hook(
            "UserPromptSubmit",
            json!({"prompt_id":"plan","prompt":"plan"}),
        )?;
        let delivery = || -> Result<Option<String>> {
            let db = store.lock()?;
            first_use::delivery_evidence(&db, CAPACITY_NATIVE, "e", "credential", "result")
        };
        if matches!(case, "inspection_loss" | "reserved_loss") {
            take_keyboard("operator")?;
            let sink = TranscriptSink::create(&root, CAPACITY_NATIVE, "e")?;
            sink.append(b"prompt")?;
            let poll = |after| {
                transcript::attachment_page(&root, CAPACITY_NATIVE, "e", Some("e"), after, 65536)
            };
            let stamp = poll(0)?.1.context("live prompt")?;
            let check = |wait| Ok(stamp.check("e", false, wait));
            let path = sink.path()?;
            let lose = move || {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(b"{")
                    .unwrap();
            };
            if case == "inspection_loss" {
                AFTER_INPUT_INSPECTION.set(Some(Box::new(lose.clone())));
            }
            let mut bytes = Vec::new();
            let result =
                store.write_bound_submission(&terminal, "lease", None, check, |reserved| {
                    assert!(reserved && store.connection.try_lock().unwrap().is_autocommit());
                    lose();
                    InputOutcome::admit(reserved, check(true)?, || {
                        bytes.push(b'\r');
                        Ok(())
                    })
                });
            assert!(AFTER_INPUT_INSPECTION.take().is_none());
            assert!(bytes.is_empty());
            let reservations = || {
                session.scalar::<i64>(
                "SELECT COUNT(*) FROM audit_events WHERE event_code='first_use.keyboard_reserved'",
            )
            };
            if case == "inspection_loss" {
                assert_eq!(result?, InputOutcome::Held);
                assert_eq!(reservations(), 0);
            } else {
                assert!(result.unwrap_err().is::<TerminalEffectUncertain>());
                assert_eq!(reservations(), 1);
                // ON CONFLICT leaves both later submissions without a new reservation.
                for (after, prompt, lose_at_effect, expected) in [
                    (1, "next", true, InputOutcome::Held),
                    (2, "ready", false, InputOutcome::Written),
                ] {
                    sink.append(prompt.as_bytes())?;
                    assert!(poll(after)?.0.frames[0].gap);
                    let fresh = poll(after + 1)?
                        .1
                        .with_context(|| format!("live prompt after gap at {after}"))?;
                    let check = |wait| Ok(fresh.check("e", false, wait));
                    let outcome = store.write_bound_submission(
                        &terminal,
                        "lease",
                        None,
                        check,
                        |reserved| {
                            assert!(!reserved);
                            if lose_at_effect {
                                lose();
                            }
                            InputOutcome::admit(reserved, check(true)?, || {
                                assert!(!lose_at_effect, "stale input");
                                bytes.push(b'\r');
                                Ok(())
                            })
                        },
                    )?;
                    assert_eq!(outcome, expected, "after gap at {after}");
                }
                assert_eq!(bytes, b"\r");
                assert_eq!(reservations(), 1);
            }
            let confirmed: i64 = session.scalar(
                "SELECT COUNT(*) FROM audit_events WHERE event_code='first_use.keyboard_submitted'",
            );
            assert_eq!(confirmed, 0);
            let evidence: serde_json::Value = serde_json::from_str(&delivery()?.unwrap())?;
            assert_eq!(evidence["start_event"], start["hook_event_id"]);
            assert_eq!(evidence["submit_event"], initial["hook_event_id"]);
            let followup = hook(
                "UserPromptSubmit",
                json!({"prompt_id":"answer","prompt":"go ahead"}),
            )?;
            assert_ne!(followup["hook_event_id"], initial["hook_event_id"]);
            assert!(delivery()?.is_none());
            continue;
        }
        if matches!(case, "racing_submit" | "failed_submit") {
            take_keyboard("operator")?;
            assert!(store
                .write_keyboard_submission(&terminal, "old-lease", || Ok(()))
                .is_err());
            let written = store.write_keyboard_submission(&terminal, "lease", || {
                assert!(store
                    .connection
                    .try_lock()
                    .expect("PTY write blocked the workflow store")
                    .is_autocommit());
                hook(
                    "UserPromptSubmit",
                    json!({"prompt_id":"answer","prompt":"go ahead"}),
                )?;
                assert!(delivery()?.is_none());
                if case == "failed_submit" {
                    bail!("terminal flush failed")
                }
                Ok(())
            });
            store.release_input_lease(CAPACITY_NATIVE, "lease")?;
            if case == "failed_submit" {
                assert_eq!(written.unwrap_err().to_string(), "terminal flush failed");
                assert!(delivery()?.is_none());
            } else {
                written?;
                let evidence: serde_json::Value = serde_json::from_str(&delivery()?.unwrap())?;
                assert_eq!(evidence["submit_event"], initial["hook_event_id"]);
                let db = store.lock()?;
                let stale =
                    first_use::delivery_evidence(&db, CAPACITY_NATIVE, "e", "retired", "result")?;
                assert!(stale.is_none());
            }
            continue;
        }
        if matches!(case, "keyboard" | "released" | "stale" | "guidance_lease") {
            match case {
                "stale" => (),
                "guidance_lease" => type_reply("guidance:other")?,
                _ => type_reply("operator")?,
            }
            if matches!(case, "released" | "stale") {
                store.release_input_lease(CAPACITY_NATIVE, "lease")?;
            } else if case == "keyboard" {
                store.write_keyboard_submission(&terminal, "lease", || Ok(()))?;
                let receipts: i64 = session.scalar(
                    "SELECT COUNT(*) FROM audit_events WHERE event_code='first_use.keyboard_submitted'",
                );
                assert_eq!(receipts, 1);
            }
            hook(
                "UserPromptSubmit",
                json!({"prompt_id":"answer","prompt":"go ahead"}),
            )?;
            if matches!(case, "keyboard" | "released") {
                let evidence: serde_json::Value = serde_json::from_str(&delivery()?.unwrap())?;
                assert_eq!(evidence["submit_event"], initial["hook_event_id"]);
                if case == "keyboard" {
                    assert!(store
                        .write_keyboard_submission(&terminal, "lease", || bail!(
                            "terminal write failed"
                        ))
                        .is_err());
                    // Another write cannot confirm the earlier ambiguous submission.
                    store.write_keyboard_submission(&terminal, "lease", || Ok(()))?;
                }
                hook(
                    "UserPromptSubmit",
                    json!({"prompt_id":"extra","prompt":"unrelated"}),
                )?;
            }
            assert!(delivery()?.is_none(), "{case}");
            continue;
        }
        if case == "unknown" {
            type_reply("operator")?;
            store.release_input_lease(CAPACITY_NATIVE, "lease")?;
        }
        hook(
            "Stop",
            json!({"prompt_id":"plan","background_tasks":[],"session_crons":[]}),
        )?;
        let id = if case == "guidance" {
            crate::workflow::execute(
                store,
                &crate::domain::HumanCommand::Guidance {
                    operation_id: "guide".into(),
                    task_id: "t".into(),
                    role_generation_id: "g".into(),
                    expected_version: session.scalar("SELECT version FROM tasks WHERE id='t'"),
                    body: body.into(),
                },
            )?;
            session.scalar::<String>("SELECT id FROM guidance_messages WHERE state='queued'")
        } else {
            let selected =
                crate::workflow::report_reminder_binding(&*store.lock()?, CAPACITY_NATIVE, None)?
                    .expect("missing Manager report");
            let reminder = store.reserve_report_reminder(&selected)?.unwrap();
            reminder["guidance_id"].as_str().unwrap().to_owned()
        };
        assert!(
            store.reserve_guidance_delivery(&id, CAPACITY_NATIVE, "e", None, &prompt, 1)?
                == GuidanceReservation::Reserved
        );
        store.lock()?.execute(
            "UPDATE guidance_messages SET state='written_awaiting_submit',
            reason='written_through_verified_input_lease',written_at=?1 WHERE id=?2",
            params![Utc::now().to_rfc3339(), id],
        )?;
        if case == "unknown" {
            session.execute("UPDATE guidance_messages SET state='delivery_unknown'");
        }
        let submitted = if case == "unrelated" {
            "another prompt"
        } else {
            &prompt
        };
        let prompt_id = if case == "duplicate" {
            "plan"
        } else {
            "report"
        };
        hook(
            "UserPromptSubmit",
            json!({"prompt_id":prompt_id,"prompt":submitted}),
        )?;
        let evidence = delivery()?;
        if matches!(case, "reminder" | "guidance") {
            let report: serde_json::Value = serde_json::from_str(&evidence.unwrap())?;
            assert_eq!(report["start_event"], start["hook_event_id"]);
            assert_eq!(report["submit_event"], initial["hook_event_id"]);
        } else {
            assert!(evidence.is_none(), "{case}");
        }
        if matches!(case, "unrelated" | "unknown") {
            let hold = |epoch: &str| {
                let db = store.lock()?;
                first_use::hold(
                    &db,
                    CAPACITY_NATIVE,
                    epoch,
                    "inconclusive",
                    &Utc::now().to_rfc3339(),
                )
            };
            if case == "unknown" {
                session.execute("UPDATE attempts SET status='cancelled'; UPDATE tasks SET lifecycle='cancelled'");
                let cancelled = session.revision();
                hold("e")?;
                assert_eq!(session.revision(), cancelled);
                continue;
            }
            let before = session.revision();
            hold("previous")?;
            assert_eq!(session.revision(), before);
            hold("e")?;
            let held = session.revision();
            assert!(held > before);
            hold("e")?;
            assert_eq!(session.revision(), held);
            assert_eq!(
                session.scalar::<i64>(
                    "SELECT COUNT(*) FROM audit_events WHERE event_code='attempt.attention.changed'
                   AND json_extract(detail_json,'$.reason')='first_use_unconfirmed'"
                ),
                1
            );
        }
    }
    Ok(())
}

#[test]
fn first_use_agy_resume_requires_current_release_and_original_conversation() -> Result<()> {
    let fixture = ObservedSession::new("agy-resume");
    let store = &fixture.store;
    let (mut bound, mut peer) = agy_turn(&fixture)?;
    let mut payload = serde_json::json!({"hookEventName":"SessionStart","cwd":fixture.root,"modelName":"model",
        "conversationId":CAPACITY_NATIVE,"invocationNum":0,"lastUserInput":"neutral marker"});
    store.record_agy_hook(&bound, &peer, &payload, true, None, false, None)?;
    payload["hookEventName"] = "PreInvocation".into();
    store.record_agy_hook(
        &bound,
        &peer,
        &payload,
        true,
        Some("first task"),
        true,
        None,
    )?;
    payload["invocationNum"] = 1.into();
    payload["lastUserInput"] = "first task".into();
    store.record_agy_hook(&bound, &peer, &payload, true, None, true, None)?;
    let resumed = PROCESS.replace("4242", "4848");
    {
        let db = store.lock()?;
        db.execute("INSERT INTO workflow_execution_boundaries(id,session_id,role_generation_id,transcript_epoch,
            process_identity_hash,process_identity_json,kind,observed_at) VALUES('start','s','g','e','initial',?1,'started','now')",
            [PROCESS])?;
        db.execute(
            "UPDATE sessions SET launch_state='started',capability_key='key',resume_count=1,
            transcript_epoch='next',process_identity_json=?1 WHERE id='s'",
            [&resumed],
        )?;
        db.execute(r#"INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,
            capability_key,capability_identity_json,state,process_identity_json,created_at,updated_at,prior_exit_json,
            prior_transcript_epoch,hook_event_boundary_rowid)
            VALUES('resume','s',1,'next','{}','key','{}','running',?1,'now','now',
              '{"process_group_quiescent":true}','e',(SELECT MAX(rowid) FROM hook_events))"#,[&resumed])?;
    }
    bound.transcript_epoch = "next".into();
    peer.peer_process_group_id = 4848;
    peer.managed_root_pid = 4848;
    peer.peer_pid = 4848;
    let delivered = || -> Result<bool> {
        let db = store.lock()?;
        Ok(
            crate::trip::first_use::delivery_evidence(&db, "s", "next", "credential", "result")?
                .is_some(),
        )
    };
    assert!(!delivered()?);
    payload["invocationNum"] = 0.into();
    store.record_agy_hook(&bound, &peer, &payload, true, Some("new task"), true, None)?;
    assert!(!delivered()?);
    payload["invocationNum"] = 1.into();
    payload["lastUserInput"] = "new task".into();
    store.record_agy_hook(&bound, &peer, &payload, true, None, true, None)?;
    assert!(delivered()?);
    fixture.execute("UPDATE hook_events SET peer_process_group_id=4242 WHERE json_extract(payload_json,'$.epoch')='next'");
    assert!(!delivered()?);
    fixture.execute("UPDATE hook_events SET peer_process_group_id=4848 WHERE json_extract(payload_json,'$.epoch')='next';
        UPDATE hook_events SET native_session_id='other' WHERE event_name='SessionStart'");
    assert!(!delivered()?);
    Ok(())
}

#[test]
fn agy_release_and_native_acceptance_are_distinct_and_bound_to_the_current_epoch() -> Result<()> {
    let fixture = ObservedSession::new("agy-native-turn");
    let store = &fixture.store;
    let (bound, peer) = agy_turn(&fixture)?;
    let epoch = bound.transcript_epoch.clone();
    let mut payload = serde_json::json!({"hookEventName":"PreInvocation","cwd":fixture.root,"modelName":"model",
        "conversationId":CAPACITY_NATIVE,"invocationNum":0,"lastUserInput":"neutral marker"});
    store.record_agy_hook(
        &bound,
        &peer,
        &payload,
        true,
        Some("reserved task"),
        true,
        None,
    )?;
    let accepted = || -> Result<i64> {
        Ok(store.lock()?.query_row(
            "SELECT COUNT(*) FROM hook_events WHERE json_extract(payload_json,'$.task_accepted')=1",
            [],
            |r| r.get(0),
        )?)
    };
    assert_eq!(accepted()?, 0);
    payload["invocationNum"] = 1.into();
    payload["lastUserInput"] = "other task".into();
    store.record_agy_hook(&bound, &peer, &payload, true, None, true, None)?;
    assert_eq!(accepted()?, 0);
    payload["lastUserInput"] = "reserved task".into();
    for _ in 0..2 {
        store.record_agy_hook(&bound, &peer, &payload, true, None, true, None)?;
    }
    assert_eq!(accepted()?, 1);
    let supervisor =
        crate::supervisor::Supervisor::new(store.clone(), fixture.root.join("transcripts"));
    let mut stop = payload.clone();
    stop["hookEventName"] = "Stop".into();
    stop["fullyIdle"] = true.into();
    stop["terminationReason"] = "ERROR".into();
    store.record_agy_hook(&bound, &peer, &stop, true, None, true, None)?;
    assert_eq!(
        supervisor.inspect_agy_startup("s", &epoch, None)?,
        "native_turn_error"
    );
    assert_ne!(
        fixture.scalar::<String>("SELECT readiness_state FROM sessions WHERE id='s'"),
        "idle_candidate"
    );
    fixture.execute(
        "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,
        created_at,written_at,delivery_session_id,delivery_transcript_epoch)
        VALUES('note','a','g','continue review','written_awaiting_submit','now','now','s','e')",
    );
    let state = || fixture.scalar::<String>("SELECT state FROM guidance_messages WHERE id='note'");
    payload["lastUserInput"] = "continue review".into();
    store.record_agy_hook(&bound, &peer, &payload, true, None, true, None)?;
    assert_eq!(state(), "written_awaiting_submit");
    payload["invocationNum"] = 0.into();
    store.record_agy_hook(&bound, &peer, &payload, false, None, false, None)?;
    assert_eq!(state(), "written_awaiting_submit");
    store.record_agy_hook(&bound, &peer, &payload, true, None, true, None)?;
    assert_eq!(state(), "submitted");
    assert_eq!(accepted()?, 1);
    store.record_agy_hook(&bound, &peer, &payload, true, None, true, None)?;
    assert_ne!(
        supervisor.inspect_agy_startup("s", &epoch, None)?,
        "native_turn_error"
    );
    store
        .lock()?
        .execute("UPDATE sessions SET status='exited' WHERE id='s'", [])?;
    assert_eq!(
        supervisor.inspect_agy_startup("s", &epoch, None)?,
        "exited_after_task_release"
    );
    store.lock()?.execute(
        "UPDATE sessions SET transcript_epoch='next' WHERE id='s'",
        [],
    )?;
    assert!(supervisor.inspect_agy_startup("s", &epoch, None).is_err());
    assert_eq!(
        supervisor.inspect_agy_startup("s", "next", None)?,
        "exited_before_task_release"
    );
    Ok(())
}

#[test]
fn comparison_timing_atomic_boundaries_replay_conflict_and_backup() {
    let session = ObservedSession::new("comparison-boundaries");
    session.execute("UPDATE sessions SET status='launch_reserved',launch_state='spawning',process_identity_json=NULL;
            UPDATE role_generations SET status='launch_reserved';
            CREATE TEMP TRIGGER refuse_timing_start BEFORE INSERT ON workflow_execution_boundaries
            BEGIN SELECT RAISE(ABORT,'timing write refused'); END;");
    assert!(session
        .store
        .update_session_running("s", "e", PROCESS)
        .is_err());
    assert_eq!(
        session.scalar::<String>("SELECT status FROM sessions WHERE id='s'"),
        "launch_reserved"
    );
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM workflow_execution_boundaries"),
        0
    );
    session.execute("DROP TRIGGER refuse_timing_start");
    session
        .store
        .update_session_running("s", "e", PROCESS)
        .unwrap();
    let applied = read_state_revision(&session.store.lock().unwrap()).unwrap();
    {
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        record_execution_boundary_in(
            &transaction,
            "s",
            "e",
            PROCESS,
            ExecutionBoundaryKind::Started,
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        transaction.commit().unwrap();
    }
    assert_eq!(
        read_state_revision(&session.store.lock().unwrap()).unwrap(),
        applied
    );
    let exit = r#"{"observed_at":"2026-01-01T00:01:00Z","process_group_quiescent":true}"#;
    session.execute(
        "CREATE TEMP TRIGGER refuse_timing_end BEFORE INSERT ON workflow_execution_boundaries
            WHEN NEW.kind='ended' BEGIN SELECT RAISE(ABORT,'timing end refused'); END;",
    );
    assert!(session
        .store
        .update_session_observed_exit("s", "e", PROCESS, exit)
        .is_err());
    assert_eq!(
        session.scalar::<String>("SELECT status FROM sessions WHERE id='s'"),
        "running"
    );
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM workflow_execution_boundaries"),
        1
    );
    session.execute("DROP TRIGGER refuse_timing_end");
    assert!(session
        .store
        .update_session_observed_exit("s", "e", PROCESS, exit)
        .unwrap());
    assert!(!session
        .store
        .update_session_observed_exit("s", "e", PROCESS, exit)
        .unwrap());
    let timing = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert_eq!(
        timing.runs[0].complete_observed_interval_millis,
        Some(60_000)
    );
    assert_eq!(timing.state, crate::domain::ComparisonTimingState::Ongoing);
    assert_ne!(timing.state_revision, applied);
    let before_conflict = timing.state_revision;
    {
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        for _ in 0..2 {
            record_execution_boundary_in(
                &transaction,
                "s",
                "e",
                PROCESS,
                ExecutionBoundaryKind::Ended,
                "2026-01-01T00:02:00Z",
            )
            .unwrap();
        }
        transaction.commit().unwrap();
    }
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM workflow_execution_boundary_conflicts"),
        1
    );
    assert_eq!(
        session.scalar::<String>(
            "SELECT observed_at FROM workflow_execution_boundaries WHERE kind='ended'"
        ),
        "2026-01-01T00:01:00Z"
    );
    let invalid = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert!(invalid.state_revision > before_conflict);
    assert_eq!(invalid.runs[0].complete_observed_interval_millis, None);
    assert_eq!(invalid.runs[0].missing_epochs, 1);
    let mut copied = Connection::open_in_memory().unwrap();
    {
        let connection = session.store.lock().unwrap();
        let backup = rusqlite::backup::Backup::new(&connection, &mut copied).unwrap();
        assert!(matches!(
            backup.step(-1).unwrap(),
            rusqlite::backup::StepResult::Done
        ));
    }
    assert_eq!(
        copied
            .query_row(
                "SELECT COUNT(*) FROM workflow_execution_boundaries",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        2
    );
    assert_eq!(
        copied
            .query_row(
                "SELECT COUNT(*) FROM workflow_execution_boundary_conflicts",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    assert_eq!(
        copied
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        CURRENT_SCHEMA_VERSION
    );
}

#[test]
fn comparison_timing_missing_earlier_epoch_prevents_accepted_elapsed_sample() {
    let session = ObservedSession::new("comparison-epochs");
    {
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        record_execution_boundary_in(
            &transaction,
            "s",
            "e",
            PROCESS,
            ExecutionBoundaryKind::Started,
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        transaction.commit().unwrap();
    }
    assert!(session
        .store
        .update_session_observed_exit(
            "s",
            "e",
            PROCESS,
            r#"{"observed_at":"2026-01-01T00:01:00Z","process_group_quiescent":true}"#
        )
        .unwrap());
    session.execute(
        "UPDATE tasks SET lifecycle='done';
            UPDATE attempts SET status='done',human_acceptance_at='2026-01-01T00:02:00Z';",
    );
    let complete = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert_eq!(complete.elapsed_to_acceptance_millis, Some(120_000));
    assert!(complete.first_start_coverage_complete);
    session.execute("UPDATE sessions SET resume_count=1;
            INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,prior_transcript_epoch,
                launch_config_json,capability_key,capability_identity_json,state,process_identity_json,created_at,updated_at)
            SELECT 'resume','s',1,'e','earlier','{}','key','{}','exited',process_identity_json,created_at,updated_at
              FROM sessions WHERE id='s';");
    let partial = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert_eq!(
        partial.state,
        crate::domain::ComparisonTimingState::Unavailable
    );
    assert_eq!(partial.elapsed_to_acceptance_millis, None);
    assert_eq!(
        partial.human_acceptance_at.as_deref(),
        Some("2026-01-01T00:02:00Z")
    );
    assert!(!partial.first_start_coverage_complete);
    assert_eq!(partial.runs[0].complete_observed_interval_millis, None);
    assert_eq!(partial.runs[0].known_partial_interval_millis, Some(60_000));
    assert_eq!(
        (
            partial.runs[0].complete_epochs,
            partial.runs[0].missing_epochs
        ),
        (1, 1)
    );
    assert!(partial.runs[0].invocations.iter().any(|invocation| {
        invocation.transcript_epoch.as_deref() == Some("earlier")
            && invocation.start_boundary_id.is_none()
    }));
    session.execute("UPDATE resume_invocations SET prior_transcript_epoch=NULL;");
    let missing_history = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert!(missing_history.runs[0]
        .invocations
        .iter()
        .any(|invocation| {
            invocation.transcript_epoch.is_none()
                && invocation.unavailable_reason.as_deref() == Some("incomplete_invocation_history")
        }));
    session.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
            VALUES('old-run','t','old-context','implementation','base',1,'failed','2025-12-31T00:00:00Z','2025-12-31T00:00:00Z');
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
            VALUES('old-generation','old-run','implementer','claude',1,1,'exited','old-authority','2025-12-31T00:00:00Z','2025-12-31T00:00:00Z');
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
            VALUES('old-session','old-generation','claude','exited','{}','fixture','old-epoch','2025-12-31T00:00:00Z','2025-12-31T00:00:00Z');");
    let historical = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert_eq!(historical.runs.len(), 2);
    assert_eq!(historical.runs[0].attempt_id, "old-run");
    assert_eq!(historical.runs[0].invocations[0].session_id, "old-session");
    assert_eq!(historical.elapsed_to_acceptance_millis, None);
}

#[test]
fn comparison_timing_ongoing_absence_and_invalid_intervals_never_become_zero() {
    let session = ObservedSession::new("comparison-missing-end");
    {
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        record_execution_boundary_in(
            &transaction,
            "s",
            "e",
            PROCESS,
            ExecutionBoundaryKind::Started,
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
        transaction.commit().unwrap();
    }
    let ongoing = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert_eq!(ongoing.runs[0].ongoing_epochs, 1);
    assert_eq!(ongoing.runs[0].known_partial_interval_millis, None);
    assert!(session.store.update_session_exit("s", "e", PROCESS,
            r#"{"observed_at":"2026-01-01T00:01:00Z","process_group_quiescent":true,"source":"absence_only"}"#).unwrap());
    assert_eq!(
        session
            .scalar::<i64>("SELECT COUNT(*) FROM workflow_execution_boundaries WHERE kind='ended'"),
        0
    );
    let absent = crate::comparisons::task_timing(&session.store, "t").unwrap();
    assert_eq!(absent.runs[0].missing_epochs, 1);
    assert_eq!(absent.runs[0].complete_observed_interval_millis, None);
    for end in ["2025-12-31T23:59:59Z", "not-a-timestamp"] {
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        record_execution_boundary_in(
            &transaction,
            "s",
            "e",
            PROCESS,
            ExecutionBoundaryKind::Ended,
            end,
        )
        .unwrap();
        transaction.commit().unwrap();
        drop(connection);
        let invalid = crate::comparisons::task_timing(&session.store, "t").unwrap();
        assert_eq!(invalid.runs[0].complete_observed_interval_millis, None);
        assert_eq!(invalid.runs[0].known_partial_interval_millis, None);
    }
    let copied_path = session.root.join("timing-restore.sqlite3");
    {
        let mut copy = Connection::open(&copied_path).unwrap();
        let source = session.store.lock().unwrap();
        let backup = rusqlite::backup::Backup::new(&source, &mut copy).unwrap();
        assert!(matches!(
            backup.step(-1).unwrap(),
            rusqlite::backup::StepResult::Done
        ));
    }
    let restored = Store::open_current_readonly(&copied_path).unwrap();
    assert_eq!(
        crate::comparisons::task_timing(&restored, "t")
            .unwrap()
            .runs[0]
            .complete_observed_interval_millis,
        None
    );
    for (end, expected) in [("not-a-timestamp", None), ("2026-01-01T00:00:00Z", Some(0))] {
        let isolated = ObservedSession::new("comparison-interval-value");
        {
            let mut connection = isolated.store.lock().unwrap();
            let transaction = connection.transaction().unwrap();
            record_execution_boundary_in(
                &transaction,
                "s",
                "e",
                PROCESS,
                ExecutionBoundaryKind::Started,
                "2026-01-01T00:00:00Z",
            )
            .unwrap();
            transaction.commit().unwrap();
        }
        isolated
            .store
            .update_session_observed_exit(
                "s",
                "e",
                PROCESS,
                &serde_json::json!({"observed_at":end,"process_group_quiescent":true}).to_string(),
            )
            .unwrap();
        let value = crate::comparisons::task_timing(&isolated.store, "t").unwrap();
        assert_eq!(value.runs[0].complete_observed_interval_millis, expected);
    }
}

#[test]
fn report_reminder_requirements_follow_each_role_and_admitted_report() {
    use crate::workflow::ReportRequirement;

    for (role, phase) in [
        (RoleKind::Manager, "planning"),
        (RoleKind::Explorer, "implementation"),
        (RoleKind::Implementer, "implementation"),
        (RoleKind::PlanReviewer, "plan_review"),
        (RoleKind::CodeReviewer, "code_review"),
    ] {
        let session = ObservedSession::codex_capacity();
        session.enable_report_reminders();
        {
            let connection = session.store.lock().unwrap();
            connection
                .execute(
                    "UPDATE role_generations SET role=?1",
                    params![role.to_string()],
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE role_settings SET role=?1",
                    params![role.to_string()],
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE attempts SET phase=?1,candidate_hash='candidate'",
                    params![phase],
                )
                .unwrap();
        }
        let (expected, invalidate, restore, metadata, outcome) = match role {
            RoleKind::Manager => {
                session.execute("UPDATE attempts SET plan_hash=NULL,plan_approved_at=NULL");
                (
                    ReportRequirement::ManagerPlan,
                    "UPDATE attempts SET phase='manager_handoff'",
                    "UPDATE attempts SET phase='planning'",
                    serde_json::json!({}),
                    "blocked",
                )
            }
            RoleKind::Explorer => {
                session.execute("INSERT INTO trip_explorer_decisions(id,attempt_id,stage,census_json,trigger,
                        activated,limits_json,role_generation_id,candidate_hash,created_at)
                        VALUES('decision','a','implementation','{}','complexity',1,'{}','g','candidate','2026-01-01T00:00:00Z')");
                (
                    ReportRequirement::Explorer {
                        decision_id: "decision".into(),
                    },
                    "UPDATE trip_explorer_decisions SET activated=0",
                    "UPDATE trip_explorer_decisions SET activated=1",
                    serde_json::json!({"explorer_decision_id":"decision"}),
                    "needs_input",
                )
            }
            RoleKind::Implementer => (
                ReportRequirement::ImplementerCandidate {
                    plan_hash: "approved-plan".into(),
                },
                "UPDATE attempts SET plan_approved_at=NULL",
                "UPDATE attempts SET plan_approved_at='2026-01-01T00:00:00Z'",
                serde_json::json!({}),
                "blocked",
            ),
            RoleKind::PlanReviewer | RoleKind::CodeReviewer => {
                let (kind, hash) = if role == RoleKind::PlanReviewer {
                    ("plan", "approved-plan")
                } else {
                    ("code", "candidate")
                };
                session.store.lock().unwrap().execute(
                        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
                         session_id,prompt_hash,handoff_hash,delivery_state,created_at,updated_at)
                         VALUES('review','a',?1,?2,'g','s','prompt','handoff','delivered','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                        params![kind,hash],
                    ).unwrap();
                (
                    ReportRequirement::Review {
                        request_id: "review".into(),
                        kind: kind.into(),
                        candidate_hash: hash.into(),
                    },
                    "UPDATE review_requests SET session_id=NULL",
                    "UPDATE review_requests SET session_id='s'",
                    serde_json::json!({"review_request_id":"review","review_kind":kind,"candidate_hash":hash}),
                    "needs_rework",
                )
            }
            RoleKind::FinalReviewer => unreachable!(),
        };
        let selected =
            crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
                .unwrap()
                .unwrap();
        assert_eq!(selected.role, role);
        assert_eq!(selected.requirement, expected);
        session.execute(invalidate);
        assert!(crate::workflow::report_reminder_binding(
            &session.store.lock().unwrap(),
            "s",
            None
        )
        .unwrap()
        .is_none());
        assert!(session
            .store
            .reserve_report_reminder(&selected)
            .unwrap()
            .is_none());
        assert_eq!(
            session.scalar::<i64>("SELECT COUNT(*) FROM guidance_messages"),
            0
        );
        session.execute(restore);
        let reminder = session
            .store
            .reserve_report_reminder(&selected)
            .unwrap()
            .unwrap();
        let context = session.store.role_context("capacity-token").unwrap();
        let report = session
            .store
            .save_role_result(
                &context,
                &RoleResultReport {
                    operation_id: uuid::Uuid::new_v4().to_string(),
                    outcome: outcome.into(),
                    summary: "The assigned work needs a decision.".into(),
                    evidence: vec![],
                    metadata,
                },
            )
            .unwrap();
        assert_eq!(report["accepted"], true);
        session.execute("UPDATE role_results SET consumed_at='2999-01-01T00:00:00Z'");
        let id = reminder["guidance_id"].as_str().unwrap();
        assert!(crate::workflow::report_reminder_binding(
            &session.store.lock().unwrap(),
            "s",
            Some(id)
        )
        .unwrap()
        .is_none());
        assert_eq!(
            session
                .store
                .cancel_stale_report_reminder(id)
                .unwrap()
                .unwrap()["state"],
            "cancelled"
        );
        assert_eq!(
            session.scalar::<i64>(
                "SELECT COUNT(*) FROM guidance_messages WHERE written_at IS NOT NULL"
            ),
            0
        );
    }
}

#[test]
fn report_reminder_old_turn_invocation_and_review_reports_do_not_satisfy_new_work() {
    let session = ObservedSession::codex_capacity();
    session.enable_report_reminders();
    let context = session.store.role_context("capacity-token").unwrap();
    session
        .store
        .save_role_result(
            &context,
            &RoleResultReport {
                operation_id: "old-report".into(),
                outcome: "blocked".into(),
                summary: "An earlier turn was blocked.".into(),
                evidence: vec![],
                metadata: serde_json::json!({}),
            },
        )
        .unwrap();
    assert!(
        crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
            .unwrap()
            .is_none()
    );
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"prompt":"new obligation"}),
    );
    session.capacity_hook(
        "Stop",
        serde_json::json!({"background_tasks":[],"session_crons":[]}),
    );
    assert!(
        crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
            .unwrap()
            .is_some()
    );
    session.store.lock().unwrap().execute(
            "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,
             capability_key,capability_identity_json,state,hook_event_boundary_rowid,created_at,updated_at)
             VALUES('resume','s',1,'resumed','{}','fixture','{}','running',(SELECT MAX(rowid) FROM hook_events),?1,?1)",
            params![Utc::now().to_rfc3339()],
        ).unwrap();
    session.execute("UPDATE sessions SET transcript_epoch='resumed',readiness_state='unknown'");
    session.capacity_hook("SessionStart", serde_json::json!({}));
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"prompt":"resumed obligation"}),
    );
    session.capacity_hook(
        "Stop",
        serde_json::json!({"background_tasks":[],"session_crons":[]}),
    );
    assert!(
        crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
            .unwrap()
            .is_some()
    );

    for (role, phase, kind, hash) in [
        ("plan_reviewer", "plan_review", "plan", "approved-plan"),
        ("code_reviewer", "code_review", "code", "candidate"),
    ] {
        let session = ObservedSession::codex_capacity();
        session.enable_report_reminders();
        {
            let connection = session.store.lock().unwrap();
            connection
                .execute("UPDATE role_generations SET role=?1", params![role])
                .unwrap();
            connection
                .execute("UPDATE role_settings SET role=?1", params![role])
                .unwrap();
            connection
                .execute(
                    "UPDATE attempts SET phase=?1,candidate_hash='candidate'",
                    params![phase],
                )
                .unwrap();
            connection.execute(
                    "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
                     session_id,prompt_hash,handoff_hash,delivery_state,created_at,updated_at)
                     VALUES('old-review','a',?1,?2,'g','s','prompt','handoff','delivered','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                    params![kind,hash],
                ).unwrap();
        }
        let context = session.store.role_context("capacity-token").unwrap();
        session.store.save_role_result(&context,&RoleResultReport {
                operation_id:"old-review-report".into(),outcome:"approved".into(),summary:"Earlier review complete.".into(),
                evidence:vec![],metadata:serde_json::json!({"review_request_id":"old-review","review_kind":kind,"candidate_hash":hash}),
            }).unwrap();
        assert!(crate::workflow::report_reminder_binding(
            &session.store.lock().unwrap(),
            "s",
            None
        )
        .unwrap()
        .is_none());
        session.execute("UPDATE review_requests SET delivery_state='finished';
                INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,session_id,
                    prompt_hash,handoff_hash,delivery_state,created_at,updated_at)
                    SELECT 'current-review',attempt_id,review_kind,candidate_hash,role_generation_id,session_id,
                        prompt_hash,handoff_hash,'delivered',created_at,updated_at FROM review_requests WHERE id='old-review';");
        let selected =
            crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
                .unwrap()
                .unwrap();
        assert!(
            matches!(selected.requirement,crate::workflow::ReportRequirement::Review { ref request_id,.. } if request_id=="current-review")
        );
        session.execute("UPDATE review_requests SET candidate_hash='stale-candidate'");
        assert!(session
            .store
            .reserve_report_reminder(&selected)
            .unwrap()
            .is_none());
        assert_eq!(
            session.scalar::<i64>("SELECT COUNT(*) FROM guidance_messages"),
            0
        );
    }
}

#[test]
fn report_reminder_setup_probe_final_and_unsafe_sessions_cannot_reserve() {
    for mutation in [
            "UPDATE sessions SET setup_permit_id='setup'",
            "UPDATE attempts SET setup_operation_id='setup'",
            "UPDATE sessions SET validation_cell='trip_runtime_probe'",
            "UPDATE attempts SET status='capability_validation'",
            "UPDATE projects SET internal_purpose='capability_validation'",
            "UPDATE trip_project_state SET readiness='needs_attention'",
            "UPDATE attempts SET workflow_hash='obsolete-workflow'",
            "UPDATE role_generations SET role='final_verifier'; UPDATE role_settings SET role='final_verifier'",
            "UPDATE role_generations SET role='final_reviewer'; UPDATE role_settings SET role='final_reviewer'",
            "UPDATE role_generations SET lane_id='worker-lane'; UPDATE sessions SET lane_id='worker-lane'",
        ] {
            let session = ObservedSession::codex_capacity();
            session.enable_report_reminders();
            let selected = crate::workflow::report_reminder_binding(&session.store.lock().unwrap(),"s",None).unwrap().unwrap();
            session.execute(mutation);
            assert!(crate::workflow::report_reminder_binding(&session.store.lock().unwrap(),"s",None).unwrap().is_none(),"{mutation}");
            assert!(session.store.reserve_report_reminder(&selected).unwrap().is_none(),"{mutation}");
            assert_eq!(session.scalar::<i64>("SELECT COUNT(*) FROM guidance_messages"),0);
        }
    for (provider, event, payload) in [
        (
            "codex",
            "UserPromptSubmit",
            serde_json::json!({"prompt":"still working"}),
        ),
        ("claude", "Stop", serde_json::json!({})),
        (
            "claude",
            "Stop",
            serde_json::json!({"background_tasks":[{"id":"active"}],"session_crons":[]}),
        ),
        (
            "codex",
            "StopFailure",
            serde_json::json!({"error":"turn failed"}),
        ),
    ] {
        let session = ObservedSession::codex_capacity();
        session.enable_report_reminders();
        let selected =
            crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
                .unwrap()
                .unwrap();
        {
            let connection = session.store.lock().unwrap();
            connection
                .execute("UPDATE role_generations SET provider=?1", params![provider])
                .unwrap();
            connection
                .execute("UPDATE sessions SET provider=?1", params![provider])
                .unwrap();
        }
        session.capacity_hook("UserPromptSubmit", serde_json::json!({"prompt":"new work"}));
        session.capacity_hook(event, payload);
        assert!(
            crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
                .unwrap()
                .is_none(),
            "{event}"
        );
        assert!(session
            .store
            .reserve_report_reminder(&selected)
            .unwrap()
            .is_none());
        assert_eq!(
            session.scalar::<i64>("SELECT COUNT(*) FROM guidance_messages"),
            0
        );
    }
}

#[test]
fn report_reminder_cap_survives_concurrent_reservation_noise_reopen_and_resume() {
    let session = ObservedSession::codex_capacity();
    session.enable_report_reminders();
    let selected =
        crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
            .unwrap()
            .unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let first = std::thread::scope(|scope| {
        let workers = (0..2)
            .map(|_| {
                let barrier = barrier.clone();
                let selected = &selected;
                let path = session.root.join("state.sqlite3");
                scope.spawn(move || {
                    let store = Store::open(&path).unwrap();
                    barrier.wait();
                    store.reserve_report_reminder(selected).unwrap()
                })
            })
            .collect::<Vec<_>>();
        let reservations = workers
            .into_iter()
            .filter_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(reservations.len(), 1);
        reservations.into_iter().next().unwrap()
    });
    let first_id = first["guidance_id"].as_str().unwrap();
    session.execute("UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false')); ");
    session
        .store
        .cancel_stale_report_reminder(first_id)
        .unwrap()
        .unwrap();
    session.execute("UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('true'));");
    assert!(session
        .store
        .reserve_report_reminder(&selected)
        .unwrap()
        .is_none());
    session.capacity_hook(
        "Stop",
        serde_json::json!({"background_tasks":[],"session_crons":[]}),
    );
    let same_turn =
        crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
            .unwrap()
            .unwrap();
    assert!(session
        .store
        .reserve_report_reminder(&same_turn)
        .unwrap()
        .is_none());
    {
        let connection = session.store.lock().unwrap();
        connection.execute(
            "WITH RECURSIVE numbers(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM numbers WHERE n<509)
             INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             SELECT 'noise-'||n,'noise-'||n,'service','fixture.noise','session','s','{}',?1 FROM numbers",
            params![Utc::now().to_rfc3339()],
        ).unwrap();
        connection.execute_batch("INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,
                capability_key,capability_identity_json,state,hook_event_boundary_rowid,created_at,updated_at)
                VALUES('resume','s',1,'resumed','{}','fixture','{}','running',(SELECT MAX(rowid) FROM hook_events),'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                UPDATE sessions SET transcript_epoch='resumed',readiness_state='unknown';").unwrap();
    }
    session.capacity_hook("SessionStart", serde_json::json!({}));
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"prompt":"report if finished"}),
    );
    session.capacity_hook(
        "Stop",
        serde_json::json!({"background_tasks":[],"session_crons":[]}),
    );
    let resumed = Store::open(&session.root.join("state.sqlite3")).unwrap();
    let selected = crate::workflow::report_reminder_binding(&resumed.lock().unwrap(), "s", None)
        .unwrap()
        .unwrap();
    let second = resumed.reserve_report_reminder(&selected).unwrap().unwrap();
    assert_eq!(second["ordinal"], 2);
    session.execute("UPDATE guidance_messages SET state='delivery_unknown',reason='uncertain write' WHERE state='queued';");
    assert_eq!(
        report_reminder_reservations(&resumed.lock().unwrap(), "g")
            .unwrap()
            .len(),
        2
    );
    session
        .execute("UPDATE guidance_messages SET state='abandoned' WHERE state='delivery_unknown';");
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"prompt":"new obligation"}),
    );
    session.capacity_hook(
        "Stop",
        serde_json::json!({"background_tasks":[],"session_crons":[]}),
    );
    let latest = crate::workflow::report_reminder_binding(&resumed.lock().unwrap(), "s", None)
        .unwrap()
        .unwrap();
    assert!(resumed.reserve_report_reminder(&latest).unwrap().is_none());
    session.execute("UPDATE role_generations SET status='replaced' WHERE id='g';
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
              SELECT 'g-new',attempt_id,role,provider,2,config_revision,'running','new',created_at,updated_at FROM role_generations WHERE id='g';
            UPDATE role_settings SET effective_generation_id='g-new'; UPDATE role_credentials SET role_generation_id='g-new';
            UPDATE sessions SET role_generation_id='g-new',transcript_epoch='new-generation',initial_hook_event_boundary_rowid=(SELECT MAX(rowid) FROM hook_events);");
    session.capacity_hook("SessionStart", serde_json::json!({}));
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"prompt":"new generation"}),
    );
    session.capacity_hook(
        "Stop",
        serde_json::json!({"background_tasks":[],"session_crons":[]}),
    );
    let replacement = crate::workflow::report_reminder_binding(&resumed.lock().unwrap(), "s", None)
        .unwrap()
        .unwrap();
    assert_eq!(
        resumed
            .reserve_report_reminder(&replacement)
            .unwrap()
            .unwrap()["ordinal"],
        1
    );
}

#[test]
fn report_reminder_selection_rechecks_policy_report_turn_and_permission() {
    for mutation in [
            "UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false'))",
            "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
             VALUES('report','report','s','g','blocked','blocked','[]','{}','2999-01-01T00:00:00Z')",
            "UPDATE tasks SET attention='paused'",
            "UPDATE role_settings SET effective_generation_id=NULL",
        ] {
            let session = ObservedSession::codex_capacity();
            session.enable_report_reminders();
            let selected = crate::workflow::report_reminder_binding(&session.store.lock().unwrap(),"s",None).unwrap().unwrap();
            session.execute(mutation);
            assert!(session.store.reserve_report_reminder(&selected).unwrap().is_none(),"{mutation}");
            assert_eq!(session.scalar::<i64>("SELECT COUNT(*) FROM guidance_messages"),0);
        }
    let session = ObservedSession::codex_capacity();
    session.enable_report_reminders();
    let selected =
        crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
            .unwrap()
            .unwrap();
    session.capacity_hook("UserPromptSubmit", serde_json::json!({"prompt":"new turn"}));
    assert!(session
        .store
        .reserve_report_reminder(&selected)
        .unwrap()
        .is_none());
    session.capacity_hook(
        "Stop",
        serde_json::json!({"background_tasks":[],"session_crons":[]}),
    );
    let selected =
        crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
            .unwrap()
            .unwrap();
    session.permission();
    assert!(session
        .store
        .reserve_report_reminder(&selected)
        .unwrap()
        .is_none());
}

#[test]
fn report_reminder_queue_rechecks_authority_after_concurrent_commits() -> Result<()> {
    let session = ObservedSession::codex_capacity();
    session.enable_report_reminders();
    session.execute(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('b','p','other','in_progress','now','now');
         INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,
            folder,scope_hash,state,created_at)
         VALUES('grant','t',1,'a','a','main_checkout','scope','active','now')",
    );
    let store = &session.store;
    let selected = crate::workflow::report_reminder_binding(&*store.lock()?, "s", None)?.unwrap();
    let disable = "UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false'))";
    let enable = "UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('true'))";
    let during_inspection = |sql: &'static str| {
        let other = store.clone();
        AFTER_INPUT_INSPECTION.set(Some(Box::new(move || {
            assert_eq!(other.lock().unwrap().execute(sql, []).unwrap(), 1);
        })));
    };
    during_inspection("UPDATE task_access_grants SET state='revoked' WHERE id='grant'");
    assert!(store.reserve_report_reminder(&selected)?.is_none());
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    session.execute("UPDATE task_access_grants SET state='active' WHERE id='grant'");
    during_inspection(disable);
    assert!(store.reserve_report_reminder(&selected)?.is_none());
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    session.execute(enable);
    advance_other_task(store);
    let reminder = store.reserve_report_reminder(&selected)?.unwrap();
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    assert_eq!(reminder["ordinal"], 1);
    let id = reminder["guidance_id"].as_str().unwrap();

    session.execute(disable);
    during_inspection(enable);
    assert!(store.cancel_stale_report_reminder(id)?.is_none());
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    assert_eq!(
        session.scalar::<String>("SELECT state FROM guidance_messages"),
        "queued"
    );
    session.execute(disable);
    advance_other_task(store);
    assert!(store.cancel_stale_report_reminder(id)?.is_some());
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    assert!(store.cancel_stale_report_reminder(id)?.is_none());
    assert_eq!(
        session.scalar::<i64>(
            "SELECT COUNT(*) FROM audit_events WHERE event_code='role.report_reminder.cancelled'"
        ),
        1
    );
    Ok(())
}

#[test]
fn report_reminder_admission_allows_other_tasks_and_rechecks_settings() -> Result<()> {
    let session = ObservedSession::codex_capacity();
    fs::write(session.root.join("fixture"), serde_json::to_vec("fixture")?)?;
    let policy = serde_json::json!({
        "workspace_mode":"isolated_worktree","workspace_ownership":"owned_worktree",
        "kind":"setup_fixture","target_files_copied":false,"workflow_id":crate::trip::WORKFLOW_ID,
        "upstream_source_hash":crate::trip::source_hash(),"overlay_hash":crate::trip::overlay_hash(),
        "files":{"fixture":json_hash(&"fixture")?}
    });
    session.store.lock()?.execute(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,
            worktree_head,policy_json,state,created_at,updated_at)
         VALUES('w','a','attention-fixture',?1,'base','base',?2,'ready','now','now')",
        params![session.root.to_str(), policy.to_string()],
    )?;
    session.execute("UPDATE projects SET repository_path='/tmp/agentpane-attention' WHERE id='p'");
    session.enable_report_reminders();
    session.execute(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('b','p','other','in_progress','now','now')",
    );
    let store = &session.store;
    let selected = crate::workflow::report_reminder_binding(&*store.lock()?, "s", None)?.unwrap();
    let reminder = store.reserve_report_reminder(&selected)?.unwrap();
    let id = reminder["guidance_id"].as_str().unwrap();
    store.acquire_input_lease_for(
        InputLeasePurpose::AutomatedGuidance,
        "s",
        "fixture",
        &format!("guidance:{id}"),
        PROCESS,
        "g",
        "9999-01-01T00:00:00Z",
    )?;
    advance_other_task(store);
    assert!(
        store.reserve_leased_guidance(
            id,
            "s",
            "e",
            None,
            REPORT_REMINDER_PROMPT,
            1,
            Some("fixture"),
        )? == GuidanceReservation::Reserved
    );
    assert!(AFTER_INPUT_INSPECTION.take().is_none());

    let binding = AttachmentBinding {
        session_id: "s".into(),
        role_generation_id: "g".into(),
        transcript_epoch: "e".into(),
        process: serde_json::from_str(PROCESS)?,
    };
    let mut db = store.admission_connection()?;
    advance_other_task(store);
    verify_reminder_input(&mut db, &binding, "fixture", id)?;
    assert!(AFTER_INPUT_INSPECTION.take().is_none());
    let other = store.clone();
    AFTER_INPUT_INSPECTION.set(Some(Box::new(move || {
        other.lock().unwrap().execute(
            "UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false'))",
            [],
        ).unwrap();
    })));
    let error = verify_reminder_input(&mut db, &binding, "fixture", id).unwrap_err();
    assert!(error.is::<ReportReminderRefused>(), "{error:#}");
    assert_eq!(
        session.scalar::<String>("SELECT state FROM guidance_messages"),
        "delivery_reserved"
    );
    Ok(())
}

#[test]
fn report_reminder_cancellation_never_overwrites_a_new_turn_or_invocation() {
    for changed in ["turn", "invocation", "uncertain"] {
        let session = ObservedSession::codex_capacity();
        session.enable_report_reminders();
        let selected =
            crate::workflow::report_reminder_binding(&session.store.lock().unwrap(), "s", None)
                .unwrap()
                .unwrap();
        let reminder = session
            .store
            .reserve_report_reminder(&selected)
            .unwrap()
            .unwrap();
        let id = reminder["guidance_id"].as_str().unwrap();
        assert!(session
            .store
            .reserve_guidance_delivery(id, "s", "e", None, REPORT_REMINDER_PROMPT, 1)
            .map(|outcome| outcome == GuidanceReservation::Reserved)
            .unwrap());
        match changed {
            "turn" => {
                session.capacity_hook("UserPromptSubmit", serde_json::json!({"prompt":"later"}));
                session.capacity_hook(
                    "Stop",
                    serde_json::json!({"background_tasks":[],"session_crons":[]}),
                );
            }
            "invocation" => session.execute(
                "UPDATE sessions SET transcript_epoch='replaced',readiness_state='unknown'",
            ),
            "uncertain" => session.execute("UPDATE guidance_messages SET state='delivery_unknown'"),
            _ => unreachable!(),
        }
        let before: String = session.scalar("SELECT readiness_state FROM sessions WHERE id='s'");
        let cancellation = session
            .store
            .cancel_report_reminder_before_write(id, "stale reservation");
        if changed == "uncertain" {
            assert!(cancellation.is_err());
        } else {
            assert_eq!(cancellation.unwrap()["readiness_restored"], false);
        }
        assert_eq!(
            session.scalar::<String>("SELECT readiness_state FROM sessions WHERE id='s'"),
            before
        );
        assert_eq!(
            report_reminder_reservations(&session.store.lock().unwrap(), "g")
                .unwrap()
                .len(),
            1
        );
    }
}

fn live() -> ProcessSnapshot {
    ProcessSnapshot::Read(vec![LiveInvocation {
        session_id: "s".into(),
        owner: SessionOwner::RoleGeneration("g".into()),
        transcript_epoch: "e".into(),
        process_identity_json: PROCESS.into(),
    }])
}

#[test]
fn codex_usage_deduplicates_committed_records_and_preserves_authority() {
    use crate::domain::ObservedUsageStatus;
    let session = ObservedSession::codex_capacity();
    let response = |id: &str, count| {
        serde_json::json!({"type":"token_usage_record","payload":{
            "thread_id":CAPACITY_NATIVE,"session_id":CAPACITY_NATIVE,"turn_id":CAPACITY_TURN,
            "root_turn_id":CAPACITY_TURN,"response_id":id,"usage":{"input_tokens":count,
                "cached_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":count},
            "turn_token_usage":{"input_tokens":999,"cached_input_tokens":0,"output_tokens":0,
                "reasoning_output_tokens":0,"total_tokens":999},
            "thread_token_usage":{"input_tokens":9999,"cached_input_tokens":0,"output_tokens":0,
                "reasoning_output_tokens":0,"total_tokens":9999}}})
    };
    let mut measured = response("a", 15);
    measured["payload"]["usage"]["cache_write_input_tokens"] = serde_json::json!(3);
    let records = [measured, response("b", 15), response("zero", 0)];
    session.write_usage(CAPACITY_TURN, &records);
    session.capacity_hook("Stop", serde_json::json!({"turn_id":CAPACITY_TURN}));
    let observations = session.read_usage();
    assert_eq!(
        observations.len(),
        1,
        "matching Stop must not suppress observed usage"
    );
    let before = session.business_rows();
    let revision = session.revision();
    session.record_usage(&observations[0]).unwrap();
    assert_eq!(session.business_rows(), before);
    assert_eq!(session.revision(), revision + 3);
    assert_eq!(
            session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations
                WHERE source_version='0.162.1' AND contract_revision='codex-0.162.1-response-usage-v1'"),
            3
        );
    let state = crate::workflow::state(&session.store).unwrap();
    let task = state.tasks[0].observed_usage.as_ref().unwrap();
    assert_eq!(task.status, ObservedUsageStatus::Observed);
    assert_eq!(task.observed_responses, Some(3));
    assert_eq!(task.counters.as_ref().unwrap().total_tokens, 30);
    assert_eq!(
        task.counters.as_ref().unwrap().cache_write_input_tokens,
        None
    );
    assert_eq!(
        state.active_sessions[0]["observed_usage"]["current_turn"]["counters"]["total_tokens"],
        30
    );
    assert!(
        session.read_usage().is_empty(),
        "unchanged source must skip parsing"
    );
    session.record_usage(&observations[0]).unwrap();
    assert_eq!(session.revision(), revision + 3);
    let mut changed = records.to_vec();
    changed.push(records[2].clone());
    session.write_usage(CAPACITY_TURN, &changed);
    assert_eq!(
        session.read_usage().len(),
        1,
        "changed identity must be read again"
    );
    let restarted = Store::open(&session.root.join("state.sqlite3")).unwrap();
    let reread = restarted
        .read_codex_usage(&session.root.join("sessions"), &live())
        .unwrap();
    restarted
        .record_codex_usage(
            &session.root.join("sessions"),
            &reread[0].0,
            &reread[0].1,
            &live(),
        )
        .unwrap();
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations"),
        3
    );
    assert_eq!(
        crate::workflow::state(&restarted).unwrap().tasks[0]
            .observed_usage
            .as_ref()
            .unwrap()
            .counters
            .as_ref()
            .unwrap()
            .total_tokens,
        30
    );
    session.execute("UPDATE sessions SET transcript_epoch='next';
            INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,
                capability_key,capability_identity_json,state,created_at,updated_at,hook_event_boundary_rowid)
            VALUES('resume','s',1,'next','{}','fixture','{}','running','2026-01-01T00:00:00Z',
                '2026-01-01T00:00:00Z',(SELECT MAX(rowid) FROM hook_events));");
    session.capacity_hook("SessionStart", serde_json::json!({}));
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"turn_id":"next-turn",
            "transcript_path":session.root.join("sessions/day/turn.jsonl")}),
    );
    let mut next = response("next-response", 7);
    next["payload"]["turn_id"] = serde_json::json!("next-turn");
    next["payload"]["root_turn_id"] = serde_json::json!("next-turn");
    session.write_usage("next-turn", &[records[0].clone(), next]);
    let processes = ProcessSnapshot::Read(vec![LiveInvocation {
        session_id: "s".into(),
        owner: SessionOwner::RoleGeneration("g".into()),
        transcript_epoch: "next".into(),
        process_identity_json: PROCESS.into(),
    }]);
    let observed = session
        .store
        .read_codex_usage(&session.root.join("sessions"), &processes)
        .unwrap();
    assert_eq!(observed.len(), 1);
    session
        .store
        .record_codex_usage(
            &session.root.join("sessions"),
            &observed[0].0,
            &observed[0].1,
            &processes,
        )
        .unwrap();
    let state = crate::workflow::state(&session.store).unwrap();
    assert_eq!(
        state.active_sessions[0]["observed_usage"]["current_turn"]["counters"]["total_tokens"],
        7
    );
    assert_eq!(
        state.active_sessions[0]["observed_usage"]["session"]["counters"]["total_tokens"],
        37
    );
    assert_eq!(
        session.scalar::<String>(
            "SELECT transcript_epoch FROM codex_usage_observations WHERE response_id='a'"
        ),
        "e"
    );
}

#[test]
fn codex_usage_revalidation_and_transaction_failure_never_advance_cache() {
    let session = ObservedSession::codex_capacity();
    session.write_usage(CAPACITY_TURN, &[]);
    let empty = session.read_usage();
    session.record_usage(&empty[0]).unwrap();
    assert!(
        session.read_usage().is_empty(),
        "valid empty read can be cached"
    );
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"turn_id":CAPACITY_TURN,
            "transcript_path":session.root.join("sessions/day/turn.jsonl")}),
    );
    assert_eq!(
        session.read_usage().len(),
        1,
        "new accepted binding requires a fresh read"
    );
    let record = serde_json::json!({"type":"token_usage_record","payload":{
            "thread_id":CAPACITY_NATIVE,"session_id":CAPACITY_NATIVE,"turn_id":CAPACITY_TURN,
            "root_turn_id":CAPACITY_TURN,"response_id":"one","usage":{"input_tokens":0,
                "cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":0,
                "reasoning_output_tokens":0,"total_tokens":0}}});
    session.write_usage(CAPACITY_TURN, &[record.clone()]);
    let observed = session.read_usage();
    session.execute(
        "CREATE TRIGGER fail_usage BEFORE INSERT ON codex_usage_observations
            BEGIN SELECT RAISE(ABORT,'usage persistence fixture failure'); END;",
    );
    let before = session.business_rows();
    let revision = session.revision();
    let error = session.record_usage(&observed[0]).unwrap_err();
    assert!(error
        .to_string()
        .contains("usage persistence fixture failure"));
    assert_eq!(session.business_rows(), before);
    assert_eq!(session.revision(), revision);
    assert_eq!(
        session.read_usage().len(),
        1,
        "failed persistence cannot cache the new identity"
    );
    session.execute("DROP TRIGGER fail_usage;");
    session.write_usage(CAPACITY_TURN, &[]);
    session.record_usage(&observed[0]).unwrap();
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations"),
        0,
        "changed file identity after reading must discard the source"
    );
    session.write_usage(CAPACITY_TURN, &[record.clone()]);
    let fresh = session.read_usage();
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"turn_id":"later-turn",
            "transcript_path":session.root.join("sessions/day/turn.jsonl")}),
    );
    session.record_usage(&fresh[0]).unwrap();
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations"),
        0
    );
    for turn in ["x".repeat(129), "invalid\u{0085}turn".into()] {
        session.capacity_hook(
            "UserPromptSubmit",
            serde_json::json!({"turn_id":turn,
                "transcript_path":session.root.join("sessions/day/turn.jsonl")}),
        );
        assert!(session.read_usage().is_empty());
    }
    let session = ObservedSession::codex_capacity();
    let cwd = session.root.join("working");
    std::fs::create_dir(&cwd).unwrap();
    {
        let connection = session.store.lock().unwrap();
        connection
            .execute(
                "UPDATE projects SET repository_path=?1",
                params![cwd.to_str().unwrap()],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE sessions SET launch_config_json=json_set(launch_config_json,'$.cwd',?1)",
                params![cwd.to_str().unwrap()],
            )
            .unwrap();
        connection.execute("UPDATE hook_events SET payload_json=json_set(payload_json,'$.cwd',?1) WHERE event_name='UserPromptSubmit'",
                params![cwd.to_str().unwrap()]).unwrap();
    }
    session.write_usage(CAPACITY_TURN, &[record]);
    let path = session.root.join("sessions/day/turn.jsonl");
    let mut records: Vec<serde_json::Value> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    records[0]["payload"]["cwd"] = serde_json::json!(cwd);
    std::fs::write(
        &path,
        records
            .iter()
            .map(|record| format!("{record}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let original = session.read_usage();
    assert_eq!(original.len(), 1);
    std::fs::rename(&cwd, session.root.join("previous-working")).unwrap();
    std::fs::create_dir(&cwd).unwrap();
    session.record_usage(&original[0]).unwrap();
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations"),
        0
    );
    let replacement = session.read_usage();
    assert_eq!(original[0].0.canonical_cwd, replacement[0].0.canonical_cwd);
    assert_ne!(original[0].0.cwd_identity, replacement[0].0.cwd_identity);
}

#[test]
fn history_dates_filter_session_creation_and_bind_the_usage_cursor() -> Result<()> {
    use crate::domain::UsageComparisonQuery;
    let session = ObservedSession::new("usage-dates");
    let compare = |query| crate::workflow::usage_comparisons(&session.store, query, "boot");
    // Chicago's fall transition spans 25 hours from midnight to midnight.
    let query = UsageComparisonQuery {
        start_date: Some("2026-11-01T05:00:00Z".into()),
        end_date: Some("2026-11-02T06:00:00Z".into()),
        ..Default::default()
    };
    let from = UsageComparisonQuery {
        end_date: None,
        ..query.clone()
    };
    let through = UsageComparisonQuery {
        start_date: None,
        ..query.clone()
    };
    for (created, after_start, before_end) in [
        ("2026-11-01T04:59:59.999Z", false, true),
        ("2026-11-01T00:00:00-05:00", true, true),
        ("2026-11-02T05:59:59.999Z", true, true),
        ("2026-11-02T06:00:00Z", true, false),
    ] {
        session
            .store
            .lock()?
            .execute("UPDATE sessions SET created_at=?1", [created])?;
        assert_eq!(!compare(from.clone())?.groups.is_empty(), after_start);
        assert_eq!(!compare(through.clone())?.groups.is_empty(), before_end);
        assert_eq!(
            !compare(query.clone())?.groups.is_empty(),
            after_start && before_end,
            "{created}"
        );
    }
    session.execute("UPDATE sessions SET created_at='2026-11-01T23:30:00-06:00'");
    let legacy = UsageComparisonQuery {
        start_date: Some("2026-11-02".into()),
        end_date: Some("2026-11-02".into()),
        ..Default::default()
    };
    assert_eq!(compare(legacy)?.groups.len(), 1);
    let page = compare(query.clone())?;
    let cursor = crate::workflow::history_cursor(
        "boot",
        session.revision(),
        &serde_json::to_value(&query)?,
        vec![page.groups[0].key.clone()],
    )?;
    let next = UsageComparisonQuery {
        cursor: Some(cursor.clone()),
        ..query
    };
    assert!(compare(next)?.groups.is_empty());
    let stale = UsageComparisonQuery {
        cursor: Some(cursor),
        ..from
    };
    assert!(compare(stale)
        .unwrap_err()
        .to_string()
        .contains("Results changed"));
    Ok(())
}

#[test]
fn stage_b_usage_conflicts_reach_visible_alternates_and_keep_zero_distinct() -> Result<()> {
    use crate::domain::{ObservedUsageStatus, UsageComparisonQuery as Query, UsageGroupBy};
    let session = ObservedSession::codex_capacity();
    let record = serde_json::json!({"type":"token_usage_record","payload":{
            "thread_id":CAPACITY_NATIVE,"session_id":CAPACITY_NATIVE,"turn_id":CAPACITY_TURN,
            "root_turn_id":CAPACITY_TURN,"response_id":"zero","usage":{"input_tokens":0,
                "cached_input_tokens":0,"output_tokens":0,"reasoning_output_tokens":0,"total_tokens":0}}});
    session.write_usage(CAPACITY_TURN, &[record]);
    session.record_usage(&session.read_usage()[0])?;
    session.store.lock()?.execute(
        "UPDATE attempts SET workflow_version=?1",
        params![crate::trip::WORKFLOW_ID],
    )?;
    session.execute("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
            SELECT 'p-alt','Alternate','/tmp/alternate','alternate',base_revision,created_at,updated_at FROM projects;
            INSERT INTO tasks(id,project_id,title,lifecycle,archived_at,created_at,updated_at)
            SELECT 't-alt','p-alt','Archived','done',created_at,created_at,updated_at FROM tasks;
            INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,workflow_version,created_at,updated_at)
            SELECT 'a-alt','t-alt','alternate',phase,base_revision,configuration_revision,'completed',workflow_version,created_at,updated_at FROM attempts;
            INSERT INTO workflow_run_bindings(attempt_id,family,definition_state,evaluator_revision,selection_hash,scope_hash,created_at)
            VALUES('a-alt','single_agent','unavailable',1,'selection','scope','2026-01-01');
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
            SELECT 'g-alt','a-alt','code_reviewer','codex',1,1,'exited','alt',created_at,updated_at FROM role_generations;
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
            VALUES('s-alt','g-alt','codex','exited','{}','fixture','alt','2026-02-01T00:00:00Z','2026-02-01'),
                  ('s-missing','g-alt','claude','exited','{}','fixture','missing','2026-02-01T23:59:59Z','2026-02-01');");
    let compare = |query| crate::workflow::usage_comparisons(&session.store, query, "boot");
    let before = compare(Query::default())?;
    let zero = &before.groups[0];
    assert_eq!(zero.key, "p");
    assert_eq!(zero.usage.status, ObservedUsageStatus::Observed);
    let counters = zero.usage.counters.as_ref().unwrap();
    assert_eq!(counters.total_tokens, 0);
    assert_eq!(counters.cache_write_input_tokens, None);
    let missing = &before.groups[1];
    assert_eq!(missing.key, "p-alt");
    assert_eq!(missing.usage.status, ObservedUsageStatus::Unavailable);
    assert!(missing.usage.counters.is_none());
    assert_eq!(missing.sessions_without_observations, 2);
    let families = compare(Query {
        group_by: UsageGroupBy::Workflow,
        ..Query::default()
    })?;
    assert!(families.groups.iter().any(|group| group.key == "trip"));
    assert!(families
        .groups
        .iter()
        .any(|group| group.key == "single_agent"));
    for (identity, expected) in [
        (crate::trip::WORKFLOW_ID, "trip"),
        ("trip-explorer-0.17.0-agentpane-1", "trip"),
        ("trip-explorer-0.16.0-agentpane-1", "trip"),
        ("trip-explorer-0.15.3-agentpane-1", "trip"),
        ("trip-explorer-0.12.0-agentpane-1", "trip"),
        ("trip-explorer-0.11.0-agentpane-1", "trip"),
        ("trip-explorer-0.9.0-agentpane-1", "trip"),
        ("trip-v1", "trip"),
        ("trip-explorer-0.99.0-agentpane-1", "unknown"),
        ("", "unknown"),
    ] {
        session
            .store
            .lock()?
            .execute("UPDATE attempts SET workflow_version=?1", params![identity])?;
        let page = compare(Query {
            group_by: UsageGroupBy::Workflow,
            workflow: Some(expected.into()),
            ..Query::default()
        })?;
        assert_eq!(page.groups.len(), 1);
        assert_eq!(page.groups[0].key, expected);
        assert_eq!(page.groups[0].sessions, 1);
    }
    session.execute(r#"UPDATE projects SET internal_purpose='trip_setup_fixture' WHERE id='p';
            UPDATE codex_usage_observations SET invalid=1,conflict_owners_json=
            '[{"task_id":"t-alt","session_id":"s-alt"},{"task_id":"t-alt","session_id":"s-alt"}]';"#);
    let query = Query {
        group_by: UsageGroupBy::Role,
        project_id: Some("p-alt".into()),
        workflow: Some("single_agent".into()),
        role: Some("code_reviewer".into()),
        start_date: Some("2026-02-01".into()),
        end_date: Some("2026-02-01".into()),
        ..Query::default()
    };
    let revision = session.revision();
    let page = compare(query.clone())?;
    assert_eq!(page.groups.len(), 1);
    let group = &page.groups[0];
    assert_eq!(group.key, "code_reviewer");
    assert_eq!(group.usage.status, ObservedUsageStatus::Invalid);
    assert!(group.usage.counters.is_none());
    assert_eq!(group.usage.observed_responses, Some(1));
    assert_eq!(group.sessions_with_observations, 1);
    assert_eq!(group.sessions_without_observations, 1);
    assert_eq!(group.claude_sessions, 1);
    assert_eq!(session.revision(), revision);
    session.execute("UPDATE codex_usage_observations SET conflict_owners_json='[{}]'");
    let unresolved = compare(query).unwrap_err().to_string();
    assert!(unresolved.contains("cannot be linked"));
    Ok(())
}

#[test]
fn codex_usage_conflicts_keep_original_provenance_and_invalidate_both_turn_owners() {
    use crate::domain::ObservedUsageStatus;
    let session = ObservedSession::codex_capacity();
    let mut record = serde_json::json!({"type":"token_usage_record","payload":{
            "thread_id":CAPACITY_NATIVE,"session_id":CAPACITY_NATIVE,"turn_id":CAPACITY_TURN,
            "root_turn_id":CAPACITY_TURN,"response_id":"conflict","usage":{"input_tokens":10,
                "cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":0,
                "reasoning_output_tokens":0,"total_tokens":10}}});
    session.write_usage(CAPACITY_TURN, &[record.clone()]);
    let original = session.read_usage();
    session.record_usage(&original[0]).unwrap();
    let provenance: String = session.scalar("SELECT accepted_hook_event_id||':'||transcript_epoch||':'||input_tokens FROM codex_usage_observations");
    record["payload"]["usage"]["input_tokens"] = serde_json::json!(200);
    record["payload"]["usage"]["total_tokens"] = serde_json::json!(200);
    session.write_usage(CAPACITY_TURN, &[record]);
    let conflict = session.read_usage();
    session.record_usage(&conflict[0]).unwrap();
    let revision = session.revision();
    session.record_usage(&conflict[0]).unwrap();
    assert_eq!(
        session.revision(),
        revision,
        "identical conflict replay is idempotent"
    );
    session.capacity_hook(
        "UserPromptSubmit",
        serde_json::json!({"turn_id":CAPACITY_TURN,
            "transcript_path":session.root.join("sessions/day/turn.jsonl")}),
    );
    let reassignment = session.read_usage();
    session.record_usage(&reassignment[0]).unwrap();
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations"),
        1
    );
    assert_eq!(session.scalar::<String>("SELECT accepted_hook_event_id||':'||transcript_epoch||':'||input_tokens FROM codex_usage_observations"), provenance);
    let reopened = Store::open(&session.root.join("state.sqlite3")).unwrap();
    let state = crate::workflow::state(&reopened).unwrap();
    let task = state.tasks[0].observed_usage.as_ref().unwrap();
    assert_eq!(task.status, ObservedUsageStatus::Invalid);
    assert!(task.counters.is_none());
    assert_eq!(
        state.active_sessions[0]["observed_usage"]["current_turn"]["status"],
        "invalid"
    );
    assert!(state.active_sessions[0]["observed_usage"]["current_turn"]["counters"].is_null());
    assert_eq!(
        session.scalar::<i64>(
            "SELECT json_array_length(conflict_owners_json) FROM codex_usage_observations"
        ),
        2
    );
}

#[test]
fn codex_usage_task_projection_survives_session_window_and_rejects_overflow() {
    use crate::domain::ObservedUsageStatus;
    let session = ObservedSession::codex_capacity();
    let response = |id: &str| {
        serde_json::json!({"type":"token_usage_record","payload":{
            "thread_id":CAPACITY_NATIVE,"session_id":CAPACITY_NATIVE,"turn_id":CAPACITY_TURN,
            "root_turn_id":CAPACITY_TURN,"response_id":id,"usage":{"input_tokens":15,
                "cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":0,
                "reasoning_output_tokens":0,"total_tokens":15}}})
    };
    session.write_usage(CAPACITY_TURN, &[response("one"), response("two")]);
    let observations = session.read_usage();
    session.execute("UPDATE sessions SET status='exited',exit_json='{}'");
    session.record_usage(&observations[0]).unwrap();
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations"),
        0,
        "exit after reading retires the binding"
    );
    session.execute("UPDATE sessions SET status='running',exit_json=NULL");
    session
        .store
        .record_codex_usage(
            &session.root.join("sessions"),
            &observations[0].0,
            &observations[0].1,
            &ProcessSnapshot::Unavailable,
        )
        .unwrap();
    assert_eq!(
        session.scalar::<i64>("SELECT COUNT(*) FROM codex_usage_observations"),
        0
    );
    session.record_usage(&observations[0]).unwrap();
    session.execute("UPDATE sessions SET status='exited',exit_json='{}'");
    session.execute(
        "WITH RECURSIVE numbers(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM numbers WHERE n<200)
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
             executable_version,transcript_epoch,created_at,updated_at)
         SELECT 'newer-'||n,'g','codex','exited','{}','fixture','newer-'||n,
             '2026-02-01T00:00:00Z','2026-02-01T00:00:00Z' FROM numbers;",
    );
    let state = crate::workflow::state(&session.store).unwrap();
    assert!(!state.active_sessions.iter().any(|row| row["id"] == "s"));
    assert_eq!(
        state.tasks[0]
            .observed_usage
            .as_ref()
            .unwrap()
            .counters
            .as_ref()
            .unwrap()
            .total_tokens,
        30
    );
    assert!(session.read_usage().is_empty());
    assert!(session.store.codex_usage_cache.lock().unwrap().is_empty());
    session.execute("UPDATE codex_usage_observations SET source_version='0.157.1',contract_revision='codex-0.157.1-response-usage-v1' WHERE response_id='one'");
    let historical = crate::workflow::state(&session.store).unwrap().tasks[0]
        .observed_usage
        .clone()
        .unwrap();
    assert_eq!(historical.status, ObservedUsageStatus::Observed);
    assert_eq!(historical.counters.unwrap().total_tokens, 30);
    session.execute("UPDATE codex_usage_observations SET contract_revision='codex-0.160.0-response-usage-v1' WHERE response_id='one'");
    assert_eq!(
        crate::workflow::state(&session.store).unwrap().tasks[0]
            .observed_usage
            .as_ref()
            .unwrap()
            .status,
        ObservedUsageStatus::Invalid
    );
    session.execute(
        "UPDATE codex_usage_observations SET source_version='0.160.0' WHERE response_id='one'",
    );
    let historical = crate::workflow::state(&session.store).unwrap().tasks[0]
        .observed_usage
        .clone()
        .unwrap();
    assert_eq!(historical.status, ObservedUsageStatus::Observed);
    assert_eq!(historical.counters.unwrap().total_tokens, 30);
    session
        .store
        .lock()
        .unwrap()
        .execute(
            "UPDATE codex_usage_observations SET contract_revision=?1 WHERE response_id='one'",
            params![crate::providers::codex::USAGE_CONTRACT_REVISION],
        )
        .unwrap();
    assert_eq!(
        crate::workflow::state(&session.store).unwrap().tasks[0]
            .observed_usage
            .as_ref()
            .unwrap()
            .status,
        ObservedUsageStatus::Invalid
    );
    session.execute("UPDATE codex_usage_observations SET source_version='0.162.1',contract_revision='codex-0.160.0-response-usage-v1' WHERE response_id='one'");
    assert_eq!(
        crate::workflow::state(&session.store).unwrap().tasks[0]
            .observed_usage
            .as_ref()
            .unwrap()
            .status,
        ObservedUsageStatus::Invalid
    );
    session.execute("UPDATE codex_usage_observations SET source_version='0.157.1',contract_revision='codex-0.157.1-response-usage-v1' WHERE response_id='one'");
    let revision = session.revision();
    session.store.lock().unwrap().execute("UPDATE codex_usage_observations SET input_tokens=?1,total_tokens=?1 WHERE response_id='two'",
            params![crate::domain::MAX_OBSERVED_TOKENS]).unwrap();
    assert_eq!(session.revision(), revision + 1);
    let usage = crate::workflow::state(&session.store).unwrap().tasks[0]
        .observed_usage
        .clone()
        .unwrap();
    assert_eq!(usage.status, ObservedUsageStatus::Invalid);
    assert!(usage.counters.is_none());
    session.execute("DELETE FROM codex_usage_observations WHERE response_id='two'");
    assert_eq!(session.revision(), revision + 2);
    assert_eq!(
        crate::workflow::state(&session.store).unwrap().tasks[0]
            .observed_usage
            .as_ref()
            .unwrap()
            .counters
            .as_ref()
            .unwrap()
            .total_tokens,
        15
    );
}

#[test]
fn provider_error_recovery_enforces_sources() {
    let session = ObservedSession::new("failure-hold-sources");
    session.hook("active-hook", "StopFailure", "{}", 0);
    session.hook("accepted", "UserPromptSubmit", "{}", 0);
    let connection = session.store.lock().unwrap();
    connection.execute_batch(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES('history','history','service','provider.codex_capacity_observed','session','s','{}','2026-01-01T00:00:00Z'),
                   ('history-next','history-next','service','provider.codex_capacity_observed','session','s','{}','2026-01-01T00:00:01Z');"
        ).unwrap();
    let revision = read_state_revision(&connection).unwrap();
    for (source, hook, history, accepted, attribution, expected_error) in [
        (
            "codex_history",
            Some("active-hook"),
            Some("history"),
            Some("accepted"),
            "accepted_turn_history",
            "CHECK constraint failed",
        ),
        (
            "failure_hook",
            None,
            None,
            None,
            "startup_invocation",
            "CHECK constraint failed",
        ),
        (
            "failure_hook",
            None,
            Some("history"),
            Some("accepted"),
            "arrival_order",
            "CHECK constraint failed",
        ),
        (
            "codex_history",
            None,
            Some("history"),
            Some("accepted"),
            "arrival_order",
            "CHECK constraint failed",
        ),
        (
            "failure_hook",
            Some("active-hook"),
            None,
            Some("accepted"),
            "accepted_turn_history",
            "CHECK constraint failed",
        ),
        (
            "codex_history",
            None,
            Some("history"),
            None,
            "accepted_turn_history",
            "CHECK constraint failed",
        ),
        (
            "unknown",
            None,
            Some("history"),
            Some("accepted"),
            "accepted_turn_history",
            "CHECK constraint failed",
        ),
        (
            "codex_history",
            None,
            Some("missing"),
            Some("accepted"),
            "accepted_turn_history",
            "FOREIGN KEY constraint failed",
        ),
        (
            "failure_hook",
            Some("missing"),
            None,
            None,
            "startup_invocation",
            "FOREIGN KEY constraint failed",
        ),
        (
            "codex_history",
            None,
            Some("history"),
            Some("missing"),
            "accepted_turn_history",
            "FOREIGN KEY constraint failed",
        ),
    ] {
        let error = connection.execute(
                "INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,transcript_epoch,
                    source,failure_hook_event_id,history_observation_id,accepted_hook_event_id,failure_kind,attribution,created_at,state)
                 VALUES('invalid','a','g','s','e',?1,?2,?3,?4,'usage_limit_exceeded',?5,'2026-01-01T00:00:00Z','active')",
                params![source, hook, history, accepted, attribution],
            ).unwrap_err();
        assert!(
            error.to_string().contains(expected_error),
            "{source}: {error}"
        );
        assert_eq!(read_state_revision(&connection).unwrap(), revision);
    }
    connection.execute_batch(
            "INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,transcript_epoch,
                source,history_observation_id,accepted_hook_event_id,failure_kind,attribution,created_at,state)
             VALUES('history-hold','a','g','s','e','codex_history','history','accepted',
                'usage_limit_exceeded','accepted_turn_history','2026-01-01T00:00:00Z','active');"
        ).unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), revision + 1);
    let duplicate = connection.execute(
            "INSERT INTO provider_failure_holds SELECT 'duplicate',attempt_id,role_generation_id,session_id,
                transcript_epoch,accepted_hook_event_id,source,failure_hook_event_id,history_observation_id,
                failure_kind,attribution,created_at,expires_at,state,resolved_at,resolution_kind,resolution_ref
             FROM provider_failure_holds WHERE id='history-hold'", [],
        ).unwrap_err();
    assert!(duplicate.to_string().contains("UNIQUE constraint failed"));
    connection
        .execute(
            "UPDATE provider_failure_holds SET source=source WHERE id='history-hold'",
            [],
        )
        .unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), revision + 1);
    connection.execute("UPDATE provider_failure_holds SET history_observation_id='history-next' WHERE id='history-hold'", []).unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), revision + 2);
    connection.execute(
            "UPDATE provider_failure_holds SET source='failure_hook',history_observation_id=NULL,
                failure_hook_event_id='accepted',attribution='arrival_order' WHERE id='history-hold'", [],
        ).unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), revision + 3);
    connection
        .execute(
            "DELETE FROM provider_failure_holds WHERE id='history-hold'",
            [],
        )
        .unwrap();
    assert_eq!(read_state_revision(&connection).unwrap(), revision + 4);
}

#[test]
fn codex_capacity_pipeline_preserves_authority_and_immutable_frontier() {
    for (tag, kind) in [
        ("server_overloaded", NativeTurnFailureKind::Overloaded),
        ("rate_limit_exceeded", NativeTurnFailureKind::RateLimit),
        (
            "usage_limit_exceeded",
            NativeTurnFailureKind::UsageLimitExceeded,
        ),
    ] {
        let mut session = ObservedSession::codex_capacity();
        session.write_capacity_failure(tag);
        session.execute("UPDATE sessions SET launch_state='started';");
        session.capacity_hook(
            "PreToolUse",
            serde_json::json!({"turn_id":CAPACITY_TURN,"tool_use_id":"before"}),
        );
        let observations = session.read_capacity();
        assert_eq!(
            observations.len(),
            1,
            "activity before capture does not mask a later native completion"
        );
        let (candidate, source) = &observations[0];
        for event in ["PostToolUse", "Stop", "Interrupt"] {
            for payload in [
                serde_json::json!({"turn_id":"other"}),
                serde_json::json!({}),
                serde_json::json!({"turn_id":12}),
                serde_json::json!({"prompt_id":CAPACITY_TURN}),
            ] {
                session.capacity_hook(event, payload);
            }
        }
        let before = session.business_rows();
        let revision = session.revision();
        session.execute(
            "CREATE TEMP TRIGGER refuse_history_hold BEFORE INSERT ON provider_failure_holds
                BEGIN SELECT RAISE(ABORT,'fixture hold insertion failure'); END;",
        );
        assert!(session
            .store
            .record_codex_capacity(candidate, source, &live())
            .is_err());
        assert_eq!(session.scalar::<i64>("SELECT COUNT(*) FROM audit_events WHERE event_code='provider.codex_capacity_observed'"), 0);
        assert_eq!(session.business_rows(), before);
        assert_eq!(session.revision(), revision);
        session.execute("DROP TRIGGER refuse_history_hold;");
        session
            .store
            .record_codex_capacity(candidate, source, &live())
            .unwrap();
        let after = session.business_rows();
        assert_eq!(
            after
                .iter()
                .filter(|(table, _)| table != "provider_failure_holds")
                .collect::<Vec<_>>(),
            before
                .iter()
                .filter(|(table, _)| table != "provider_failure_holds")
                .collect::<Vec<_>>()
        );
        assert_eq!(session.revision(), revision + 2);
        let hold_id: String = session.scalar("SELECT id FROM provider_failure_holds");
        assert_eq!(session.scalar::<String>("SELECT source||':'||attribution||':'||(failure_hook_event_id IS NULL) FROM provider_failure_holds"), "codex_history:accepted_turn_history:1");
        assert_eq!(
            session.scalar::<String>("SELECT failure_kind FROM provider_failure_holds"),
            kind.as_str()
        );
        assert_eq!(
            session.scalar::<bool>("SELECT expires_at IS NULL FROM provider_failure_holds"),
            !kind.app_cooldown()
        );
        assert_eq!(session.scalar::<i64>("SELECT COUNT(*) FROM provider_failure_holds hold JOIN audit_events audit ON audit.id=hold.history_observation_id"), 1);
        let state = crate::workflow::state(&session.store).unwrap();
        let projected = state
            .active_sessions
            .iter()
            .find(|value| value["id"] == "s")
            .unwrap();
        assert!(projected["native_turn"]["failure"].is_null());
        assert_eq!(projected["readiness"], "busy");
        assert_eq!(
            projected["provider_failure_holds"][0]["source"],
            "codex_history"
        );
        let binding: crate::domain::FailedSessionStopBinding =
            serde_json::from_value(projected["failed_session_stop"].clone()).unwrap();
        assert_eq!(
            binding.process_identity,
            serde_json::from_str::<crate::domain::ProcessIdentity>(PROCESS).unwrap()
        );
        let audit_id: String = session.scalar(
            "SELECT id FROM audit_events WHERE event_code='provider.codex_capacity_observed'",
        );
        assert!(
            matches!(&binding.failure_source, crate::domain::ProviderFailureSource::CodexHistory { history_observation_id }
                if history_observation_id == &audit_id)
        );
        let mut mismatched = binding.clone();
        mismatched.failure_source = crate::domain::ProviderFailureSource::FailureHook {
            failure_hook_event_id: binding.accepted_hook_event_id.clone().unwrap(),
        };
        assert!(session
            .store
            .reserve_failed_session_stop(&crate::domain::HumanCommand::StopFailedSession {
                operation_id: "wrong-source".into(),
                binding: mismatched,
            })
            .is_err());
        assert_eq!(session.business_rows(), after);
        if kind == NativeTurnFailureKind::UsageLimitExceeded {
            let item = state
                .attention
                .iter()
                .find(|item| item.id == format!("provider_failure_hold:{hold_id}"))
                .unwrap();
            assert!(item.reason.contains("usage allowance or plan access"));
            assert!(item.reason.contains("releasing it sends no input"));
            assert!(!item.reason.contains("reset"));
        }
        let items = session.capacity_items();
        assert_eq!(items.len(), 1);
        if kind == NativeTurnFailureKind::Overloaded {
            assert_eq!(items[0].reason, "Codex reported that the selected model is at capacity; open agent output to inspect it and choose the next action.");
        }
        assert_eq!(
            serde_json::to_value(&items[0].target).unwrap(),
            serde_json::json!({"kind":"session",
                "project_id":"p","task_id":"t","attempt_id":"a","session_id":"s","role_generation_id":"g"})
        );
        assert_eq!(
            serde_json::to_value(&items[0].action).unwrap()["kind"],
            "open_agent_output"
        );
        let detail: String = session.scalar("SELECT detail_json FROM audit_events WHERE event_code='provider.codex_capacity_observed'");
        assert!(!detail.contains("private provider text") && !detail.contains("turn.jsonl"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&detail).unwrap()["hook_frontier"],
            candidate.hook_frontier
        );
        session
            .store
            .record_codex_capacity(candidate, source, &live())
            .unwrap();
        assert!(session.read_capacity().is_empty());
        assert_eq!(session.revision(), revision + 2);
        let released = crate::workflow::execute(
            &session.store,
            &crate::domain::HumanCommand::ReleaseProviderFailureHold {
                operation_id: "release-history".into(),
                task_id: binding.task_id.clone(),
                attempt_id: binding.attempt_id.clone(),
                session_id: binding.session_id.clone(),
                hold_id: hold_id.clone(),
                expected_task_version: binding.expected_task_version,
            },
        )
        .unwrap();
        assert_eq!(released.state, "released");
        let released_revision = session.revision();
        let released_rows = session.business_rows();
        session.store = Store::open(&session.root.join("state.sqlite3")).unwrap();
        assert!(session.read_capacity().is_empty());
        session
            .store
            .record_codex_capacity(candidate, source, &live())
            .unwrap();
        assert_eq!(session.revision(), released_revision);
        assert_eq!(session.business_rows(), released_rows);
        assert_eq!(
            session.scalar::<String>("SELECT state FROM provider_failure_holds"),
            "human_released"
        );
        let binding =
            crate::workflow::failed_session_stop_binding(&session.store.lock().unwrap(), "s")
                .unwrap()
                .unwrap();
        session.capacity_hook(
            "PostToolUse",
            serde_json::json!({"turn_id":CAPACITY_TURN,"tool_use_id":"after"}),
        );
        let retired_revision = session.revision();
        assert!(session.capacity_items().is_empty());
        assert!(session.read_capacity().is_empty());
        assert!(session
            .store
            .reserve_failed_session_stop(&crate::domain::HumanCommand::StopFailedSession {
                operation_id: "superseded-source".into(),
                binding,
            })
            .is_err());
        session
            .store
            .record_codex_capacity(candidate, source, &live())
            .unwrap();
        assert_eq!(session.revision(), retired_revision);
        assert_eq!(session.scalar::<String>("SELECT detail_json FROM audit_events WHERE event_code='provider.codex_capacity_observed'"), detail);
        assert_eq!(session.scalar::<i64>("SELECT COUNT(*) FROM audit_events WHERE event_code='provider.codex_capacity_observed'"), 1);
        assert_eq!(
            session.scalar::<i64>("SELECT COUNT(*) FROM provider_failure_holds"),
            1
        );
    }
}

#[test]
fn codex_capacity_commit_revalidates_identity_attempt_and_activity() {
    for mutation in [
            "UPDATE sessions SET transcript_epoch='new'",
            "UPDATE sessions SET native_session_id='01a0fad3-1e45-71e2-8686-83184958e2c9'",
            "UPDATE sessions SET process_identity_json=json_set(process_identity_json,'$.pid',9999,'$.process_group_id',9999)",
            "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
             SELECT 'replacement',attempt_id,role,provider,2,config_revision,status,authority_generation,created_at,updated_at FROM role_generations WHERE id='g';
             UPDATE sessions SET role_generation_id='replacement'; UPDATE role_settings SET effective_generation_id='replacement'",
            "UPDATE role_settings SET effective_generation_id=NULL",
            "UPDATE role_generations SET status='replaced'",
            "UPDATE projects SET repository_path='/changed'",
            "UPDATE sessions SET launch_config_json=json_set(launch_config_json,'$.cwd','/changed')",
            "UPDATE hook_events SET payload_json=json_set(payload_json,'$.cwd','/changed') WHERE event_name='UserPromptSubmit'",
            "UPDATE hook_events SET payload_json=json_set(payload_json,'$.transcript_path','/changed') WHERE event_name='UserPromptSubmit'",
            "UPDATE attempts SET status='completed'",
            "UPDATE sessions SET status='recovery_required'",
            "UPDATE sessions SET status='exited',exit_json='{}'",
        ] {
            let session = ObservedSession::codex_capacity();
            let observations = session.read_capacity();
            assert_eq!(observations.len(), 1);
            session.execute(mutation);
            let before = session.business_rows();
            let revision = session.revision();
            session.store.record_codex_capacity(&observations[0].0, &observations[0].1, &live()).unwrap();
            assert!(session.capacity_items().is_empty(), "{mutation}");
            assert_eq!(session.scalar::<i64>("SELECT COUNT(*) FROM audit_events WHERE event_code='provider.codex_capacity_observed'"), 0);
            assert_eq!(session.business_rows(), before);
            assert_eq!(session.revision(), revision);
        }
    for event in [
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "SubagentStart",
        "SubagentStop",
        "Stop",
        "Interrupt",
        "SessionEnd",
        "SessionStart",
        "UserPromptSubmit",
    ] {
        let session = ObservedSession::codex_capacity();
        let observations = session.read_capacity();
        let payload = if matches!(event, "SessionEnd" | "SessionStart") {
            serde_json::json!({})
        } else {
            serde_json::json!({"turn_id":CAPACITY_TURN,
                    "transcript_path":session.root.join("sessions/day/turn.jsonl")})
        };
        session.capacity_hook(event, payload);
        let revision = session.revision();
        session
            .store
            .record_codex_capacity(&observations[0].0, &observations[0].1, &live())
            .unwrap();
        assert_eq!(session.revision(), revision, "{event}");
        assert!(session.capacity_items().is_empty(), "{event}");
    }
    let session = ObservedSession::codex_capacity();
    let observations = session.read_capacity();
    let mut mismatched_process: crate::domain::ProcessIdentity =
        serde_json::from_str(PROCESS).unwrap();
    mismatched_process.pid = 99;
    mismatched_process.process_group_id = 99;
    for processes in [
        ProcessSnapshot::Unavailable,
        ProcessSnapshot::Read(vec![]),
        ProcessSnapshot::Read(vec![LiveInvocation {
            session_id: "s".into(),
            owner: SessionOwner::RoleGeneration("g".into()),
            transcript_epoch: "old".into(),
            process_identity_json: PROCESS.into(),
        }]),
        ProcessSnapshot::Read(vec![LiveInvocation {
            session_id: "s".into(),
            owner: SessionOwner::RoleGeneration("other".into()),
            transcript_epoch: "e".into(),
            process_identity_json: PROCESS.into(),
        }]),
        // Equal ID text under the validation owner is a different process owner.
        ProcessSnapshot::Read(vec![LiveInvocation {
            session_id: "s".into(),
            owner: SessionOwner::ProviderValidationInvocation("g".into()),
            transcript_epoch: "e".into(),
            process_identity_json: PROCESS.into(),
        }]),
        ProcessSnapshot::Read(vec![LiveInvocation {
            session_id: "s".into(),
            owner: SessionOwner::RoleGeneration("g".into()),
            transcript_epoch: "e".into(),
            process_identity_json: serde_json::to_string(&mismatched_process).unwrap(),
        }]),
        ProcessSnapshot::Read(vec![LiveInvocation {
            session_id: "other".into(),
            owner: SessionOwner::RoleGeneration("g".into()),
            transcript_epoch: "e".into(),
            process_identity_json: PROCESS.into(),
        }]),
    ] {
        session
            .store
            .record_codex_capacity(&observations[0].0, &observations[0].1, &processes)
            .unwrap();
        assert!(session.capacity_items().is_empty());
        assert!(session
            .store
            .read_codex_capacity(&session.root.join("sessions"), &processes)
            .unwrap()
            .is_empty());
    }
}

#[test]
fn codex_capacity_selection_requires_admitted_explicit_current_turn() {
    let session = ObservedSession::codex_capacity();
    for tag in [
        "unknown",
        "quota_exceeded",
        "usage_not_included",
        "rate_limit",
    ] {
        session.write_capacity_failure(tag);
        assert!(session.read_capacity().is_empty(), "{tag}");
        assert_eq!(
            session.scalar::<i64>("SELECT COUNT(*) FROM provider_failure_holds"),
            0
        );
    }
    session.write_capacity_failure("server_overloaded");
    assert_eq!(session.read_capacity().len(), 1);
    for mutation in [
        "UPDATE sessions SET executable_version='codex-cli 0.159.2'",
        "UPDATE sessions SET executable_version='codex-cli 0.160.0'",
        "UPDATE sessions SET executable_version='unknown'",
        "UPDATE sessions SET launch_config_json=json_set(launch_config_json,'$.compatibility.synthetic_origin',json('true'))",
        "UPDATE sessions SET launch_config_json=json_remove(launch_config_json,'$.compatibility')",
        "UPDATE sessions SET launch_config_json=json_set(launch_config_json,'$.compatibility.effective_hash','wrong')",
        "UPDATE hook_events SET event_name='UntrustedNativeEvent' WHERE event_name='UserPromptSubmit'",
        "DELETE FROM hook_events WHERE event_name='SessionStart'",
    ] {
        // Selection only reads. Roll back each invalid input to the admitted session.
        session.execute("SAVEPOINT selection");
        session.execute(mutation);
        assert!(session.read_capacity().is_empty(), "{mutation}");
        session.execute("ROLLBACK TO selection; RELEASE selection");
    }
    assert_eq!(session.read_capacity().len(), 1);
    for turn in [
        serde_json::Value::Null,
        serde_json::json!(""),
        serde_json::json!(4),
        serde_json::json!("wrong-turn"),
    ] {
        let session = ObservedSession::codex_capacity();
        session.capacity_hook(
            "UserPromptSubmit",
            serde_json::json!({"turn_id":turn,"prompt_id":CAPACITY_TURN,
                "transcript_path":session.root.join("sessions/day/turn.jsonl")}),
        );
        assert!(session.read_capacity().is_empty());
    }
    for event in ["Stop", "Interrupt", "SessionEnd"] {
        let session = ObservedSession::codex_capacity();
        session.capacity_hook(
            event,
            if event == "SessionEnd" {
                serde_json::json!({})
            } else {
                serde_json::json!({"turn_id":CAPACITY_TURN})
            },
        );
        assert!(
            session.read_capacity().is_empty(),
            "{event} before snapshot"
        );
    }
}

#[test]
fn codex_capacity_projection_retires_current_binding_without_new_audits() {
    // Commit revalidation covers all ten events through the same candidate query.
    // Check each distinct way an already published observation becomes stale.
    for event in [
        "UserPromptSubmit",
        "SessionStart",
        "SessionEnd",
        "Stop",
        "PermissionRequest",
    ] {
        let session = ObservedSession::codex_capacity();
        session.execute("UPDATE sessions SET launch_state='started';");
        let observations = session.read_capacity();
        session
            .store
            .record_codex_capacity(&observations[0].0, &observations[0].1, &live())
            .unwrap();
        assert_eq!(session.capacity_items().len(), 1);
        let binding =
            crate::workflow::failed_session_stop_binding(&session.store.lock().unwrap(), "s")
                .unwrap()
                .unwrap();
        session.capacity_hook(event, if matches!(event, "SessionStart" | "SessionEnd") { serde_json::json!({}) }
                else { serde_json::json!({"turn_id":if event == "UserPromptSubmit" { "new-turn" } else { CAPACITY_TURN },
                    "transcript_path":session.root.join("sessions/day/turn.jsonl")}) });
        let revision = session.revision();
        assert!(session.capacity_items().is_empty(), "{event}");
        assert!(session.read_capacity().is_empty(), "{event}");
        assert!(
            session
                .store
                .reserve_failed_session_stop(&crate::domain::HumanCommand::StopFailedSession {
                    operation_id: format!("superseded-{event}"),
                    binding,
                })
                .is_err(),
            "{event}"
        );
        assert_eq!(session.revision(), revision);
        assert_eq!(session.scalar::<i64>("SELECT COUNT(*) FROM audit_events WHERE event_code='provider.codex_capacity_observed'"), 1);
    }
    for mutation in ["UPDATE sessions SET status='exited',exit_json='{}'", "UPDATE sessions SET status='recovery_required'",
            "UPDATE sessions SET transcript_epoch='new'", "UPDATE role_generations SET status='replaced'",
            "UPDATE audit_events SET actor_kind='hook' WHERE event_code='provider.codex_capacity_observed'",
            "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
             VALUES('new-attempt','t','context','implementation','base',1,'running','2999-01-01','2999-01-01')"]
        {
            let session = ObservedSession::codex_capacity();
            let observations = session.read_capacity();
            session.store.record_codex_capacity(&observations[0].0, &observations[0].1, &live()).unwrap();
            session.execute(mutation);
            let revision = session.revision();
            assert!(session.capacity_items().is_empty(), "{mutation}");
            assert!(session.read_capacity().is_empty());
            assert_eq!(session.revision(), revision);
        }
}

#[test]
fn codex_capacity_fifo_does_not_starve_later_candidate_or_h3() {
    use std::os::unix::ffi::OsStrExt;
    let mut session = ObservedSession::codex_capacity();
    let fifo = session.root.join("sessions/day/fifo");
    let fifo_name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // mkfifo receives a live NUL-terminated path; no writer ever opens it.
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    session.execute("INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
            transcript_epoch,native_session_id,process_identity_json,created_at,updated_at)
            SELECT 's-bad',role_generation_id,provider,status,launch_config_json,executable_version,
                transcript_epoch,native_session_id,process_identity_json,created_at,updated_at FROM sessions WHERE id='s'");
    let mut context = session.store.role_context("capacity-token").unwrap();
    context.session_id = "s-bad".into();
    for event in ["SessionStart", "UserPromptSubmit"] {
        session.store.save_hook_event(&context, &HookEnvelope { provider: context.provider,
                payload: serde_json::json!({"hook_event_name":event,"session_id":CAPACITY_NATIVE,"cwd":session.root,
                    "turn_id":CAPACITY_TURN,"transcript_path":fifo}) },
                &RolePeerProvenance { peer_pid:4242, peer_process_group_id:4242, peer_start_marker:"peer".into(),
                    managed_root_pid:4242, managed_root_start_marker:"root".into(), state:"managed_process_group_untrusted_payload".into() }).unwrap();
    }
    let processes = ProcessSnapshot::Read(
        ["s-bad", "s"]
            .into_iter()
            .map(|id| LiveInvocation {
                session_id: id.into(),
                owner: SessionOwner::RoleGeneration("g".into()),
                transcript_epoch: "e".into(),
                process_identity_json: PROCESS.into(),
            })
            .collect(),
    );
    session.base = Utc::now();
    let observed = session
        .store
        .read_codex_capacity(&session.root.join("sessions"), &processes)
        .unwrap();
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].0.binding.session_id, "s");
    session
        .store
        .record_codex_capacity(&observed[0].0, &observed[0].1, &processes)
        .unwrap();
    let before = session.business_rows();
    session.observe(1_000, &processes, true);
    session.observe(601_000, &processes, false);
    session.observe(602_000, &processes, false);
    assert!(
        session.scalar::<i64>(
            "SELECT COUNT(*) FROM attention_observations WHERE kind='quiet_turn' AND state='open'"
        ) > 0
    );
    assert_eq!(session.business_rows(), before);
    assert_eq!(session.capacity_items().len(), 1);
}

#[test]
fn codex_capacity_projection_uses_entity_index_beyond_display_windows() {
    let session = ObservedSession::codex_capacity();
    let observed = session.read_capacity();
    session
        .store
        .record_codex_capacity(&observed[0].0, &observed[0].1, &live())
        .unwrap();
    session.execute("WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n<205)
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
            SELECT 'history-'||n,'g','codex','exited','{}','fixture','old','2999-01-01','2999-01-01' FROM numbers;
            WITH RECURSIVE numbers(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM numbers WHERE n<505)
            INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
            SELECT 'noise-'||n,'noise','service','unrelated','session','unrelated','{}','2999-01-01' FROM numbers;");
    let revision = session.revision();
    let state = crate::workflow::state(&session.store).unwrap();
    assert!(state
        .attention
        .iter()
        .any(|item| item.id.starts_with("codex_capacity:")));
    assert!(state.active_sessions.iter().any(|value| value["id"] == "s"
        && value["role_generation_id"] == "g"
        && value["attempt_id"] == "a"
        && value["status"] == "running"));
    assert_eq!(session.revision(), revision);
    let connection = session.store.lock().unwrap();
    let plan = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {CODEX_CAPACITY_AUDITS_SQL}"))
        .unwrap()
        .query_map(params!["s"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join(" ");
    assert!(
        plan.contains("SEARCH audit_events USING INDEX audit_events_entity"),
        "{plan}"
    );
    assert!(!plan.contains("SCAN audit_events"), "{plan}");
}

#[test]
fn dismissed_native_prompt_still_suppresses_raw_wait_observations() {
    let session = ObservedSession::new("dismissed-native-wait");
    session.hook("start", "SessionStart", "{}", 0);
    session.hook(
        "notice",
        "Notification",
        r#"{"notification_type":"agent_needs_input"}"#,
        1_000,
    );
    session.observe(5_000, &live(), true);
    let projected = crate::workflow::state(&session.store).unwrap();
    let binding =
        serde_json::from_value(projected.active_sessions[0]["native_prompt"]["dismissal"].clone())
            .unwrap();
    crate::workflow::execute(
        &session.store,
        &crate::domain::HumanCommand::DismissNativePrompt {
            operation_id: "dismiss".into(),
            binding,
        },
    )
    .unwrap();
    let revision = session.revision();
    session.observe(31_000, &live(), false);
    session.observe(33_000, &live(), false);
    assert_eq!(session.state("process_without_accepted_turn"), "none");
    assert_eq!(session.revision(), revision);
    assert!(
        crate::workflow::native_prompt(&session.store.lock().unwrap(), "s")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        crate::workflow::state(&session.store)
            .unwrap()
            .active_sessions[0]["native_prompt"]["dismissed"],
        true
    );
    assert_eq!(
        session.scalar::<String>("SELECT readiness_state FROM sessions WHERE id='s'"),
        "busy"
    );
}

#[test]
fn an_unaccepted_live_invocation_opens_on_two_spaced_checks_and_ends_on_its_acceptance() {
    let session = ObservedSession::new("unaccepted");
    let kind = "process_without_accepted_turn";
    // Without its own trusted start, absent acceptance proves nothing.
    session.observe(5_000, &live(), true);
    assert_eq!(session.state(kind), "none");
    session.hook("start", "SessionStart", "{}", 0);
    session.observe(10_000, &live(), false);
    assert_eq!(session.state(kind), "candidate:0:0:-");
    let quiet = session.revision();
    // An unreadable process table discards the candidate; it confirms nothing.
    session.observe(31_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "none");
    session.observe(32_000, &live(), false);
    assert_eq!(session.state(kind), "candidate:1:0:-");
    // A second check needs a later, distinct time at least a second on.
    session.observe(32_500, &live(), false);
    session.observe(31_500, &live(), false);
    assert_eq!(session.state(kind), "candidate:1:0:-");
    assert_eq!(
        session.revision(),
        quiet,
        "candidate bookkeeping moved the cursor"
    );
    session.observe(32_500, &live(), false);
    assert_eq!(session.state(kind), "open:2:0:-");
    assert!(session.revision() > quiet);
    // Keyboard control suppresses classification; it is not acceptance.
    session.execute(&format!(
        "INSERT INTO input_leases(session_id,lease_id_hash,owner_kind,owner_id,role_generation_id,
                 process_identity_json,expires_at,revoked_at,created_at,updated_at)
               VALUES('s','hash','human','person','g','{PROCESS}','2999-01-01T00:00:00Z',NULL,
                 '2026-03-01T00:00:00Z','2026-03-01T00:00:00Z');"
    ));
    let gated = session.revision();
    session.observe(36_000, &live(), false);
    assert_eq!(session.state(kind), "open:2:0:-");
    assert_eq!(session.revision(), gated);
    session.execute("DELETE FROM input_leases;");
    // Unknown inventory keeps the open record, marked uncertain.
    session.observe(37_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:2:1:-");
    session.hook("accepted", "UserPromptSubmit", r#"{"prompt":"go"}"#, 38_000);
    session.observe(39_000, &live(), false);
    assert_eq!(session.state(kind), "resolved:2:0:turn_accepted");
    assert_eq!(
        session
            .store
            .lock()
            .unwrap()
            .query_row(
                "SELECT group_concat(event_code) FROM (SELECT event_code FROM audit_events
                       WHERE entity_kind='attention_observation' ORDER BY rowid)",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "attention.observation.opened,attention.observation.resolved"
    );
    // Classification never touched the work it describes.
    assert_eq!(
            session
                .store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT t.attention||':'||t.version||':'||a.status||':'||s.status||':'||s.readiness_state
                     FROM tasks t JOIN attempts a ON a.task_id=t.id
                     JOIN role_generations rg ON rg.attempt_id=a.id JOIN sessions s ON s.role_generation_id=rg.id",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            "none:1:running:running:busy"
        );
}

#[test]
fn a_quiet_turn_starts_its_own_clock_and_ends_on_activity() {
    let session = ObservedSession::new("quiet");
    let kind = "quiet_turn";
    session.hook("start", "SessionStart", "{}", -1_200_000);
    session.hook(
        "accepted",
        "UserPromptSubmit",
        r#"{"prompt":"go"}"#,
        -660_000,
    );
    session.execute("UPDATE sessions SET transcript_last_sequence=7;");
    // The old session timestamp is not quiet history; the first look starts the clock.
    session.observe(0, &live(), true);
    assert_eq!(session.state(kind), "candidate:0:0:-");
    session.observe(299_000, &live(), false);
    assert_eq!(session.state(kind), "candidate:0:0:-");
    // A restart forgets the candidate, so its quiet time starts over.
    session.observe(299_500, &live(), true);
    session.observe(300_000, &live(), false);
    assert_eq!(session.state(kind), "candidate:0:0:-");
    session.observe(599_500, &live(), false);
    assert_eq!(session.state(kind), "candidate:1:0:-");
    session.observe(600_500, &live(), false);
    assert_eq!(session.state(kind), "open:2:0:-");
    let opened = session.revision();
    // Lost capture keeps the last confirmed evidence, marked uncertain.
    session.execute("UPDATE sessions SET capture_state='failed';");
    session.observe(601_500, &live(), false);
    assert_eq!(session.state(kind), "open:2:1:-");
    assert!(session.revision() > opened);
    session.execute("UPDATE sessions SET capture_state='capturing';");
    session.observe(602_500, &live(), false);
    assert_eq!(session.state(kind), "open:2:0:-");
    session.execute(&format!("UPDATE sessions SET transcript_last_sequence=8;
            INSERT INTO input_leases(session_id,lease_id_hash,owner_kind,owner_id,role_generation_id,
                process_identity_json,expires_at,created_at,updated_at)
            VALUES('s','quiet-control','human','person','g','{PROCESS}','2999-01-01T00:00:00Z',
                '2026-03-01T00:10:03Z','2026-03-01T00:10:03Z');"));
    session.observe(603_500, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:2:1:-");
    let before = session.business_rows();
    session.observe(604_500, &live(), false);
    assert_eq!(session.state(kind), "resolved:2:0:activity_resumed");
    assert_eq!(session.business_rows(), before);
}

#[test]
fn observation_identity_survives_reopen_and_retirement_has_no_workflow_effects() {
    let session = ObservedSession::new("identity");
    session.hook("start", "SessionStart", "{}", 0);
    let before = session.business_rows();
    session.observe(30_000, &live(), true);
    session.observe(31_000, &live(), false);
    let id: String = session.scalar("SELECT id FROM attention_observations WHERE state='open'");
    let revision = session.revision();
    session.observe(32_000, &live(), false);
    assert_eq!(session.revision(), revision);
    assert_eq!(session.business_rows(), before);
    let reopened = Store::open(&session.root.join("state.sqlite3")).unwrap();
    reopened
        .observe_attention(session.at(33_000), &ProcessSnapshot::Unavailable, true)
        .unwrap();
    assert_eq!(
        session.scalar::<String>("SELECT id FROM attention_observations WHERE state='open'"),
        id
    );
    assert_eq!(session.state("process_without_accepted_turn"), "open:2:1:-");
    session
        .execute("UPDATE tasks SET lifecycle='cancelled'; UPDATE attempts SET status='cancelled';");
    session.observe(34_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(
        session.state("process_without_accepted_turn"),
        "resolved:2:0:attempt_retired"
    );
    session
        .execute("UPDATE tasks SET lifecycle='in_progress'; UPDATE attempts SET status='running';");
    session.observe(35_000, &live(), false);
    session.observe(36_000, &live(), false);
    assert_eq!(
        session.scalar::<String>("SELECT id FROM attention_observations WHERE state='open'"),
        id
    );
    session.execute("UPDATE sessions SET transcript_epoch='replacement';");
    session.observe(37_000, &live(), false);
    assert_eq!(session.scalar::<String>("SELECT resolution_reason FROM attention_observations WHERE id=(SELECT id FROM attention_observations WHERE entity_key='s:e')"), "invocation_replaced");
}

#[test]
fn quiet_candidates_require_uninterrupted_capture_activity_and_person_gates() {
    let session = ObservedSession::new("quiet-gates");
    let kind = "quiet_turn";
    session.hook("start", "SessionStart", "{}", -1_000_000);
    session.hook(
        "accepted",
        "UserPromptSubmit",
        r#"{"prompt_id":"turn"}"#,
        -700_000,
    );
    session.observe(0, &live(), true);
    session.observe(300_000, &live(), false);
    session.permission();
    session.observe(301_000, &live(), false);
    assert_eq!(session.state(kind), "none");
    session.execute("UPDATE permission_requests SET state='expired';");
    session.observe(302_000, &live(), false);
    session.observe(602_000, &live(), false);
    session.observe(602_500, &ProcessSnapshot::Read(vec![]), false);
    assert_eq!(
        session.state(kind),
        "none",
        "an unattached process is unknown"
    );
    session.observe(603_000, &live(), false);
    session.execute("UPDATE sessions SET transcript_last_sequence=1;");
    session.observe(903_000, &live(), false);
    assert_eq!(session.state(kind), "candidate:0:0:-");
    session.observe(1_203_000, &live(), false);
    session.observe(1_204_000, &live(), false);
    assert_eq!(session.state(kind), "open:2:0:-");
    session.hook("stop", "Stop", r#"{"prompt_id":"turn"}"#, 1_205_000);
    session.observe(1_206_000, &live(), false);
    assert_eq!(session.state(kind), "resolved:2:0:turn_completed");
}

#[test]
fn a_failed_observation_transaction_rolls_back_classification_only() {
    let session = ObservedSession::new("rollback");
    session.hook("start", "SessionStart", "{}", 0);
    session.observe(30_000, &live(), true);
    session.execute("INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,
            created_at,written_at,delivery_session_id,delivery_transcript_epoch)
            VALUES('guidance','a','g','private','written_awaiting_submit','2026-03-01T00:00:00Z',
                '2026-03-01T00:00:00Z','s','e');
            CREATE TRIGGER fail_guidance_observation BEFORE INSERT ON attention_observations
            WHEN NEW.kind='guidance_unaccepted' BEGIN SELECT RAISE(ABORT,'observation write fault'); END;");
    let before = session.business_rows();
    let revision = session.revision();
    let error = session
        .store
        .observe_attention(session.at(31_000), &live(), false)
        .unwrap_err();
    assert!(
        error.to_string().contains("observation write fault"),
        "{error}"
    );
    assert_eq!(
        session.state("process_without_accepted_turn"),
        "candidate:1:0:-"
    );
    assert_eq!(session.state("guidance_unaccepted"), "none");
    assert_eq!(session.business_rows(), before);
    assert_eq!(session.revision(), revision);
    assert_eq!(
        session.scalar::<i64>(
            "SELECT COUNT(*) FROM audit_events WHERE entity_kind='attention_observation'"
        ),
        0
    );
}

#[test]
fn no_session_requires_complete_effective_inventory_and_a_session_required_decision() {
    let session = ObservedSession::new("no-session");
    let kind = "attempt_without_live_session";
    let classify = |milliseconds, processes: &ProcessSnapshot, required| {
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        let pass = ObservationPass {
            transaction: &transaction,
            now: session.at(milliseconds),
            now_text: session.at(milliseconds).to_rfc3339(),
            processes,
        };
        let (subject, finding) = pass.attempt_without_live_session("a", required).unwrap();
        pass.advance(subject, finding).unwrap();
        transaction.commit().unwrap();
    };
    classify(0, &ProcessSnapshot::Read(vec![]), true);
    assert_eq!(
        session.state(kind),
        "none",
        "missing handle alone is unknown"
    );
    session.execute("UPDATE sessions SET status='exited',exit_json='{}';");
    classify(0, &ProcessSnapshot::Read(vec![]), true);
    classify(60_000, &ProcessSnapshot::Read(vec![]), true);
    classify(60_500, &ProcessSnapshot::Unavailable, true);
    assert_eq!(session.state(kind), "none");
    classify(61_000, &ProcessSnapshot::Read(vec![]), true);
    classify(121_000, &ProcessSnapshot::Read(vec![]), true);
    classify(122_000, &ProcessSnapshot::Read(vec![]), true);
    assert_eq!(session.state(kind), "open:2:0:-");
    classify(123_000, &live(), true);
    assert_eq!(session.state(kind), "resolved:2:0:effective_session_live");
    classify(124_000, &ProcessSnapshot::Read(vec![]), false);
    assert_eq!(session.state(kind), "resolved:2:0:effective_session_live");
}

#[test]
fn no_session_helper_uses_only_the_four_reviewed_manager_waits() {
    let session = ObservedSession::new("manager-waits");
    {
        let connection = session.store.lock().unwrap();
        connection.execute("INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
                detected_json,workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
                VALUES('p','ready','fixture','compatible','{}',?1,?2,?3,?4,'2026-01-01T00:00:00Z')",
                params![crate::trip::WORKFLOW_ID, crate::trip::PACKAGE_VERSION, crate::trip::source_hash(), crate::trip::overlay_hash()]).unwrap();
        connection.execute("UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0",
                params![crate::trip::WORKFLOW_ID, crate::workflow_resources::workflow_hash()]).unwrap();
    }
    session.execute(
        "UPDATE role_generations SET role='manager'; UPDATE role_settings SET role='manager';",
    );
    let required = || {
        crate::coordinator::attempts_waiting_on_manager_turn(
            &session.store.lock().unwrap(),
            &session.store.compatibility_bundles,
        )
        .unwrap()
        .contains("a")
    };
    for (phase, plan_hash, candidate_hash) in [
        ("planning", None, None),
        ("planning", Some("plan"), None),
        ("implementation", Some("plan"), Some("candidate")),
        ("manager_handoff", Some("plan"), Some("candidate")),
    ] {
        session
            .store
            .lock()
            .unwrap()
            .execute(
                "UPDATE attempts SET phase=?1,plan_hash=?2,candidate_hash=?3",
                params![phase, plan_hash, candidate_hash],
            )
            .unwrap();
        assert!(required(), "{phase} must use the reviewed manager wait");
    }
    session.execute("UPDATE tasks SET attention='paused';");
    assert!(
        !required(),
        "a persisted hold is not a missing-session wait"
    );
    session.execute("UPDATE tasks SET attention='none'; UPDATE sessions SET status='exited',exit_json='{}'; UPDATE role_generations SET status='exited';");
    assert!(
        !required(),
        "dispatching a manager is outside the reviewed set"
    );
}

#[test]
fn guidance_requires_its_delivery_and_exit_or_an_unrelated_prompt_never_clears_it() {
    let session = ObservedSession::new("guidance");
    let kind = "guidance_unaccepted";
    session.execute("INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,
            created_at,written_at,delivery_session_id,delivery_transcript_epoch)
            VALUES('guidance','a','g','private body','written_awaiting_submit','2026-03-01T00:00:00Z',
            '2026-03-01T00:00:00Z','s','e');");
    session.observe(29_999, &ProcessSnapshot::Unavailable, true);
    assert_eq!(session.state(kind), "candidate:0:0:-");
    session.observe(30_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:1:0:-");
    session.hook("start", "SessionStart", "{}", 31_000);
    session.hook(
        "unrelated",
        "UserPromptSubmit",
        r#"{"prompt":"another instruction"}"#,
        32_000,
    );
    assert_eq!(session.scalar::<i64>(
        "SELECT COUNT(*) FROM guidance_messages WHERE submitted_at IS NOT NULL OR state='acknowledged'"),0);
    session.execute("UPDATE sessions SET status='exited',exit_json='{}';");
    session.observe(33_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:1:0:-");
    session.execute("UPDATE guidance_messages SET state='delivery_unknown';");
    session.observe(33_500, &ProcessSnapshot::Unavailable, false);
    assert_eq!(
        session.state(kind),
        "open:1:1:-",
        "uncertain delivery is not disposition"
    );
    session.execute("UPDATE guidance_messages SET state='written_awaiting_submit';");
    assert!(!session
        .scalar::<String>(
            "SELECT evidence_json FROM attention_observations WHERE kind='guidance_unaccepted'"
        )
        .contains("private body"));
    session.execute("UPDATE guidance_messages SET state='submitted';");
    session.observe(34_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "resolved:1:0:guidance_submitted");

    // Submission settles the missing-prompt observation. The delivery
    // remains actionable until acknowledged, even outside the first page.
    session.execute(
        "WITH RECURSIVE n(v) AS (VALUES(1) UNION ALL SELECT v+1 FROM n WHERE v<200)
         INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
         SELECT 'new-'||v,'a','g','queued','queued','2026-03-02' FROM n;
         INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
         VALUES('past','a','g','done','acknowledged','2026-03-03');",
    );
    let (snapshot, counts) = crate::workflow::state_with_chat(&session.store, None).unwrap();
    assert_eq!(counts["a"]["active"], 201);
    assert_eq!(counts["a"]["completed"], 1);
    assert_eq!(snapshot.guidance.len(), 200);
    let read = |kind: &str, cursor| {
        crate::workflow::evidence_page(
            &session.store,
            "boot",
            crate::domain::EvidencePageRequest {
                kind: kind.into(),
                revision: snapshot.revision.clone(),
                project_id: "p".into(),
                task_id: Some("t".into()),
                attempt_id: Some("a".into()),
                cursor,
            },
        )
    };
    let paired = crate::server::desktop::paired_state(
        "boot",
        crate::workflow::state_with_chat(&session.store, None).unwrap(),
    )
    .unwrap();
    let after_visible = paired["guidance_counts"]["a"]["active_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let hidden = read("active", Some(after_visible.clone())).unwrap();
    assert_eq!(hidden["rows"].as_array().unwrap().len(), 1);
    assert_eq!(hidden["rows"][0]["id"], "guidance");
    assert_eq!(hidden["remaining"], 0);
    assert!(read("completed", Some(after_visible.clone())).is_err());
    let first = read("active", None).unwrap();
    let boundary = first["next_cursor"].as_str().unwrap().to_owned();
    assert_eq!(first["remaining"], 161);
    assert!(read("completed", Some(boundary.clone())).is_err());
    assert_eq!(read("completed", None).unwrap()["rows"][0]["id"], "past");
    let mut page = first;
    for _ in 0..5 {
        let cursor = page["next_cursor"].as_str().unwrap().to_owned();
        page = read("active", Some(cursor)).unwrap();
    }
    assert_eq!(page["remaining"], 0);
    assert_eq!(page["rows"][0]["id"], "guidance");
    assert_eq!(page["rows"][0]["state"], "submitted");
    assert_eq!(page["rows"][0]["delivery_session_id"], "s");
    session.execute("UPDATE guidance_messages SET state='cancelled' WHERE id='new-1';");
    assert!(read("active", Some(boundary)).is_err());
    assert!(read("active", Some(after_visible)).is_err());

    // One editable Manager message is beyond the compact snapshot. Reload
    // its exact revision after editing before allowing cancellation.
    let manager = ObservedSession::new("overflow-manager");
    manager.execute(
        "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
             status,authority_generation,created_at,updated_at)
           VALUES('mg','a','manager','codex',1,1,'running','mf','2026-01-01','2026-01-01');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
             executable_version,transcript_epoch,readiness_state,created_at,updated_at)
           VALUES('ms','mg','codex','running','{}','fixture','me','busy','2026-01-01','2026-01-01');
         INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
           VALUES('old','a','mg','original','queued','awaiting_supported_idle_boundary','2026-01-01');
         WITH RECURSIVE n(v) AS (VALUES(1) UNION ALL SELECT v+1 FROM n WHERE v<200)
         INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
           SELECT 'later-'||v,'a','g','pending','submitted','2026-01-02' FROM n;",
    );
    let hidden_message = || {
        let snapshot = crate::workflow::state_with_chat(&manager.store, None).unwrap();
        let revision = snapshot.0.revision.clone();
        let version = snapshot
            .0
            .tasks
            .iter()
            .find(|t| t.id == "t")
            .unwrap()
            .version;
        assert_eq!(snapshot.0.guidance.len(), 200);
        assert!(!snapshot.0.guidance.iter().any(|row| row["id"] == "old"));
        let paired = crate::server::desktop::paired_state("boot", snapshot).unwrap();
        let page = crate::workflow::evidence_page(
            &manager.store,
            "boot",
            crate::domain::EvidencePageRequest {
                kind: "active".into(),
                revision,
                project_id: "p".into(),
                task_id: Some("t".into()),
                attempt_id: Some("a".into()),
                cursor: Some(
                    paired["guidance_counts"]["a"]["active_cursor"]
                        .as_str()
                        .unwrap()
                        .into(),
                ),
            },
        )
        .unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 1);
        assert_eq!(page["rows"][0]["id"], "old");
        assert_eq!(page["rows"][0]["state"], "queued");
        (
            version,
            page["rows"][0]["message_revision"].as_i64().unwrap(),
        )
    };
    let (version, revision) = hidden_message();
    assert_eq!(revision, 1);
    crate::workflow::execute(
        &manager.store,
        &crate::domain::HumanCommand::EditGuidance {
            operation_id: "edit".into(),
            task_id: "t".into(),
            guidance_id: "old".into(),
            expected_revision: revision,
            expected_version: version,
            body: "revised".into(),
        },
    )
    .unwrap();
    let (version, revision) = hidden_message();
    assert_eq!(revision, 2);
    crate::workflow::execute(
        &manager.store,
        &crate::domain::HumanCommand::CancelGuidance {
            operation_id: "cancel".into(),
            task_id: "t".into(),
            guidance_id: "old".into(),
            expected_revision: revision,
            expected_version: version,
        },
    )
    .unwrap();
    manager.execute("UPDATE sessions SET readiness_state='idle_candidate' WHERE id='ms'");
    let roles = crate::roles::RoleService::new(
        manager.store.clone(),
        crate::supervisor::Supervisor::new(manager.store.clone(), manager.root.join("transcripts")),
    );
    assert!(roles.deliver_next_for_session("ms").unwrap().is_none());
    assert_eq!(
        manager.scalar::<i64>(
            "SELECT count(*) FROM guidance_messages WHERE id='old'
        AND state='cancelled' AND message_revision=3 AND delivery_session_id IS NULL
        AND submitted_digest IS NULL AND body='revised'"
        ),
        1
    );
}

#[test]
fn permission_observes_only_a_residual_native_unresolved_request_and_never_answers_it() {
    let session = ObservedSession::new("permission");
    let kind = "permission_on_exited_session";
    session.permission();
    session.observe(0, &ProcessSnapshot::Unavailable, true);
    assert_eq!(session.state(kind), "none");
    session.execute("UPDATE sessions SET status='exited';");
    session.observe(1_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(
        session.state(kind),
        "none",
        "status alone is not matched exit evidence"
    );
    session.execute("UPDATE sessions SET exit_json='{}';");
    let before = session.business_rows();
    session.observe(2_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:1:0:-");
    assert_eq!(session.business_rows(), before);
    session.execute("UPDATE permission_requests SET state='expired';");
    session.observe(3_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "resolved:1:0:request_settled");
}

#[test]
fn resume_contradiction_requires_exact_supersession_and_keeps_independent_holds() {
    let session = ObservedSession::new("resume");
    let kind = "resume_failure_after_acceptance";
    session.execute(r#"UPDATE tasks SET attention='resume_failed'; UPDATE attempts SET status='needs_input';
            UPDATE sessions SET resume_count=1,capability_key='key';
            INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,prior_transcript_epoch,
                launch_config_json,capability_key,capability_identity_json,state,hook_event_boundary_rowid,created_at,updated_at)
            VALUES('resume','s',1,'e','prior','{}','key','{}','running',
                (SELECT COALESCE(MAX(rowid),0) FROM hook_events WHERE session_id='s'),'2026-03-01T00:00:00Z','2026-03-01T00:00:00Z');
            INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('rejection','rejection','service','session.resume.rejected','session','s',
                '{"attempt_id":"a","role":"implementer","lane_id":"default","role_generation_id":"g","transcript_epoch":"prior","resume_count":0}',
                '2026-02-28T23:59:00Z');"#);
    session.hook("start", "SessionStart", "{}", 0);
    session.hook("accepted", "UserPromptSubmit", "{}", 1_000);
    session.observe(2_000, &ProcessSnapshot::Unavailable, true);
    assert_eq!(
        session.state(kind),
        "none",
        "a submit alone is not supersession"
    );
    session.execute(r#"INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('reconciled','reconciled','hook','session.resume.turn_reconciled','session','s',
            '{"role_generation_id":"g","transcript_epoch":"e","resume_invocation_id":"resume","superseding_hook_event_id":"accepted","rejection_event_ids":["rejection"]}',
            '2026-03-01T00:00:01Z');"#);
    session.hook("gated-failure", "StopFailure", "{}", 2_500);
    session.execute("INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,
            transcript_epoch,accepted_hook_event_id,failure_hook_event_id,failure_kind,attribution,created_at,state)
            VALUES('candidate-hold','a','g','s','e','accepted','gated-failure','authentication_failed',
                'arrival_order','2026-03-01T00:00:02.500Z','active');");
    let before = session.business_rows();
    session.observe(3_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(
        session.state(kind),
        "none",
        "an H4 hold suppresses a candidate"
    );
    assert_eq!(session.business_rows(), before);
    session.execute("UPDATE provider_failure_holds SET state='human_released',resolved_at='2026-03-01T00:00:03.500Z',
                resolution_kind='human_release',resolution_ref='fixture-release' WHERE id='candidate-hold';
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                VALUES('g-manager','a','manager','claude',1,1,'running','f','2026-03-01T00:00:00Z','2026-03-01T00:00:00Z');
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                VALUES('s-manager','g-manager','claude','exited','{}','fixture','manager-epoch','2026-03-01T00:00:00Z','2026-03-01T00:00:00Z');
            INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,payload_json,peer_pid,peer_process_group_id,
                peer_start_marker,provenance_state,received_at) VALUES('manager-failure','s-manager','g-manager','claude','StopFailure',
                '{}',42,42,'peer','managed_process_group_untrusted_payload','2026-03-01T00:00:03.500Z');
            INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,transcript_epoch,
                failure_hook_event_id,failure_kind,attribution,created_at,state)
                VALUES('unrelated-hold','a','g-manager','s-manager','manager-epoch','manager-failure','authentication_failed',
                    'startup_invocation','2026-03-01T00:00:03.500Z','active');");
    let before = session.business_rows();
    session.observe(4_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "candidate:1:0:-");
    session.observe(5_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:2:0:-");
    assert_eq!(session.business_rows(), before);
    session.hook("standing-failure", "StopFailure", "{}", 5_500);
    session.execute("INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,transcript_epoch,
            accepted_hook_event_id,failure_hook_event_id,failure_kind,attribution,created_at,state)
            VALUES('standing-hold','a','g','s','e','accepted','standing-failure','authentication_failed','arrival_order',
                '2026-03-01T00:00:05.500Z','active');");
    let before = session.business_rows();
    session.observe(6_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "resolved:2:0:provider_failure_hold");
    assert_eq!(session.business_rows(), before);
    let projected = crate::workflow::state(&session.store).unwrap();
    assert!(projected
        .attention
        .iter()
        .any(|item| item.id == "provider_failure_hold:standing-hold"));
    assert!(!projected
        .attention
        .iter()
        .any(|item| item.reason.contains("nothing else explains the hold")));
    session.execute("UPDATE provider_failure_holds SET state='human_released',resolved_at='2026-03-01T00:00:06.500Z',
            resolution_kind='human_release',resolution_ref='fixture-release' WHERE id='standing-hold';");
    session.observe(7_000, &ProcessSnapshot::Unavailable, false);
    session.observe(8_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:2:0:-");
    session.execute("INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at)
            VALUES('independent',NULL,'a','attention_required','{}','2026-03-01T00:00:09Z','2026-03-01T00:00:09Z');");
    session.observe(9_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "resolved:2:0:independent_hold");
}

#[test]
fn busy_exit_preserves_app_stop_intent_and_excludes_history_and_completed_turns() {
    let session = ObservedSession::new("busy-exit");
    let kind = "busy_after_exit";
    session.hook("start", "SessionStart", "{}", 0);
    session.hook("accepted", "UserPromptSubmit", "{}", 1_000);
    session.execute("UPDATE sessions SET status='exited',exit_json='{}';");
    session.observe(2_000, &ProcessSnapshot::Unavailable, true);
    assert_eq!(session.state(kind), "none");
    session.execute("UPDATE sessions SET status='interrupt_requested',interrupt_requested_at='2026-03-01T00:00:02Z';");
    assert!(session
        .store
        .update_session_exit(
            "s",
            "e",
            PROCESS,
            r#"{"app_stop_requested":false,"observed_at":"2026-03-01T00:00:03Z","exit_code":0}"#
        )
        .unwrap());
    assert_eq!(
        session
            .scalar::<i64>("SELECT json_extract(exit_json,'$.app_stop_requested') FROM sessions"),
        1
    );
    assert_eq!(
        session.scalar::<i64>("SELECT json_extract(exit_json,'$.exit_code') FROM sessions"),
        0
    );
    assert!(session
        .scalar::<Option<String>>("SELECT interrupt_requested_at FROM sessions")
        .is_none());
    session.observe(3_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "none");
    session.execute("UPDATE sessions SET status='running';");
    assert!(session
        .store
        .update_session_exit(
            "s",
            "e",
            PROCESS,
            r#"{"app_stop_requested":true,"observed_at":"2026-03-01T00:00:04Z","exit_code":1}"#
        )
        .unwrap());
    assert_eq!(
        session
            .scalar::<i64>("SELECT json_extract(exit_json,'$.app_stop_requested') FROM sessions"),
        0
    );
    session.observe(4_000, &ProcessSnapshot::Unavailable, false);
    session.observe(5_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "open:2:0:-");
    session.execute("INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,
            summary,evidence_json,metadata_json,created_at) VALUES('report','report','s','g','candidate_ready',
            'completed','[]','{}','2026-03-01T00:00:06Z');");
    session.observe(7_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state(kind), "resolved:2:0:report_recorded");
}

#[test]
fn recurring_episodes_reset_only_at_published_progress_in_source_order() {
    let session = ObservedSession::new("recurrence");
    let consume = |id: &str, milliseconds: i64| {
        let now = session.at(milliseconds).to_rfc3339();
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        transaction
            .execute(
                "INSERT OR IGNORE INTO role_results(id,operation_id,session_id,role_generation_id,
                outcome,summary,evidence_json,metadata_json,created_at,consumed_at)
                VALUES(?1,?1,'s','g','blocked','same wording','[]','{}',?2,?2)",
                params![id, now],
            )
            .unwrap();
        transaction
            .execute("UPDATE tasks SET attention='needs_input'", [])
            .unwrap();
        transaction
            .execute(
                "UPDATE attempts SET status='needs_input',updated_at=?1",
                params![now],
            )
            .unwrap();
        transaction.execute("INSERT OR IGNORE INTO audit_events(id,operation_id,actor_kind,event_code,
                entity_kind,entity_id,detail_json,created_at) VALUES(?1,?1,'service','attempt.attention.changed',
                'attempt','a',?2,?3)", params![format!("hold-{id}"), serde_json::json!({"attention":"needs_input",
                "reason":"role_blocked","result_id":id,"role_generation_id":"g"}).to_string(), now]).unwrap();
        count_blocking_episode(&transaction, id, &now).unwrap();
        transaction.commit().unwrap();
    };
    let count = || {
        session.scalar::<i64>(
            "SELECT recurrence_count FROM attention_observations WHERE kind='recurring_block'",
        )
    };
    consume("block-1", 0);
    assert_eq!(count(), 1);
    consume("block-1", 0);
    assert_eq!(count(), 1);
    session.observe(1_000, &ProcessSnapshot::Unavailable, true);
    assert_eq!(session.state("recurring_block"), "candidate:0:0:-");
    consume("block-2", 2_000);
    session.observe(3_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(session.state("recurring_block"), "open:0:0:-");
    let id: String =
        session.scalar("SELECT id FROM attention_observations WHERE kind='recurring_block'");
    consume("block-3", 4_000);
    assert_eq!(count(), 2);
    session.execute("UPDATE tasks SET attention='none'; UPDATE attempts SET status='running';");
    session.hook("start", "SessionStart", "{}", 5_000);
    session.hook("prompt", "UserPromptSubmit", "{}", 6_000);
    session.observe(7_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(
        count(),
        2,
        "Continue and a new prompt preserve episode history"
    );
    assert_eq!(session.state("recurring_block"), "resolved:0:0:block_ended");
    session.execute("INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,
            summary,evidence_json,metadata_json,created_at,consumed_at) VALUES('retired-progress','retired-progress',
            's','g','candidate_ready','retired','[]','{}','2026-03-01T00:00:08Z','2026-03-01T00:00:08Z');
            UPDATE role_generations SET status='replaced';");
    session.observe(9_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(count(), 2, "switch retirement completed no freeze");
    session.execute("UPDATE role_generations SET status='running';
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,
                metadata_json,created_at,consumed_at) VALUES('duplicate-progress','duplicate-progress','s','g',
                'candidate_ready','duplicate','[]','{}','2026-03-01T00:00:10Z','2026-03-01T00:00:10Z');
            INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                VALUES('duplicate-retirement','duplicate-retirement','service','role_result.superseded',
                'role_result','duplicate-progress','{}','2026-03-01T00:00:10Z');");
    session.observe(11_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(count(), 2);
    session.execute("INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
            VALUES('reused','a','candidate','base','same-content','{}',1,'2026-01-01T00:00:00Z');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,
                metadata_json,created_at,consumed_at) VALUES('published','published','s','g','candidate_ready',
                'published','[]','{}','2026-03-01T00:00:12Z','2026-03-01T00:00:12Z');
            INSERT INTO freeze_intents(id,attempt_id,kind,source_role_generation_id,state,result_snapshot_id,created_at,updated_at)
                VALUES('new-freeze','a','candidate','g','complete','reused','2026-03-01T00:00:12Z','2026-03-01T00:00:12Z');");
    consume("block-after-publication", 13_000);
    assert_eq!(
        count(),
        1,
        "an older publication resets before the later episode, not after it"
    );
    session.observe(14_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(count(), 1);
    assert_eq!(session.scalar::<String>("SELECT json_extract(reset_evidence_json,'$.freeze_intent_id') FROM attention_observations WHERE kind='recurring_block'"), "new-freeze");
    consume("second-after-publication", 15_000);
    session.observe(16_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(count(), 2);
    assert_eq!(
        session
            .scalar::<String>("SELECT id FROM attention_observations WHERE kind='recurring_block'"),
        id
    );
    session.execute("INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
            authority_generation,created_at,updated_at) VALUES('manager','a','manager','claude',1,1,'exited','f',
            '2026-03-01T00:00:17Z','2026-03-01T00:00:17Z');
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
            VALUES('manager-session','manager','claude','exited','{}','fixture','manager-epoch','2026-03-01T00:00:17Z','2026-03-01T00:00:17Z');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at,consumed_at)
            VALUES('other-role-progress','other-role-progress','manager-session','manager','plan_ready','published','[]','{}',
                '2026-03-01T00:00:17Z','2026-03-01T00:00:17Z');
            INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
            VALUES('manager-plan','a','plan','base','plan-content','{}',1,'2026-03-01T00:00:17Z');
            INSERT INTO freeze_intents(id,attempt_id,kind,source_role_generation_id,state,result_snapshot_id,created_at,updated_at)
            VALUES('manager-freeze','a','plan','manager','complete','manager-plan','2026-03-01T00:00:17Z','2026-03-01T00:00:17Z');");
    session.observe(18_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(
        count(),
        2,
        "another role's published progress does not reset this role"
    );
    session.execute(r#"INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
                evidence_json,metadata_json,created_at,consumed_at)
            VALUES('pending-before-freeze','pending-before-freeze','s','g','blocked','blocked','[]','{}',
                '2026-03-01T00:00:19Z','2026-03-01T00:00:19Z');
            INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('pending-hold-before','pending-hold-before','service','attempt.attention.changed','attempt','a',
                '{"attention":"needs_input","reason":"role_blocked","result_id":"pending-before-freeze","role_generation_id":"g"}',
                '2026-03-01T00:00:19Z');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,
                metadata_json,created_at,consumed_at)
            VALUES('pending-publication','pending-publication','s','g','candidate_ready','same content','[]','{}',
                '2026-03-01T00:00:22Z','2026-03-01T00:00:22Z');
            INSERT INTO freeze_intents(id,attempt_id,kind,source_role_generation_id,state,result_snapshot_id,created_at,updated_at)
            VALUES('pending-freeze','a','candidate','g','complete','reused','2026-03-01T00:00:22Z','2026-03-01T00:00:22Z');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,
                metadata_json,created_at,consumed_at)
            VALUES('pending-after-freeze','pending-after-freeze','s','g','blocked','blocked','[]','{}',
                '2026-03-01T00:00:23Z','2026-03-01T00:00:23Z');
            INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('pending-hold-after','pending-hold-after','service','attempt.attention.changed','attempt','a',
                '{"attention":"needs_input","reason":"role_blocked","result_id":"pending-after-freeze","role_generation_id":"g"}',
                '2026-03-01T00:00:23Z');
            UPDATE attempts SET status='needs_input',updated_at='2026-03-01T00:00:23Z' WHERE id='a';
            UPDATE tasks SET attention='needs_input';"#);
    let before = session.business_rows();
    session.observe(24_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(
        count(),
        1,
        "catch-up orders the publication between pending episodes"
    );
    assert_eq!(session.business_rows(), before);
    assert_eq!(session.scalar::<String>("SELECT last_counted_result_id FROM attention_observations WHERE kind='recurring_block'"), "pending-after-freeze");
    assert_eq!(session.scalar::<String>("SELECT json_extract(reset_evidence_json,'$.freeze_intent_id') FROM attention_observations WHERE kind='recurring_block'"), "pending-freeze");
    session.observe(24_500, &ProcessSnapshot::Unavailable, false);
    assert_eq!(count(), 1);
    consume("second-after-deferred-publication", 25_000);
    session.observe(26_000, &ProcessSnapshot::Unavailable, false);
    assert_eq!(count(), 2);
    session.execute(r#"INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
            VALUES('other-attempt','t','context','implementation','base',1,'running','2026-03-02T00:00:00Z','2026-03-02T00:00:00Z');
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,lane_id,created_at,updated_at)
            VALUES('lane-generation','other-attempt','implementer','claude',1,1,'running','f','other-lane','2026-03-02T00:00:00Z','2026-03-02T00:00:00Z');
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
            VALUES('lane-session','lane-generation','claude','exited','{}','fixture','lane-epoch','2026-03-02T00:00:00Z','2026-03-02T00:00:00Z');
            INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at,consumed_at)
            VALUES('retired-lane-result','retired-lane-result','lane-session','lane-generation','needs_input','retired','[]','{}','2026-03-02T00:00:01Z','2026-03-02T00:00:01Z'),
                ('lane-result','lane-result','lane-session','lane-generation','needs_input','same wording','[]','{}','2026-03-02T00:00:01Z','2026-03-02T00:00:01Z');
            UPDATE tasks SET attention='needs_input'; UPDATE attempts SET status='needs_input',updated_at='2026-03-02T00:00:01Z' WHERE id='other-attempt';
            INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
            VALUES('lane-hold','lane-hold','service','attempt.attention.changed','attempt','other-attempt',
                '{"attention":"needs_input","reason":"role_needs_input","result_id":"lane-result","role_generation_id":"lane-generation"}',
                '2026-03-02T00:00:01Z');"#);
    {
        let mut connection = session.store.lock().unwrap();
        let transaction = connection.transaction().unwrap();
        count_blocking_episode(&transaction, "lane-result", "2026-03-02T00:00:01Z").unwrap();
        transaction.commit().unwrap();
    }
    assert_eq!(
        session.scalar::<i64>(
            "SELECT recurrence_count FROM attention_observations WHERE attempt_id='a'"
        ),
        2
    );
    assert_eq!(session.scalar::<i64>("SELECT recurrence_count FROM attention_observations WHERE attempt_id='other-attempt' AND lane_id='other-lane' AND entity_key LIKE '%:needs_input'"), 1);
}
