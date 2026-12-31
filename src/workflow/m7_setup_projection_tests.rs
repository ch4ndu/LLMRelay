use super::{
    continuation_actions, missing_selection_observation, permanent_resume_rejection_is_current,
    selected_setup_capability, workspace_recovery_reason, AttentionSources,
};
use crate::domain::{AttentionTarget, ProjectDto, RoleKind, TaskDto};
use serde_json::{json, Value};

// Observe the shared projection before attention and workspace reduce it.
// Only the measured reads on this test thread collect intermediate sizes.
#[derive(Debug)]
struct SetupRead {
    admissions: usize,
    failures: usize,
    sessions: usize,
    definitions: usize,
    selections: usize,
    bytes: usize,
    active_sessions: usize,
    capability_bytes: usize,
    proof_bytes: usize,
    scope_bytes: usize,
    scopes: usize,
}

thread_local! {
    static SETUP_READS: std::cell::RefCell<Option<Vec<SetupRead>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn record_setup_read(state: &crate::domain::AppStateDto) {
    SETUP_READS.with_borrow_mut(|reads| {
        let Some(reads) = reads else { return };
        let setups = &state.trip_setups;
        let admissions = setups
            .iter()
            .flat_map(|s| s["runtime_admissions"].as_array().unwrap());
        let ids = admissions
            .clone()
            .map(|a| a["id"].as_str().unwrap())
            .collect::<std::collections::HashSet<_>>();
        let proofs = state
            .capabilities
            .iter()
            .map(|c| &c["proof"])
            .collect::<Vec<_>>();
        let scopes = proofs
            .iter()
            .flat_map(|proof| {
                proof["runtime_scopes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(proof.get("runtime_scope").filter(|s| !s.is_null()))
            })
            .collect::<Vec<_>>();
        reads.push(SetupRead {
            active_sessions: state.active_sessions.len(),
            capability_bytes: serde_json::to_vec(&state.capabilities).unwrap().len(),
            proof_bytes: serde_json::to_vec(&proofs).unwrap().len(),
            scope_bytes: serde_json::to_vec(&scopes).unwrap().len(),
            scopes: scopes.len(),
            admissions: ids.len(),
            failures: admissions
                .filter(|a| a["summary"]["state"] == "failed")
                .count(),
            sessions: setups
                .iter()
                .map(|s| s["sessions"].as_array().unwrap().len())
                .sum(),
            definitions: state.trip_checks.len(),
            selections: state.trip_task_verification.len(),
            bytes: serde_json::to_vec(setups).unwrap().len(),
        });
    });
}

#[test]
fn setup_poll_cost_is_bounded_by_live_evidence() -> anyhow::Result<()> {
    measure_setup_history(false)?;
    measure_setup_history(true)
}

fn measure_setup_history(fixed_proof: bool) -> anyhow::Result<()> {
    use crate::domain::EvidencePageRequest;
    use crate::store::Store;
    use rusqlite::ffi;
    use sha2::Digest;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static STATEMENTS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn count(_: u32, _: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
        STATEMENTS.fetch_add(1, Ordering::Relaxed);
        0
    }
    let store = Store::open(std::path::Path::new(":memory:"))?;
    {
        let db = store.lock()?;
        // This private in-memory store serves all three reads on one connection.
        // The callback uses static storage and never dereferences SQLite pointers.
        unsafe {
            assert_eq!(
                ffi::sqlite3_trace_v2(
                    db.handle(),
                    ffi::SQLITE_TRACE_STMT as u32,
                    Some(count),
                    std::ptr::null_mut()
                ),
                ffi::SQLITE_OK
            );
        }
        db.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','Project','/synthetic','synthetic','base','2026-01-01','2026-01-01');
             INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,preflight_json,
                verification_json,source_hash,overlay_hash,configuration_hash,created_at)
               VALUES('config','p',1,'activated','{}','{}','[]','{}','source','overlay','hash','2026-01-01');
             INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at,internal_purpose)
               VALUES('fixture','Fixture','/fixture','fixture-repo','base','2026-01-01','2026-01-01','trip_setup_fixture');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('validation','fixture','Work access','validation','2026-01-01','2026-01-01');
             INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,validation_task_id,state,
                target_inventory_json,proposal_json,created_at,updated_at)
               VALUES('active','p','fixture','validation','activated','{}','{}','2026-01-01','2026-01-01');
             INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,detected_json,
                setup_operation_id,active_config_revision_id,updated_at)
               VALUES('p','ready','fixture','compatible','{}','active','config','2026-01-01');
             INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,
                executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
               SELECT key,'p','config',key,'focused','structured_argv','/usr/bin/true','[]','.',10,'[]','[]','{}',key
               FROM (SELECT 'selected-old' AS key UNION ALL SELECT 'recipe-old' UNION ALL SELECT 'unused-old');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('historical','p','Historical','cancelled','2025-01-01','2025-01-01');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
                selected_checks_revision,created_at,updated_at)
               VALUES('prior','historical','context','checks','base',1,'cancelled',1,'2025-01-01','2025-01-01');
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
                authority_generation,created_at,updated_at)
               VALUES('manager','prior','manager','codex',1,1,'exited','old','2025-01-01','2025-01-01');
             INSERT INTO trip_selected_checks(attempt_id,revision,check_id,selected_by_generation_id,created_at)
               VALUES('prior',1,'selected-old','manager','2025-01-01');

             -- Keep the recent window full of unrelated records throughout.
             -- A retry must use its own earlier generations to prove closure.
             WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<200)
             INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
                 authority_generation,created_at,updated_at)
               SELECT 'recent-'||i,'prior','manager','codex',i+1,1,'exited','recent-'||i,
                   '2026-02-01','2026-02-01' FROM seq;
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,
                 executable_version,transcript_epoch,capture_state,exit_json,created_at,updated_at)
               SELECT id,id,provider,'exited','finished','{}','synthetic',id,'complete',
                   json_object('process_group_quiescent',json('true')),created_at,updated_at
               FROM role_generations WHERE attempt_id='prior' AND generation>1;
             INSERT INTO project_profile_sets(id,project_id,name,current_revision,version,created_at,updated_at)
               VALUES('profiles','p','Saved',1,1,'2025-01-01','2025-01-01');
             INSERT INTO project_profile_set_revisions(id,profile_set_id,revision,roles_json,config_revision_id,
                configuration_hash,created_at) VALUES('profile','profiles',1,'{}','config','hash','2025-01-01');
             INSERT INTO task_recipes(id,project_id,name,current_revision,version,created_at,updated_at)
               VALUES('recipe','p','Saved',1,1,'2025-01-01','2025-01-01');
             INSERT INTO task_recipe_revisions(id,recipe_id,revision,title,description,acceptance_criteria_json,
                priority,profile_revision_id,required_check_ids_json,config_revision_id,configuration_hash,
                workflow_version,workflow_hash,created_at)
               VALUES('recipe-v1','recipe',1,'Saved','Synthetic','[]',1,'profile',json_array('recipe-old'),
                 'config','hash','version','workflow','2025-01-01');")?;
    }
    let profile = json!({"role":"plan_reviewer","settings_revision":null,"source":"project_default",
        "profile_hash":"stable","project_config_revision_id":"config","project_configuration_hash":"hash",
        "adapter":"adapter","adapter_hash":"adapter-hash","capability_key":"stable",
        "capability_identity":{"executable_version":"synthetic"}});
    let witness = json!({"project_id":"p","task_id":null,"setup_operation_id":"active",
        "fixture_project_id":"fixture","fixture_repository_identity":"fixture-repo",
        "fixture_root_hash":hex::encode(sha2::Sha256::digest(b"/fixture")),"profiles":[profile]});
    if fixed_proof {
        let db = store.lock()?;
        db.execute_batch(
            "UPDATE sessions SET created_at='2025-12-01' WHERE role_generation_id LIKE 'recent-%';
             INSERT INTO restart_candidates(session_id,attempt_id,task_id,source,state,reason,result_json,created_at,updated_at)
               SELECT id,'prior','historical','planned_shutdown','skipped','task is terminal','{}',created_at,updated_at
               FROM sessions WHERE id IN ('recent-1','recent-2');
             INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,checked_at,proof_json)
               VALUES('stable','codex','synthetic','plan_reviewer','interactive_pty','stable','supported','now','{}');",
        )?;
    }
    let mut baseline = None;
    let mut previous_stored = 0;
    let mut previous_export = 0;
    let mut previous_decisions = None;
    for n in 0..=80 {
        let id = format!("run-{n:03}");
        {
            let db = store.lock()?;
            if n > 0 {
                db.execute("INSERT INTO trip_setup_operations(id,project_id,state,target_inventory_json,proposal_json,created_at,updated_at)
                    VALUES(?1,'p','superseded','{}',json_object('old',hex(zeroblob(4096))),'2025-01-01','2025-01-01')",[&id])?;
            }
            // Each team save creates new definition IDs, even for identical commands.
            db.execute("INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
                preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
                VALUES(?1,'p',?2,'activated','{}','{}','[]',json_object('focused',json_array('/usr/bin/true')),
                  'source','overlay','hash','2026-01-01')", rusqlite::params![id,n+2])?;
            db.execute("INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,
                executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
                VALUES(?1,'p',?1,'current','focused','structured_argv','/usr/bin/true','[]','.',10,'[]','[]',
                  json_object('evidence',hex(zeroblob(2048))),'/usr/bin/true')", [&id])?;
            db.execute(
                "UPDATE trip_project_state SET active_config_revision_id=?1 WHERE project_id='p'",
                [&id],
            )?;
            db.execute("INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,checked_at,proof_json)
                VALUES(?1,'codex','synthetic','manager','interactive_pty',?1,'unsupported','now',
                    json_object('evidence',hex(zeroblob(1024))))",[&id])?;
            db.execute("INSERT INTO trip_runtime_admissions(id,project_id,scope_hash,state,fresh_call_count,created_at,updated_at)
                    VALUES(?1,'p','scope','failed',1,'2026-01-01','2026-01-01')",[&id])?;
            db.execute(
                "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
                    setup_operation_id,created_at,updated_at)
                 VALUES(?1,'validation',?1,'planning','base',1,'failed','active','2026-01-01','2026-01-01')",
                [&id],
            )?;
            for generation in [1, 2] {
                let session = format!("{id}-{generation}");
                db.execute(
                    "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
                         status,authority_generation,created_at,updated_at)
                     VALUES(?1,?2,'manager','codex',?3,1,'exited',?1,'2026-01-01','2026-01-01')",
                    rusqlite::params![session, id, generation],
                )?;
                db.execute(
                    "INSERT INTO sessions(id,role_generation_id,provider,validation_cell,status,launch_state,
                         launch_config_json,executable_version,transcript_epoch,capture_state,exit_json,created_at,updated_at)
                     VALUES(?1,?1,'codex','trip_runtime_probe','exited','finished','{}','synthetic',?1,
                         'complete',json_object('process_group_quiescent',json('true')),'2026-01-01','2026-01-01')",
                    [&session],
                )?;
            }
            db.execute(
                "INSERT INTO trip_runtime_probes(admission_id,role,launch_config_json,profile_json,profile_hash,project_config_revision_id,
                     project_configuration_hash,adapter_name,adapter_hash,capability_key,capability_identity_json,fixture_project_id,
                     fixture_repository_identity,fixture_root,nonce,state,failure_reason,created_at,updated_at,capability_id,attempt_id,session_id)
                 VALUES(?1,'manager','{}','{}','profile',?1,'hash','adapter','hash',?1,'{}','fixture',
                     'fixture-repo','/fixture',?1,'failed','os_denial','2026-01-01','2026-01-01',?1,?1,?1||'-2')",[&id])?;
            if fixed_proof {
                db.execute(
                    "INSERT INTO trip_runtime_probes(admission_id,role,launch_config_json,profile_json,profile_hash,
                     project_config_revision_id,project_configuration_hash,adapter_name,adapter_hash,capability_key,
                     capability_identity_json,fixture_project_id,fixture_repository_identity,fixture_root,nonce,
                     state,created_at,updated_at,capability_id,attempt_id,published_at)
                     VALUES(?1,'plan_reviewer','{}',json_object('provider','codex','model','model','effort','high'),
                      'stable','config','hash','adapter','adapter-hash','stable',json_object('executable_version','synthetic'),
                      'fixture','fixture-repo','/fixture',?1,'published','2026-01-01','2026-01-01','stable',?1,'2026-01-01')",
                    [&id],
                )?;
            }
        }
        if !matches!(n, 0 | 20 | 80) {
            continue;
        }
        {
            let db = store.lock()?;
            if fixed_proof {
                let mut history = Vec::new();
                for i in 0..=n {
                    let mut old = witness.clone();
                    old["profiles"][0]["project_config_revision_id"] = json!(format!("old-{i}"));
                    old["padding"] = json!("x".repeat(2048));
                    history.push(old);
                }
                if n == 20 {
                    history.insert(0, witness.clone());
                    history.insert(0, witness.clone());
                } else if n == 80 {
                    history.extend([witness.clone(), witness.clone()]);
                }
                let proof = json!({"provider":"codex","version":"synthetic","role":"plan_reviewer",
                    "config_hash":"stable","model":"model","effort":"high",
                    "runtime_scope":if n == 0 { &witness } else { &Value::Null },
                    "runtime_scopes":history});
                db.execute(
                    "UPDATE capabilities SET proof_json=?1 WHERE id='stable'",
                    [proof.to_string()],
                )?;
                let stored: usize = db.query_row(
                    "SELECT length(proof_json) FROM capabilities WHERE id='stable'
                    AND status='supported'",
                    [],
                    |r| r.get(0),
                )?;
                assert!(stored > previous_stored);
                previous_stored = stored;
                // Measure scanning the stored JSON separately from bytes
                // returned to Rust. Wall time is diagnostic, never a gate.
                let need = json!({"id":"stable","project_id":"p","task_id":null,
                    "profile":crate::trip::runtime_profile_fields(&profile)});
                let started = std::time::Instant::now();
                let matches = crate::trip::matching_runtime_scopes(&db, &[need])?;
                eprintln!(
                    "stored scope scan runs={} bytes={stored} elapsed={:?}",
                    n + 1,
                    started.elapsed()
                );
                assert_eq!(matches.into_iter().collect::<Vec<_>>(), [0]);
            }
            let before: i64 =
                db.query_row("SELECT revision FROM state_revision", [], |r| r.get(0))?;
            let facts =
                crate::recovery::restart_session_facts(&db, &store.compatibility_bundles, None)?;
            let expected = facts
                .iter()
                .filter(|f| fixed_proof && matches!(f.session_id.as_str(), "recent-1" | "recent-2"))
                .map(|f| f.session_id.as_str())
                .collect::<Vec<_>>();
            let decisions =
                crate::recovery::read_only_restart_decisions(&db, &store.compatibility_bundles)?;
            assert_eq!(
                decisions
                    .iter()
                    .map(|d| d.subject.session_id.as_deref().unwrap())
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(decisions.len(), if fixed_proof { 2 } else { 0 });
            assert!(decisions.iter().all(|d| d.reason_code == "restart.complete"
                && d.control_policy.allowed_controls.is_empty()));
            let decisions = serde_json::to_value(decisions)?;
            assert_eq!(
                decisions,
                *previous_decisions.get_or_insert_with(|| decisions.clone())
            );
            assert_eq!(
                before,
                db.query_row("SELECT revision FROM state_revision", [], |r| r
                    .get::<_, i64>(0))?
            );
        }
        if fixed_proof {
            let full = super::state(&store)?;
            let original = full
                .capabilities
                .iter()
                .find(|c| c["id"] == "stable")
                .unwrap();
            let exported = serde_json::to_vec(&original["proof"])?.len();
            assert!(exported > previous_export);
            assert_eq!(exported, previous_stored);
            previous_export = exported;
        }
        SETUP_READS.set(Some(Vec::new()));
        STATEMENTS.store(0, Ordering::Relaxed);
        let desktop =
            crate::server::desktop::paired_state("boot", super::state_with_chat(&store, None)?)?;
        let sql = STATEMENTS.swap(0, Ordering::Relaxed);
        let attention =
            crate::operations::Application::attention_snapshot(&store, "instance".into(), "boot")?;
        assert_ne!(serde_json::to_value(&attention)?["revision"], "0");
        let attention_sql = STATEMENTS.swap(0, Ordering::Relaxed);
        let workspace = super::desktop_workspace(&store, "instance", "boot")?;
        let workspace_sql = STATEMENTS.swap(0, Ordering::Relaxed);
        let reads = SETUP_READS.take().unwrap();
        assert_eq!(reads.len(), 3);
        for (i, read) in reads.iter().enumerate() {
            assert_eq!((read.admissions, read.failures, read.sessions), (1, 1, 2));
            assert_eq!(
                (read.active_sessions, read.scopes),
                (200, usize::from(fixed_proof))
            );
            assert_eq!(
                (read.definitions, read.selections),
                if i == 0 { (3, 1) } else { (0, 0) }
            );
        }
        let recent = desktop["active_sessions"].as_array().unwrap();
        assert_eq!(recent.len(), 200);
        assert!(recent.iter().all(|s| s["attempt_id"] == "prior"));
        assert_eq!(desktop["trip_setups"].as_array().unwrap().len(), 1);
        assert_eq!(
            desktop["capabilities"].as_array().unwrap().len(),
            1 + usize::from(fixed_proof)
        );
        assert_eq!(
            desktop["trip_setups"][0]["runtime_admission_ids"],
            json!([id])
        );
        assert_eq!(desktop["trip_setups"][0]["reuse_hints"], json!([]));
        let unique = desktop["runtime_admissions"].as_array().unwrap();
        assert_eq!(unique.len(), 1);
        assert_eq!(unique[0]["id"], id);
        assert_eq!(unique[0]["summary"]["state"], "failed");
        assert_eq!(unique[0]["summary"]["failed"], 1);
        assert_eq!(unique[0]["summary"]["superseded"], false);
        let probe = &unique[0]["probes"][0];
        if fixed_proof {
            assert_eq!(unique[0]["probes"][1]["verified_origin"], true);
            assert_eq!(unique[0]["probes"][1]["setup_operation_id"], "active");
        }
        let sessions = desktop["trip_setups"][0]["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(sessions
            .iter()
            .all(|s| s["attempt_id"] == probe["attempt_id"]
                && s["role"] == probe["role"]
                && s["status"] == "exited"
                && s["process_group_quiescent"] == true));
        assert!(sessions.iter().any(|s| s["generation"] == 1));
        assert!(sessions.iter().any(|s| s["generation"] == 2
            && s["id"] == probe["session_id"]
            && s["status"] == probe["session_status"]));
        let definitions = desktop["trip_checks"].as_array().unwrap();
        let selected = &desktop["trip_task_verification"][0];
        assert_eq!(selected["check_id"], "selected-old");
        assert_eq!(
            desktop["task_recipes"][0]["required_check_ids"],
            json!(["recipe-old"])
        );
        assert_eq!(definitions.len(), 3);
        for expected in [&id[..], "selected-old", "recipe-old"] {
            assert_eq!(
                definitions
                    .iter()
                    .filter(|row| row["id"] == expected)
                    .count(),
                1
            );
        }
        let queries = [sql, attention_sql, workspace_sql];
        let bytes = [
            serde_json::to_vec(&desktop)?.len(),
            serde_json::to_vec(&attention)?.len(),
            serde_json::to_vec(&workspace)?.len(),
            reads[0].bytes,
            reads[1].bytes,
            reads[2].bytes,
            reads[0].capability_bytes,
            reads[1].capability_bytes,
            reads[2].capability_bytes,
            reads[0].proof_bytes,
            reads[1].proof_bytes,
            reads[2].proof_bytes,
            reads[0].scope_bytes,
            reads[1].scope_bytes,
            reads[2].scope_bytes,
        ];
        eprintln!(
            "stored proof scan bytes={previous_stored} full export proof bytes={previous_export}"
        );
        eprintln!("runs={} desktop/attention/workspace {reads:?} SQL={queries:?} response and setup bytes={bytes:?}", n+1);
        let (original, sizes) = baseline.get_or_insert((queries, bytes));
        assert_eq!(queries, *original);
        for (size, first) in bytes.iter().zip(sizes.iter()) {
            assert!(*size <= *first + 1024 && *size < 8 * 1024 * 1024);
        }
    }
    let export = super::state(&store)?;
    let active = export
        .trip_setups
        .iter()
        .find(|s| s["setup_operation_id"] == "active")
        .unwrap();
    assert_eq!(active["runtime_admissions"].as_array().unwrap().len(), 81);
    assert_eq!(active["sessions"].as_array().unwrap().len(), 162);
    assert_eq!(export.capabilities.len(), 81 + usize::from(fixed_proof));
    assert_eq!(export.trip_checks.len(), 84);
    assert!(export
        .trip_checks
        .iter()
        .any(|row| row["id"] == "unused-old"));
    let read = |cursor| {
        super::evidence_page(
            &store,
            "boot",
            EvidencePageRequest {
                kind: "verification".into(),
                project_id: "p".into(),
                task_id: None,
                attempt_id: None,
                revision: export.revision.clone(),
                cursor,
            },
        )
    };
    let first = read(None)?;
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let second = read(Some(cursor.clone()))?;
    assert_eq!(second["remaining"], 1);
    assert_ne!(first["rows"][39]["id"], second["rows"][0]["id"]);
    let last = read(Some(second["next_cursor"].as_str().unwrap().to_owned()))?;
    assert_eq!(last["remaining"], 0);
    assert_eq!(last["rows"][0]["id"], "run-000");
    assert_eq!(last["rows"][0]["probes"][0]["session_id"], "run-000-2");
    assert_eq!(last["rows"][0]["probes"][0]["session_status"], "exited");

    // The primary exit alone cannot prove the earlier generation is quiet.
    // Also keep sessions belonging to older live and recovery attempts.
    store.lock()?.execute_batch(
        "UPDATE sessions SET exit_json=json_object('process_group_quiescent',json('false'))
            WHERE id='run-080-1';
         UPDATE sessions SET status='interrupt_requested' WHERE id='run-001-1';
         INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at)
            VALUES('recovery','run-002-2','run-002','attention_required','{}','2026-01-01','2026-01-01');",
    )?;
    assert!(read(Some(cursor)).is_err());
    let db = store.lock()?;
    let (setups, ..) = crate::trip::projected_rows(&db, &store.compatibility_bundles, true, false)?;
    let sessions = setups[0]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 6);
    assert!(sessions
        .iter()
        .any(|s| s["id"] == "run-080-1" && s["process_group_quiescent"] == false));
    assert!(sessions
        .iter()
        .any(|s| s["id"] == "run-080-2" && s["process_group_quiescent"] == true));
    assert!(sessions
        .iter()
        .any(|s| s["id"] == "run-001-1" && s["status"] == "interrupt_requested"));
    assert!(sessions.iter().any(|s| s["id"] == "run-002-2"));
    assert_eq!(
        setups[0]["recoveries"][0]["runtime_admission_id"],
        "run-002"
    );
    if fixed_proof {
        check_exact_runtime_correction(&db, &store.compatibility_bundles)?;
        // Keep one retained first exit in the compact desktop read, even
        // when its ordinary recording would have fallen off the recent page.
        db.execute_batch(
            "UPDATE trip_runtime_admissions SET state='running' WHERE id='run-080';
             UPDATE trip_runtime_probes SET state='awaiting_resume',
                 profile_json=json_object('provider','codex','session','retained')
               WHERE admission_id='run-080' AND role='manager';
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,
                 executable_version,transcript_epoch,capture_state,exit_json,created_at,updated_at)
               VALUES('earliest','manager','codex','exited','finished','{}','synthetic','earliest',
                   'complete',json_object('process_group_quiescent',json('true')),'2025-01-01','2025-01-01');",
        )?;
        drop(db);
        for newer in [0, 199, 200, 201] {
            store.lock()?.execute(
                "UPDATE sessions SET created_at=CASE WHEN role_generation_id IN
                   (SELECT id FROM role_generations WHERE attempt_id='prior' AND generation<=?1)
                   THEN '2026-02-01' ELSE '2025-01-01' END
                 WHERE role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id='prior')",
                [newer],
            )?;
            let (compact, _) = super::state_with_chat(&store, None)?;
            let visible = |id: &str| {
                compact
                    .active_sessions
                    .iter()
                    .filter(|s| s["id"] == id)
                    .count()
            };
            assert_eq!(visible("run-080-2"), 1, "{newer} newer ordinary sessions");
            assert_eq!(visible("run-001-1"), 1);
            assert_eq!(visible("run-002-2"), 1);
            assert_eq!(visible("run-079-2"), 0);
            assert_eq!(
                compact
                    .active_sessions
                    .iter()
                    .filter(|s| s["attempt_id"] == "prior")
                    .count(),
                200
            );
        }
    }
    Ok(())
}

