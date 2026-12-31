use super::{command, create_detached_worktree, inspect_for_registration, reservation, setup};
use crate::domain::HumanCommand;
use crate::{snapshot, store::Store, workflow};
use anyhow::Result;
use rusqlite::params;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

fn commit_setup(source: &std::path::Path) -> Result<()> {
    let message = "Prepare private project settings";
    assert!(!message.contains(['\n', '\r', ':']));
    command(source, &["add", "setup.sh", ".gitignore"])?;
    command(
        source,
        &["-c", "commit.gpgsign=false", "commit", "-qm", message],
    )?;
    assert_eq!(super::git(source, &["log", "-1", "--format=%B"])?, message);
    Ok(())
}

fn confirm_watch_ownership(store: &Store, role: &str, worktree: &std::path::Path) -> Result<()> {
    use crate::domain::{AttachmentBinding, ProcessIdentity};
    let binding = AttachmentBinding {
        session_id: "watch".into(),
        role_generation_id: "generation".into(),
        transcript_epoch: "epoch".into(),
        process: ProcessIdentity {
            pid: 42,
            process_group_id: 42,
            native_start_marker: "fixture".into(),
            observed_started_at: "now".into(),
        },
    };
    let process = serde_json::to_string(&binding.process)?;
    let launch = serde_json::json!({"cwd": worktree.to_str()}).to_string();
    store.lock()?.execute(
        "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
         VALUES('generation','attempt',?1,'codex',1,1,'running','fixture','now','now')",
        [role],
    )?;
    store.lock()?.execute(
        "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at,process_identity_json)
         VALUES('watch','generation','codex','running',?2,'fixture','epoch','now','now',?1)",
        [&process, &launch],
    )?;
    store.acquire_input_lease(
        "watch",
        "fixture",
        "terminal-a",
        &process,
        "generation",
        "9999-01-01T00:00:00Z",
    )?;

    let after_inspection = |sql: &'static str| {
        let other = store.clone();
        super::branch::AFTER_OWNER_CHECK.set(Some(Box::new(move || {
            assert_eq!(other.lock().unwrap().execute(sql, []).unwrap(), 1);
        })));
    };
    let sent = std::cell::Cell::new(0);
    let submit = || {
        store.write_keyboard_submission(&binding, "fixture", || {
            sent.set(sent.get() + 1);
            Ok(())
        })
    };
    after_inspection("UPDATE tasks SET version=version+1 WHERE id='watch-other'");
    submit()?;
    assert!(super::branch::AFTER_OWNER_CHECK.take().is_none());
    assert_eq!(sent.get(), 1);
    after_inspection("UPDATE tasks SET version=version+1 WHERE id='watch-other'");
    store.verify_input_lease("watch", "fixture", &process, "generation")?;
    assert!(super::branch::AFTER_OWNER_CHECK.take().is_none());
    let error = if role == "single_agent" {
        let other = store.clone();
        super::branch::AFTER_OWNER_CHECK.set(Some(Box::new(move || {
            other.revoke_input_lease_for_session("watch").unwrap();
        })));
        store
            .verify_input_lease("watch", "fixture", &process, "generation")
            .unwrap_err()
    } else {
        after_inspection("UPDATE input_leases SET owner_id='terminal-b',lease_id_hash='other' WHERE session_id='watch'");
        submit().unwrap_err()
    };
    assert!(super::branch::AFTER_OWNER_CHECK.take().is_none());
    assert!(error.to_string().contains("owner changed"), "{error:#}");
    assert_eq!(sent.get(), 1);
    store.lock()?.execute_batch(
        "DELETE FROM input_leases WHERE session_id='watch';
         DELETE FROM sessions WHERE id='watch';
         DELETE FROM role_generations WHERE id='generation';",
    )?;
    Ok(())
}

