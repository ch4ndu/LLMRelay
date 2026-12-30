use super::*;

fn m4a_assert_file_binding(path: &std::path::Path, binding: &serde_json::Value) {
    let metadata = std::fs::metadata(path).unwrap();
    assert_eq!(metadata.dev(), binding["device"].as_u64().unwrap());
    assert_eq!(metadata.ino(), binding["inode"].as_u64().unwrap());
    assert_eq!(metadata.len(), binding["bytes"].as_u64().unwrap());
    assert_eq!(
        sha256(&std::fs::read(path).unwrap()),
        binding["sha256"].as_str().unwrap()
    );
}

fn m4a_recreate_verified_boundary(paths: &InstancePaths, journal: &mut serde_json::Value) {
    let staged = PathBuf::from(journal["staged_database"].as_str().unwrap());
    std::fs::rename(&paths.database, &staged).unwrap();
    let backup = PathBuf::from(journal["backup_database"].as_str().unwrap());
    let backup_bytes = std::fs::read(backup).unwrap();
    let mut staged_file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&staged)
        .unwrap();
    staged_file.write_all(&backup_bytes).unwrap();
    staged_file.sync_all().unwrap();
    drop(staged_file);
    for item in journal["moves"].as_array_mut().unwrap() {
        let source = PathBuf::from(item["source"].as_str().unwrap());
        let quarantine = PathBuf::from(item["quarantine"].as_str().unwrap());
        if source != paths.database && source.exists() {
            std::fs::remove_file(&source).unwrap();
        }
        match item["disposition"].as_str().unwrap() {
            "moved" => std::fs::rename(quarantine, source).unwrap(),
            "absent" => assert!(!source.exists()),
            disposition => panic!("unexpected completed move disposition {disposition}"),
        }
        item["disposition"] = serde_json::Value::Null;
    }
    m4a_assert_file_binding(&staged, &journal["staged_binding"]);
    for binding in journal["live_family_before"].as_array().unwrap() {
        m4a_assert_file_binding(
            std::path::Path::new(binding["path"].as_str().unwrap()),
            binding,
        );
    }
    journal["installed"] = serde_json::Value::Bool(false);
    journal["phase"] = serde_json::Value::String("verified".into());
    m4a_write_journal(paths, journal);
}

fn m4a_assert_recovered_restore(paths: &InstancePaths, journal: &serde_json::Value) {
    assert_eq!(m4a_read_journal(paths)["phase"], "completed");
    assert_eq!(database::check(paths).unwrap()["integrity"], "ok");
    let store = Store::open_current_readonly(&paths.database).unwrap();
    let receipt = |id: &str| {
        store
            .operation_receipt(id, "human_control", "journal", id)
            .unwrap()
    };
    assert_eq!(receipt("before"), Some(serde_json::json!({"id":"before"})));
    assert_eq!(receipt("after"), None);
    let staged = PathBuf::from(journal["staged_database"].as_str().unwrap());
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", staged.display()));
        assert!(
            !sidecar.exists(),
            "staged verifier left {}",
            sidecar.display()
        );
    }
    let live_metadata = std::fs::metadata(&paths.database).unwrap();
    assert_eq!(
        live_metadata.dev(),
        journal["staged_binding"]["device"].as_u64().unwrap()
    );
    assert_eq!(
        live_metadata.ino(),
        journal["staged_binding"]["inode"].as_u64().unwrap()
    );
    m4a_assert_quarantine(journal);
}

fn m4a_assert_quarantine(journal: &serde_json::Value) {
    let quarantine = PathBuf::from(journal["quarantine"].as_str().unwrap());
    for binding in journal["live_family_before"].as_array().unwrap() {
        let source = PathBuf::from(binding["path"].as_str().unwrap());
        m4a_assert_file_binding(&quarantine.join(source.file_name().unwrap()), binding);
    }
}

fn m4a_prepare_installing_boundary(paths: &InstancePaths, journal: &mut serde_json::Value) {
    m4a_recreate_verified_boundary(paths, journal);
    for item in journal["moves"].as_array_mut().unwrap() {
        let source = PathBuf::from(item["source"].as_str().unwrap());
        if source.exists() {
            std::fs::rename(&source, PathBuf::from(item["quarantine"].as_str().unwrap())).unwrap();
            item["disposition"] = serde_json::Value::String("moved".into());
        } else {
            item["disposition"] = serde_json::Value::String("absent".into());
        }
    }
    journal["phase"] = serde_json::Value::String("installing".into());
    m4a_write_journal(paths, journal);
}

fn m4a_prepare_hold_pending_boundary(paths: &InstancePaths, journal: &mut serde_json::Value) {
    m4a_prepare_installing_boundary(paths, journal);
    std::fs::rename(
        PathBuf::from(journal["staged_database"].as_str().unwrap()),
        &paths.database,
    )
    .unwrap();
    journal["installed"] = serde_json::Value::Bool(true);
    journal["phase"] = serde_json::Value::String("hold_pending".into());
    m4a_write_journal(paths, journal);
}

fn m4a_restore_file_snapshot(
    paths: &InstancePaths,
    journal: &serde_json::Value,
) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut files = vec![
        paths.state.join("database-restore-journal.json"),
        PathBuf::from(journal["staged_database"].as_str().unwrap()),
    ];
    for item in journal["moves"].as_array().unwrap() {
        files.push(PathBuf::from(item["source"].as_str().unwrap()));
        files.push(PathBuf::from(item["quarantine"].as_str().unwrap()));
    }
    files.sort();
    files.dedup();
    files
        .into_iter()
        .map(|path| {
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => panic!("snapshot {}: {error}", path.display()),
            };
            (path, bytes)
        })
        .collect()
}

fn m4a_assert_recovery_refusal_preserves_files(
    paths: &InstancePaths,
    journal: &serde_json::Value,
    expected_error: &str,
) {
    let before = m4a_restore_file_snapshot(paths, journal);
    let error = database::recover_interrupted_restore_locked(paths)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(expected_error),
        "unexpected refusal: {error}"
    );
    assert_eq!(m4a_restore_file_snapshot(paths, journal), before);
}

#[test]
fn m4a_readonly_and_restore_leave_incompatible_database_untouched() {
    let paths = m4a_paths("readonly");
    assert!(!paths.database.exists());
    let missing = database::inspect(&paths).unwrap_err().to_string();
    assert!(missing.contains("read-only") || missing.contains("unable to open"));
    assert!(!paths.database.exists());

    drop(Store::open(&paths.database).unwrap());
    let current = database::inspect(&paths).unwrap()["schema_version"]
        .as_u64()
        .unwrap();
    let live = Connection::open(&paths.database).unwrap();
    live.pragma_update(None, "journal_mode", "WAL").unwrap();
    live.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    live.execute_batch(
        "CREATE TABLE live_marker(value TEXT NOT NULL);
         INSERT INTO live_marker(value) VALUES('checkpointed');
         PRAGMA wal_checkpoint(TRUNCATE);
         BEGIN IMMEDIATE;
         UPDATE live_marker SET value='committed-in-wal';
         PRAGMA user_version=1;
         COMMIT;",
    )
    .unwrap();
    let main_bytes = std::fs::read(&paths.database).unwrap();
    assert_eq!(
        u64::from(u32::from_be_bytes(main_bytes[60..64].try_into().unwrap())),
        current
    );
    assert!(
        std::fs::metadata(format!("{}-wal", paths.database.display()))
            .unwrap()
            .len()
            > 0
    );
    let unsupported = database::check(&paths).unwrap_err().to_string();
    assert!(unsupported.contains("unsupported database schema version 1"));
    assert_eq!(
        live.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        live.query_row("SELECT value FROM live_marker", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap(),
        "committed-in-wal"
    );

    let source = m4a_paths("readonly-restore-source");
    Store::open(&source.database).unwrap();
    let backup = m4a_backup_path(&database::backup(&source, None).unwrap());
    let live_family = [
        paths.database.clone(),
        PathBuf::from(format!("{}-wal", paths.database.display())),
        PathBuf::from(format!("{}-shm", paths.database.display())),
    ];
    let before = live_family
        .iter()
        .map(|path| {
            let metadata = std::fs::metadata(path).unwrap();
            (metadata.dev(), metadata.ino(), std::fs::read(path).unwrap())
        })
        .collect::<Vec<_>>();

    let refusal = database::restore(&paths, &backup).unwrap_err().to_string();

    assert!(refusal.contains("unsupported database schema version 1"));
    assert!(!paths.state.join("database-restore-journal.json").exists());
    assert!(!paths.state.join("database-quarantine").exists());
    for (index, path) in live_family.iter().enumerate() {
        let metadata = std::fs::metadata(path).unwrap();
        assert_eq!(metadata.dev(), before[index].0);
        assert_eq!(metadata.ino(), before[index].1);
        if index != 2 {
            assert_eq!(std::fs::read(path).unwrap(), before[index].2);
        }
    }
    assert_eq!(
        live.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        live.query_row("SELECT value FROM live_marker", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap(),
        "committed-in-wal"
    );
}

#[test]
fn m4a_readable_inventory_failure_aborts_before_displacement() {
    let source = m4a_paths("capture-source");
    Store::open(&source.database).unwrap();
    let backup = m4a_backup_path(&database::backup(&source, None).unwrap());
    let target = m4a_paths("capture-target");
    Store::open(&target.database).unwrap();
    let connection = Connection::open(&target.database).unwrap();
    connection
        .pragma_update(None, "foreign_keys", "OFF")
        .unwrap();
    connection.execute_batch("DROP TABLE sessions").unwrap();
    drop(connection);
    let before = std::fs::read(&target.database).unwrap();

    let error = database::restore(&target, &backup).unwrap_err().to_string();

    assert!(error.contains("capture inventory from readable displaced database"));
    assert_eq!(std::fs::read(&target.database).unwrap(), before);
    assert!(!target.state.join("database-restore-journal.json").exists());
    assert!(!target.state.join("database-quarantine").exists());
}

#[test]
fn m4a_restore_rejects_symlinked_live_database_before_journaling() {
    let source = m4a_paths("live-link-source");
    Store::open(&source.database).unwrap();
    let backup = m4a_backup_path(&database::backup(&source, None).unwrap());
    let target = m4a_paths("live-link-target");
    let outside = target.root.with_extension("outside.sqlite3");
    std::fs::copy(&source.database, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &target.database).unwrap();

    let error = database::restore(&target, &backup).unwrap_err().to_string();

    assert!(error.contains("live database files must be regular"));
    assert!(std::fs::symlink_metadata(&target.database)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!target.state.join("database-restore-journal.json").exists());
}

#[test]
fn m4a_instance_lock_refuses_backup_before_snapshot_writes() {
    let paths = m4a_paths("lock");
    Store::open(&paths.database).unwrap();
    let backup_root = paths.root.with_extension("lock-backups");
    let _lock = database::InstanceLock::acquire(&paths).unwrap();
    let error = database::backup(&paths, Some(&backup_root))
        .unwrap_err()
        .to_string();
    assert!(error.contains("another AgentPane instance owns"));
    assert!(!backup_root.exists());

    let symlink_paths = m4a_paths("lock-symlink");
    let outside = symlink_paths.state.join("outside-lock");
    std::fs::write(&outside, b"not the stable lock inode").unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&outside, &symlink_paths.lock_file).unwrap();
    let symlink_error = database::InstanceLock::acquire(&symlink_paths)
        .err()
        .unwrap()
        .to_string();
    assert!(symlink_error.contains("open instance lock"));
}

#[test]
fn m4a_backup_captures_wal_and_rejects_changed_snapshot_bytes() {
    let paths = m4a_paths("backup");
    Store::open(&paths.database).unwrap();
    Connection::open(&paths.database)
        .unwrap()
        .execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,queue_paused,created_at,updated_at)
             VALUES('wal-project','WAL project','/tmp','wal-identity','base',1,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )
        .unwrap();
    let result = database::backup(&paths, None).unwrap();
    let snapshot = m4a_backup_path(&result);
    let snapshot_database = snapshot.join("database.sqlite3");
    let snapshot_wal = PathBuf::from(format!("{}-wal", snapshot_database.display()));
    let snapshot_shm = PathBuf::from(format!("{}-shm", snapshot_database.display()));
    assert!(!snapshot_wal.exists() && !snapshot_shm.exists());
    assert!(database::verify(&snapshot).unwrap()["verified"] == true);
    assert!(!snapshot_wal.exists() && !snapshot_shm.exists());
    let snapshot_connection = Connection::open(&snapshot_database).unwrap();
    assert_eq!(
        snapshot_connection
            .query_row(
                "SELECT display_name FROM projects WHERE id='wal-project'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "WAL project"
    );
    drop(snapshot_connection);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&snapshot_database)
        .unwrap()
        .write_all(b"changed")
        .unwrap();
    let changed = database::verify(&snapshot).unwrap_err().to_string();
    assert!(changed.contains("length mismatch") || changed.contains("SHA-256 mismatch"));
}