fn check_exact_runtime_correction(
    db: &rusqlite::Connection,
    bundles: &crate::provider_compatibility::BundleSet,
) -> anyhow::Result<()> {
    db.execute_batch(
        "UPDATE trip_runtime_admissions SET created_at=CASE id
             WHEN 'run-078' THEN '2026-01-01T00:00:00Z' WHEN 'run-079' THEN '2026-01-02T00:00:00Z'
             ELSE '2026-01-03T00:00:00Z' END WHERE id IN ('run-078','run-079','run-080');
         UPDATE trip_runtime_probes SET state='failed',published_at=NULL,capability_id=NULL
             WHERE admission_id='run-078' AND role='plan_reviewer';
         UPDATE trip_runtime_probes SET published_at='2026-01-02T00:01:00Z'
             WHERE admission_id='run-079' AND role='plan_reviewer';
         UPDATE trip_runtime_probes SET capability_key='different',capability_id=NULL
             WHERE admission_id='run-080' AND role='plan_reviewer';",
    )?;
    let (setups, ..) = crate::trip::projected_rows(db, bundles, true, false)?;
    let admissions = setups[0]["runtime_admissions"].as_array().unwrap();
    let old = admissions.iter().find(|a| a["id"] == "run-078").unwrap();
    let different = admissions.iter().find(|a| a["id"] == "run-080").unwrap();
    let failed = &old["probes"][1];
    assert!(admissions.iter().any(|a| a["id"] == "run-079"));
    let proof: String = db.query_row(
        "SELECT proof_json FROM capabilities WHERE id='stable'",
        [],
        |r| r.get(0),
    )?;
    // Supply the compatibility verdict here so the test isolates the scope comparison.
    let capability = json!({"id":"stable","role":"plan_reviewer","mode":"interactive_pty",
        "config_hash":"stable","provider":"codex","version":"synthetic","status":"supported",
        "checked_at":"2026-01-02","rowid":1,"compatibility":{"status":"matched"},
        "proof":serde_json::from_str::<Value>(&proof)?});
    let superseded = |rows: &[Value], caps: &[Value]| {
        super::runtime_probe_attention_is_superseded("p", old, failed, rows, caps)
    };
    let history = crate::trip::runtime_admission_rows(db, "p", None)?;
    assert!(superseded(&history, std::slice::from_ref(&capability)));
    let mut compact = [capability];
    compact[0]["proof"]
        .as_object_mut()
        .unwrap()
        .remove("runtime_scopes");
    super::current_runtime_scopes(db, &setups, &mut compact)?;
    assert!(superseded(admissions, &compact));
    assert!(!superseded(std::slice::from_ref(different), &compact));
    assert!(!superseded(admissions, &[]));
    compact[0]["status"] = json!("unsupported");
    assert!(!superseded(admissions, &compact));
    db.execute(
        "UPDATE capabilities SET status='unsupported' WHERE id='stable'",
        [],
    )?;
    let (withdrawn, ..) = crate::trip::projected_rows(db, bundles, true, false)?;
    assert!(!superseded(
        withdrawn[0]["runtime_admissions"].as_array().unwrap(),
        &compact
    ));
    Ok(())
}