#[test]
fn workspace_setup_reviews_exact_inputs_and_blocks_private_snapshot_bytes() -> Result<()> {
    let root = std::env::temp_dir().join(format!("agentpane-setup-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("state"))?;
    let root = root.canonicalize()?;
    let source = root.join("repo");
    fs::create_dir(&source)?;
    command(&source, &["init", "-q"])?;
    command(&source, &["config", "filter.fixture.clean", "false"])?;
    let excludes = root.join("excludes");
    fs::write(&excludes, "global.local\nsetup.local\n")?;
    command(
        &source,
        &["config", "core.excludesFile", excludes.to_str().unwrap()],
    )?;
    fs::write(source.join(".gitignore"), "setup.local\nlocal.properties\n")?;
    fs::write(
        source.join("setup.sh"),
        "#!/bin/sh\nIFS= read -r VALUE < setup.local\nprintf '%s\\n' \"app.mode=$VALUE\"\n",
    )?;
    fs::set_permissions(source.join("setup.sh"), fs::Permissions::from_mode(0o755))?;
    commit_setup(&source)?;
    let repo = inspect_for_registration(&source)?;
    let store = Store::open(&root.join("state/agentpane.sqlite3"))?;
    let local = source.join("setup.local");
    let worktree = root.join("artifacts/worktrees/attempt");
    store.lock()?.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('project','Sample',?1,?2,?3,'now','now')",
        params![source.to_str(),repo.identity,repo.head],
    )?;
    let registration = super::branch::registration_input(&repo)?;
    super::branch::register(&*store.lock()?, "project", registration)?;
    command(&source, &["branch", "release/2.0"])?;
    command(&source, &["branch", "agentpane/task-unavailable"])?;
    command(
        &source,
        &[
            "symbolic-ref",
            "refs/heads/alias",
            &format!("refs/heads/{}", repo.branch.as_deref().unwrap()),
        ],
    )?;
    let listed = super::branch::list(
        &store,
        serde_json::from_value(serde_json::json!({"project_id":"project"}))?,
    )?;
    assert_eq!(listed["default_branch"], repo.branch.as_deref().unwrap());
    assert_eq!(listed["version"], 1);
    assert_eq!(listed["branches"].as_array().unwrap().len(), 2);
    assert!(listed["branches"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "release/2.0"));
    for value in [
        "HEAD",
        "auto_merge",
        "release.LOCK/another",
        "release.LoCk",
        "0123456789012345678901234567890123456789",
        "--help",
        "refs/heads/main",
        "release/2.0~1",
        "alias",
        "agentpane/task-unavailable",
    ] {
        if value != "alias" {
            assert!(!super::branch::valid(value), "{value}");
        }
        assert!(super::branch::set(&*store.lock()?, "project", 1, value).is_err());
    }
    assert!(
        serde_json::from_value::<reservation::Request>(serde_json::json!({
            "task_id":"task","expected_version":1,"starting_branch":null
        }))
        .is_err()
    );
    store.lock()?.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
        VALUES('task','project','Sample','backlog','now','now')",
    )?;
    let commands = if cfg!(target_os = "macos") {
        vec!["./setup.sh".to_owned()]
    } else {
        vec![]
    };
    let preview = |files: Vec<String>, commands: Vec<String>, version| {
        reservation::preview(
            &store,
            reservation::Request {
                edits: vec![],
                starting_branch: None,
                task_id: "task".into(),
                expected_version: version,
                files,
                commands,
            },
        )
    };
    let files = vec!["setup.local".to_owned()];
    symlink("setup.sh", &local)?;
    assert_eq!(preview(files.clone(), vec![], 1)?["eligible"], false);
    fs::remove_file(&local)?;
    fs::write(&local, "private-fixture-value\n")?;
    fs::write(source.join("global.local"), "global only\n")?;
    assert_eq!(
        preview(vec!["global.local".into()], vec![], 1)?["eligible"],
        false
    );
    assert_eq!(
        preview(vec![], vec!["./setup.sh".into()], 1)?["eligible"],
        false
    );
    fs::write(source.join(".gitattributes"), "setup.sh filter=fixture\n")?;
    assert!(super::inspect(&source).is_err());
    command(&source, &["add", ".gitattributes"])?;
    fs::write(source.join(".gitattributes"), "")?;
    assert_eq!(preview(files.clone(), vec![], 1)?["eligible"], false);
    command(&source, &["rm", "-f", "--cached", ".gitattributes"])?;
    fs::remove_file(source.join(".gitattributes"))?;
    assert_eq!(
        preview(vec![], vec!["./setup.sh --token".into()], 1)?["eligible"],
        false
    );
    command(
        &source,
        &["config", "--local", "core.hooksPath", "custom-hooks"],
    )?;
    let unsupported = preview(files.clone(), commands.clone(), 1)?;
    assert_eq!(unsupported["eligible"], false, "{unsupported}");
    assert!(
        unsupported["reason"]
            .as_str()
            .unwrap()
            .contains("hooksPath"),
        "{unsupported}"
    );
    command(&source, &["config", "--local", "--unset", "core.hooksPath"])?;
    let before = preview(files.clone(), commands.clone(), 1)?;
    assert_eq!(before["eligible"], true, "{before}");
    assert_eq!(before["commit_hooks"], serde_json::json!([]));
    assert!(!before.to_string().contains("private-fixture-value"));
    let approve = |key: &str| HumanCommand::ApproveWorkspaceSetup {
        edits: vec![],
        allow_commit_hooks: false,
        starting_branch: None,
        operation_id: "approve".into(),
        task_id: "task".into(),
        expected_version: 1,
        review_key: key.into(),
        files: files.clone(),
        commands: commands.clone(),
    };
    let hook = source.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap())?;
    fs::write(&hook, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    let hooked = preview(files.clone(), commands.clone(), 1)?;
    if hooked["eligible"] == true {
        assert_eq!(hooked["commit_hooks"][0]["name"], "pre-commit");
        let mut consent = approve(hooked["review_key"].as_str().unwrap());
        assert!(workflow::execute(&store, &consent).is_err());
        if let HumanCommand::ApproveWorkspaceSetup {
            allow_commit_hooks, ..
        } = &mut consent
        {
            *allow_commit_hooks = true;
        }
        fs::write(&hook, "#!/bin/sh\nexit 1\n")?;
        assert!(workflow::execute(&store, &consent).is_err());
    } else {
        assert!(
            hooked["reason"].as_str().unwrap().contains("git hook run"),
            "{hooked}"
        );
    }
    fs::rename(&hook, source.join(".git/hooks/pre-push"))?;
    assert_eq!(
        preview(files.clone(), commands.clone(), 1)?["review_key"],
        before["review_key"]
    );
    fs::remove_file(source.join(".git/hooks/pre-push"))?;
    fs::write(&local, "replacement-private-value\nPIN=z9!\n")?;
    assert!(workflow::execute(&store, &approve(before["review_key"].as_str().unwrap())).is_err());
    let fresh = preview(files.clone(), commands.clone(), 1)?;
    let approval = approve(fresh["review_key"].as_str().unwrap());
    let saved = workflow::execute(&store, &approval)?;
    assert_eq!(saved.state, "workspace_setup_reviewed");
    assert_eq!(saved.version, Some(2));
    assert_eq!(workflow::execute(&store, &approval)?.detail, saved.detail);
    assert!(!worktree.exists() && !source.join("local.properties").exists());
    if !commands.is_empty() {
        fs::write(source.join("setup.sh"), "#!/bin/sh\n. ./other.sh\n")?;
        commit_setup(&source)?;
        let indirect = preview(files.clone(), commands.clone(), 2)?;
        assert_eq!(indirect["eligible"], false);
        assert!(indirect["reason"].as_str().unwrap().contains("printf"));
        assert!(!worktree.exists());
    }
    fs::write(
        source.join("setup.sh"),
        "#!/bin/sh\nIFS= read -r VALUE < setup.local\nprintf '%s\\n' \"app.variant=$VALUE\"\n",
    )?;
    commit_setup(&source)?;
    let repo = inspect_for_registration(&source)?;
    command(&source, &["checkout", "-q", "release/2.0"])?;
    command(&source, &["rm", "-q", "setup.sh"])?;
    let message = "Keep setup on the selected branch only";
    assert!(!message.contains(['\n', '\r', ':']));
    command(
        &source,
        &["-c", "commit.gpgsign=false", "commit", "-qm", message],
    )?;
    assert_eq!(super::git(&source, &["log", "-1", "--format=%B"])?, message);
    assert!(!source.join("setup.sh").exists());
    assert_ne!(inspect_for_registration(&source)?.head, repo.head);
    {
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        assert!(reservation::queue(&tx, "task").is_err());
    }
    let changed = preview(files.clone(), commands.clone(), 2)?;
    assert_eq!(changed["eligible"], true, "{changed}");
    assert!(changed["changes"].to_string().contains("setup.sh"));
    assert_ne!(changed["review_key"], fresh["review_key"]);
    let skip = preview(vec![], vec![], 2)?;
    let skipped = workflow::execute(
        &store,
        &HumanCommand::ApproveWorkspaceSetup {
            edits: vec![],
            starting_branch: None,
            operation_id: "skip".into(),
            allow_commit_hooks: false,
            task_id: "task".into(),
            expected_version: 2,
            review_key: skip["review_key"].as_str().unwrap().into(),
            files: vec![],
            commands: vec![],
        },
    )?;
    assert_eq!(skipped.version, Some(3));
    assert!(store.lock()?.query_row(
        "SELECT json_array_length(review_json,'$.copies')=0 AND json_array_length(review_json,'$.commands')=0
         AND reserved_base IS NULL FROM task_workspace_plans WHERE task_id='task'", [], |r| r.get::<_, bool>(0))?);
    let selected = preview(files.clone(), commands.clone(), 3)?;
    assert_eq!(selected["eligible"], true, "{selected}");
    assert_eq!(selected["base_revision"], repo.head);
    workflow::execute(
        &store,
        &HumanCommand::ApproveWorkspaceSetup {
            edits: vec![],
            starting_branch: None,
            operation_id: "reselect".into(),
            allow_commit_hooks: false,
            task_id: "task".into(),
            expected_version: 3,
            review_key: selected["review_key"].as_str().unwrap().into(),
            files,
            commands: commands.clone(),
        },
    )?;
    {
        let mut admission = store.admission_connection()?;
        let tx = admission.transaction()?;
        let review = reservation::prepare_queue(&tx, "task")?.unwrap();
        assert_eq!(review.base, repo.head);
        // A competing writer can commit during inspection. The stale reader cannot reserve.
        store
            .lock()?
            .execute("UPDATE tasks SET updated_at='changed' WHERE id='task'", [])?;
        let error = reservation::reserve(&tx, "task", &repo.head).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<rusqlite::Error>()
                .and_then(|e| e.sqlite_error_code()),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        tx.rollback()?;
    }
    {
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        reservation::queue(&tx, "task")?;
        reservation::reserve(&tx, "task", &repo.head)?;
        tx.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
            VALUES('attempt','task','context','planning',?1,1,'workspace_reserved','now','now')", [&repo.head])?;
        tx.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
            VALUES('workspace','attempt',?1,?2,?3,?3,'{\"workspace_mode\":\"isolated_worktree\",\"workspace_ownership\":\"owned_worktree\"}','reserved','now','now')",
            params![repo.identity,worktree.to_str(),repo.head])?;
        tx.execute("INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
            VALUES('claim','task','attempt',?1,'reserved','now','now')", [&repo.identity])?;
        tx.execute(
            "UPDATE tasks SET lifecycle='in_progress' WHERE id='task'",
            [],
        )?;
        super::branch::reserve(&tx, "attempt", None)?;
        tx.commit()?;
    }
    create_detached_worktree(&inspect_for_registration(&source)?, &worktree, &repo.head)?;
    for (step, fresh) in [("update-ref", true), ("symbolic-ref", false)] {
        super::branch::INTERRUPT_AFTER.set(step);
        let error = super::branch::stage(&store, "attempt", fresh).unwrap_err();
        assert_eq!(error.to_string(), "Interrupted branch setup");
        assert_eq!(
            inspect_for_registration(&worktree)?.branch.is_some(),
            !fresh
        );
    }
    super::branch::stage(&store, "attempt", false)?;
    assert_eq!(
        inspect_for_registration(&worktree)?.branch,
        Some(super::branch::task_name("task"))
    );
    setup::prepare(&store, "attempt")?;
    setup::prepare(&store, "attempt")?;
    assert_eq!(fs::read(worktree.join("setup.local"))?, fs::read(&local)?);
    assert!(!worktree.join("global.local").exists());
    // Match the scheduler, which publishes the worktree before any session starts.
    let published = store.lock()?.execute(
        "UPDATE workspaces SET state='ready',updated_at='now'
         WHERE id='workspace' AND attempt_id='attempt' AND path=?1 AND state='reserved'",
        [worktree.to_str()],
    )?;
    assert_eq!(published, 1);
    store.lock()?.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         SELECT 'watch-other',project_id,'Other','in_progress','now','now' FROM tasks WHERE id='task';",
    )?;
    confirm_watch_ownership(&store, "manager", &worktree)?;
    confirm_watch_ownership(&store, "single_agent", &worktree)?;
    store
        .lock()?
        .execute("DELETE FROM tasks WHERE id='watch-other'", [])?;
    // A concurrent commit unrelated to admission must not break the first write.
    {
        let mut connection = store.admission_connection()?;
        let tx = connection.transaction()?;
        let inspected = super::admission::Inspected::read(&tx, "attempt")?;
        store.lock()?.execute(
            "UPDATE tasks SET updated_at='unrelated' WHERE id='task'",
            [],
        )?;
        tx.commit()?;
        let tx = inspected.write(&mut connection)?;
        tx.execute(
            "UPDATE attempts SET updated_at='admitted' WHERE id='attempt'",
            [],
        )?;
        tx.rollback()?;

        let tx = connection.transaction()?;
        let inspected = super::admission::Inspected::read(&tx, "attempt")?;
        store
            .lock()?
            .execute("UPDATE tasks SET version=version+1 WHERE id='task'", [])?;
        tx.commit()?;
        assert!(inspected
            .write(&mut connection)
            .unwrap_err()
            .to_string()
            .contains("changed during verification"));
    }
    let inventory: String = store.lock()?.query_row(
        "SELECT inventory_json FROM workspace_setup_runs WHERE workspace_id='workspace' AND state='ready'",
        [],
        |row| row.get(0),
    )?;
    assert!(!inventory.contains("replacement-private-value"));
    let inventory: serde_json::Value = serde_json::from_str(&inventory)?;
    let files = inventory["files"].as_array().unwrap();
    assert_eq!(files.len(), 1 + commands.len());
    assert_eq!(files[0]["path"], "setup.local");
    assert_eq!(files[0]["digest"], reservation::digest(&fs::read(&local)?));
    if !commands.is_empty() {
        assert_eq!(files[1]["path"], "local.properties");
        assert_eq!(
            files[1]["digest"],
            reservation::digest(&fs::read(worktree.join("local.properties"))?)
        );
        assert_eq!(
            fs::read_to_string(worktree.join("local.properties"))?,
            "app.variant=replacement-private-value\n"
        );
        assert!(!source.join("local.properties").exists());
        let script = worktree.join("setup.sh");
        let approved = fs::read(&script)?;
        fs::write(&script, "#!/bin/sh\nprintf '%s\\n' \"unexpected\"\n")?;
        assert!(setup::prepare(&store, "attempt").is_err());
        assert_eq!(
            fs::read_to_string(worktree.join("local.properties"))?,
            "app.variant=replacement-private-value\n"
        );
        fs::write(&script, approved)?;
    }
    let capture =
        |name: &str| snapshot::capture_task(&store, "attempt", &worktree, &root.join(name));
    fs::create_dir(worktree.join("nested"))?;
    let binary = worktree.join("nested/raw.bin");
    fs::write(&binary, b"\xff\x00ordinary\x80data")?;
    let (manifest, _) = capture("clean")?;
    assert_eq!(manifest.original_base, repo.head);
    assert_eq!(
        fs::read(root.join("clean/nested/raw.bin"))?,
        b"\xff\x00ordinary\x80data"
    );
    fs::write(&binary, b"\xff\x00prefixz9!\x80")?;
    assert!(capture("binary-leak").is_err());
    assert!(!root.join("binary-leak/nested/raw.bin").exists());
    fs::remove_file(binary)?;
    assert!(!manifest
        .entries
        .iter()
        .any(|file| matches!(file.path.as_str(), "setup.local" | "local.properties")));
    fs::copy(&local, worktree.join("alias.txt"))?;
    assert!(capture("leak").is_err());
    assert!(!root.join("leak/alias.txt").exists());
    fs::remove_file(worktree.join("alias.txt"))?;
    if !commands.is_empty() {
        command(&worktree, &["add", "-f", "local.properties"])?;
        assert!(capture("settings-staged").is_err());
        assert!(!root.join("settings-staged/local.properties").exists());
        command(&worktree, &["rm", "--cached", "local.properties"])?;
    }
    fs::write(worktree.join(".gitignore"), "local.properties\n")?;
    assert!(capture("ignore-changed").is_err());
    fs::write(
        worktree.join(".gitignore"),
        "setup.local\nlocal.properties\n",
    )?;
    command(&worktree, &["add", "-f", "setup.local"])?;
    assert!(capture("staged").is_err());
    assert!(!root.join("staged/setup.local").exists());
    super::branch::verify(&*store.lock()?, "attempt")?;
    assert!(!source.join("setup.sh").exists());
    let earlier = inspect_for_registration(&source)?.head;
    assert_ne!(earlier, repo.head);
    let mut connection = store.admission_connection()?;
    let tx = connection.transaction()?;
    let inspected = super::admission::Inspected::read(&tx, "attempt")?;
    tx.commit()?;
    command(&worktree, &["update-ref", "HEAD", &earlier, &repo.head])?;
    assert!(inspected.write(&mut connection).is_err());
    drop(connection);
    assert!(super::branch::verify(&*store.lock()?, "attempt").is_err());
    drop(store);
    fs::remove_dir_all(root)?;
    Ok(())
}
