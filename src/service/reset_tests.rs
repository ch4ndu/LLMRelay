use super::reset::{Selection, Switch};
use super::*;
use serde_json::json;

pub(crate) fn assert_retained_review(
    app: &crate::operations::Application,
    parked: bool,
) -> Result<()> {
    let boot = crate::supervisor::system_boot_identity()?;
    let shutdown = shutdown::check_children(&app.store, &[], &boot);
    if parked {
        shutdown?;
    } else {
        assert!(shutdown.is_err());
    }
    let db = app.store.lock()?;
    let summary =
        inventory::read_summary(&db, &app.paths, Instant::now() + Duration::from_secs(10))?;
    assert_eq!(summary.needs_shutdown(), !parked);
    assert_eq!(summary.parked, parked);
    if parked {
        assert!(!summary.check_hold && !summary.external_hold);
        assert!(summary.managed.is_empty());
        assert!(summary
            .items
            .items
            .iter()
            .any(|item| item.kind == "workspace"
                && item
                    .title
                    .as_deref()
                    .is_some_and(|title| title.contains("PR #")
                        && title.starts_with(&crate::workspace::branch::task_name("task")))));
    }
    Ok(())
}

fn folders() -> Result<(PathBuf, InstancePaths, PathBuf)> {
    let home = std::env::temp_dir().join(format!("agentpane-switch-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&home)?;
    let home = fs::canonicalize(home)?;
    let instances = crate::config::instances_directory(&home);
    let paths = InstancePaths::resolve(Some(instances.join("Default")))?;
    create_owned_directories(&home, &paths.state)?;
    let next = instances.join(uuid::Uuid::new_v4().to_string());
    Ok((home, paths, next))
}

#[test]
#[cfg(target_os = "macos")]
fn workspace_cleanup_holds_an_open_file_at_review_and_unlink() -> Result<()> {
    let (home, paths, _) = folders()?;
    let path = paths.state.join("draft");
    fs::write(&path, b"reviewed")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let reviewed = ownership::freeze_tree(&paths.state, deadline, true)?;
    let folder = File::open(&paths.state)?;
    assert!(ownership::freeze_tree(&paths.state, deadline, true).is_err());
    drop(folder);
    ownership::freeze_tree(&paths.state, deadline, true)?;
    let reader = File::open(&path)?;
    assert!(ownership::freeze_tree(&paths.state, deadline, true).is_err());
    assert!(reviewed[0].unlink(deadline).is_err());
    assert_eq!(fs::read(&path)?, b"reviewed");
    drop(reader);
    fs::write(&path, b"changed after review")?;
    assert!(reviewed[0].unlink(deadline).is_err());
    assert_eq!(fs::read(&path)?, b"changed after review");
    let fresh = ownership::freeze_tree(&paths.state, deadline, true)?;
    fresh[0].unlink(deadline)?;
    assert!(!path.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn recovery_before_setup_observes_the_selection_without_creating_a_workspace() -> Result<()> {
    let (home, paths, next) = folders()?;
    fs::remove_dir_all(&paths.root)?;
    for selection in [Selection::Default, Selection::Explicit] {
        let source = match selection {
            Selection::Default => paths.clone(),
            Selection::Explicit => {
                InstancePaths::resolve(Some(paths.root.with_file_name("Trial")))?
            }
        };
        let request = Switch {
            destination: &next,
            create: false,
            selection,
            confirm: None,
            journals: Some(("absent", "absent")),
        };
        let result = request.execute(&home, &source, Some(reset::Action::Recover), None, None)?;
        assert_eq!(result["selected_root"], json!(source.root));
        assert_eq!(result["phase"], "preview");
        assert_eq!(result["source_inventory"]["database"]["state"], "empty");
        assert!(result["operation_id"].is_null());
        let actions = result["actions"].as_object().context("Missing actions")?;
        assert!(actions.values().all(|action| action["available"] == false));
        assert!(request.run(&home, &source).is_err());
        assert!(!source.root.try_exists()? && !next.try_exists()?);

        let journal = reset::journal_directory(&home, &source);
        create_owned_directories(&home, &journal)?;
        let pending = journal.join("pending.json");
        crate::config::atomic_write_mode(&pending, b"saved", Some(0o600))?;
        let error = request
            .execute(&home, &source, Some(reset::Action::Recover), None, None)
            .unwrap_err();
        assert!(error.to_string().contains("already has saved work"));
        assert_eq!(fs::read(&pending)?, b"saved");
        fs::remove_file(pending)?;

        create_owned_directories(&home, &source.state)?;
        drop(Store::open(&source.database)?);
        let ready = request.execute(&home, &source, Some(reset::Action::Recover), None, None)?;
        assert_eq!(ready["phase"], "preview");
        assert_eq!(ready["source_inventory"]["database"]["state"], "compatible");
        assert!(ready["recovery"].is_null());
    }
    assert!(!shutdown::directory(&home).try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_preview_leaves_both_roots_and_sidecars_untouched() -> Result<()> {
    let (home, paths, next) = folders()?;
    drop(Store::open(&paths.database)?);
    let target = InstancePaths::resolve(Some(next.clone()))?;
    create_owned_directories(&home, &target.state)?;
    Store::open(&target.database)?.lock()?.pragma_update(
        None,
        "user_version",
        crate::store::CURRENT_SCHEMA_VERSION + 1,
    )?;
    let before = [fs::read(&paths.database)?, fs::read(&target.database)?];
    let preview = switch_workspace_in(&home, &paths, &next, false, None)?;
    let source = &preview["source_inventory"]["database"];
    let destination = &preview["destination_inventory"]["database"];
    assert_eq!(source["state"], "compatible");
    assert_eq!(source["summary"]["tasks"], 0);
    assert_eq!(destination["state"], "incompatible");
    assert_eq!(destination["summary"], json!(null));
    assert_eq!(preview["phase"], "held");
    assert_eq!(preview["actions"]["return"]["available"], false);
    assert_eq!(preview["actions"]["delete"]["available"], false);
    assert_eq!(preview["known_folders"]["total"], 1);
    for (root, data) in [&paths, &target].into_iter().zip(before) {
        assert_eq!(fs::read(&root.database)?, data);
        assert_eq!(fs::read_dir(&root.state)?.count(), 1);
        assert!(!root.runtime.try_exists()?);
    }
    let support = home.join("Library/Application Support/AgentPane");
    assert!(!support.join("Services").try_exists()?);
    assert!(!support.join("Menu").try_exists()?);
    fs::write(&target.database, b"damaged")?;
    let damaged = switch_workspace_in(&home, &paths, &next, false, None)?;
    assert_eq!(
        damaged["destination_inventory"]["database"]["state"],
        "unavailable"
    );
    assert!(damaged["destination_inventory"]["database"]["summary"].is_null());
    assert!(switch_workspace_in(
        &home,
        &paths,
        &next,
        false,
        damaged["confirmation"].as_str()
    )
    .is_err());
    fs::rename(&target.database, target.state.join("agenticjira.sqlite3"))?;
    let legacy = switch_workspace_in(&home, &paths, &next, false, None)?;
    assert_eq!(
        legacy["destination_inventory"]["database"]["state"],
        "incompatible"
    );
    assert_eq!(legacy["phase"], "held");
    assert!(InstancePaths::resolve(Some(next.clone())).is_err());
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_active_preview_reads_committed_wal_without_changing_the_host() -> Result<()> {
    let (home, paths, next) = folders()?;
    create_owned_directories(&home, &paths.runtime)?;
    let owner = InstanceLock::acquire(&paths)?;
    let boot = uuid::Uuid::new_v4().to_string();
    crate::config::atomic_write(
        &paths.instance_file,
        &serde_json::to_vec(&json!({
            "instance_id":"test", "boot_id":boot, "pid":123, "address":"fixture",
            "data_dir":paths.root, "control_socket":paths.control_socket, "role_socket":paths.role_socket,
            "started_at":"now", "status":"running"
        }))?,
    )?;
    let store = Store::open(&paths.database)?;
    store.lock()?.execute(
        "INSERT INTO ideas(id,version,snapshot_json,updated_at)
         VALUES('personal',1,json_object('id','personal','version',1,'title','private idea'),'now')",
        [],
    )?;
    let personal = switch_workspace_in(&home, &paths, &next, true, None)?;
    let summary = &personal["source_inventory"]["database"]["summary"];
    assert_eq!(summary["projects"], 0);
    assert_eq!(summary["draft_tasks"], 0);
    assert_eq!(summary["saved_ideas"], 1);
    assert!(!next.try_exists()?);
    assert_eq!(
        store.lock()?.execute(
            "UPDATE ideas SET version=2,snapshot_json=NULL WHERE id='personal'
           AND version=1 AND json_extract(snapshot_json,'$.title')='private idea'",
            [],
        )?,
        1
    );
    store.lock()?.execute_batch(
        "PRAGMA main.wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=0;
         INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('p','p','/synthetic/project','repo','base','now','now');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES
           ('q','p','Queued','ready','now','now'), ('d','p','Draft','backlog','now','now'),
           ('t','p','Active','in_progress','now','now'), ('r','p','Accepted','done','now','now');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           VALUES('a','t','ctx','implementation','base',1,'running','now','now'),
                 ('b','r','ctx','done','base',1,'done','now','now');
         UPDATE attempts SET human_acceptance_at='now',accepted_snapshot_id='snapshot',candidate_hash='candidate' WHERE id='b';
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
           VALUES('w','a','repo','/synthetic/project','base','head','{}','ready','now','now');
         INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,created_at)
           VALUES('check','a','hash','fixture','[]','/synthetic/project','running','now');
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
           VALUES('g','a','manager','codex',1,1,'running','authority','now','now');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
           VALUES('s','g','codex','running','{}','synthetic','g','now','now');",
    )?;
    let wal = paths.database.with_extension("sqlite3-wal");
    let shm = paths.database.with_extension("sqlite3-shm");
    let family = || -> Result<_> {
        Ok((
            fs::read(&paths.database)?,
            fs::read(&wal)?,
            fs::read(&shm)?,
            fs::read(&paths.instance_file)?,
        ))
    };
    let before = family()?;
    assert!(!before.1.is_empty());
    let preview = switch_workspace_in(&home, &paths, &next, true, None)?;
    assert_eq!(family()?, before);
    let source = &preview["source_inventory"];
    assert_eq!(source["service_state"], "active");
    assert_eq!(source["boot_id"], boot);
    assert_eq!(preview["phase"], "held");
    assert_eq!(preview["actions"]["keep"]["available"], false);
    let summary = &source["database"]["summary"];
    assert_eq!(summary["tasks"], 4);
    assert_eq!(summary["saved_ideas"], 0);
    assert_eq!(summary["active_chats"], 0);
    assert_eq!(summary["chats"], 0);
    for key in [
        "projects",
        "queued_tasks",
        "draft_tasks",
        "active_tasks",
        "active_sessions",
        "active_checks",
        "unapplied_results",
        "workspaces",
    ] {
        assert_eq!(summary[key], 1, "{key}");
    }
    assert!(!next.try_exists()?);
    assert!(InstanceLock::try_acquire(&paths)?.is_none());
    store.lock()?.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES('apply','repo','taskdeck_delivery','hash',?1,'now')",
        [json!({"action":"apply","state":"applied","operation_id":"apply","target":{
            "project_id":"p","task_id":"r","attempt_id":"b","candidate_hash":"candidate","snapshot_id":"snapshot"
        }}).to_string()],
    )?;
    store.lock()?.execute(
        "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
         VALUES('chat','epoch','private chat title','/other','key','boot','held','Unknown closure')",[]
    )?;
    store.lock()?.execute_batch(
        "INSERT INTO ideas(id,version,snapshot_json,converted_task_id,updated_at) VALUES
          ('saved',1,json_object('id','saved','version',1,'title','private idea'),NULL,'now'),
          ('deleted',2,NULL,NULL,'now'),('converted',2,NULL,'d','now');",
    )?;
    let updated = switch_workspace_in(&home, &paths, &next, true, None)?;
    let inventory = &updated["source_inventory"]["database"]["summary"];
    assert_eq!(inventory["saved_ideas"], 1);
    assert!(!inventory.to_string().contains("private idea"));
    assert_eq!(inventory["chats"], 1);
    assert_eq!(inventory["active_chats"], 1);
    assert!(!inventory.to_string().contains("private chat title"));
    assert_eq!(
        inventory["unapplied_results"], 1,
        "Apply is not a verified merge"
    );
    assert_ne!(updated["confirmation"], preview["confirmation"]);
    drop(store);
    drop(owner);
    fs::write(&paths.database, &before.0)?;
    fs::write(&wal, &before.1)?;
    assert!(!shm.try_exists()?);
    let offline = switch_workspace_in(&home, &paths, &next, true, None)?;
    let restored = &offline["source_inventory"]["database"]["summary"];
    assert_eq!(restored["unapplied_results"], 1);
    assert_eq!(restored["chats"], 0);
    assert_eq!(restored["saved_ideas"], 0);
    assert_eq!(restored["tasks"], 4);
    assert!(!shm.try_exists()?);
    assert_eq!(fs::read(&wal)?, before.1);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_startup_streams_committed_schema_past_review_limit() -> Result<()> {
    let (home, paths, _) = folders()?;
    let store = Store::open(&paths.database)?;
    let wal = paths.database.with_extension("sqlite3-wal");
    let shm = paths.database.with_extension("sqlite3-shm");
    store.lock()?.execute_batch(
        "PRAGMA main.wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=0;
         INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('committed','fixture','/fixture','repo','base','now','now');",
    )?;
    let main = fs::read(&paths.database)?;
    let mut compatible = fs::read(&wal)?;
    store.lock()?.pragma_update(None, "user_version", 1)?;
    let mut incompatible = fs::read(&wal)?;
    drop(store);
    fs::write(&paths.database, &main)?;
    let file = OpenOptions::new().write(true).open(&paths.database)?;
    file.set_len(129 * 1024 * 1024)?;
    incompatible.extend_from_slice(&[0; 13]);
    fs::write(&wal, &incompatible)?;
    let error = shutdown::preflight(&paths).unwrap_err();
    assert!(error
        .to_string()
        .contains("unsupported database schema version 1"));
    assert_eq!(fs::read(&wal)?, incompatible);
    compatible.extend_from_slice(&[0; 13]);
    fs::write(&wal, &compatible)?;
    shutdown::preflight(&paths)?;
    assert!(
        reset_state::physical_database(&paths, Instant::now() + Duration::from_secs(1)).is_err()
    );
    assert_eq!(fs::read(&wal)?, compatible);
    assert!(!shm.try_exists()?);
    file.set_len(main.len() as u64)?;
    drop(file);
    let recovered = Store::open_service(&paths.database)?;
    let present: bool = recovered.lock()?.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id='committed')",
        [],
        |row| row.get(0),
    )?;
    assert!(present);
    drop(recovered);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_explicit_selection_and_exact_journal_binding() -> Result<()> {
    let (home, paths, next) = folders()?;
    let explicit = InstancePaths::resolve(Some(home.join("explicit")))?;
    create_owned_directories(&home, &explicit.root)?;
    let journal = home
        .join("Library/Application Support/AgentPane/Menu")
        .join(explicit.root_key());
    create_owned_directories(&home, &journal)?;
    let forms = br#"{"version":1,"records":[{"id":"draft"}]}"#;
    let write = |name: &str, bytes: &[u8]| {
        crate::config::atomic_write_mode(&journal.join(name), bytes, Some(0o600))
    };
    write("forms.json", forms)?;
    write("pending.json", b"first")?;
    let pending = hash(b"first");
    let saved = hash(forms);
    let mut request = Switch {
        destination: &next,
        create: true,
        selection: Selection::Explicit,
        confirm: None,
        journals: Some((&pending, &saved)),
    };
    let preview = request.run(&home, &explicit)?;
    assert_eq!(preview["default_root"], json!(paths.root));
    assert_eq!(preview["selected_root"], json!(explicit.root));
    assert_eq!(preview["selection"], "explicit");
    assert_eq!(preview["source_inventory"]["form_count"], 1);
    assert_eq!(preview["source_inventory"]["pending_sha256"], pending);
    assert_eq!(preview["source_inventory"]["forms_sha256"], saved);
    assert!(!journal.join("requests.lock").try_exists()?);
    write("pending.json", b"other")?;
    assert!(request
        .run(&home, &explicit)
        .unwrap_err()
        .to_string()
        .contains("saved request"));
    write("pending.json", b"first")?;
    write("forms.json", br#"{"version":1,"records":[{"id":"other"}]}"#)?;
    assert!(request
        .run(&home, &explicit)
        .unwrap_err()
        .to_string()
        .contains("drafts"));
    request.confirm = preview["confirmation"].as_str();
    assert!(request.run(&home, &explicit).is_err());
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    assert!(!next.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_return_binds_the_physical_folder_and_recorded_backups() -> Result<()> {
    let (home, paths, next) = folders()?;
    create_owned_directories(&home, &next)?;
    drop(Store::open(&paths.database)?);
    let custom = home.join("custom");
    let snapshot = crate::database::backup(&paths, Some(&custom))?;
    crate::diagnostics::DiagnosticSink::new(paths.logs.clone())?.record(
        "info",
        "backup.configuration",
        "database_backup",
        "configured",
        None,
        json!({"enabled":true, "destination":custom}),
    )?;
    let preview = switch_workspace_in(&home, &paths, &next, false, None)?;
    let backups = &preview["source_inventory"]["backups"];
    let recorded = backups["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["path"] == snapshot["backup"])
        .context("Missing custom backup")?;
    assert_eq!(recorded["state"], "recorded");
    assert!(recorded["bytes"].as_u64().unwrap() > 0);
    assert_eq!(preview["actions"]["return"]["available"], true);
    fs::rename(&next, home.join("moved"))?;
    create_owned_directories(&home, &next)?;
    let error = switch_workspace_in(
        &home,
        &paths,
        &next,
        false,
        preview["confirmation"].as_str(),
    )
    .expect_err("the empty destination was replaced");
    assert!(error.to_string().contains("saved work changed"), "{error}");
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    fs::remove_dir_all(home)?;
    fs::remove_dir(&paths.socket_dir)?;
    Ok(())
}

#[test]
fn workspace_switch_seals_hidden_rows_but_ignores_empty_wal_and_runtime_noise() -> Result<()> {
    let (home, paths, next) = folders()?;
    Store::open(&paths.database)?.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('p','p','/synthetic/project','repo','base','now','now');
         WITH RECURSIVE queue(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM queue WHERE n<33)
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           SELECT printf('%02d',n),'p','First','ready','now','now' FROM queue;",
    )?;
    let choose = |token: Option<&str>| switch_workspace_in(&home, &paths, &next, true, token);
    let preview = choose(None)?;
    let items = &preview["source_inventory"]["database"]["summary"]["items"];
    assert_eq!(items["total"], 33);
    assert_eq!(items["limit"], 32);
    assert_eq!(items["items"].as_array().unwrap().len(), 32);
    assert_eq!(items["truncated"], true);
    let wal = paths.database.with_extension("sqlite3-wal");
    fs::write(&wal, b"")?;
    create_owned_directories(&home, &paths.logs)?;
    fs::write(paths.logs.join("service.log"), b"diagnostic")?;
    assert_eq!(choose(None)?["confirmation"], preview["confirmation"]);
    fs::remove_file(&wal)?;
    Store::open_current_writable(&paths.database)?
        .lock()?
        .execute("UPDATE tasks SET title='Other' WHERE id='33'", [])?;
    let error = choose(preview["confirmation"].as_str()).expect_err("the last queued task changed");
    assert!(error.to_string().contains("saved work changed"), "{error}");
    assert!(!next.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

fn host_record(paths: &InstancePaths, boot: &str, state: &str) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&crate::server::InstanceRecord {
        instance_id: uuid::Uuid::new_v4().to_string(),
        boot_id: boot.to_owned(),
        pid: std::process::id(),
        address: "fixture".into(),
        data_dir: paths.root.clone(),
        control_socket: paths.control_socket.clone(),
        role_socket: paths.role_socket.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        status: state.to_owned(),
    })?;
    crate::config::atomic_write(&paths.instance_file, &bytes)?;
    Ok(bytes)
}

fn stopped(home: &Path, paths: &InstancePaths) -> Result<shutdown::Observation> {
    create_owned_directories(home, &paths.runtime)?;
    let _owner = InstanceLock::acquire(paths)?;
    let new = !paths.database.try_exists()?;
    drop(Store::open(&paths.database)?);
    let boot = uuid::Uuid::new_v4().to_string();
    shutdown::activate(home, paths, &boot, None, new)?;
    let observation = shutdown::observation(home, paths)?.context("Missing activation")?;
    let bytes = host_record(paths, &boot, "stopped")?;
    shutdown::close(
        home,
        paths,
        observation,
        &bytes,
        Instant::now() + Duration::from_secs(10),
    )?;
    shutdown::observation(home, paths)?.context("Missing close")
}

#[test]
fn workspace_switch_requires_the_exact_close_even_after_an_older_host_relaunch() -> Result<()> {
    let (home, paths, next) = folders()?;
    let mut legacy = stopped(&home, &paths)?;
    legacy.version = 1;
    let record_path = shutdown::record(&home, &paths, "host.json")?;
    shutdown::save(&home, &record_path, &legacy)?;
    let stale = switch_workspace_in(&home, &paths, &next, true, None)?;
    assert_eq!(stale["actions"]["keep"]["available"], false);
    let proof = stopped(&home, &paths)?;
    assert_ne!(proof.nonce, legacy.nonce);
    assert_eq!(proof.version, 2);
    assert!(!proof.owner_exited(&crate::recovery::process_inventory()?));
    assert!(proof.owner_exited(&[]));
    let choose = |token: Option<&str>| switch_workspace_in(&home, &paths, &next, true, token);
    let preview = choose(None)?;
    assert_eq!(preview["actions"]["keep"]["available"], true);
    assert_eq!(preview["actions"]["review_delete"]["available"], true);
    let record = fs::read(&paths.instance_file)?;
    host_record(&paths, &uuid::Uuid::new_v4().to_string(), "stopped")?;
    assert_eq!(choose(None)?["phase"], "held");
    assert!(choose(preview["confirmation"].as_str()).is_err());
    crate::config::atomic_write(&paths.instance_file, &record)?;
    let new_boot = uuid::Uuid::new_v4().to_string();
    shutdown::activate(&home, &paths, &new_boot, None, false)?;
    assert_eq!(choose(None)?["phase"], "held");
    assert_ne!(
        shutdown::observation(&home, &paths)?.unwrap().nonce,
        proof.nonce
    );
    assert!(choose(preview["confirmation"].as_str()).is_err());
    assert!(!next.try_exists()?);
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_incompatible_install_preserves_close_and_holds_return() -> Result<()> {
    let (home, paths, next) = folders()?;
    let other = InstancePaths::resolve(Some(next.clone()))?;
    create_owned_directories(&home, &other.state)?;
    stopped(&home, &other)?;
    let file = shutdown::record(&home, &other, "host.json")?;
    let manifest = shutdown::record(&home, &other, "ownership.json")?;
    let evidence = (fs::read(&file)?, fs::read(&manifest)?);
    Store::open_current_writable(&other.database)?
        .lock()?
        .pragma_update(
            None,
            "user_version",
            crate::store::CURRENT_SCHEMA_VERSION + 1,
        )?;
    let before = fs::read(&other.database)?;
    assert!(acquire_install_owner(&other).is_err());
    assert!(shutdown::preflight(&other).is_err());
    let preview = switch_workspace_in(&home, &paths, &next, false, None)?;
    assert_eq!(preview["actions"]["return"]["available"], false);
    assert_eq!(preview["actions"]["review_delete"]["available"], false);
    assert_eq!(fs::read(&other.database)?, before);
    assert_eq!(evidence, (fs::read(file)?, fs::read(manifest)?));
    assert!(!other.database.with_extension("sqlite3-shm").try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_sealed_v1_allows_keep_and_reviewed_delete_but_no_reopen() -> Result<()> {
    sealed_offline_workspace(1)
}

#[test]
fn workspace_switch_sealed_v2_allows_keep_and_reviewed_delete_but_no_reopen() -> Result<()> {
    sealed_offline_workspace(2)
}

#[test]
fn workspace_switch_sealed_v3_allows_keep_and_reviewed_delete_but_no_reopen() -> Result<()> {
    sealed_offline_workspace(3)
}

#[test]
fn workspace_switch_sealed_v4_allows_keep_and_reviewed_delete_but_no_reopen() -> Result<()> {
    sealed_offline_workspace(4)
}

#[test]
fn workspace_switch_sealed_v5_allows_keep_and_reviewed_delete_but_no_reopen() -> Result<()> {
    sealed_offline_workspace(5)
}

fn sealed_offline_workspace(version: u8) -> Result<()> {
    use super::reset::Action;
    let (home, paths, next) = folders()?;
    let mut proof = stopped(&home, &paths)?;
    let mut saved = ownership::load(&home, &paths, &proof)?;
    // Model a prior close with the same on-disk ownership format. Its inventory
    // is opaque to this service and must never be reconstructed from SQLite.
    Store::open_current_writable(&paths.database)?
        .lock()?
        .pragma_update(None, "user_version", version)?;
    let physical =
        reset_state::physical_database(&paths, Instant::now() + Duration::from_secs(10))?;
    proof.schema = physical.schema;
    proof.seal = physical.seal;
    proof.ownership_sha256 = None;
    saved.version = version;
    let manifest = shutdown::record(&home, &paths, "ownership.json")?;
    let host = shutdown::record(&home, &paths, "host.json")?;
    let mut weak = proof.clone();
    weak.version = 1;
    saved.evidence = weak.clone();
    shutdown::save(&home, &manifest, &saved)?;
    weak.ownership_sha256 = Some(hash(&serde_json::to_vec(&saved)?));
    shutdown::save(&home, &host, &weak)?;
    let stale = switch_workspace_in(&home, &paths, &next, true, None)?;
    assert_eq!(
        stale["source_inventory"]["database"]["summary"],
        json!(null)
    );
    assert_eq!(stale["actions"]["keep"]["available"], false);
    assert_eq!(stale["actions"]["review_delete"]["available"], false);
    assert!(
        switch_workspace_in(&home, &paths, &next, true, stale["confirmation"].as_str()).is_err()
    );
    assert!(!next.try_exists()?);
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    saved.evidence = proof.clone();
    saved.delivery_clear = None;
    shutdown::save(&home, &manifest, &saved)?;
    proof.ownership_sha256 = Some(hash(&serde_json::to_vec(&saved)?));
    shutdown::save(&home, &host, &proof)?;
    let unknown = switch_workspace_in(&home, &paths, &next, true, None)?;
    assert_eq!(unknown["actions"]["keep"]["available"], true);
    assert_eq!(unknown["actions"]["review_delete"]["available"], false);
    // Only an affirmative status sealed by the compatible writer permits review.
    saved.delivery_clear = Some(true);
    shutdown::save(&home, &manifest, &saved)?;
    proof.ownership_sha256 = Some(hash(&serde_json::to_vec(&saved)?));
    shutdown::save(&home, &host, &proof)?;
    let before = (fs::read(&paths.database)?, fs::read(&manifest)?);
    assert!(acquire_install_owner(&paths).is_err());
    assert!(Store::open(&paths.database).is_err());
    assert!(Store::open_current_readonly(&paths.database).is_err());
    let preview = switch_workspace_in(&home, &paths, &next, true, None)?;
    let db = &preview["source_inventory"]["database"];
    assert_eq!(db["schema"], version);
    assert_eq!(db["state"], "incompatible");
    assert_eq!(db["summary"], json!(null));
    assert_eq!(preview["actions"]["keep"]["available"], true);
    let token = preview["confirmation"]
        .as_str()
        .context("Missing Keep token")?;
    let kept = switch_workspace_in(&home, &paths, &next, true, Some(token))?;
    assert_eq!(kept["version"], 1);
    assert_eq!(kept["phase"], "complete");
    assert_eq!(kept["confirmation"], token);
    assert_eq!((fs::read(&paths.database)?, fs::read(&manifest)?), before);
    assert!(!paths.database.with_extension("sqlite3-shm").try_exists()?);
    assert!(!paths.database.with_extension("sqlite3-wal").try_exists()?);

    let current = InstancePaths::resolve(Some(next.clone()))?;
    let run = |action, id, confirm: Option<&str>| {
        Switch {
            destination: &paths.root,
            create: false,
            selection: Selection::Default,
            confirm,
            journals: Some(("absent", "absent")),
        }
        .execute(&home, &current, Some(action), id, None)
    };
    let back = run(Action::Return, None, None)?;
    assert_eq!(back["actions"]["return"]["available"], false);
    assert_eq!(back["actions"]["review_delete"]["available"], true);
    let review = run(Action::ReviewDelete, None, None)?;
    let id = serde_json::from_value(review["operation_id"].clone())?;
    assert_eq!(review["phase"], "delete_review");
    assert_ne!(review["deletion"]["confirmation"], review["confirmation"]);
    assert!(paths.database.try_exists()?);
    let done = run(
        Action::Delete,
        Some(id),
        review["deletion"]["confirmation"].as_str(),
    )?;
    assert_eq!(done["deletion"]["complete"], true);
    assert!(!paths.database.try_exists()?);
    assert_eq!(crate::config::default_root(&home)?, next);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_pending_delivery_holds_delete_until_resolved() -> Result<()> {
    let (home, paths, next) = folders()?;
    stopped(&home, &paths)?;
    Store::open_current_writable(&paths.database)?.lock()?.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES('apply','repo','taskdeck_delivery_pending','hash','{}','now')",
        [],
    )?;
    let proof = stopped(&home, &paths)?;
    assert!(proof.ownership_sha256.is_none());
    let preview = switch_workspace_in(&home, &paths, &next, true, None)?;
    assert_eq!(preview["actions"]["keep"]["available"], true);
    assert_eq!(preview["actions"]["review_delete"]["available"], false);
    let review = Switch {
        destination: &next,
        create: true,
        selection: Selection::Default,
        confirm: preview["confirmation"].as_str(),
        journals: Some(("absent", "absent")),
    };
    assert!(review
        .execute(&home, &paths, Some(reset::Action::ReviewDelete), None, None)
        .is_err());
    assert!(!next.try_exists()?);
    Store::open_current_writable(&paths.database)?
        .lock()?
        .execute(
            "DELETE FROM operation_receipts WHERE operation_id='apply'",
            [],
        )?;
    let clear = stopped(&home, &paths)?;
    assert_eq!(
        ownership::load(&home, &paths, &clear)?.delivery_clear,
        Some(true)
    );
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_surviving_child_blocks_close_despite_parent_exit() -> Result<()> {
    let (home, paths, next) = folders()?;
    let store = Store::open(&paths.database)?;
    store.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
            VALUES('p','fixture','/fixture','repo','base','now','now');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
            VALUES('t','p','fixture','done','now','now');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
            VALUES('a','t','ctx','done','base',1,'done','now','now');
         INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,created_at)
            VALUES('c','a','hash','fixture','[]','/fixture','passed','now');
         INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
            VALUES('c',101,'fixture start',100,100,'now');",
    )?;
    let boot = format!("linux:{}", uuid::Uuid::new_v4());
    let later = format!("linux:{}", uuid::Uuid::new_v4());
    assert!(shutdown::check_children(&store, &[], &boot).is_err());
    store.lock()?.execute(
        "UPDATE check_runs SET launch_state='finished',launch_boot_identity=?1 WHERE id='c'",
        [&boot],
    )?;
    for process in [
        (101, 201, "fixture start".into()),
        (200, 100, "another start".into()),
    ] {
        let error = shutdown::check_children(&store, &[process], &boot).unwrap_err();
        assert!(error.to_string().contains("recorded child"));
    }
    // A process that escaped before the first sample leaves no live group.
    assert!(shutdown::check_children(&store, &[], &boot).is_err());
    shutdown::check_children(&store, &[(101, 201, "new process".into())], &later)?;
    shutdown::check_children(&store, &[(200, 100, "reused group".into())], &later)?;
    store.lock()?.execute_batch(
        "SAVEPOINT interrupted;
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
            authority_generation,created_at,updated_at)
            VALUES('reviewer','a','code_reviewer','fixture',1,1,'exited','gen','t','t');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
            transcript_epoch,exit_json,launch_state,capture_state,created_at,updated_at)
            VALUES('review','reviewer','fixture','exited','{}','1','turn',
              json_object('process_group_quiescent',1),'started','capturing','t','t');
         INSERT INTO session_processes VALUES('review',1234,'birth',1234,NULL,'t')",
    )?;
    assert!(shutdown::check_children(&store, &[], &later).is_err());
    store.lock()?.execute_batch(
        "UPDATE sessions SET capture_state='complete',launch_state='finished' WHERE id='review'",
    )?;
    shutdown::check_children(&store, &[], &later)?;
    store.lock()?.execute_batch(
        "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,
            capability_key,capability_identity_json,state,created_at,updated_at)
            VALUES('unknown','review',1,'turn','{}','fixture','{}','delivery_unknown','t','t')",
    )?;
    assert!(shutdown::check_children(&store, &[], &later).is_err());
    store
        .lock()?
        .execute_batch("ROLLBACK TO interrupted; RELEASE interrupted")?;
    store.lock()?.execute(
        "INSERT INTO cmux_task_workspaces(id,service_boot_id,task_id,generation,state,created_at,updated_at)
         VALUES('external','old','t',1,'unknown','now','now')", [],
    )?;
    assert!(shutdown::check_children(&store, &[], &later).is_err());
    assert_eq!(
        store.retire_prior_cmux_presentation_boots(&uuid::Uuid::new_v4().to_string())?,
        1
    );
    assert!(shutdown::check_children(&store, &[], &later).is_err());
    drop(store);
    create_owned_directories(&home, &paths.runtime)?;
    let boot = uuid::Uuid::new_v4().to_string();
    shutdown::activate(&home, &paths, &boot, None, true)?;
    host_record(&paths, &boot, "stopped")?;
    let preview = switch_workspace_in(&home, &paths, &next, true, None)?;
    assert_eq!(preview["actions"]["keep"]["available"], false);
    assert!(
        switch_workspace_in(&home, &paths, &next, true, preview["confirmation"].as_str()).is_err()
    );
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    assert!(!next.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_lost_drain_reply_requires_owner_exit_then_recovers_publication() -> Result<()> {
    use super::reset::Action;
    let (home, paths, next) = folders()?;
    paths.create()?;
    let owner = InstanceLock::acquire(&paths)?;
    let store = Store::open(&paths.database)?;
    let app = crate::operations::Application::new(paths.clone(), store, std::env::current_exe()?)?;
    let boot = app.service_boot_id().to_owned();
    let activation = shutdown::activate(&home, &paths, &boot, None, true)?;
    host_record(&paths, &boot, "running")?;
    let action = |kind, id, token: Option<&str>| {
        Switch {
            destination: &next,
            create: true,
            selection: Selection::Default,
            confirm: token,
            journals: Some(("absent", "absent")),
        }
        .execute(&home, &paths, kind, id, None)
    };
    let preview = action(None, None, None)?;
    assert_eq!(preview["source_inventory"]["service_state"], "active");
    assert_eq!(preview["actions"]["keep"]["available"], true);
    let lost = action(None, None, preview["confirmation"].as_str())?;
    let id: uuid::Uuid = serde_json::from_value(lost["operation_id"].clone())?;
    assert_eq!(lost["recovery"]["phase"], "draining");
    assert_eq!(lost["recovery"]["create"], true);
    assert_eq!(lost["selected"], false);
    assert!(!next.try_exists()?);
    app.begin_drain()?;
    let record = host_record(&paths, &boot, "stopped")?;
    shutdown::finish(activation, app, &owner, &record)?;
    let still_owned = action(Some(Action::Retry), Some(id), lost["confirmation"].as_str())?;
    assert_eq!(still_owned["selected"], false);
    assert!(!next.try_exists()?);
    drop(owner);
    let reply = action(
        Some(Action::Retry),
        Some(id),
        still_owned["confirmation"].as_str(),
    )?;
    assert_eq!(reply["recovery"]["published"], true);
    assert_eq!(reply["recovery"]["restart_pending"], true);
    assert_eq!(reply["selected_root"], json!(next));
    let target = InstancePaths::resolve(Some(next.clone()))?;
    assert_eq!(
        i64::from(reset_state::startup_schema(&target)?.0),
        crate::store::CURRENT_SCHEMA_VERSION
    );
    assert!(shutdown::observation(&home, &target)?.is_none());
    let file = shutdown::directory(&home).join("default.json");
    let mut interrupted: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(interrupted["version"], crate::store::CURRENT_SCHEMA_VERSION);
    assert_eq!(
        interrupted["required_close_version"],
        shutdown::CLOSE_VERSION
    );
    interrupted["phase"] = json!("stopped");
    interrupted["published"] = json!(false);
    interrupted["selector"] = json!(null);
    crate::config::atomic_write_mode(&file, &serde_json::to_vec(&interrupted)?, Some(0o600))?;
    let actual = action(Some(Action::Recover), None, None)?;
    assert_eq!(actual["operation_id"], json!(id));
    assert_eq!(actual["recovery"]["published"], true);
    assert_eq!(actual["selected_root"], json!(next));
    let original = fs::symlink_metadata(&next)?.ino();
    let retry = action(
        Some(Action::Retry),
        Some(id),
        actual["confirmation"].as_str(),
    )?;
    assert_eq!(retry["recovery"]["restart_pending"], true);
    assert_eq!(fs::symlink_metadata(&next)?.ino(), original);
    assert!(stopped(&home, &target)?.created);
    fs::remove_dir_all(home)?;
    fs::remove_dir(&paths.socket_dir)?;
    Ok(())
}

#[test]
fn workspace_switch_foreign_writer_holds_empty_target_until_complete() -> Result<()> {
    use super::reset::Action;
    let (home, paths, next) = folders()?;
    stopped(&home, &paths)?;
    let run = |action, id, confirm: Option<&str>| {
        Switch {
            destination: &next,
            create: true,
            selection: Selection::Default,
            confirm,
            journals: Some(("absent", "absent")),
        }
        .execute(&home, &paths, Some(action), id, None)
    };
    let preview = run(Action::Keep, None, None)?;
    let selected = run(Action::Keep, None, preview["confirmation"].as_str())?;
    let id = serde_json::from_value(selected["operation_id"].clone())?;
    let current = InstancePaths::resolve(Some(next.clone()))?;
    let back =
        |confirm: Option<&str>| switch_workspace_in(&home, &current, &paths.root, false, confirm);
    let file = shutdown::directory(&home).join("default.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
    assert_eq!(record["version"], 6);
    assert_eq!(selected["version"], 1);
    assert!(record.get("required_close_version").is_none());
    record["phase"] = json!("restarting");
    record["restart_pending"] = json!(true);
    crate::config::atomic_write_mode(&file, &serde_json::to_vec(&record)?, Some(0o600))?;
    assert!(run(Action::Recover, None, None).is_err());
    record["required_close_version"] = json!(shutdown::CLOSE_VERSION);
    for foreign in [1, 2, 3, 4, 5, 7] {
        record["version"] = json!(foreign);
        crate::config::atomic_write_mode(&file, &serde_json::to_vec(&record)?, Some(0o600))?;
        assert!(run(Action::Recover, None, None).is_err());
    }
    record["version"] = json!(3);
    let bytes = serde_json::to_vec(&record)?;
    crate::config::atomic_write_mode(&file, &bytes, Some(0o600))?;
    assert!(run(Action::Recover, None, None).is_err());
    for action in [Action::Retry, Action::Cancel, Action::Delete] {
        let error = run(action, Some(id), selected["confirmation"].as_str()).unwrap_err();
        assert!(
            error.to_string().contains("version of AgentPane"),
            "{error}"
        );
    }
    assert!(back(None).is_err());
    assert_eq!(fs::read(&file)?, bytes);
    assert_eq!(crate::config::default_root(&home)?, next);
    assert!(!current.database.try_exists()?);
    let layout = Layout::in_home(&current, home.clone(), fs::metadata(&home)?.uid());
    assert!(!layout.manifest.try_exists()? && !layout.pending.try_exists()?);
    record["phase"] = json!("complete");
    crate::config::atomic_write_mode(&file, &serde_json::to_vec(&record)?, Some(0o600))?;
    assert!(back(None).is_err());
    record["restart_pending"] = json!(false);
    record
        .as_object_mut()
        .unwrap()
        .remove("required_close_version");
    for prior in [1, 2, 3, 4, 5] {
        record["version"] = json!(prior);
        crate::config::atomic_write_mode(&file, &serde_json::to_vec(&record)?, Some(0o600))?;
        assert!(run(Action::Retry, Some(id), selected["confirmation"].as_str()).is_err());
        assert_eq!(back(None)?["actions"]["return"]["available"], true);
    }
    let preview = back(None)?;
    assert_eq!(preview["actions"]["return"]["available"], true);
    assert_eq!(back(preview["confirmation"].as_str())?["phase"], "complete");
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_explicit_publication_and_recovery_never_change_default() -> Result<()> {
    use super::reset::Action;
    let (home, default, next) = folders()?;
    let paths = InstancePaths::resolve(Some(home.join("specific")))?;
    create_owned_directories(&home, &paths.state)?;
    stopped(&home, &paths)?;
    let mut request = Switch {
        destination: &next,
        create: true,
        selection: Selection::Explicit,
        confirm: None,
        journals: Some(("absent", "absent")),
    };
    let preview = request.run(&home, &paths)?;
    assert_eq!(preview["actions"]["review_delete"]["available"], false);
    request.confirm = preview["confirmation"].as_str();
    let selected = request.run(&home, &paths)?;
    assert_eq!(selected["selected"], true);
    assert_eq!(selected["confirmation"], preview["confirmation"]);
    assert_eq!(selected["default_root"], json!(default.root));
    assert_eq!(selected["selected_root"], json!(next));
    request.confirm = None;
    let placeholder =
        crate::config::instances_directory(&home).join(uuid::Uuid::new_v4().to_string());
    request.destination = &placeholder;
    let recovered = request.execute(&home, &paths, Some(Action::Recover), None, None)?;
    assert_eq!(recovered["destination"], json!(next));
    assert_eq!(recovered["selected_root"], selected["selected_root"]);
    assert_eq!(crate::config::default_root(&home)?, default.root);
    assert!(!placeholder.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_return_requires_verified_helper_and_fresh_replacement_consent() -> Result<()> {
    use super::reset::Action;
    let (home, paths, next) = folders()?;
    let target = InstancePaths::resolve(Some(next.clone()))?;
    create_owned_directories(&home, &target.state)?;
    stopped(&home, &target)?;
    let layout = Layout::in_home(&target, home.clone(), fs::metadata(&home)?.uid());
    let publish = |bytes: &[u8]| -> Result<Manifest> {
        let _lock = layout.lock()?;
        let manifest = layout.dormant_manifest(bytes)?;
        create_owned_directories(&home, &layout.generation_dir(&manifest.generation))?;
        synced_write(&manifest.files[0].path, bytes, 0o700)?;
        synced_write(
            &manifest.files[1].path,
            &layout.plist(&manifest, false)?,
            0o600,
        )?;
        layout.publish(&manifest)?;
        Ok(manifest)
    };
    let old = publish(b"older service")?;
    stopped(&home, &target)?;
    let run = |action, id, confirm: Option<&str>| {
        Switch {
            destination: &next,
            create: false,
            selection: Selection::Default,
            confirm,
            journals: Some(("absent", "absent")),
        }
        .execute(&home, &paths, Some(action), id, None)
    };
    let held = run(Action::Return, None, None)?;
    assert_eq!(held["actions"]["return"]["available"], false);
    assert!(run(Action::Return, None, held["confirmation"].as_str()).is_err());
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    layout.remove_generation(&old)?;
    remove_if_present(&layout.manifest)?;
    stopped(&home, &target)?;
    let preview = run(Action::Return, None, None)?;
    let done = run(Action::Return, None, preview["confirmation"].as_str())?;
    assert_eq!(done["phase"], "complete");
    let id = serde_json::from_value(done["operation_id"].clone())?;
    // Model a published Return whose original installation has been replaced.
    let file = shutdown::directory(&home).join("default.json");
    let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
    saved["phase"] = json!("restoring_login");
    saved["required_close_version"] = json!(shutdown::CLOSE_VERSION);
    saved["target"]["generation"] = json!(old.generation);
    saved["login_before"] = json!(true);
    saved["login_pending"] = json!(true);
    crate::config::atomic_write_mode(&file, &serde_json::to_vec(&saved)?, Some(0o600))?;
    let missing = run(Action::Recover, Some(id), None)?;
    assert_eq!(missing["actions"]["retry"]["available"], false);
    let replacement = publish(&installer_bytes()?)?;
    let review = run(Action::Recover, Some(id), None)?;
    assert_eq!(review["actions"]["retry"]["available"], true);
    assert_eq!(
        review["destination_inventory"]["generation"],
        replacement.generation
    );
    assert_ne!(review["confirmation"], missing["confirmation"]);
    assert!(run(Action::Retry, Some(id), missing["confirmation"].as_str()).is_err());
    assert!(!layout.login.try_exists()?);
    let restored = run(Action::Retry, Some(id), review["confirmation"].as_str())?;
    assert_eq!(restored["phase"], "complete");
    assert_eq!(restored["selected_root"], json!(next));
    assert_eq!(
        layout.login_state(&layout.read_manifest()?.unwrap())?,
        (true, None)
    );
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_login_retry_reconciles_only_the_owned_login_file() -> Result<()> {
    let (home, paths, _) = folders()?;
    let layout = Layout::in_home(&paths, home.clone(), fs::metadata(&home)?.uid());
    let _lock = layout.lock()?;
    let mut manifest = layout.dormant_manifest(b"fixture")?;
    create_owned_directories(&home, &layout.generation_dir(&manifest.generation))?;
    synced_write(&manifest.files[0].path, b"fixture", 0o700)?;
    synced_write(
        &manifest.files[1].path,
        &layout.plist(&manifest, false)?,
        0o600,
    )?;
    layout.publish(&manifest)?;
    layout.prepare_login(&mut manifest, LoginOperation::Enable)?;
    create_owned_directories(&home, layout.login.parent().unwrap())?;
    synced_write(&layout.login, b"foreign", 0o600)?;
    assert!(reset::change_login(&layout, &mut manifest, true).is_err());
    assert_eq!(fs::read(&layout.login)?, b"foreign");
    fs::remove_file(&layout.login)?;
    let mut retry = layout.read_manifest()?.unwrap();
    reset::change_login(&layout, &mut retry, true)?;
    let revision = retry.revision;
    reset::change_login(&layout, &mut retry, true)?;
    assert_eq!(retry.revision, revision);
    assert_eq!(layout.login_state(&retry)?, (true, None));
    reset::change_login(&layout, &mut retry, false)?;
    assert!(!layout.login.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_fresh_delete_needs_distinct_consent_and_keeps_foreign_content() -> Result<()> {
    use super::reset::Action;
    use base64::Engine;
    let (home, paths, next) = folders()?;
    let proof = stopped(&home, &paths)?;
    let foreign = paths.root.join("notes.txt");
    fs::write(&foreign, b"personal")?;
    let menu = reset::journal_directory(&home, &paths);
    create_owned_directories(&home, &menu)?;
    let identity = json!({"instanceKey":paths.root_key(),"incarnation":"fixture"});
    let forms = serde_json::to_vec(&json!({"journalGeneration":6,"formsVersion":6,"records":[{
        "id":uuid::Uuid::new_v4(), "stamp":uuid::Uuid::new_v4(),
        "scope":{"identity":identity,"kind":"ticket","projectID":"p","repository":"repo",
            "path":"/fixture","baseRevision":"base","projectVersion":1,"taskID":"",
            "setupID":"","setupRevision":""},
        "fields":{"title":"private draft text"}
    }]}))?;
    let request = json!({"path":"/api/operation","body":{"kind":"workflow",
        "command":{"kind":"create_task","operation_id":"op","title":"private request text"}}});
    let payload = serde_json::to_vec(&json!({"body":request["body"],"incarnation":"fixture",
        "method":"POST","path":request["path"]}))?;
    let pending = serde_json::to_vec(&json!({
        "journalGeneration":6,
        "mutationID":uuid::Uuid::new_v4(),"identity":identity,"revision":"1","projectID":"p","taskID":"",
        "operationID":"op","title":"create","detail":"","request":request,
        "requestHash":base64::engine::general_purpose::STANDARD.encode(Sha256::digest(payload))
    }))?;
    for (name, bytes, new, old) in [
        ("forms.json", &forms, "formsVersion", "version"),
        ("pending.json", &pending, "mutationID", "id"),
    ] {
        let owned = |value: &serde_json::Value, evidence: &shutdown::Observation| -> Result<bool> {
            Ok(ownership::desktop_owned(
                name,
                &serde_json::to_vec(value)?,
                &paths.root_key(),
                evidence,
            ))
        };
        let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
        let mut legacy = proof.clone();
        legacy.schema = Some(1);
        for generation in [2, 3, 4, 5] {
            let mut prior = proof.clone();
            prior.schema = Some(generation);
            let mut older = value.clone();
            older["journalGeneration"] = json!(generation);
            if name == "forms.json" {
                assert!(!owned(&older, &prior)?);
                older["formsVersion"] = json!(generation);
            }
            assert!(owned(&older, &prior)?);
            assert!(!owned(&older, &proof)?);
            assert!(!owned(&value, &prior)?);
        }
        assert!(owned(&value, &proof)?);
        assert!(!owned(&value, &legacy)?);
        value[old] = if old == "version" {
            json!(1)
        } else {
            value[new].clone()
        };
        assert!(!owned(&value, &proof)?);
        value.as_object_mut().unwrap().remove(new);
        assert!(!owned(&value, &proof)?);
        assert!(!owned(&value, &legacy)?);
        value.as_object_mut().unwrap().remove("journalGeneration");
        assert!(owned(&value, &legacy)?);
        assert!(!owned(&value, &proof)?);
    }
    let mut journal: serde_json::Value = serde_json::from_slice(&pending)?;
    let owns_pending = |journal: &mut serde_json::Value, generation: u32| -> Result<bool> {
        let mut evidence = proof.clone();
        evidence.schema = Some(generation);
        journal["journalGeneration"] = json!(generation);
        let payload = serde_json::to_vec(&json!({
            "body":journal["request"]["body"],"incarnation":"fixture",
            "method":"POST","path":journal["request"]["path"]
        }))?;
        journal["requestHash"] =
            json!(base64::engine::general_purpose::STANDARD.encode(Sha256::digest(payload)));
        Ok(ownership::desktop_owned(
            "pending.json",
            &serde_json::to_vec(journal)?,
            &paths.root_key(),
            &evidence,
        ))
    };
    let original = uuid::Uuid::new_v4();
    let mut review = journal.clone();
    review["taskID"] = json!("task");
    review["operationID"] = json!(original);
    review["title"] = json!("Compare");
    review["detail"] = json!("Compare task changes");
    review["savedAt"] = json!(1);
    review["ticketReview"] = json!(base64::engine::general_purpose::STANDARD.encode([1; 32]));
    review["request"] = json!({"path":"/api/delivery/command","body":{
        "kind":"target_review","operation_id":original,"authorization":"a".repeat(64),
        "target":{"task_id":"task","project_id":"p","task_version":2,"attempt_id":"attempt"},
        "proposal_id":null,"decision":{"action":"compare","live":false}
    }});
    let mut stop = review.clone();
    let stop_id = uuid::Uuid::new_v4();
    stop["operationID"] = json!(stop_id);
    stop["request"]["body"]["operation_id"] = json!(stop_id);
    stop["request"]["body"]["decision"] = json!({"action":"stop","stops_operation_id":original});
    for saved in [&mut review, &mut stop] {
        assert!(!owns_pending(saved, 5)?);
        assert!(owns_pending(saved, 6)?);
    }
    stop["request"]["body"]["decision"]["stops_operation_id"] = json!(stop_id);
    assert!(!owns_pending(&mut stop, 6)?);
    for (field, invalid) in [
        ("/projectID", json!("other")),
        ("/taskID", json!("other")),
        ("/operationID", json!(stop_id)),
        ("/ticketReview", json!("AQ==")),
        ("/detail", json!("")),
        ("/identity/instanceKey", json!("other")),
        ("/request/path", json!("/api/command")),
        ("/request/body/target/task_version", json!(0)),
        ("/request/body/target/attempt_id", json!(null)),
        (
            "/request/body/decision",
            json!({"action":"compare","live":false,"extra":true}),
        ),
    ] {
        let mut invalid_review = review.clone();
        *invalid_review.pointer_mut(field).unwrap() = invalid;
        assert!(!owns_pending(&mut invalid_review, 6)?, "{field}");
    }
    let mut mixed = review.clone();
    mixed["draftVersion"] = json!(1);
    assert!(!owns_pending(&mut mixed, 6)?);
    let mut wrapped = review.clone();
    wrapped["request"] = json!({"path":"/api/operation","body":{
        "kind":"workflow","command":review["request"]["body"]
    }});
    assert!(!owns_pending(&mut wrapped, 6)?);
    let mut query = review.clone();
    query["request"] = json!({"path":"/api/delivery/target","body":{
        "kind":"target_review","target":review["request"]["body"]["target"],"lookup_id":original
    }});
    assert!(!owns_pending(&mut query, 6)?);
    review["request"]["body"]["decision"]["live"] = json!(true);
    assert!(!ownership::desktop_owned(
        "pending.json",
        &serde_json::to_vec(&review)?,
        &paths.root_key(),
        &proof,
    ));
    for kind in [
        "replace_reviewer",
        "start_task",
        "withdraw_start",
        "approve_workspace_setup",
        "end_task",
        "retry_end_task",
        "redirect_dependency",
        "delete_idea",
        "open",
    ] {
        if kind == "open" {
            let operation = uuid::Uuid::new_v4();
            journal["operationID"] = json!(operation);
            journal["taskID"] = json!("");
            journal["request"] = json!({"path":"/api/chat/command","body":{
                "kind":kind,"operation_id":operation,"expected_version":1,"title":"Personal",
                "project_id":"p","project_review":{"version":1,"display_name":"Project",
                    "repository_path":"/project","repository_identity":"repo"},
                "path":null
            }});
            for (consent, owner) in [
                (
                    json!({"keyboard_requested":false,"allow_limited":true}),
                    Some(4),
                ),
                (
                    json!({"keyboard_requested":true,"allow_limited":true}),
                    Some(4),
                ),
                (json!({"text_only":true,"allow_limited":true}), Some(5)),
                (json!({"allow_limited":true}), None),
                (
                    json!({"keyboard_requested":false,"text_only":true,"allow_limited":true}),
                    None,
                ),
                (
                    json!({"keyboard_requested":null,"allow_limited":true}),
                    None,
                ),
                (json!({"text_only":false,"allow_limited":true}), None),
                (json!({"keyboard_requested":false}), None),
                (json!({"text_only":true}), None),
                (
                    json!({"keyboard_requested":true,"allow_limited":false}),
                    None,
                ),
                (json!({"text_only":true,"allow_limited":false}), None),
            ] {
                let mut candidate = journal.clone();
                candidate["request"]["body"]
                    .as_object_mut()
                    .unwrap()
                    .extend(consent.as_object().unwrap().clone());
                for generation in [2, 3, 4, 5, 6] {
                    assert_eq!(
                        owns_pending(&mut candidate, generation)?,
                        owner == Some(generation) || (generation == 6 && owner == Some(5)),
                        "Chat Open {consent} in generation {generation}"
                    );
                }
            }
            continue;
        } else if kind == "delete_idea" {
            let operation = uuid::Uuid::new_v4();
            journal["operationID"] = json!(operation);
            journal["taskID"] = json!("");
            journal["request"] = json!({"path":"/api/operation","body":{
                "kind":"workflow","command":{"kind":kind,"operation_id":operation,
                    "idea_id":uuid::Uuid::new_v4(),"expected_version":1}
            }});
        } else {
            journal["taskID"] = json!("task");
            journal["request"] = json!({"path":"/api/command","body":{
                "kind":kind,"operation_id":"op","task_id":"task","expected_version":1
            }});
            let body = &mut journal["request"]["body"];
            match kind {
                "approve_workspace_setup" => {
                    body["review_key"] = json!("a".repeat(64));
                    body["files"] = json!([]);
                    body["commands"] = json!([]);
                }
                "end_task" | "retry_end_task" => {
                    body["review_key"] = json!("a".repeat(64));
                    if kind == "end_task" {
                        body["choice"] = json!("keep");
                    } else {
                        body["end_id"] = json!("original");
                    }
                }
                "redirect_dependency" => {
                    body["from_task_id"] = json!("old");
                    body["to_task_id"] = json!("new");
                }
                _ => {}
            }
        }
        for generation in [2, 3, 4, 5, 6] {
            assert_eq!(
                owns_pending(&mut journal, generation)?,
                matches!(generation, 5 | 6)
                    || (generation == 4 && kind != "approve_workspace_setup")
                    || (kind == "replace_reviewer" && generation == 3)
            );
        }
    }
    let forms_path = menu.join("forms.json");
    let pending_path = menu.join("pending.json");
    crate::config::atomic_write_mode(&forms_path, &forms, Some(0o600))?;
    crate::config::atomic_write_mode(&pending_path, &pending, Some(0o600))?;
    let digests = (hash(&pending), hash(&forms));
    let run = |action, id, confirm: Option<&str>| {
        Switch {
            destination: &next,
            create: true,
            selection: Selection::Default,
            confirm,
            journals: Some((&digests.0, &digests.1)),
        }
        .execute(&home, &paths, action, id, None)
    };
    let preview = run(None, None, None)?;
    assert_eq!(preview["source_inventory"]["form_count"], 1);
    let review = run(
        Some(Action::ReviewDelete),
        None,
        preview["confirmation"].as_str(),
    )?;
    let id: uuid::Uuid = serde_json::from_value(review["operation_id"].clone())?;
    assert_eq!(review["phase"], "delete_review");
    assert_eq!(review["selected"], false);
    let targets = &review["deletion"]["targets"];
    assert_eq!(targets["total"], 3);
    assert_eq!(targets["items"][0]["path"], json!(pending_path));
    assert_eq!(targets["items"][0]["manifest_sha256"], digests.0);
    assert_eq!(targets["items"][1]["path"], json!(forms_path));
    assert_eq!(targets["items"][1]["manifest_sha256"], digests.1);
    assert!(!review.to_string().contains("private draft text"));
    assert!(!review.to_string().contains("private request text"));
    let state = shutdown::directory(&home).join("default.json");
    assert!(!fs::read_to_string(&state)?.contains("private request text"));
    assert_ne!(review["deletion"]["confirmation"], review["confirmation"]);
    assert!(run(
        Some(Action::Delete),
        Some(id),
        preview["confirmation"].as_str()
    )
    .is_err());
    assert!(!next.try_exists()?);
    let cancelled = run(
        Some(Action::Cancel),
        Some(id),
        review["confirmation"].as_str(),
    )?;
    assert_eq!(cancelled["phase"], "complete");
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    assert!(paths.database.try_exists()?);
    assert_eq!(fs::read(&forms_path)?, forms);
    assert_eq!(fs::read(&pending_path)?, pending);
    let reviewed = run(
        Some(Action::ReviewDelete),
        None,
        preview["confirmation"].as_str(),
    )?;
    let new_id: uuid::Uuid = serde_json::from_value(reviewed["operation_id"].clone())?;
    let token = reviewed["deletion"]["confirmation"].as_str();
    assert_ne!(new_id, id);
    assert!(run(Some(Action::Delete), Some(id), token).is_err());
    let moved = home.join("original-forms");
    fs::rename(&forms_path, &moved)?;
    crate::config::atomic_write_mode(&forms_path, &forms, Some(0o600))?;
    let held = run(Some(Action::Recover), Some(new_id), None)?;
    assert_eq!(held["actions"]["delete"]["available"], false);
    assert_eq!(held["phase"], "held");
    assert!(!next.try_exists()?);
    fs::remove_file(&forms_path)?;
    fs::rename(&moved, &forms_path)?;
    let done = run(Some(Action::Delete), Some(new_id), token)?;
    assert_eq!(done["selected_root"], json!(next));
    assert_eq!(done["deletion"]["complete"], true);
    assert_eq!(done["deletion"]["remaining"]["total"], 0);
    assert!(run(Some(Action::Delete), Some(new_id), token).is_err());
    assert!(!paths.database.try_exists()?);
    assert!(!forms_path.try_exists()?);
    assert!(!pending_path.try_exists()?);
    assert!(menu.join("requests.lock").try_exists()?);
    let recovered = run(Some(Action::Recover), Some(new_id), None)?;
    assert_eq!(recovered["deletion"]["complete"], true);
    assert_eq!(recovered["selected_root"], json!(next));
    crate::config::atomic_write_mode(&forms_path, &forms, Some(0o600))?;
    assert!(run(Some(Action::Recover), Some(new_id), None).is_err());
    assert_eq!(fs::read(&forms_path)?, forms);
    assert_eq!(fs::read(foreign)?, b"personal");
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_journal_cleanup_resumes_only_its_own_unlink() -> Result<()> {
    let (home, paths, next) = folders()?;
    let proof = stopped(&home, &paths)?;
    let menu = reset::journal_directory(&home, &paths);
    create_owned_directories(&home, &menu)?;
    let pending = menu.join("pending.json");
    let forms = menu.join("forms.json");
    let receipt = serde_json::to_vec(&json!({
        "journalGeneration":6,
        "mutationID":uuid::Uuid::new_v4(), "identity":{"instanceKey":paths.root_key(),"incarnation":"first"},
        "revision":"1", "projectID":"p", "taskID":"", "operationID":"inspect", "title":"Saved", "detail":""
    }))?;
    let foreign = serde_json::to_vec(&json!({"journalGeneration":6,"formsVersion":6,"records":[{
        "id":uuid::Uuid::new_v4(), "stamp":uuid::Uuid::new_v4(),
        "scope":{"identity":{"instanceKey":"0".repeat(64),"incarnation":"second"},
            "kind":"ticket","projectID":"p","repository":"repo","path":"/fixture","baseRevision":"",
            "projectVersion":1,"taskID":"","setupID":"","setupRevision":""},
        "fields":{"title":"foreign"}
    }]}))?;
    crate::config::atomic_write_mode(&pending, &receipt, Some(0o600))?;
    crate::config::atomic_write_mode(&forms, &foreign, Some(0o600))?;
    let preview = switch_workspace_in(&home, &paths, &next, true, None)?;
    let kept = switch_workspace_in(&home, &paths, &next, true, preview["confirmation"].as_str())?;
    assert_eq!(kept["selected"], true);
    assert_eq!(fs::read(&pending)?, receipt);
    assert_eq!(fs::read(&forms)?, foreign);

    let deadline = Instant::now() + Duration::from_secs(20);
    let journal = reset::read_journal(&home, &paths, false, true)?;
    let mut plan = removal::Plan::review(&home, &paths, &proof, &journal, deadline)?;
    let review = plan.receipt(None)?;
    assert_eq!(review["targets"]["total"], 2);
    assert_eq!(review["targets"]["items"][0]["path"], json!(pending));
    assert!(review["excluded"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["path"] == json!(forms) && entry["reason"].is_string()));
    assert!(plan.prepare(&home, &paths, deadline)?);
    let intent = serde_json::to_vec(&plan)?;
    assert_eq!(plan.remove_one(&home, &paths, deadline)?, pending);
    drop(journal);
    let mut resumed: removal::Plan = serde_json::from_slice(&intent)?;
    resumed.observe_progress()?;
    assert_eq!(resumed.receipt(None)?["remaining"]["total"], 1);
    let request_hash = hash(&receipt);
    let forms_hash = hash(&foreign);
    let original = [Some(request_hash.as_str()), Some(forms_hash.as_str())];
    resumed.check_journals(
        &menu,
        [None, original[1]],
        original,
        Some((&request_hash, &forms_hash)),
    )?;
    crate::config::atomic_write_mode(&pending, &receipt, Some(0o600))?;
    assert!(resumed
        .check_journals(&menu, original, original, None)
        .is_err());
    assert!(resumed.prepare(&home, &paths, deadline).is_err());
    assert!(paths.database.try_exists()?);
    fs::remove_file(&pending)?;
    let journal = reset::read_journal(&home, &paths, false, true)?;
    resumed.check_lock(journal.lock_identity(&home, &paths)?)?;
    assert!(resumed.prepare(&home, &paths, deadline)?);
    resumed.remove_one(&home, &paths, deadline)?;
    assert_eq!(fs::read(&forms)?, foreign);
    assert!(!paths.database.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_private_log_requires_a_matching_launch_and_unchanged_bytes() -> Result<()> {
    let (home, _, next) = folders()?;
    let old = InstancePaths::resolve(Some(next))?;
    for dir in [&old.state, &old.runtime, &old.logs] {
        create_owned_directories(&home, dir)?;
    }
    let owner = InstanceLock::acquire(&old)?;
    drop(Store::open(&old.database)?);
    let boot = uuid::Uuid::new_v4().to_string();
    shutdown::activate(&home, &old, &boot, None, true)?;
    let launch = shutdown::observation(&home, &old)?.unwrap();
    let record = host_record(&old, &boot, "stopped")?;
    let host: crate::server::InstanceRecord = serde_json::from_slice(&record)?;
    let log = old.logs.join("agentpane.jsonl");
    let event = json!({
        "schema":1, "timestamp":host.started_at, "severity":"info", "event_code":"service.started",
        "component":"server", "outcome":"success", "instance_id":host.instance_id,
        "boot_id":boot, "version":crate::VERSION, "data_dir":old.root, "address":host.address
    });
    fs::write(&log, format!("{event}\n"))?;
    let foreign = old.logs.join("other.jsonl");
    fs::write(&foreign, b"unrelated")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    shutdown::close(&home, &old, launch, &record, deadline)?;
    drop(owner);
    let proof = shutdown::observation(&home, &old)?.unwrap();
    let journal = reset::read_journal(&home, &old, false, true)?;
    let mut plan = removal::Plan::review(&home, &old, &proof, &journal, deadline)?;
    let review = plan.receipt(None)?;
    assert_eq!(review["targets"]["total"], 2);
    assert_eq!(review["targets"]["items"][0]["path"], json!(log));
    fs::write(&log, b"replacement bytes")?;
    assert!(plan.prepare(&home, &old, deadline).is_err());
    assert_eq!(fs::read(foreign)?, b"unrelated");
    assert!(old.database.try_exists()?);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_retained_delete_rechecks_backup_and_resumes_a_lost_unlink() -> Result<()> {
    let (home, paths, next) = folders()?;
    let old = InstancePaths::resolve(Some(next.clone()))?;
    create_owned_directories(&home, &old.state)?;
    stopped(&home, &old)?;
    let custom = home.join("private-backups");
    let backup = crate::database::backup(&old, Some(&custom))?;
    ownership::remember(&home, &old, ownership::backup_origin(&backup)?)?;
    let proof = stopped(&home, &old)?;
    let review = Switch {
        destination: &next,
        create: false,
        selection: Selection::Default,
        confirm: None,
        journals: Some(("absent", "absent")),
    }
    .execute(&home, &paths, Some(reset::Action::ReviewDelete), None, None)?;
    let targets = &review["deletion"]["targets"];
    assert_eq!(targets["total"], 2);
    assert_eq!(review["recovery"]["create"], false);
    assert_eq!(review["recovery"]["published"], true);
    assert_eq!(review["deletion"]["complete"], false);
    assert_eq!(targets["items"][0]["kind"], "backup");
    assert_eq!(targets["items"][0]["path"], backup["backup"]);
    assert_eq!(
        targets["items"][0]["manifest_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(review["destination_inventory"]["backups"]["total"], 1);
    let journal = reset::read_journal(&home, &old, false, true)?;
    let mut plan = removal::Plan::review(
        &home,
        &old,
        &proof,
        &journal,
        Instant::now() + Duration::from_secs(20),
    )?;
    let dir = PathBuf::from(backup["backup"].as_str().unwrap());
    let manifest = dir.join("manifest.json");
    let database_bytes = fs::metadata(dir.join("database.sqlite3"))?.len();
    assert_eq!(
        targets["items"][0]["bytes"],
        database_bytes + fs::metadata(&manifest)?.len()
    );
    let moved = home.join("moved");
    fs::rename(&manifest, &moved)?;
    crate::config::atomic_write_mode(&manifest, &fs::read(&moved)?, Some(0o600))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    assert!(plan.prepare(&home, &old, deadline).is_err());
    assert!(old.database.try_exists()?);
    let replaced = removal::Plan::review(&home, &old, &proof, &journal, deadline)?.receipt(None)?;
    assert_eq!(replaced["targets"]["total"], 1);
    assert_eq!(replaced["targets"]["items"][0]["kind"], "database");
    assert!(replaced["excluded"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["path"] == backup["backup"] && item["reason"].is_string()));
    assert_eq!(plan.receipt(None)?["targets"], *targets);
    fs::remove_file(&manifest)?;
    fs::rename(&moved, &manifest)?;
    assert!(plan.prepare(&home, &old, deadline)?);
    let intent = serde_json::to_vec(&plan)?;
    let offline = home.join("disconnected");
    fs::rename(&custom, &offline)?;
    assert!(removal::Plan::review(&home, &old, &proof, &journal, deadline).is_err());
    let mut unavailable: removal::Plan = serde_json::from_slice(&intent)?;
    assert!(unavailable.observe_progress().is_err());
    assert_eq!(serde_json::to_vec(&unavailable)?, intent);
    create_owned_directories(&home, &custom)?;
    assert!(removal::Plan::review(&home, &old, &proof, &journal, deadline).is_err());
    assert!(unavailable.prepare(&home, &old, deadline).is_err());
    assert_eq!(serde_json::to_vec(&unavailable)?, intent);
    fs::remove_dir(&custom)?;
    fs::rename(&offline, &custom)?;
    assert!(unavailable.prepare(&home, &old, deadline)?);
    plan.remove_one(&home, &old, deadline)?;
    let mut recovered: removal::Plan = serde_json::from_slice(&intent)?;
    assert!(recovered.prepare(&home, &old, deadline)?);
    let resumed = recovered.receipt(None)?;
    assert_eq!(resumed["remaining"]["total"], 2);
    assert_eq!(resumed["remaining"]["items"][0]["bytes"], database_bytes);
    assert_ne!(
        resumed["remaining"]["items"][0]["manifest_sha256"],
        targets["items"][0]["manifest_sha256"]
    );
    let foreign = dir.join("foreign");
    fs::write(&foreign, b"foreign")?;
    assert!(recovered.remove_one(&home, &old, deadline).is_err());
    assert_eq!(fs::read(&foreign)?, b"foreign");
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    fs::remove_file(foreign)?;
    while recovered.prepare(&home, &old, deadline)? {
        recovered.remove_one(&home, &old, deadline)?;
    }
    assert!(!dir.try_exists()?);
    assert!(custom.try_exists()?);
    unavailable.observe_progress()?;
    assert_eq!(unavailable.receipt(None)?["remaining"]["total"], 1);
    assert!(!old.database.try_exists()?);
    fs::remove_dir_all(home)?;
    fs::remove_dir(&old.socket_dir)?;
    Ok(())
}

#[test]
fn workspace_switch_delete_recovers_with_changed_backups_retained() -> Result<()> {
    use super::reset::Action;
    let (home, paths, next) = folders()?;
    let old = InstancePaths::resolve(Some(next.clone()))?;
    create_owned_directories(&home, &old.state)?;
    stopped(&home, &old)?;
    let custom = home.join("private-backups");
    let backup = || -> Result<PathBuf> {
        let snapshot = crate::database::backup(&old, Some(&custom))?;
        let origin = ownership::backup_origin(&snapshot)?;
        let path = origin.path().to_owned();
        ownership::remember(&home, &old, origin)?;
        Ok(path)
    };
    let malformed = backup()?;
    let changed = backup()?;
    let valid = backup()?;
    fs::write(malformed.join("manifest.json"), b"private invalid manifest")?;
    let data = changed.join("database.sqlite3");
    let mut bytes = fs::read(&data)?;
    bytes[0] ^= 1;
    fs::write(&data, &bytes)?;
    stopped(&home, &old)?;
    let run = |action, id, confirm: Option<&str>| {
        Switch {
            destination: &next,
            create: false,
            selection: Selection::Default,
            confirm,
            journals: Some(("absent", "absent")),
        }
        .execute(&home, &paths, Some(action), id, None)
    };
    let review = run(Action::ReviewDelete, None, None)?;
    let id = serde_json::from_value(review["operation_id"].clone())?;
    let deletion = &review["deletion"];
    assert_eq!(deletion["targets"]["total"], 2);
    assert_eq!(deletion["targets"]["items"][0]["path"], json!(valid));
    assert_eq!(deletion["targets"]["items"][1]["path"], json!(old.database));
    for path in [&malformed, &changed] {
        assert!(deletion["excluded"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["path"] == json!(path) && item["reason"].is_string()));
    }
    assert!(!review.to_string().contains("private invalid manifest"));
    let extra = valid.join("unreviewed");
    fs::write(&extra, b"new file")?;
    let held = run(Action::Recover, Some(id), None)?;
    assert_eq!(held["phase"], "held");
    assert!(held["deletion"]["confirmation"].is_null());
    assert_eq!(held["deletion"]["targets"], deletion["targets"]);
    fs::remove_file(extra)?;
    let recovered = run(Action::Recover, Some(id), None)?;
    assert_eq!(recovered["deletion"], *deletion);
    let done = run(Action::Delete, Some(id), deletion["confirmation"].as_str())?;
    assert_eq!(done["deletion"]["complete"], true);
    assert_eq!(done["deletion"]["excluded"], deletion["excluded"]);
    assert!(!old.database.try_exists()? && !valid.try_exists()?);
    assert_eq!(
        fs::read(malformed.join("manifest.json"))?,
        b"private invalid manifest"
    );
    assert_eq!(fs::read(data)?, bytes);
    fs::remove_dir_all(home)?;
    fs::remove_dir(&old.socket_dir)?;
    Ok(())
}

#[test]
fn workspace_switch_clear_passes_preserves_projects_and_never_selects_the_placeholder() -> Result<()>
{
    use crate::trip::first_use;

    let (home, paths, next) = folders()?;
    stopped(&home, &paths)?;
    Store::open_current_writable(&paths.database)?.lock()?.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
            VALUES('p','fixture','/fixture','repo','base','now','now');
         INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,checked_at)
            VALUES('c','codex','fixture','single_agent','single_agent_writer','key','supported','now'),
                  ('failed','codex','fixture','single_agent','single_agent_writer','failed-key','unsupported','now');
         INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
            VALUES('config','p',1,'{}','config-hash','now','now');",
    )?;
    let scope = first_use::Scope {
        project: "p",
        task: None,
        setup: None,
        configuration: None,
        execution: Some("config"),
        configuration_hash: "config-hash",
        profile: "profile",
        adapter: "adapter",
        revision: None,
    };
    let identity = json!({"provider":"codex","executable_version":"fixture","executable":{"sha256":"a".repeat(64)},
        "policy_binding_hash":"mapping","security_policy":{"actor":"single_agent"},"hook_revision":"hook"});
    let original = {
        let store = Store::open_current_writable(&paths.database)?;
        let db = store.lock()?;
        let id = first_use::record(&db, &scope, "single_agent", "key", &identity, "now")?;
        assert_eq!(first_use::identity(&db, &id, "key")?, identity);
        id
    };
    stopped(&home, &paths)?;
    let run = |confirm: Option<&str>| {
        Switch {
            destination: &next,
            create: false,
            selection: Selection::Default,
            confirm,
            journals: Some(("absent", "absent")),
        }
        .execute(&home, &paths, Some(reset::Action::ClearPasses), None, None)
    };
    let preview = run(None)?;
    assert_eq!(preview["actions"]["clear_passes"]["available"], true);
    let reply = run(preview["confirmation"].as_str())?;
    assert_eq!(reply["phase"], "complete");
    assert_eq!(reply["selected"], false);
    assert_eq!(
        reply["source_inventory"]["database"]["summary"]["projects"],
        1
    );
    assert!(!next.try_exists()?);
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    assert!(run(preview["confirmation"].as_str()).is_err());
    let status: String = Store::open_current_readonly(&paths.database)?
        .lock()?
        .query_row("SELECT status FROM capabilities WHERE id='c'", [], |row| {
            row.get(0)
        })?;
    assert_eq!(status, "unverified");
    let invalidated: bool = Store::open_current_readonly(&paths.database)?
        .lock()?
        .query_row(
            "SELECT invalidated_at IS NOT NULL FROM first_use_bindings WHERE id=?1",
            [&original],
            |row| row.get(0),
        )?;
    assert!(invalidated);
    {
        let store = Store::open_current_writable(&paths.database)?;
        let db = store.lock()?;
        assert!(first_use::identity(&db, &original, "key").is_err());
        let check = |key| first_use::record(&db, &scope, "single_agent", key, &identity, "later");
        assert!(check("failed-key").is_err());
        let fresh = check("key")?;
        assert_ne!(fresh, original);
        assert_eq!(first_use::identity(&db, &fresh, "key")?, identity);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM capabilities WHERE status='supported'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            0
        );
    }
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_detached_copy_requires_registration_and_never_adopts_the_original() -> Result<()>
{
    let (home, paths, next) = folders()?;
    let old = InstancePaths::resolve(Some(next))?;
    create_owned_directories(&home, &old.state)?;
    stopped(&home, &old)?;
    let project = home.join("project");
    create_owned_directories(&home, &project)?;
    let git = |args: &[&str]| -> Result<()> {
        let result = crate::workspace::workspace_git_command(&project)?
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()?;
        anyhow::ensure!(
            result.status.success(),
            "Disposable repository setup failed"
        );
        Ok(())
    };
    git(&["init"])?;
    fs::write(project.join("file.txt"), b"original")?;
    for index in 0..64 {
        fs::write(project.join(format!("tracked-{index}.txt")), b"tracked")?;
    }
    git(&["add", "."])?;
    git(&["commit", "-m", "fixture"])?;
    let repo = crate::workspace::inspect_for_registration(&project)?;
    let copy = old.artifacts.join("worktrees/a");
    crate::workspace::create_detached_worktree(&repo, &copy, &repo.head)?;
    let origin = ownership::worktree_origin(&repo, &copy)?;
    assert!(ownership::worktree_origin(&repo, &project).is_err());
    ownership::remember(&home, &old, origin)?;
    {
        let store = Store::open_current_writable(&old.database)?;
        let db = store.lock()?;
        db.execute("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
            VALUES('p','fixture',?1,?2,'base','now','now')", rusqlite::params![project.to_str(), repo.identity])?;
        db.execute_batch(
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                VALUES('t','p','fixture','done','now','now');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                VALUES('a','t','ctx','done','base',1,'done','now','now');"
        )?;
        db.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
            VALUES('w','a',?1,?2,'base','head','{}','ready','now','now')",
            rusqlite::params![repo.identity, project.to_str()])?;
    }
    let original = stopped(&home, &old)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let journal = reset::read_journal(&home, &old, false, true)?;
    let protected =
        removal::Plan::review(&home, &old, &original, &journal, deadline)?.receipt(None)?;
    assert_eq!(protected["targets"]["total"], 1);
    Store::open_current_writable(&old.database)?
        .lock()?
        .execute(
            "UPDATE workspaces SET path=?1 WHERE id='w'",
            [copy.to_str().unwrap()],
        )?;
    fs::write(copy.join("file.txt"), b"edited task result")?;
    let proof = stopped(&home, &old)?;
    let mut plan = removal::Plan::review(&home, &old, &proof, &journal, deadline)?;
    let review = plan.receipt(None)?;
    let targets = &review["targets"];
    assert_eq!(targets["total"], 3);
    assert_eq!(targets["truncated"], false);
    assert_eq!(targets["items"][0]["path"], json!(copy));
    assert_eq!(targets["items"][0]["kind"], "task_copy");
    assert_eq!(
        targets["items"][0]["bytes"],
        64 * 7 + 18 + fs::metadata(copy.join(".git"))?.len()
    );
    assert_eq!(targets["items"][1]["kind"], "git_registration");
    assert_eq!(targets["items"][2]["kind"], "database");
    drop(journal);
    let baseline = inventory::folder_bytes(&old.root, deadline)?;
    let mut check_retained = |added_bytes: u64| -> Result<()> {
        let preview = switch_workspace_in(&home, &paths, &old.root, false, None)?;
        assert_eq!(
            preview["destination_inventory"]["bytes"],
            baseline + added_bytes
        );
        assert_eq!(preview["actions"]["review_delete"]["available"], true);
        let journal = reset::read_journal(&home, &old, false, true)?;
        assert!(plan.prepare(&home, &old, deadline).is_err());
        let mut retained = removal::Plan::review(&home, &old, &proof, &journal, deadline)?;
        let review = retained.receipt(None)?;
        assert_eq!(review["targets"]["total"], 1);
        assert_eq!(review["targets"]["items"][0]["kind"], "database");
        for root in [&targets["items"][0]["path"], &targets["items"][1]["path"]] {
            assert!(review["excluded"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| {
                    &item["path"] == root
                        && item["reason"]
                            .as_str()
                            .is_some_and(|reason| reason.contains("Git registration"))
                }));
        }
        assert!(retained.prepare(&home, &old, deadline)?);
        Ok(())
    };
    let lock = Path::new(targets["items"][1]["path"].as_str().unwrap()).join("locked");
    let reason = fs::read(&lock)?;
    fs::write(&lock, b"personal\n")?;
    check_retained(0)?;
    fs::write(&lock, reason)?;
    fs::write(copy.join("foreign"), b"extra")?;
    check_retained(5)?;
    fs::remove_file(copy.join("foreign"))?;
    let tracked = copy.join("tracked-0.txt");
    let prior = home.join("before-rework");
    fs::rename(&tracked, &prior)?;
    fs::write(&tracked, b"tracked")?;
    check_retained(0)?;
    fs::rename(&prior, &tracked)?;

    let link = copy.join("loop");
    std::os::unix::fs::symlink("loop", &link)?;
    check_retained(fs::symlink_metadata(&link)?.len())?;
    fs::remove_file(&link)?;
    fs::hard_link(&tracked, &link)?;
    check_retained(fs::symlink_metadata(&link)?.len())?;
    fs::remove_file(&link)?;

    let build = copy.join("build");
    fs::create_dir(&build)?;
    for index in 0..ownership::ENTRY_LIMIT {
        fs::write(build.join(index.to_string()), b"x")?;
    }
    check_retained(ownership::ENTRY_LIMIT as u64)?;
    fs::remove_dir_all(build)?;

    let _journal = reset::read_journal(&home, &old, false, true)?;
    assert!(plan.prepare(&home, &old, deadline)?);
    let saved = serde_json::to_vec(&plan)?;
    for _ in 0..12 {
        plan.remove_one(&home, &old, deadline)?;
    }
    let mut plan: removal::Plan = serde_json::from_slice(&saved)?;
    fs::write(copy.join("foreign"), b"added during interruption")?;
    assert!(plan.prepare(&home, &old, deadline).is_err());
    assert_eq!(
        fs::read(copy.join("foreign"))?,
        b"added during interruption"
    );
    fs::remove_file(copy.join("foreign"))?;
    while plan.prepare(&home, &old, deadline)? {
        while plan.in_progress() {
            plan.remove_one(&home, &old, deadline)?;
        }
    }
    assert!(!copy.try_exists()?);
    assert_eq!(fs::read(project.join("file.txt"))?, b"original");
    assert_eq!(
        crate::workspace::inspect_for_registration(&project)?.head,
        repo.head
    );
    assert_eq!(crate::config::default_root(&home)?, paths.root);
    fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn workspace_switch_unhealthy_exit_and_missing_ownership_have_distinct_holds() -> Result<()> {
    let (home, paths, next) = folders()?;
    create_owned_directories(&home, &paths.runtime)?;
    let owner = InstanceLock::acquire(&paths)?;
    drop(Store::open(&paths.database)?);
    let boot = uuid::Uuid::new_v4().to_string();
    shutdown::activate(&home, &paths, &boot, None, true)?;
    let launch = shutdown::observation(&home, &paths)?.unwrap();
    let record = host_record(&paths, &boot, "unhealthy")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    assert!(shutdown::close(&home, &paths, launch, &record, deadline).is_err());
    drop(owner);
    let preview = || switch_workspace_in(&home, &paths, &next, true, None);
    assert_eq!(preview()?["actions"]["keep"]["available"], false);
    let proof = stopped(&home, &paths)?;
    let db = reset_state::physical_database(&paths, deadline)?;
    assert!(db.summary.is_none());
    let verified = shutdown::verify(&home, &paths, &db, None, false)?;
    assert_eq!(verified, proof);
    let mut saved = ownership::load(&home, &paths, &verified)?;
    assert_eq!(saved.version, 6);
    assert_eq!(saved.evidence.schema, Some(6));
    let file = shutdown::record(&home, &paths, "ownership.json")?;
    let mut damaged: serde_json::Value = serde_json::from_slice(&fs::read(&file)?)?;
    saved.version = 1;
    shutdown::save(&home, &file, &saved)?;
    let mut mismatched = verified.clone();
    mismatched.ownership_sha256 = Some(hash(&serde_json::to_vec(&saved)?));
    assert!(ownership::load(&home, &paths, &mismatched).is_err());
    damaged["inventory"] = json!("0".repeat(64));
    crate::config::atomic_write_mode(&file, &serde_json::to_vec(&damaged)?, Some(0o600))?;
    let review = preview()?;
    assert_eq!(review["actions"]["keep"]["available"], true);
    assert_eq!(review["actions"]["review_delete"]["available"], false);
    let journal = reset::read_journal(&home, &paths, false, true)?;
    assert!(removal::Plan::review(&home, &paths, &proof, &journal, deadline).is_err());
    fs::remove_dir_all(home)?;
    Ok(())
}