#[test]
fn missing_profile_observation_names_the_stale_fact_instead_of_an_unknown_version() {
    let selection = json!({
        "role":"explorer","profile":{"provider":"claude"},"profile_hash":"current"
    });
    let receipt = |hash: &str, result: &str| {
        json!({"role":"explorer","provider":"claude","profile_hash":hash,"result":result,
                   "created_at":"2026-01-01T00:00:00Z"})
    };
    assert_eq!(
        missing_selection_observation(&selection, &[]),
        "Check this agent in Project setup before starting."
    );
    assert_eq!(
        missing_selection_observation(&selection, &[receipt("older", "success")]),
        "The agent settings changed. Check the team again in Project setup."
    );
    assert_eq!(
        missing_selection_observation(&selection, &[receipt("current", "failure")]),
        "The last agent check failed. Try again in Project setup."
    );
    assert_eq!(
        missing_selection_observation(&selection, &[receipt("current", "success")]),
        "A newer check replaced this result. Review the team in Project setup."
    );
    for message in [
        missing_selection_observation(&selection, &[]),
        missing_selection_observation(&selection, &[receipt("older", "success")]),
    ] {
        assert!(!message.contains("version"), "{message}");
    }
}

#[test]
fn workspace_recovery_explains_whether_retrying_can_succeed() {
    let guidance = workspace_recovery_reason(&json!({
        "reason":"TRIP policy materialization requires recovery: approved guidance collides with different worktree content: AGENTS.md",
    }));
    assert!(
        guidance.contains("AGENTS.md") && guidance.contains("Inspect and retry"),
        "{guidance}"
    );
    let collision = workspace_recovery_reason(&json!({
        "reason":"TRIP policy materialization requires recovery: policy materialization collision: /w/.agents/trip-explorer/config.json",
        "observed_filesystem":{"stage":"policy_materialization"}
    }));
    assert!(
        collision.contains("retrying cannot fix")
            && collision.contains("Validate and relink")
            && collision.contains("cancels the task"),
        "{collision}"
    );
    assert!(
        workspace_recovery_reason(&json!({"reason":"worktree creation failed"}))
            .contains("Inspect and retry workspace reservation")
    );
}