#[test]
fn m4a_knowledge_roundtrip_retains_manifests_but_requires_revalidation_and_sanitizes_export() {
    use agentpane::domain::{
        KnowledgeManifestBinding, KnowledgeMutationRequest, KnowledgeUserActor,
    };
    let source = Fixture::new("m4a-knowledge");
    seed_attempt(&source, "planning");
    source.execute_batch(
        "UPDATE tasks SET lifecycle='backlog' WHERE id='t';
        UPDATE attempts SET status='completed' WHERE id='a';
        INSERT INTO task_comments(id,task_id,body,actor_kind,created_at)
        VALUES('knowledge-source','t','PRIVATE-KNOWLEDGE-SOURCE-SENTINEL','human','now');",
    );
    let actor = KnowledgeUserActor {
        user_id: "fixture-human".into(),
    };
    let draft: KnowledgeMutationRequest = serde_json::from_value(serde_json::json!({
        "operation_id":"roundtrip-draft", "project_id":"p", "mutation":{"kind":"draft",
        "entry_id":null,"expected_version":null,"body":{"title":"PRIVATE-KNOWLEDGE-TITLE",
        "statement":"PRIVATE-KNOWLEDGE-STATEMENT-SENTINEL","category":"PRIVATE-KNOWLEDGE-CATEGORY",
        "tags":["PRIVATE-KNOWLEDGE-TAG"],"sources":[{"kind":"historical","source":{
            "task_id":"t","attempt_id":null,"kind":"comment","id":"knowledge-source"}},
            {"kind":"user_assertion"}]}}}))
    .unwrap();
    let entry = source.store.knowledge_mutate(&actor, &draft).unwrap();
    let approve = serde_json::from_value(serde_json::json!({
        "operation_id":"roundtrip-approve","project_id":"p","mutation":{"kind":"approve",
        "entry_id":entry.id,"expected_version":entry.version,"revision_id":entry.latest_draft_id,
        "replaces_revision_id":null}}))
    .unwrap();
    let entry = source.store.knowledge_mutate(&actor, &approve).unwrap();
    let revision = entry.approved_revision_id.as_ref().unwrap();
    let selection = vec![task_knowledge_selection(&source, &entry)];
    let request = task_knowledge_request(&source, "p", "t", selection, None);
    let preview = source.store.knowledge_preview(&request).unwrap();
    {
        let mut connection = source.connection();
        let tx = connection.transaction().unwrap();
        let manifest = agentpane::knowledge::prepare_knowledge_manifest_in(
            &tx,
            &request,
            &preview.fingerprint,
            KnowledgeManifestBinding::TaskAttempt {
                attempt_id: "a".into(),
            },
        )
        .unwrap();
        agentpane::knowledge::insert_knowledge_manifest_in(&tx, &manifest).unwrap();
        tx.commit().unwrap();
    }
    let manifests_sql = "SELECT json_group_array(json_object('id',id,'body',manifest_json,'hash',manifest_hash)) FROM (SELECT * FROM knowledge_manifests ORDER BY id)";
    let manifests = source.scalar::<String>(manifests_sql);
    let revision_json = source.scalar::<String>("SELECT body_json FROM knowledge_revisions");
    let receipts_sql = "SELECT json_group_array(result_json) FROM (SELECT result_json FROM knowledge_operation_receipts ORDER BY operation_id)";
    let receipts = source.scalar::<String>(receipts_sql);
    let events =
        serde_json::to_value(source.store.knowledge_history("p", &entry.id, 0).unwrap()).unwrap();
    let observations = source.scalar::<i64>("SELECT COUNT(*) FROM knowledge_observations");
    let retained_observations_sql = "SELECT json_group_array(observation_json) FROM (SELECT observation_json FROM knowledge_observations WHERE json_extract(observation_json,'$.restore_operation_id') IS NULL ORDER BY rowid)";
    let retained_observations = source.scalar::<String>(retained_observations_sql);
    let mut paths = m4a_paths("knowledge-source");
    paths.database = source.database.clone();
    paths.state = source.root.clone();
    let backup = m4a_backup_path(&database::backup(&paths, None).unwrap());
    let snapshot = Connection::open_with_flags(
        backup.join("database.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    assert_eq!(
        snapshot
            .query_row(manifests_sql, [], |row| row.get::<_, String>(0))
            .unwrap(),
        manifests
    );
    assert_eq!(
        snapshot
            .query_row("SELECT body_json FROM knowledge_revisions", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
        revision_json
    );
    assert_eq!(
        snapshot
            .query_row(receipts_sql, [], |row| row.get::<_, String>(0))
            .unwrap(),
        receipts
    );
    assert_eq!(
        snapshot
            .query_row(retained_observations_sql, [], |row| row.get::<_, String>(0))
            .unwrap(),
        retained_observations
    );
    assert_eq!(
        snapshot
            .query_row(
                "SELECT body FROM task_comments WHERE id='knowledge-source'",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
        "PRIVATE-KNOWLEDGE-SOURCE-SENTINEL"
    );
    drop(snapshot);
    let target = m4a_paths("knowledge-target");
    database::restore(&target, &backup).unwrap();
    let restored = Fixture {
        root: target.root.clone(),
        database: target.database.clone(),
        store: Store::open(&target.database).unwrap(),
        synthetic_bundles: None,
    };
    assert_eq!(restored.scalar::<String>(manifests_sql), manifests);
    assert_eq!(
        restored.scalar::<String>("SELECT body_json FROM knowledge_revisions"),
        revision_json
    );
    assert_eq!(restored.scalar::<String>(receipts_sql), receipts);
    assert_eq!(
        restored.scalar::<String>(retained_observations_sql),
        retained_observations
    );
    for retained in serde_json::from_str::<Vec<serde_json::Value>>(&manifests).unwrap() {
        let historical = restored
            .store
            .knowledge_manifest("p", retained["id"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            serde_json::to_value(historical).unwrap(),
            serde_json::from_str::<serde_json::Value>(retained["body"].as_str().unwrap()).unwrap()
        );
    }
    assert_eq!(
        serde_json::to_value(restored.store.knowledge_history("p", &entry.id, 0).unwrap()).unwrap(),
        events
    );
    assert_eq!(
        restored.scalar::<i64>("SELECT COUNT(*) FROM knowledge_observations"),
        observations + 1
    );
    assert_eq!(
        restored
            .store
            .knowledge_entry("p", &entry.id)
            .unwrap()
            .approved_revision_id
            .as_ref(),
        Some(revision)
    );
    let observation = restored
        .store
        .knowledge_freshness("p", &entry.id, revision)
        .unwrap();
    assert_eq!(
        observation.state,
        agentpane::domain::KnowledgeFreshness::NeedsRevalidation
    );
    assert!(observation.restore_operation_id.is_some());
    assert!(restored
        .store
        .knowledge_preview(&request)
        .unwrap_err()
        .to_string()
        .contains("Revalidate"));
    let mut new_request = request.clone();
    new_request.selection[0].observation_fingerprint = observation.fingerprint.clone();
    new_request.selection[0].acknowledged_warning = true;
    assert!(restored
        .store
        .knowledge_preview(&new_request)
        .unwrap_err()
        .to_string()
        .contains("Revalidate"));
    let refreshed = restored
        .store
        .knowledge_revalidate(
            &actor,
            "p",
            "roundtrip-refresh",
            &entry.id,
            revision,
            entry.version,
            &observation.fingerprint,
        )
        .unwrap();
    assert_eq!(
        refreshed.state,
        agentpane::domain::KnowledgeFreshness::Verified
    );
    new_request.selection[0].observation_fingerprint = refreshed.fingerprint;
    restored.store.knowledge_preview(&new_request).unwrap();
    assert_eq!(restored.scalar::<String>(manifests_sql), manifests);
    // Revalidation is a source observation, never an execution or resume grant.
    assert!(
        Scheduler::new(restored.store.clone(), target.artifacts.clone())
            .claim_next()
            .unwrap_err()
            .to_string()
            .contains("database restore hold")
    );
    let delete = HumanCommand::DeleteDraftTask {
        operation_id: "delete-knowledge-history".into(),
        task_id: "t".into(),
        expected_version: 1,
    };
    assert!(workflow::execute(&source.store, &delete)
        .unwrap_err()
        .to_string()
        .contains("never started"));
    let state = workflow::state(&source.store).unwrap();
    assert!(
        !state
            .tasks
            .iter()
            .find(|task| task.id == "t")
            .unwrap()
            .draft_deletion
            .as_ref()
            .unwrap()
            .allowed
    );
    let connection = source.connection();
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    for sql in [
        "DELETE FROM attempts WHERE id='a'",
        "DELETE FROM projects WHERE id='p'",
        "DELETE FROM knowledge_manifests",
        "DELETE FROM knowledge_manifest_items",
    ] {
        assert!(connection.execute(sql, []).is_err(), "allowed {sql}");
    }
    drop(connection);
    assert_eq!(source.scalar::<String>(manifests_sql), manifests);
    assert_eq!(restored.scalar::<String>(manifests_sql), manifests);
    let output = target.root.join("sanitized-knowledge.zip");
    agentpane::export::export_sanitized(&target, &output).unwrap();
    let exported = String::from_utf8_lossy(&std::fs::read(&output).unwrap()).into_owned();
    assert!(!exported.contains("PRIVATE-KNOWLEDGE-"), "{exported}");
    assert!(exported.contains(
        &source.scalar::<String>("SELECT id FROM knowledge_manifests WHERE attempt_id='a'")
    ));
    assert!(exported.contains(&preview.block_hash));
    assert!(exported.contains("\"availability\": \"Frozen and available in context\""));
}

#[test]
fn m4a_restore_revokes_old_authority_and_persists_execution_hold() {
    let source = Fixture::new("m4a-authority-source");
    seed_attempt(&source, "implementation");
    seed_session_for_provider(
        &source,
        "a",
        "implementer",
        "m4a-generation",
        "m4a-session",
        "running",
        Provider::Codex,
    );
    source.execute(
        "INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
         VALUES('m4a-credential','m4a-generation',?1,'[\"report_result\"]','2026-01-01T00:00:00Z')",
        params![auth::hash_secret("m4a-old-token")],
    );
    source.execute_batch(
        "UPDATE attempts SET phase='checks',candidate_hash='m4a-candidate',selected_checks_revision=1 WHERE id='a';
         INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,
           command_kind,executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,
           relevant_inputs_json,invalidation_json,original_text)
         VALUES('m4a-check','p','synthetic-seeded-config','focused','focused','argv',
           '/usr/bin/true','[]','/tmp',60,'[]','[]','[]','fixture check');
         INSERT INTO trip_selected_checks(attempt_id,revision,check_id,required,selected_by_generation_id,created_at)
         VALUES('a',1,'m4a-check',1,'m4a-generation','2026-01-01T00:00:00Z');
         INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
         VALUES('m4a-guidance','a','m4a-generation','old pending guidance','delivery_unknown',
           'ambiguous before restore','2026-01-01T00:00:00Z');
         INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
           max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
         VALUES('pv-uncertain','pv-op-1','h','p','[]',2,1,'cancel_requested','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
               ('pv-settled','pv-op-2','h','p','[]',2,1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,
           state,created_at,updated_at)
         VALUES('pv-running','pv-uncertain',0,'codex','model','low','k0','running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
               ('pv-unstarted','pv-uncertain',1,'codex','model','low','k1','pending','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
               ('pv-done','pv-settled',0,'codex','model','low','k2','succeeded','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
               ('pv-waiting','pv-settled',1,'codex','model','low','k3','pending','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
    );
    source.execute(
        "INSERT INTO restart_candidates(session_id,attempt_id,task_id,source,state,reason,requested_by,result_json,created_at,updated_at)
         VALUES('m4a-session','a','t','planned_shutdown','queued_capacity','fixture','human',?1,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        params![queued_restart_result_json(
            "restore-batch",
            "m4a-session",
            2,
            4,
            Some("2099-01-01T00:00:00Z")
        )],
    );
    let mut source_paths = m4a_paths("authority-source");
    source_paths.database = source.database.clone();
    source_paths.state = source.root.clone();
    let backup = m4a_backup_path(&database::backup(&source_paths, None).unwrap());

    let target = m4a_paths("authority-target");
    database::restore(&target, &backup).unwrap();
    let restored = Store::open(&target.database).unwrap();
    assert_restart_accounting(
        &target.database,
        "m4a-session",
        "cancelled:restore-batch:terminated:2:4:preserved",
    );
    let denied = restored
        .role_context("m4a-old-token")
        .unwrap_err()
        .to_string();
    assert!(denied.contains("database restore hold"));
    let scheduler_denied = Scheduler::new(restored.clone(), target.artifacts.clone())
        .claim_next()
        .unwrap_err()
        .to_string();
    assert!(scheduler_denied.contains("database restore hold"));
    let restored_fixture = Fixture {
        root: target.root.clone(),
        database: target.database.clone(),
        store: restored.clone(),
        synthetic_bundles: None,
    };
    let exact_command_hash = agentpane::store::json_hash(&serde_json::json!({
        "kind":"argv","executable":"/usr/bin/true","arguments":"[]","shell":null,"cwd":"/tmp"
    }))
    .unwrap();
    let scope_hash = agentpane::store::json_hash(&serde_json::json!({
        "attempt_id":"a","candidate_hash":"m4a-candidate","check_id":"m4a-check",
        "selected_revision":1,"cwd":"/tmp"
    }))
    .unwrap();
    for lifetime in ["once", "reusable", "family"] {
        let error = execute_trip(
            &restored_fixture,
            &target,
            &format!("held-check-{lifetime}"),
            &TripHumanAction::AuthorizeCheck {
                attempt_id: "a".into(),
                check_id: "m4a-check".into(),
                selected_revision: 1,
                exact_command_hash: exact_command_hash.clone(),
                scope_hash: scope_hash.clone(),
                decision: "approved".into(),
                lifetime: lifetime.into(),
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("database restore hold"));
    }
    let app = Application::new(
        target.clone(),
        restored.clone(),
        std::env::current_exe().unwrap(),
    )
    .unwrap();
    let downstream_state = || {
        Connection::open(&target.database)
            .unwrap()
            .query_row(
                "SELECT
                   (SELECT COUNT(*) FROM permission_requests) || ':' ||
                   (SELECT COUNT(*) FROM permission_rules) || ':' ||
                   (SELECT COUNT(*) FROM trip_check_authorizations) || ':' ||
                   (SELECT COUNT(*) FROM check_runs) || ':' ||
                   (SELECT state FROM guidance_messages WHERE id='m4a-guidance') || ':' ||
                   (SELECT COUNT(*) FROM operation_receipts)",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    let before_direct_entries = downstream_state();
    let context = RoleContext {
        project_id: "p".into(),
        task_id: "t".into(),
        attempt_id: "a".into(),
        role_generation_id: "m4a-generation".into(),
        session_id: "m4a-session".into(),
        credential_id: "m4a-credential".into(),
        transcript_epoch: "e".into(),
        role: RoleKind::Implementer,
        provider: Provider::Codex,
        configuration_revision: 1,
        lane_id: "default".into(),
        permissions: Vec::new(),
    };
    let permission_error = agentpane::permissions::begin_request(
        &restored,
        &context,
        &serde_json::json!({"tool_name":"shell","tool_input":{"command":"true"}}),
        "held-boot",
        "held-nonce",
    )
    .unwrap_err()
    .to_string();
    assert!(permission_error.contains("database restore hold"));
    let mut decision_connection = Connection::open(&target.database).unwrap();
    let decision_tx = decision_connection.transaction().unwrap();
    let decision_error = agentpane::permissions::apply_human_decision(
        &restored,
        &decision_tx,
        "held-decision",
        "missing-request",
        0,
        PermissionDecision::ApproveOnce,
        None,
        "must remain held",
    )
    .unwrap_err()
    .to_string();
    assert!(decision_error.contains("database restore hold"));
    drop(decision_tx);
    for error in [
        app.checks.run_selected("a", "m4a-check").unwrap_err(),
        app.roles.deliver_guidance("m4a-guidance").unwrap_err(),
        app.coordinator_tick().unwrap_err(),
        app.resume_restart_sessions("held-restart", None)
            .unwrap_err(),
        app.resume_validation("m4a-session", "unchanged prompt")
            .unwrap_err(),
        app.resume_role_session("m4a-session", "unchanged prompt")
            .unwrap_err(),
        app.launch_validation(ValidationLaunchRequest {
            operation_id: "held-validation-launch".into(),
            cell: "L01".into(),
            provider: Provider::Codex,
            role: RoleKind::Explorer,
            project_path: PathBuf::from("/tmp"),
            model: "fixture".into(),
            effort: "medium".into(),
            prompt: "must not launch".into(),
        })
        .unwrap_err(),
        app.launch_workflow_validation(WorkflowValidationRequest {
            launch: ValidationLaunchRequest {
                operation_id: "held-workflow-validation-launch".into(),
                cell: "L05".into(),
                provider: Provider::Codex,
                role: RoleKind::Implementer,
                project_path: PathBuf::from("/tmp"),
                model: "fixture".into(),
                effort: "medium".into(),
                prompt: "must not launch".into(),
            },
            task_id: "t".into(),
            attempt_id: Some("a".into()),
        })
        .unwrap_err(),
    ] {
        assert!(error.to_string().contains("database restore hold"));
    }
    assert_eq!(downstream_state(), before_direct_entries);
    let connection = Connection::open(&target.database).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT revoked_at IS NOT NULL FROM role_credentials WHERE id='m4a-credential'",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap(),
        true
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT auto_resume_eligible FROM instance_settings WHERE singleton=1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT (SELECT COUNT(*) FROM trip_check_authorizations) +
                        (SELECT COUNT(*) FROM trip_check_permission_rules)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT state || ':' || reason FROM guidance_messages WHERE id='m4a-guidance'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "abandoned:database restore invalidated ambiguous or in-flight delivery"
    );
    // An uncertain check keeps its batch open with the cancellation intact;
    // only a batch whose checks all settled is finished.
    assert_eq!(
        connection
            .query_row(
                "SELECT group_concat(id || ':' || state, ',') FROM (
                   SELECT id,state FROM provider_validation_batches
                   UNION ALL SELECT id,state FROM provider_validation_invocations ORDER BY id)",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "pv-done:succeeded,pv-running:delivery_unknown,pv-settled:finished,\
         pv-uncertain:cancel_requested,pv-unstarted:cancelled,pv-waiting:cancelled"
    );
    database::recover_interrupted_restore_locked(&target).unwrap();
    assert_eq!(
        Connection::open(&target.database)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        1
    );
}

#[test]
fn m4a_restore_claim_and_freeze_recovery_reaches_paused_release() {
    restore_claim_and_freeze(false);
}

#[test]
fn m4a_restore_interrupted_end_retains_claim_until_explicit_retry() {
    restore_claim_and_freeze(true);
}

fn restore_claim_and_freeze(ending: bool) {
    use agentpane::domain::{EndChoice, EndPhase};

    let source = Fixture::new("m4a-claim-freeze-source");
    seed_attempt(&source, "implementation");
    source.execute_batch(
        "UPDATE projects SET repository_path='/tmp';
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('selected','p','Pending Start','ready','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO task_start_requests(task_id,start_id,version,scope_hash)
         VALUES('selected','start-before-backup',1,'reviewed');
         INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
         VALUES('restore-claim','t','a','restore-identity','reserved','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO freeze_intents(id,attempt_id,kind,state,created_at,updated_at)
         VALUES('restore-freeze','a','code_review','capturing','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
    );
    if ending {
        source.execute_batch(
            "INSERT INTO launch_permits(id,attempt_id,role,settings_revision,state,created_at)
            VALUES('reserved-before-restore','a','implementer',1,'reserved','now')",
        );
        let end = task_end_record(&source, "t");
        workflow::execute(
            &source.store,
            &HumanCommand::EndTask {
                operation_id: "end-at-restore".into(),
                task_id: "t".into(),
                expected_version: end.version,
                review_key: end.review_key,
                choice: EndChoice::Keep,
            },
        )
        .unwrap();
        assert_eq!(task_end_record(&source, "t").phase, EndPhase::Stopping);
    }
    let mut source_paths = m4a_paths("claim-freeze-source");
    source_paths.database = source.database.clone();
    source_paths.state = source.root.clone();
    let backup = m4a_backup_path(&database::backup(&source_paths, None).unwrap());
    let target = m4a_paths("claim-freeze-target");
    database::restore(&target, &backup).unwrap();
    let restored = Store::open(&target.database).unwrap();

    let hold = workflow::state(&restored)
        .unwrap()
        .decisions
        .into_iter()
        .find(|decision| decision.subject.recovery_id.as_deref() == Some("database-restore-hold"))
        .unwrap();
    assert_eq!(hold.decision_schema, 1);
    assert!(hold
        .prerequisites
        .iter()
        .any(|item| item.evidence["id"] == "restore-claim"));
    assert!(hold
        .prerequisites
        .iter()
        .any(|item| item.evidence["id"] == "restore-freeze"));
    assert!(hold
        .prerequisites
        .iter()
        .any(|item| item.code == "restore.boot_identity"
            && item.state == agentpane::domain::DecisionEvidenceState::Unknown));

    for ordinal in 0..2 {
        if ending {
            let end = workflow::state(&restored)
                .unwrap()
                .task_end
                .into_iter()
                .find(|record| record.task_id == "t")
                .unwrap();
            assert_eq!(end.phase, EndPhase::Unavailable);
            assert!(end.review_key.is_empty());
            assert!(database::release_hold(&target).is_err());
        }
        let version = Connection::open(&target.database)
            .unwrap()
            .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap();
        workflow::execute(
            &restored,
            &HumanCommand::ResolveRecovery {
                operation_id: format!("restore-local-recovery-{ordinal}"),
                task_id: "t".into(),
                attempt_id: "a".into(),
                recovery_id: Connection::open(&target.database).unwrap().query_row("SELECT id FROM recovery_records WHERE attempt_id='a' AND state='attention_required' AND id!='database-restore-hold' ORDER BY id LIMIT 1", [], |row| row.get::<_, String>(0)).unwrap(),
            session_id: None,
                expected_version: version,
                decision: "confirm_quiescent".into(),
                evidence:
                    "exclusive restore recovery verified the local prelaunch and freeze boundaries"
                        .into(),
            },
        )
        .unwrap();
    }
    let connection = Connection::open(&target.database).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT state FROM claims WHERE id='restore-claim'",
                [],
                |row| { row.get::<_, String>(0) }
            )
            .unwrap(),
        if ending { "unknown" } else { "cancelled" }
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT state FROM freeze_intents WHERE id='restore-freeze'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "abandoned"
    );
    assert_eq!(
        connection
            .query_row("SELECT status FROM attempts WHERE id='a'", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
        "held"
    );
    assert_eq!(
        connection
            .query_row("SELECT attention FROM tasks WHERE id='t'", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap(),
        "paused"
    );
    drop(connection);
    database::release_hold(&target).unwrap();
    let released = workflow::state(&restored).unwrap();
    assert!(released.start_requests.is_empty());
    let selected = released
        .tasks
        .iter()
        .find(|task| task.id == "selected")
        .unwrap();
    assert_eq!(selected.lifecycle, "backlog");
    assert_eq!(selected.version, 2);
    assert_eq!(selected.attention, "paused");
    if ending {
        let fixture = Fixture {
            root: target.root.clone(),
            database: target.database.clone(),
            store: restored,
            synthetic_bundles: None,
        };
        let held = task_end_record(&fixture, "t");
        assert_eq!(held.phase, EndPhase::Held);
        assert_eq!(held.end_id.as_deref(), Some("end-at-restore"));
        assert_eq!(held.version, 4);
        assert!(!held.review_key.is_empty());
        fixture.assert_scalar::<String>(
            "SELECT lifecycle || ':' || attention FROM tasks WHERE id='t'",
            "ending:paused".into(),
        );
        let fixture = fixture.with_synthetic_claude();
        let app = single_agent_application(&fixture);
        assert_ne!(app.coordinator_tick().unwrap()["action"], "task.ended");
        fixture.assert_scalar::<String>(
            "SELECT state FROM claims WHERE id='restore-claim'",
            "unknown".into(),
        );
        assert!(fixture
            .connection()
            .execute(
                "UPDATE claims SET state='cancelled' WHERE id='restore-claim'",
                []
            )
            .is_err());
        app.execute_human_command(&HumanCommand::RetryEndTask {
            operation_id: "retry-restored-end".into(),
            task_id: "t".into(),
            expected_version: held.version,
            review_key: held.review_key,
            end_id: held.end_id.unwrap(),
        })
        .unwrap();
        assert_eq!(app.coordinator_tick().unwrap()["action"], "task.ended");
        assert_eq!(task_end_record(&fixture, "t").phase, EndPhase::Ended);
        fixture.assert_scalar::<String>(
            "SELECT state FROM claims WHERE id='restore-claim'",
            "cancelled".into(),
        );
        fixture.assert_scalar::<i64>("SELECT COUNT(*) FROM sessions", 0);
    }
}

fn m4a_process_recovery_source() -> (Fixture, String, String) {
    let source = Fixture::new("m4a-process-recovery-source");
    seed_attempt(&source, "checks");
    seed_session(
        &source,
        "a",
        "implementer",
        "restore-generation",
        "restore-session",
        "interrupt_requested",
    );
    let prior_boot = m4a_prior_boot_identity();
    let anchor = serde_json::json!({
        "pid":429496729_u32,
        "process_group_id":429496729,
        "native_start_marker":"prior-restore-process",
        "boot_identity":&prior_boot,
    })
    .to_string();
    source.execute("UPDATE projects SET repository_path='/tmp'", []);
    source.execute(
        "UPDATE sessions SET recovery_root_pid=429496729,recovery_process_group_id=429496729,
           recovery_anchor_json=?1,launch_boot_identity=?2,desired_running=1,
           interrupt_requested_at='2026-01-01T00:00:00Z' WHERE id='restore-session'",
        params![&anchor, &prior_boot],
    );
    source.execute(
        "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,
           evidence_json,created_at,recovery_root_pid,recovery_process_group_id,recovery_anchor_json,
           launch_boot_identity)
         VALUES('restore-check','a','candidate','/usr/bin/true','[]','/tmp','running','{}',
           '2026-01-01T00:00:00Z',429496729,429496729,?1,?2)",
        params![&anchor, &prior_boot],
    );
    source.execute(
        "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
         VALUES('restore-process-claim','t','a','restore-process-identity','running',
           '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        [],
    );
    (source, anchor, prior_boot)
}

#[test]
fn m4a_restore_interrupted_end_rechecks_session_and_check_before_release() -> anyhow::Result<()> {
    use agentpane::domain::{EndChoice, EndPhase};

    let (source, _, prior_boot) = m4a_process_recovery_source();
    // An interruption recorded before backup and the new restore record both need confirmation.
    source.execute_batch(
        "UPDATE check_runs SET status='recovery_required' WHERE id='restore-check';
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
         VALUES('prior-check','a','attention_required',
            json_object('check_id','restore-check','observation','recorded_processes_absent','replacement_allowed',0),
            '2020-01-01T00:00:00Z','2020-01-01T00:00:00Z')",
    );
    let repo = workspace::inspect(&source.repository("restored-end"))?;
    source.execute("UPDATE claims SET repository_identity=?1", [&repo.identity]);
    source.execute(
        "UPDATE projects SET repository_path=?1,repository_identity=?2",
        params![repo.root.to_string_lossy(), repo.identity],
    );
    source.execute(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
           policy_json,state,created_at,updated_at)
         VALUES('workspace','a',?1,?2,'base','base','{}','ready','now','now')",
        params![repo.identity, repo.root.to_string_lossy()],
    );
    let end = task_end_record(&source, "t");
    workflow::execute(
        &source.store,
        &HumanCommand::EndTask {
            operation_id: "end-before-reboot".into(),
            task_id: "t".into(),
            expected_version: end.version,
            review_key: end.review_key,
            choice: EndChoice::Keep,
        },
    )?;
    let mut paths = m4a_paths("end-process-source");
    paths.database = source.database.clone();
    paths.state = source.root.clone();
    let target = m4a_paths("end-process-target");
    database::restore(&target, &m4a_backup_path(&database::backup(&paths, None)?))?;
    let restored = Fixture {
        root: target.root.clone(),
        database: target.database.clone(),
        store: Store::open(&target.database)?,
        synthetic_bundles: None,
    };
    for session_id in [Some("restore-session".to_owned()), None, None] {
        let recovery_id = restored.scalar::<String>(
            "SELECT id FROM recovery_records WHERE attempt_id='a' AND state='attention_required'
             ORDER BY session_id IS NULL,created_at DESC LIMIT 1",
        );
        workflow::execute(
            &restored.store,
            &HumanCommand::ResolveRecovery {
                operation_id: format!("confirm-{recovery_id}"),
                task_id: "t".into(),
                attempt_id: "a".into(),
                recovery_id,
                session_id,
                expected_version: task_end_record(&restored, "t").version,
                decision: "confirm_quiescent".into(),
                evidence: "Check the recorded boot for this invocation".into(),
            },
        )?;
        restored.assert_scalar::<String>(
            "SELECT state FROM claims WHERE attempt_id='a'",
            "unknown".into(),
        );
    }
    // An annotation and even a prior reconciliation cannot replace missing generation evidence.
    restored.execute(
        "UPDATE check_runs SET launch_boot_identity=NULL WHERE id='restore-check'",
        [],
    );
    let error = database::release_hold(&target).unwrap_err();
    assert!(error.to_string().contains("restore-check"), "{error:#}");
    restored.execute(
        "UPDATE check_runs SET launch_boot_identity=?1 WHERE id='restore-check'",
        [prior_boot],
    );
    database::release_hold(&target)?;
    assert_eq!(task_end_record(&restored, "t").phase, EndPhase::Held);
    restored.assert_scalar::<String>(
        "SELECT state FROM claims WHERE attempt_id='a'",
        "unknown".into(),
    );
    Ok(())
}

#[test]
fn m4a_restore_session_check_and_claim_recovery_never_resurrects_work() {
    let (source, anchor, prior_boot) = m4a_process_recovery_source();
    source.execute_batch(
        "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
             max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
         VALUES('checks','checks','req','preview','[]',2,1,'running','now','now'),
               ('sibling','sibling','req','preview','[]',1,1,'running','now','now');
         INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,state,created_at,updated_at)
         VALUES('interrupted','checks',0,'codex','fixture','none','a','cancel_requested','now','now'),
               ('exited','checks',1,'codex','fixture','none','b','delivery_unknown','now','now'),
               ('unrelated','sibling',0,'codex','fixture','none','c','failed','now','now');
         INSERT INTO sessions(id,provider,status,launch_config_json,executable_version,transcript_epoch,
             provider_validation_invocation_id,launch_state,desired_running,exit_json,created_at,updated_at)
         VALUES('provider-interrupted','codex','interrupt_requested','{}','fixture','pa','interrupted','started',1,NULL,'now','now'),
               ('provider-exited','codex','exited','{}','fixture','pb','exited','finished',0,
                 '{\"process_group_quiescent\":false}','now','now');",
    );
    source.execute(
        "UPDATE sessions SET recovery_anchor_json=?1,launch_boot_identity=?2
         WHERE provider_validation_invocation_id IS NOT NULL",
        params![anchor, prior_boot],
    );
    source.execute_batch(
        "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
         VALUES('old-provider-record','attention_required',
                 '{\"kind\":\"database_restore_provider_validation\",\"operation_id\":\"old\"}','now','now');",
    );
    let mut source_paths = m4a_paths("process-recovery-source");
    source_paths.database = source.database.clone();
    source_paths.state = source.root.clone();
    source.execute(
        "UPDATE sessions SET launch_state='reserved' WHERE id='provider-interrupted'",
        [],
    );
    let reserved_backup = m4a_backup_path(&database::backup(&source_paths, None).unwrap());
    source.execute(
        "UPDATE sessions SET launch_state='started' WHERE id='provider-interrupted'",
        [],
    );

    let settle_cli = |target: &InstancePaths, record: &str| {
        Command::new(env!("CARGO_BIN_EXE_agentpane"))
            .arg("database")
            .arg("--data-dir")
            .arg(&target.root)
            .args(["settle-provider-validation", "--record-id", record])
            .output()
            .unwrap()
    };
    let reserved_target = m4a_paths("process-recovery-reserved-target");
    database::restore(&reserved_target, &reserved_backup).unwrap();
    let reserved_snapshot = || -> (String, String) {
        Connection::open(&reserved_target.database).unwrap().query_row(
            "SELECT r.id,json_array(r.state,r.detail_json,r.resolved_at,r.updated_at,
                     s.status,s.launch_state,s.desired_running,s.exit_json,s.updated_at,
                     s.launch_boot_identity,s.recovery_anchor_json,
                     i.state,i.failure_reason,i.result_hash,i.finished_at,i.updated_at,
                     (SELECT revision FROM state_revision WHERE singleton=1))
             FROM recovery_records r JOIN sessions s ON s.id=r.session_id
             JOIN provider_validation_invocations i ON i.id=s.provider_validation_invocation_id
             WHERE s.id='provider-interrupted'
               AND s.launch_state='reserved' AND s.launch_boot_identity=?1 AND s.recovery_anchor_json=?2
               AND r.state='attention_required' AND i.state='delivery_unknown'
               AND json_extract(r.detail_json,'$.kind')='database_restore_provider_validation'",
            params![prior_boot, anchor],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap()
    };
    let before = reserved_snapshot();
    let refused = settle_cli(&reserved_target, &before.0);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains(
        "a restored pre-launch reservation cannot prove that no launch followed the backup"
    ));
    assert_eq!(reserved_snapshot(), before);

    let backup = m4a_backup_path(&database::backup(&source_paths, None).unwrap());
    let target = m4a_paths("process-recovery-target");
    database::restore(&target, &backup).unwrap();
    let connection = Connection::open(&target.database).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM recovery_records
         WHERE id='old-provider-record' AND state='resolved_superseded'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        1
    );
    let session_recovery =
        |session: &str, kind: &str| -> String {
            connection.query_row(
            "SELECT id FROM recovery_records WHERE session_id=?1 AND state='attention_required'
             AND json_extract(detail_json,'$.kind')=?2",
            [session, kind],
            |row| row.get(0),
        ).unwrap()
        };
    for session in ["restore-session", "provider-interrupted"] {
        assert!(connection
            .query_row(
                "SELECT status='recovery_required' AND desired_running=0 FROM sessions WHERE id=?1",
                [session],
                |row| row.get::<_, bool>(0),
            )
            .unwrap());
    }
    assert_eq!(
        connection
            .query_row(
                "SELECT launch_state FROM sessions WHERE id='provider-interrupted'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "started",
    );
    let role_record = session_recovery("restore-session", "database_restore_session");
    let provider_records = ["provider-exited", "provider-interrupted"]
        .map(|session| session_recovery(session, "database_restore_provider_validation"));
    drop(connection);
    assert!(database::release_hold(&target).is_err());

    Connection::open(&target.database)
        .unwrap()
        .execute(
            "UPDATE provider_validation_batches SET state='running',finished_at=NULL
                        WHERE id='sibling'",
            [],
        )
        .unwrap();
    let settle = |record: &str| {
        let output = settle_cli(&target, record);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    // A connection kept open across CLI processes can retain a stale WAL view.
    let batch_state = |batch: &str| {
        Connection::open(&target.database)
            .unwrap()
            .query_row(
                "SELECT state FROM provider_validation_batches WHERE id=?1",
                [batch],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    let state_revision = || {
        Connection::open(&target.database)
            .unwrap()
            .query_row(
                "SELECT revision FROM state_revision WHERE singleton=1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    for (index, record) in provider_records.iter().enumerate() {
        let prior_revision = state_revision();
        let result = settle(record);
        assert_eq!(result["already_settled"], false);
        assert_eq!(result["batch_id"], "checks");
        let settled_revision = state_revision();
        assert!(settled_revision > prior_revision);
        assert_eq!(settle(record)["already_settled"], true);
        assert_eq!(state_revision(), settled_revision);
        assert_eq!(batch_state("checks"), ["running", "finished"][index]);
        assert_eq!(batch_state("sibling"), "running");
    }
    let connection = Connection::open(&target.database).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM sessions s JOIN provider_validation_invocations i
           ON s.provider_validation_invocation_id=i.id
         WHERE s.status='exited' AND s.desired_running=0 AND i.state='failed'
           AND i.failure_reason LIKE '%delivery unknown%'
           AND json_extract(s.exit_json,'$.process_group_quiescent')=1
           AND json_extract(s.exit_json,'$.restored_settlement')=1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        2
    );
    for (table, expected, filter) in [
        ("provider_observations", 0, "1"),
        (
            "audit_events",
            2,
            "event_code='database.restore.provider_validation_settled'",
        ),
    ] {
        assert_eq!(
            connection
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {filter}"),
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            expected
        );
    }
    drop(connection);

    let restored = Store::open(&target.database).unwrap();
    let version = |path: &PathBuf| {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    let connection = Connection::open(&target.database).unwrap();
    connection.execute(
        "UPDATE check_runs SET launch_boot_identity=NULL,recovery_anchor_json=NULL WHERE id='restore-check'",
        [],
    ).unwrap();
    assert!(recovery::verify_check_quiescent(&restored, "restore-check").is_err());
    workflow::execute(
        &restored,
        &HumanCommand::ResolveRecovery {
            operation_id: "restore-session-recovery".into(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            recovery_id: role_record,
            session_id: Some("restore-session".into()),
            expected_version: version(&target.database),
            decision: "confirm_quiescent".into(),
            evidence: "prior-boot session ownership is absent".into(),
        },
    )
    .unwrap();
    assert!(connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM occupied_claims WHERE id='restore-process-claim')",
            [],
            |row| row.get::<_, bool>(0),
        )
        .unwrap());
    connection.execute(
        "UPDATE check_runs SET launch_boot_identity=?1,recovery_anchor_json=?2 WHERE id='restore-check'",
        params![prior_boot, anchor],
    ).unwrap();
    workflow::execute(
        &restored,
        &HumanCommand::ResolveRecovery {
            operation_id: "restore-check-recovery".into(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            recovery_id: connection.query_row("SELECT id FROM recovery_records WHERE json_extract(detail_json,'$.check_id') IS NOT NULL AND state='attention_required' LIMIT 1", [], |row| row.get::<_, String>(0)).unwrap(),
            session_id: None,
            expected_version: version(&target.database),
            decision: "confirm_quiescent".into(),
            evidence: "prior-boot check ownership is absent".into(),
        },
    )
    .unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT status FROM check_runs WHERE id='restore-check'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "reconciled_interrupted"
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT state FROM claims WHERE id='restore-process-claim'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "cancelled"
    );
    assert_eq!(
        connection
            .query_row(
                "SELECT status || ':' || attention FROM attempts JOIN tasks ON tasks.id=attempts.task_id WHERE attempts.id='a'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "held:paused"
    );
    drop(connection);
    assert_eq!(
        database::release_hold(&target).unwrap()["restore_hold"],
        false
    );
    assert_eq!(
        Connection::open(&target.database)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM provider_observations", [], |row| row
                .get::<_, i64>(
                0
            ),)
            .unwrap(),
        0,
    );
    std::fs::remove_dir_all(reserved_target.root).unwrap();
}

#[test]
fn m4a_restore_hold_checks_recorded_check_members_outside_a_vacant_group() {
    let empty = m4a_paths("check-member-empty");
    drop(Store::open(&empty.database).unwrap());
    let empty_backup = m4a_backup_path(&database::backup(&empty, None).unwrap());
    let pid = std::process::id();
    let output = Command::new("/bin/ps")
        .args(["-axo", "pid=,pgid=,lstart="])
        .output()
        .unwrap();
    assert!(output.status.success());
    let inventory = recovery::parse_process_inventory(&output.stdout).unwrap();
    let (_, _, start) = inventory.iter().find(|(id, _, _)| *id == pid).unwrap();
    let old_group = 2_000_000_000;
    assert!(!inventory
        .iter()
        .any(|(id, group, _)| *id == old_group as u32 || *group == old_group));
    let boot = agentpane::supervisor::system_boot_identity().unwrap();
    let anchor = serde_json::json!({
        "pid":old_group,"process_group_id":old_group,
        "native_start_marker":"absent-check-leader","boot_identity":&boot
    })
    .to_string();

    for (scenario, marker, expected) in [
        (
            "displaced",
            start.as_str(),
            "process identities remain live",
        ),
        ("restored", start.as_str(), "process identities remain live"),
        ("reused-pid", "older process start", ""),
        (
            "historical",
            "older process start",
            "no recorded check process list",
        ),
        (
            "stale-capture",
            "older process start",
            "Check output may still be open",
        ),
    ] {
        let source = Fixture::new(scenario);
        seed_attempt(&source, "checks");
        source.execute(
            "UPDATE projects SET repository_path=?1",
            [source.root.to_str().unwrap()],
        );
        let capture = if scenario == "stale-capture" {
            serde_json::json!({
                "capture_incomplete":true,
                "capture_settlement":{
                    "source":"retained_output_eof","check_id":"restore-check",
                    "launch_boot_identity":m4a_prior_boot_identity(),
                    "stdout_eof":true,"stderr_eof":true,"observed_at":"2026-01-01T00:00:00Z",
                }
            })
        } else {
            serde_json::json!({})
        };
        source.execute(
            "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,
               evidence_json,created_at,recovery_root_pid,recovery_process_group_id,recovery_anchor_json,
               launch_boot_identity)
             VALUES('restore-check','a','candidate','/usr/bin/true','[]','/tmp','running',
               ?1,'2026-01-01T00:00:00Z',?2,?2,?3,?4)",
            params![capture.to_string(), old_group, &anchor, &boot],
        );
        source.execute(
            "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
             VALUES('restore-check',?1,?2,?3,?3,'2026-01-01T00:00:00Z')",
            params![pid, marker, old_group],
        );
        let mut source_paths = m4a_paths(scenario);
        source_paths.database = source.database.clone();
        source_paths.state = source.root.clone();
        let backup = m4a_backup_path(&database::backup(&source_paths, None).unwrap());
        let target = m4a_paths(scenario);

        if scenario == "restored" {
            database::restore(&target, &backup).unwrap();
            let store = Store::open(&target.database).unwrap();
            let error = recovery::verify_check_quiescent(&store, "restore-check").unwrap_err();
            assert!(format!("{error:#}").contains(expected), "{error:#}");
            drop(store);
            let error = database::release_hold(&target).unwrap_err();
            assert!(
                format!("{error:#}").contains("check restore-check remains"),
                "{error:#}"
            );
        } else {
            std::fs::copy(backup.join("database.sqlite3"), &target.database).unwrap();
            database::restore(&target, &empty_backup).unwrap();
            let mut journal = m4a_read_journal(&target);
            let check = &mut journal["inventory"]["evidence"]["checks"][0];
            let recorded_processes = check["recorded_processes"].clone();
            if scenario == "historical" {
                let check = check.as_object_mut().unwrap();
                check.remove("recorded_processes");
                check.remove("capture_evidence");
                check.remove("recovery_capture_incomplete");
                m4a_write_journal(&target, &journal);
            }
            if expected.is_empty() {
                assert_eq!(
                    database::release_hold(&target).unwrap()["restore_hold"],
                    false
                );
            } else {
                let error = database::release_hold(&target).unwrap_err();
                assert!(format!("{error:#}").contains(expected), "{error:#}");
            }
            assert_eq!(
                recorded_processes,
                serde_json::json!([[pid, marker, old_group]])
            );
        }
        if !expected.is_empty() {
            assert_eq!(m4a_read_journal(&target)["phase"], "completed");
            assert_eq!(
                Connection::open(&target.database)
                    .unwrap()
                    .query_row(
                        "SELECT state FROM recovery_records WHERE id='database-restore-hold'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap(),
                "attention_required"
            );
        }
        if scenario == "historical" {
            let mut journal = m4a_read_journal(&target);
            journal["inventory"]["recorded_boot"] = m4a_prior_boot_identity().into();
            m4a_write_journal(&target, &journal);
            assert_eq!(
                database::release_hold(&target).unwrap()["restore_hold"],
                false
            );
        }
        std::fs::remove_dir_all(target.root).unwrap();
        std::fs::remove_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(source_paths.root).unwrap();
    }
    std::fs::remove_dir_all(empty_backup.parent().unwrap()).unwrap();
    std::fs::remove_dir_all(empty.root).unwrap();
}

#[test]
fn m4a_restore_hold_checks_exited_displaced_provider_session_members() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let source = m4a_paths("displaced-provider-old-backup");
    drop(Store::open(&source.database).unwrap());
    let backup = m4a_backup_path(&database::backup(&source, None).unwrap());

    let mut member = Command::new("/bin/cat")
        .process_group(0)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = member.id();
    let output = Command::new("/bin/ps")
        .args(["-axo", "pid=,pgid=,lstart="])
        .output()
        .unwrap();
    assert!(output.status.success());
    let inventory = recovery::parse_process_inventory(&output.stdout).unwrap();
    let (_, pgid, marker) = inventory.iter().find(|(id, _, _)| *id == pid).unwrap();
    let original_group = 2_000_000_000_i32;
    assert!(!inventory
        .iter()
        .any(|(id, group, _)| { *id == original_group as u32 || *group == original_group }));
    let boot = agentpane::supervisor::system_boot_identity().unwrap();
    let anchor = serde_json::json!({
        "pid":original_group,"process_group_id":original_group,
        "native_start_marker":"absent-provider-leader","boot_identity":boot,
    });
    let mut displaced_targets = Vec::new();
    for exit_json in [
        r#"{"process_group_quiescent":false}"#,
        r#"{"process_group_quiescent":1}"#,
        r#"{"process_group_quiescent":1.0}"#,
    ] {
        let target = m4a_paths("displaced-provider-live-member");
        drop(Store::open(&target.database).unwrap());
        let connection = Connection::open(&target.database).unwrap();
        connection.execute_batch(
            "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,
                 selection_json,max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
             VALUES('batch','batch','request','preview','[]',1,1,'running','now','now');
             INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,
                 evidence_key,state,created_at,updated_at)
             VALUES('invocation','batch',0,'codex','fixture','none','key','delivery_unknown','now','now');",
        ).unwrap();
        connection.execute(
            "INSERT INTO sessions(id,provider,status,launch_config_json,executable_version,transcript_epoch,
                 provider_validation_invocation_id,launch_state,exit_json,recovery_anchor_json,
                 recovery_process_group_id,launch_boot_identity,created_at,updated_at)
             VALUES('displaced-provider','codex','exited','{}','fixture','epoch','invocation','finished',
                 ?1,?2,?3,?4,'now','now')",
            params![exit_json, anchor.to_string(), original_group, boot],
        ).unwrap();
        connection.execute(
            "INSERT INTO session_processes(session_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
             VALUES('displaced-provider',?1,?2,?3,?4,'now')",
            params![pid, marker, pgid, std::process::id()],
        ).unwrap();
        drop(connection);

        database::restore(&target, &backup).unwrap();
        let journal = m4a_read_journal(&target);
        let sessions = journal["inventory"]["evidence"]["sessions"]
            .as_array()
            .unwrap();
        assert_eq!(sessions.len(), 1, "{exit_json}");
        assert_eq!(sessions[0]["id"], "displaced-provider");
        assert_eq!(sessions[0]["status"], "exited");
        assert_eq!(
            sessions[0]["recorded_processes"],
            serde_json::json!([[pid, marker, pgid]])
        );
        let error = database::release_hold(&target).unwrap_err();
        let detail = format!("{error:#}");
        assert!(
            detail.contains("displaced-provider")
                && detail.contains("process identities remain live"),
            "{exit_json}: {detail}"
        );
        assert_eq!(m4a_read_journal(&target)["phase"], "completed");
        displaced_targets.push(target);
    }
    drop(member.stdin.take());
    assert!(member.wait().unwrap().success());
    for target in displaced_targets {
        assert_eq!(
            database::release_hold(&target).unwrap()["restore_hold"],
            false
        );
        std::fs::remove_dir_all(target.root).unwrap();
    }
    std::fs::remove_dir_all(backup.parent().unwrap()).unwrap();
    std::fs::remove_dir_all(source.root).unwrap();
}

#[test]
fn m4a_unreadable_displaced_database_requires_changed_boot_for_release() {
    let source = m4a_paths("release-source");
    Store::open(&source.database).unwrap();
    let backup = m4a_backup_path(&database::backup(&source, None).unwrap());
    let target = m4a_paths("release-target");
    std::fs::write(&target.database, b"not a SQLite database").unwrap();
    database::restore(&target, &backup).unwrap();

    let same_boot = database::release_hold(&target).unwrap_err().to_string();
    assert!(same_boot.contains("requires a verified OS reboot"));
    let journal_path = target.state.join("database-restore-journal.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&journal_path).unwrap()).unwrap();
    let current = agentpane::supervisor::system_boot_identity().unwrap();
    let replacement = uuid::Uuid::new_v4().to_string();
    journal["inventory"]["recorded_boot"] =
        serde_json::Value::String(if current.starts_with("linux:") {
            format!("linux:{replacement}")
        } else {
            format!("darwin:bootsessionuuid:{replacement}")
        });
    std::fs::write(&journal_path, serde_json::to_vec_pretty(&journal).unwrap()).unwrap();
    let released = database::release_hold(&target).unwrap();
    assert_eq!(released["restore_hold"], false);
    assert_eq!(released["automatic_resume"], false);
    let connection = Connection::open(&target.database).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT state FROM recovery_records WHERE id='database-restore-hold'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "resolved_quiescent"
    );
    database::recover_interrupted_restore_locked(&target).unwrap();
    assert_eq!(
        Connection::open(&target.database)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
}

#[test]
fn m4a_repeated_restore_supersedes_snapshot_holds_and_remains_releasable() {
    let source = m4a_paths("repeat-source");
    Store::open(&source.database).unwrap();
    let original = m4a_backup_path(&database::backup(&source, None).unwrap());
    let target = m4a_paths("repeat-target");

    database::restore(&target, &original).unwrap();
    let during_hold = m4a_backup_path(&database::backup(&target, None).unwrap());
    database::release_hold(&target).unwrap();
    let after_release = m4a_backup_path(&database::backup(&target, None).unwrap());

    let first_repeat = database::restore(&target, &after_release).unwrap();
    let first_operation = first_repeat["operation_id"].as_str().unwrap().to_owned();
    let connection = Connection::open(&target.database).unwrap();
    assert_eq!(
        connection
            .query_row(
                "SELECT json_extract(detail_json,'$.operation_id') FROM recovery_records
                 WHERE id='database-restore-hold' AND state='attention_required'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        first_operation
    );
    drop(connection);
    database::release_hold(&target).unwrap();

    let second_repeat = database::restore(&target, &during_hold).unwrap();
    assert_ne!(second_repeat["operation_id"], first_repeat["operation_id"]);
    database::release_hold(&target).unwrap();
    assert_eq!(
        Connection::open(&target.database)
            .unwrap()
            .query_row(
                "SELECT state FROM recovery_records WHERE id='database-restore-hold'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "resolved_quiescent"
    );
}

#[test]
fn m4a_restore_rolls_back_extensions_when_hold_insert_aborts() -> anyhow::Result<()> {
    let paths = m4a_paths("hold-abort");
    drop(Store::open(&paths.database)?);
    Connection::open(&paths.database)?.execute_batch(
        "CREATE TRIGGER abort_hold BEFORE INSERT ON recovery_records
         WHEN NEW.id='database-restore-hold'
         BEGIN SELECT RAISE(ABORT,'injected hold failure'); END;",
    )?;
    let backups = paths.root.with_extension("backups");
    let backup = m4a_backup_path(&database::backup(&paths, Some(&backups))?);
    let error = database::restore(&paths, &backup).unwrap_err();
    assert_eq!(error.to_string(), "injected hold failure");
    let journal = m4a_read_journal(&paths);
    assert_eq!(journal["phase"], "hold_pending");
    m4a_assert_file_binding(&paths.database, &journal["staged_binding"]);
    m4a_assert_quarantine(&journal);
    for item in &journal["moves"].as_array().unwrap()[1..] {
        assert!(!PathBuf::from(item["source"].as_str().unwrap()).try_exists()?);
    }
    let lock = database::InstanceLock::acquire(&paths)?;
    m4a_assert_recovery_refusal_preserves_files(&paths, &journal, "injected hold failure");
    drop(lock);
    std::fs::remove_dir_all(paths.root)?;
    std::fs::remove_dir_all(backups)?;
    Ok(())
}

#[test]
fn m4a_restore_journal_boundaries_recover_or_refuse_exactly() {
    let source = m4a_paths("journal-source");
    Store::open(&source.database).unwrap();
    let db = Connection::open(&source.database).unwrap();
    let insert = "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                  VALUES(?1,'human_control','journal',?1,json_object('id',?1),'now')";
    assert_eq!(db.execute(insert, ["before"]).unwrap(), 1);
    let backup = m4a_backup_path(&database::backup(&source, None).unwrap());
    assert_eq!(db.execute(insert, ["after"]).unwrap(), 1);
    drop(db);
    let verified_target = m4a_paths("journal-verified");
    Store::open(&verified_target.database).unwrap();
    database::restore(&verified_target, &backup).unwrap();
    let mut verified = m4a_read_journal(&verified_target);
    m4a_recreate_verified_boundary(&verified_target, &mut verified);
    let refusal = database::recover_interrupted_restore_locked(&verified_target)
        .unwrap_err()
        .to_string();
    assert!(refusal.contains("stopped before displacement"));
    let resumed = database::restore(&verified_target, &backup).unwrap();
    assert_eq!(resumed["operation_id"], verified["operation_id"]);
    m4a_assert_recovered_restore(&verified_target, &verified);

    let displacing_target = m4a_paths("journal-displacing");
    Store::open(&displacing_target.database).unwrap();
    database::restore(&displacing_target, &backup).unwrap();
    let mut displacing = m4a_read_journal(&displacing_target);
    m4a_recreate_verified_boundary(&displacing_target, &mut displacing);
    let first = &mut displacing["moves"].as_array_mut().unwrap()[0];
    std::fs::rename(
        PathBuf::from(first["source"].as_str().unwrap()),
        PathBuf::from(first["quarantine"].as_str().unwrap()),
    )
    .unwrap();
    displacing["phase"] = serde_json::Value::String("displacing".into());
    m4a_write_journal(&displacing_target, &displacing);
    database::recover_interrupted_restore_locked(&displacing_target).unwrap();
    m4a_assert_recovered_restore(&displacing_target, &displacing);

    let installing_target = m4a_paths("journal-installing");
    Store::open(&installing_target.database).unwrap();
    database::restore(&installing_target, &backup).unwrap();
    let mut installing = m4a_read_journal(&installing_target);
    m4a_prepare_installing_boundary(&installing_target, &mut installing);
    database::recover_interrupted_restore_locked(&installing_target).unwrap();
    m4a_assert_recovered_restore(&installing_target, &installing);

    for hold_exists in [false, true] {
        let target = m4a_paths(if hold_exists {
            "journal-post-hold"
        } else {
            "journal-pre-hold"
        });
        database::restore(&target, &backup).unwrap();
        let mut journal = m4a_read_journal(&target);
        if !hold_exists {
            m4a_prepare_hold_pending_boundary(&target, &mut journal);
        } else {
            let live_hash = sha256(&std::fs::read(&target.database).unwrap());
            let sidecar_exists = journal["moves"].as_array().unwrap()[1..]
                .iter()
                .any(|item| PathBuf::from(item["source"].as_str().unwrap()).exists());
            assert!(
                live_hash != journal["staged_binding"]["sha256"].as_str().unwrap()
                    || sidecar_exists,
                "completed hold did not leave committed database evidence"
            );
        }
        journal["phase"] = serde_json::Value::String("hold_pending".into());
        m4a_write_journal(&target, &journal);
        database::recover_interrupted_restore_locked(&target).unwrap();
        m4a_assert_recovered_restore(&target, &journal);
        assert_eq!(
            Connection::open(&target.database)
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
    }

    let altered_quarantine_target = m4a_paths("journal-displacing-altered-quarantine");
    Store::open(&altered_quarantine_target.database).unwrap();
    database::restore(&altered_quarantine_target, &backup).unwrap();
    let mut altered_quarantine = m4a_read_journal(&altered_quarantine_target);
    m4a_recreate_verified_boundary(&altered_quarantine_target, &mut altered_quarantine);
    let first = &mut altered_quarantine["moves"].as_array_mut().unwrap()[0];
    let first_source = PathBuf::from(first["source"].as_str().unwrap());
    let first_quarantine = PathBuf::from(first["quarantine"].as_str().unwrap());
    std::fs::rename(first_source, &first_quarantine).unwrap();
    first["disposition"] = serde_json::Value::String("moved".into());
    altered_quarantine["phase"] = serde_json::Value::String("displacing".into());
    m4a_write_journal(&altered_quarantine_target, &altered_quarantine);
    std::fs::OpenOptions::new()
        .append(true)
        .open(first_quarantine)
        .unwrap()
        .write_all(b"altered quarantine evidence")
        .unwrap();
    m4a_assert_recovery_refusal_preserves_files(
        &altered_quarantine_target,
        &altered_quarantine,
        "recorded binding",
    );

    let reappeared_sidecar_target = m4a_paths("journal-installing-reappeared-sidecar");
    Store::open(&reappeared_sidecar_target.database).unwrap();
    database::restore(&reappeared_sidecar_target, &backup).unwrap();
    let mut reappeared_sidecar = m4a_read_journal(&reappeared_sidecar_target);
    m4a_prepare_installing_boundary(&reappeared_sidecar_target, &mut reappeared_sidecar);
    let live_wal = PathBuf::from(format!(
        "{}-wal",
        reappeared_sidecar_target.database.display()
    ));
    std::fs::write(&live_wal, b"foreign pre-restore WAL").unwrap();
    m4a_assert_recovery_refusal_preserves_files(
        &reappeared_sidecar_target,
        &reappeared_sidecar,
        "reappeared after displacement",
    );

    let changed_pre_hold_target = m4a_paths("journal-hold-pending-changed-bytes");
    Store::open(&changed_pre_hold_target.database).unwrap();
    database::restore(&changed_pre_hold_target, &backup).unwrap();
    let mut changed_pre_hold = m4a_read_journal(&changed_pre_hold_target);
    m4a_prepare_hold_pending_boundary(&changed_pre_hold_target, &mut changed_pre_hold);
    let changed_connection = Connection::open(&changed_pre_hold_target.database).unwrap();
    changed_connection
        .pragma_update(None, "journal_mode", "DELETE")
        .unwrap();
    changed_connection
        .execute(
            "UPDATE instance_settings SET updated_at='changed-before-hold' WHERE singleton=1",
            [],
        )
        .unwrap();
    drop(changed_connection);
    m4a_assert_recovery_refusal_preserves_files(
        &changed_pre_hold_target,
        &changed_pre_hold,
        "lacks a committed hold",
    );

    let replaced_post_hold_target = m4a_paths("journal-hold-pending-replaced-inode");
    database::restore(&replaced_post_hold_target, &backup).unwrap();
    let mut replaced_post_hold = m4a_read_journal(&replaced_post_hold_target);
    replaced_post_hold["phase"] = serde_json::Value::String("hold_pending".into());
    m4a_write_journal(&replaced_post_hold_target, &replaced_post_hold);
    let installed_bytes = std::fs::read(&replaced_post_hold_target.database).unwrap();
    let replacement = replaced_post_hold_target
        .state
        .join("replacement-restore-database.sqlite3");
    std::fs::write(&replacement, installed_bytes).unwrap();
    std::fs::rename(&replacement, &replaced_post_hold_target.database).unwrap();
    m4a_assert_recovery_refusal_preserves_files(
        &replaced_post_hold_target,
        &replaced_post_hold,
        "recorded staged-file identity",
    );

    let changed_target = m4a_paths("journal-live-changed");
    Store::open(&changed_target.database).unwrap();
    database::restore(&changed_target, &backup).unwrap();
    let mut changed = m4a_read_journal(&changed_target);
    m4a_recreate_verified_boundary(&changed_target, &mut changed);
    let staged = PathBuf::from(changed["staged_database"].as_str().unwrap());
    let staged_before_retry = std::fs::read(&staged).unwrap();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&changed_target.database)
        .unwrap()
        .write_all(b"changed after verification")
        .unwrap();
    let changed_live_before_retry = std::fs::read(&changed_target.database).unwrap();
    let changed_error = database::restore(&changed_target, &backup)
        .unwrap_err()
        .to_string();
    assert!(changed_error.contains("live database family changed"));
    assert_eq!(std::fs::read(staged).unwrap(), staged_before_retry);
    assert_eq!(
        std::fs::read(&changed_target.database).unwrap(),
        changed_live_before_retry
    );

    for (label, mutate) in [
        (
            "operation",
            (|journal: &mut serde_json::Value| {
                journal["operation_id"] = serde_json::Value::String("not-an-operation".into());
            }) as fn(&mut serde_json::Value),
        ),
        ("staging", |journal: &mut serde_json::Value| {
            journal["staged_database"] = serde_json::Value::String("/tmp/not-staged-here".into());
        }),
        ("move", |journal: &mut serde_json::Value| {
            journal["moves"][0]["source"] =
                serde_json::Value::String("/tmp/not-the-live-database".into());
        }),
    ] {
        let target = m4a_paths(&format!("journal-tamper-{label}"));
        database::restore(&target, &backup).unwrap();
        let before = std::fs::read(&target.database).unwrap();
        let mut journal = m4a_read_journal(&target);
        mutate(&mut journal);
        m4a_write_journal(&target, &journal);
        assert!(database::recover_interrupted_restore_locked(&target).is_err());
        assert_eq!(std::fs::read(&target.database).unwrap(), before);
    }
}

#[test]
fn m4a_retention_prunes_only_verified_snapshots_and_preserves_other_state() {
    let paths = m4a_paths("retention");
    Store::open(&paths.database).unwrap();
    let quarantine = paths
        .state
        .join("database-quarantine")
        .join("operator-evidence");
    std::fs::create_dir_all(&quarantine).unwrap();
    std::fs::write(quarantine.join("preserved.txt"), b"preserve").unwrap();
    let first = database::backup(&paths, None).unwrap();
    let first_snapshot = m4a_backup_path(&first);
    let backup_root = first_snapshot.parent().unwrap().to_owned();
    let unrelated = backup_root.join("operator-notes.txt");
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let expire = |snapshot: &std::path::Path, ownerless: bool| {
        let manifest_path = snapshot.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["created_at"] = serde_json::Value::String("2000-01-01T00:00:00Z".into());
        if ownerless {
            manifest
                .as_object_mut()
                .unwrap()
                .remove("source_instance")
                .unwrap();
        }
        std::fs::write(
            &manifest_path,
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
    };
    let legacy = m4a_backup_path(&database::backup(&paths, None).unwrap());
    expire(&first_snapshot, false);
    expire(&legacy, true);
    let other_instance = m4a_paths("retention-other-instance");
    Store::open(&other_instance.database).unwrap();
    let foreign = m4a_backup_path(&database::backup(&other_instance, Some(&backup_root)).unwrap());
    assert_eq!(foreign.parent().unwrap(), backup_root);
    expire(&foreign, false);
    let mut newest = PathBuf::new();
    for _ in 0..10 {
        newest = m4a_backup_path(&database::backup(&paths, None).unwrap());
    }
    let snapshot_count = std::fs::read_dir(&backup_root)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("manifest.json").is_file())
        .count();
    assert_eq!(snapshot_count, 10 + 2);
    assert!(!first_snapshot.exists());
    assert!(newest.exists());
    database::verify(&legacy).unwrap();
    database::verify(&foreign).unwrap();
    database::restore(&m4a_paths("retention-cross-owner-restore"), &foreign).unwrap();
    assert!(unrelated.exists());
    assert!(quarantine.join("preserved.txt").exists());
}