#[test]
fn exact_selected_profile_ignores_unrelated_and_newer_failed_evidence() {
    let selected =
        json!({"role":"explorer","profile":{"provider":"codex"},"profile_hash":"selected"});
    let other =
        json!({"role":"plan_reviewer","profile":{"provider":"codex"},"profile_hash":"other"});
    let receipts = vec![
        json!({"role":"explorer","provider":"codex","profile_hash":"selected","result":"success","capability_key":"selected-key","created_at":"2026-01-01"}),
        json!({"role":"plan_reviewer","provider":"codex","profile_hash":"other","result":"success","capability_key":"other-key","created_at":"2026-01-02"}),
    ];
    let capabilities = vec![
        json!({"rowid":1,"provider":"codex","version":"v1","role":"explorer","mode":"interactive_pty","config_hash":"selected-key","status":"supported","checked_at":"2026-01-01","compatibility":{"status":"matched"}}),
        json!({"rowid":2,"provider":"codex","version":"v2","role":"explorer","mode":"interactive_pty","config_hash":"unrelated-key","checked_at":"2026-01-03","compatibility":{"status":"unknown_version"}}),
        json!({"rowid":3,"provider":"codex","version":"v1","role":"plan_reviewer","mode":"interactive_pty","config_hash":"other-key","status":"supported","checked_at":"2026-01-02","compatibility":{"status":"matched"}}),
    ];
    assert_eq!(
        selected_setup_capability(&selected, &receipts, &capabilities).unwrap()["config_hash"],
        "selected-key"
    );
    assert_eq!(
        selected_setup_capability(&other, &receipts, &capabilities).unwrap()["config_hash"],
        "other-key"
    );
    let newer_same_scope = json!({"rowid":4,"provider":"codex","version":"v1","role":"explorer","mode":"interactive_pty","config_hash":"new-key","checked_at":"2026-01-04","compatibility":{"status":"evidence_stale"}});
    let mut superseded = capabilities.clone();
    superseded.push(newer_same_scope);
    assert!(selected_setup_capability(&selected, &receipts, &superseded).is_some());
    superseded[0]["status"] = json!("unsupported");
    assert!(selected_setup_capability(&selected, &receipts, &superseded).is_none());
    assert!(selected_setup_capability(&other, &receipts, &superseded).is_some());
    let mut failed = receipts.clone();
    failed.push(json!({"role":"explorer","provider":"codex","profile_hash":"selected","result":"failure","capability_key":"new-key","created_at":"2026-01-05"}));
    assert!(selected_setup_capability(&selected, &failed, &capabilities).is_some());
    failed.push(json!({"role":"explorer","provider":"codex","profile_hash":"selected","result":"failure","capability_key":"selected-key","created_at":"2026-01-05"}));
    assert!(selected_setup_capability(&selected, &failed, &capabilities).is_none());
    assert!(selected_setup_capability(&other, &failed, &capabilities).is_some());
    let wrong_profile: Value =
        json!({"role":"explorer","profile":{"provider":"codex"},"profile_hash":"new-profile"});
    assert!(selected_setup_capability(&wrong_profile, &receipts, &capabilities).is_none());
}

#[test]
fn runtime_failure_attention_tracks_exact_published_replacements() {
    let probe = |role: &str, state: &str| {
        json!({
            "role":role,"state":state,"settings_revision":null,
            "profile":{"provider":"codex","model":"model","effort":"high"},
            "profile_hash":format!("profile-{role}"),"project_config_revision_id":"config",
            "project_configuration_hash":"configuration-hash","adapter":"codex",
            "adapter_hash":"adapter-hash","capability_key":format!("key-{role}"),
            "capability_id":format!("capability-{role}"),"published_at":"2026-01-02T01:00:00Z",
            "failure_category":"model_refusal","failure_reason":"model_refusal"
        })
    };
    let old = json!({
        "id":"original","project_id":"project","task_id":null,"state":"failed",
        "created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T01:00:00Z",
        "failure_reason":"GROUP-IDENTITY-DUMP",
        "probes":[probe("manager","published"),probe("explorer","published"),
            probe("final_verifier","failed"),probe("plan_reviewer","failed"),
            probe("implementer","failed"),probe("code_reviewer","failed")]
    });
    let corrections = json!({
        "id":"corrections","project_id":"project","task_id":null,"state":"ready",
        "created_at":"2026-01-02T00:00:00Z",
        "probes":[probe("final_verifier","published"),probe("plan_reviewer","published"),
            probe("implementer","published")]
    });
    let capabilities = corrections["probes"].as_array().unwrap().iter().map(|probe| json!({
            "id":probe["capability_id"],"rowid":1,"provider":"codex","version":crate::provider_compatibility::CODEX_EXACT_VERSION,
            "role":probe["role"],"mode":"interactive_pty","config_hash":probe["capability_key"],
            "status":"supported","checked_at":"2026-01-02T00:59:00Z",
            "compatibility":{"status":"matched"},
            "proof":{"provider":"codex","version":crate::provider_compatibility::CODEX_EXACT_VERSION,
                "role":probe["role"],"config_hash":probe["capability_key"],"model":"model","effort":"high",
                "runtime_scopes":[{"project_id":"project","task_id":null,"profiles":[probe]}]}
        })).collect::<Vec<_>>();
    let projects = [ProjectDto {
        id: "project".into(),
        display_name: "Project".into(),
        repository_path: "/tmp/project".into(),
        repository_identity: "/tmp/project".into(),
        base_revision: "base".into(),
        queue_paused: false,
        run_controls: Default::default(),
        version: 1,
        settings: json!({"trip_config_revision_id":"config"}),
        trip: json!({"readiness":"ready","setup_operation_id":"setup","active_config_revision_id":"config"}),
    }];
    let tasks = [TaskDto {
        task_access: serde_json::Value::Null,
        id: "task".into(),
        project_id: "project".into(),
        knowledge: serde_json::Value::Null,
        workspace_mode: Default::default(),
        title: "Task-specific profile".into(),
        description: String::new(),
        acceptance_criteria: vec![],
        priority: 0,
        manual_order: 0,
        lifecycle: "backlog".into(),
        attention: "none".into(),
        version: 7,
        archived: false,
        can_archive: false,
        draft_deletion: None,
        recipe_provenance: None,
        permission_waiting: false,
        role_overrides: json!({}),
        dependencies: vec![],
        active_attempt: None,
        role_settings: vec![
            json!({"role":"code_reviewer","revision":1,"config":{"provider":"codex","model":"model","effort":"high"}}),
        ],
        reviews: vec![],
        snapshots: vec![],
        review_budgets: vec![],
        legacy: json!({}),
        progress: None,
        observed_usage: None,
        workflow: None,
    }];
    let attention = |admissions: &[Value], capabilities: &[Value]| {
        let setups = [json!({"project_id":"project","runtime_admissions":admissions})];
        let actions = continuation_actions(
            &projects,
            &tasks,
            &Default::default(),
            capabilities,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            &setups,
            &[],
            &[],
            &[],
        );
        AttentionSources {
            projects: &projects,
            tasks: &tasks,
            task_end: &[],
            sessions: &[],
            recovery: &[],
            permission_requests: &[],
            trip_setups: &setups,
            decisions: &[],
            continuation_actions: &actions,
            coordinator_deferral: None,
            observations: &[],
            codex_capacity: &[],
        }
        .items()
    };
    let unresolved = attention(&[old.clone(), corrections.clone()], &capabilities);
    assert_eq!(unresolved.len(), 1);
    let reviewer = &unresolved[0];
    assert_eq!(reviewer.role, Some(RoleKind::CodeReviewer));
    assert_eq!(
        reviewer.id,
        "continuation:prepare_runtime_admission:original:code_reviewer"
    );
    assert!(reviewer.title.contains("Code reviewer"));
    assert!(reviewer
        .reason
        .contains("declined a required verification check"));
    assert!(reviewer
        .reason
        .contains("Review any interrupted checks in Project settings"));
    assert!(reviewer
        .reason
        .contains("Review the Code reviewer’s session"));
    assert!(reviewer.reason.contains("Queue task"));
    assert!(!reviewer.reason.contains("GROUP-IDENTITY-DUMP"));
    assert!(reviewer
        .details
        .as_deref()
        .unwrap()
        .contains("model_refusal"));
    assert_eq!(
        reviewer.target,
        Some(AttentionTarget::ProjectSetup {
            project_id: "project".into(),
            setup_operation_id: Some("setup".into()),
        })
    );

    let mut task_admission = old.clone();
    task_admission["probes"] = json!([probe("code_reviewer", "failed")]);
    task_admission["probes"][0]["project_config_revision_id"] = json!("superseded");
    assert!(attention(&[task_admission.clone()], &capabilities).is_empty());
    task_admission["task_id"] = json!("task");
    task_admission["probes"][0]["settings_revision"] = json!(1);
    let task_attention = attention(&[task_admission], &capabilities);
    assert_eq!(task_attention.len(), 1);
    assert_eq!(task_attention[0].role, Some(RoleKind::CodeReviewer));
    assert!(task_attention[0]
        .reason
        .contains("Open the task and review the team"));
    assert!(task_attention[0]
        .reason
        .contains("Review the Code reviewer’s session"));
    assert!(!task_attention[0].reason.contains("Project settings"));
    assert_eq!(
        task_attention[0].target,
        Some(AttentionTarget::Task(crate::domain::TaskAttentionTarget {
            project_id: "project".into(),
            task_id: "task".into(),
            task_version: 7,
        }))
    );

    let separate = attention(&[old.clone()], &capabilities);
    assert_eq!(
        separate
            .iter()
            .map(|item| item.role.unwrap())
            .collect::<Vec<_>>(),
        [
            RoleKind::FinalReviewer,
            RoleKind::PlanReviewer,
            RoleKind::Implementer,
            RoleKind::CodeReviewer,
        ]
    );
    assert_eq!(
        separate
            .iter()
            .map(|item| &item.id)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );

    let mut unpublished = corrections.clone();
    for probe in unpublished["probes"].as_array_mut().unwrap() {
        probe["state"] = json!("evidence_recorded");
    }
    assert_eq!(
        attention(&[old.clone(), unpublished], &capabilities).len(),
        4
    );
    let mut foreign_scope = corrections.clone();
    foreign_scope["task_id"] = json!("another-task");
    assert_eq!(
        attention(&[old.clone(), foreign_scope], &capabilities).len(),
        4
    );
    let mut simultaneous = corrections.clone();
    simultaneous["created_at"] = old["created_at"].clone();
    assert_eq!(
        attention(&[old.clone(), simultaneous], &capabilities).len(),
        4
    );

    let mut superseded = capabilities.clone();
    let mut latest = superseded[2].clone();
    latest["rowid"] = json!(2);
    latest["config_hash"] = json!("unrelated-key");
    latest["status"] = json!("unverified");
    latest["proof"] = json!({});
    superseded.push(latest);
    assert_eq!(
        attention(&[old.clone(), corrections.clone()], &superseded).len(),
        1
    );
    superseded[2]["status"] = json!("unsupported");
    assert_eq!(
        attention(&[old.clone(), corrections.clone()], &superseded)
            .iter()
            .map(|item| item.role.unwrap())
            .collect::<Vec<_>>(),
        [RoleKind::Implementer, RoleKind::CodeReviewer,]
    );
    let mut incomplete_old = old.clone();
    let mut incomplete_corrections = corrections.clone();
    incomplete_old["probes"][4]
        .as_object_mut()
        .unwrap()
        .remove("adapter_hash");
    incomplete_corrections["probes"][2]
        .as_object_mut()
        .unwrap()
        .remove("adapter_hash");
    assert_eq!(
        attention(&[incomplete_old, incomplete_corrections], &capabilities).len(),
        2
    );
    let mut unrelated_proof = capabilities.clone();
    unrelated_proof[2]["proof"]["runtime_scopes"][0]["project_id"] = json!("another-project");
    assert_eq!(
        attention(&[old.clone(), corrections.clone()], &unrelated_proof).len(),
        2
    );

    let mut newer_failure = corrections.clone();
    newer_failure["id"] = json!("newer-failure");
    newer_failure["created_at"] = json!("2026-01-03T00:00:00Z");
    newer_failure["state"] = json!("failed");
    newer_failure["probes"] = json!([probe("code_reviewer", "failed")]);
    let newest = attention(&[old.clone(), corrections, newer_failure], &capabilities);
    assert_eq!(newest.len(), 1);
    assert_eq!(
        newest[0].id,
        "continuation:prepare_runtime_admission:newer-failure:code_reviewer"
    );
    let mut legacy = old;
    legacy["probes"] = json!([]);
    let fallback = attention(&[legacy], &capabilities);
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].role, None);
    assert!(!fallback[0].reason.contains("GROUP-IDENTITY-DUMP"));
    assert!(fallback[0]
        .details
        .as_deref()
        .unwrap()
        .contains("GROUP-IDENTITY-DUMP"));
}

#[test]
fn invalid_manifest_rejection_retires_only_for_newer_exact_proof() {
    let task = TaskDto {
        task_access: serde_json::Value::Null,
        id: "task".into(),
        project_id: "project".into(),
        knowledge: serde_json::Value::Null,
        workspace_mode: Default::default(),
        title: String::new(),
        description: String::new(),
        acceptance_criteria: vec![],
        priority: 0,
        manual_order: 0,
        lifecycle: "active".into(),
        attention: "active".into(),
        version: 1,
        archived: false,
        can_archive: false,
        draft_deletion: None,
        recipe_provenance: None,
        permission_waiting: false,
        role_overrides: json!({}),
        dependencies: vec![],
        active_attempt: Some(json!({"id":"attempt"})),
        role_settings: vec![
            json!({"role":"manager","revision":1,"effective_generation_id":"generation","config":{"provider":"codex","model":"model","effort":"high"}}),
        ],
        reviews: vec![],
        snapshots: vec![],
        review_budgets: vec![],
        legacy: json!({}),
        progress: None,
        observed_usage: None,
        workflow: None,
    };
    let session = json!({"id":"session","task_id":"task","attempt_id":"attempt","role":"manager","role_generation_id":"generation","generation_status":"exited","config_revision":1,"provider":"codex","status":"exited","resume_count":0,"transcript_epoch":"epoch","capability_current":false});
    let rejection = json!({"category":"provider_compatibility_invalid_manifest"});
    let binding = crate::provider_compatibility::BundleSet::embedded()
        .resolve(
            crate::domain::Provider::Codex,
            crate::provider_compatibility::CODEX_EXACT_VERSION,
            crate::domain::RoleKind::Manager,
        )
        .unwrap();
    let proof = json!({"compatibility":crate::provider_compatibility::AuthorityBinding::from(&binding),"model":"model","effort":"high"});
    let exact = json!({"provider":"codex","version":crate::provider_compatibility::CODEX_EXACT_VERSION,"role":"manager","mode":"interactive_pty","config_hash":"new-key","status":"supported","checked_at":"2026-01-03","proof":proof});
    let unrelated = json!({"provider":"codex","version":crate::provider_compatibility::CODEX_EXACT_VERSION,"role":"explorer","mode":"interactive_pty","config_hash":"other-key","status":"supported","checked_at":"2026-01-04","proof":proof});
    assert!(permanent_resume_rejection_is_current(
        &[task.clone()],
        &[],
        &[unrelated.clone()],
        Some("2026-01-02"),
        &rejection,
        &session
    ));
    assert!(permanent_resume_rejection_is_current(
        &[task.clone()],
        &[],
        &[exact.clone()],
        Some("2026-01-04"),
        &rejection,
        &session
    ));
    assert!(!permanent_resume_rejection_is_current(
        &[task.clone()],
        &[],
        &[unrelated.clone(), exact.clone()],
        Some("2026-01-02"),
        &rejection,
        &session
    ));
    let newer_unverified = json!({"provider":"codex","version":crate::provider_compatibility::CODEX_EXACT_VERSION,"role":"manager","mode":"interactive_pty","config_hash":"newest-key","status":"unverified","checked_at":"2026-01-05","proof":{}});
    assert!(!permanent_resume_rejection_is_current(
        &[task.clone()],
        &[],
        &[exact.clone(), newer_unverified],
        Some("2026-01-02"),
        &rejection,
        &session
    ));
    let detail = json!({"category":"provider_compatibility_invalid_manifest","role_generation_id":"generation","transcript_epoch":"epoch","resume_count":0,"attempt_id":"attempt","role":"manager","config_revision":1});
    let history = vec![
        json!({"id":"rejection","event_code":"session.resume.rejected","entity_id":"session","created_at":"2026-01-02","detail":detail}),
    ];
    let decision_actions = |evidence: &[Value]| {
        continuation_actions(
            &[],
            &[task.clone()],
            &Default::default(),
            evidence,
            &[session.clone()],
            &[],
            &[],
            &[],
            &history,
            &[],
            &[],
            &[],
            &[],
            &[],
        )
    };
    let held = decision_actions(&[unrelated.clone()]);
    assert!(held
        .iter()
        .any(|action| action.binding["session_id"] == "session"
            && action.operation == "terminal_incomplete"
            && !action.enabled));
    let released = decision_actions(&[unrelated, exact]);
    assert!(!released
        .iter()
        .any(|action| action.binding["session_id"] == "session"
            && action.operation == "terminal_incomplete"));
}
