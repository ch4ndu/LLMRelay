use super::*;
use crate::{domain::HumanCommand, operations::Application, workflow, workspace::reservation};
use rusqlite::params;
use std::os::unix::fs::PermissionsExt;

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let out = workspace::workspace_git_command(root)?
        .args(args)
        .output()?;
    ensure!(out.status.success(), "Disposable Git operation failed.");
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}

fn commit(root: &Path, message: &str) -> Result<()> {
    assert!(matches!(
        message,
        "Prepare the delivery sample"
            | "Update the independent section"
            | "Edit a separate paragraph"
            | "Confirm reviewed changes"
            | "Restore part of the change"
            | "Restore the original lines"
            | "Relocate the changed lines"
    ));
    git(
        root,
        &["-c", "commit.gpgsign=false", "commit", "-qm", message],
    )?;
    assert_eq!(git(root, &["log", "-1", "--format=%B"])?, message);
    Ok(())
}

#[test]
fn private_delivery_checks_and_hooks_require_an_exact_review() -> Result<()> {
    accepted_delivery("hook")
}

#[test]
fn local_review_recovers_created_object_and_promoted_ref_once() -> Result<()> {
    accepted_delivery("round")
}

#[test]
fn constrained_delivery_requires_fresh_explicit_steps() -> Result<()> {
    accepted_delivery("portable")
}

#[test]
fn local_review_stops_on_hook_edits() -> Result<()> {
    accepted_delivery("round-hook")
}

#[test]
fn required_signing_holds_before_task_setup() -> Result<()> {
    accepted_delivery("signing")
}

fn accepted_delivery(case: &str) -> Result<()> {
    let named = matches!(case, "round" | "round-hook" | "portable");
    let with_hook = matches!(case, "hook" | "round-hook");
    let temp = std::env::temp_dir().join(format!("agentpane-b1-{}", Uuid::new_v4()));
    fs::create_dir(&temp)?;
    let temp = temp.canonicalize()?;
    let source = temp.join("project");
    fs::create_dir(&source)?;
    git(&source, &["init", "-q", "-b", "main"])?;
    let paths = InstancePaths::resolve(Some(temp.join("instance")))?;
    paths.create()?;
    let app = Application::new(
        paths.clone(),
        Store::open(&paths.database)?,
        std::env::current_exe()?,
    )?;
    let store = &app.store;
    let before_task = if case == "round" {
        let backup = crate::database::backup(&paths, Some(&temp.join("backups")))?;
        Some(PathBuf::from(
            backup["backup"].as_str().context("Missing backup")?,
        ))
    } else {
        None
    };
    let sample = source.join("user-only.txt");
    let reference = source.join(".git/refs/heads/main");
    let index = source.join(".git/index");
    let answer = source.join("answer.txt");
    let staged = source.join("unrelated.txt");
    let base = "before\n1\n2\n3\n4\n5\n6\n7\n8\noriginal\noriginal second\n9\n10\n11\n";
    fs::write(&answer, base)?;
    fs::write(&staged, "committed\n")?;
    fs::write(&sample, "protected\n")?;
    fs::write(source.join(".gitignore"), "setup.local\nlocal.properties\n")?;
    fs::write(
        source.join("setup.sh"),
        "#!/bin/sh\nIFS= read -r VALUE < setup.local\nprintf '%s\\n' \"app.mode=$VALUE\"\n",
    )?;
    fs::set_permissions(source.join("setup.sh"), fs::Permissions::from_mode(0o755))?;
    let script = format!(
        r#"#!/bin/sh
set -eu
IFS= read -r profile < setup.local
IFS= read -r settings < local.properties
[ -n "$profile" ] && [ "$settings" = "app.mode=$profile" ] || exit 3
IFS= read -r first < answer.txt
[ "$first" = after ] || exit 4
IFS= read -r other < unrelated.txt
[ "$other" = committed ] || exit 5
(
    if printf 'bad\n' >> '{}'; then exit 6; fi
    if printf 'bad\n' >> '{}'; then exit 7; fi
    if printf 'bad\n' >> .git/index; then exit 8; fi
    exit 0
) &
wait "$!"
"#,
        sample.display(),
        reference.display()
    );
    fs::write(source.join("verify.sh"), &script)?;
    if case == "round" {
        fs::write(source.join("existing.bin"), vec![0xff; 524_305])?;
    }
    git(&source, &["add", "."])?;
    commit(&source, "Prepare the delivery sample")?;
    if case == "signing" {
        git(&source, &["config", "--local", "commit.gpgSign", "true"])?;
    }
    if with_hook {
        let hook = source.join(".git/hooks/pre-commit");
        fs::create_dir_all(hook.parent().unwrap())?;
        fs::write(
            &hook,
            format!(
            "{script}[ -n \"$GIT_AUTHOR_NAME\" ] && [ -n \"$GIT_COMMITTER_EMAIL\" ] || exit 9\n\
         printf 'review this hook edit\\n' >> answer.txt\n"
        ),
        )?;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    }
    fs::write(source.join("setup.local"), "private-b1-value\n")?;
    let repo = workspace::inspect(&source)?;
    store.lock()?.execute(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('project','Sample',?1,?2,?3,'now','now')",
        params![source.to_str(),repo.identity,repo.head],
    )?;
    let registration = workspace::branch::registration_input(&repo)?;
    workspace::branch::register(&*store.lock()?, "project", registration)?;
    if matches!(case, "round" | "portable") {
        let bare = paths.artifacts.join("publication-fixture.git");
        ensure!(
            workspace::workspace_git_command(&temp)?
                .env("GIT_ALLOW_PROTOCOL", "file")
                .args([
                    "clone",
                    "--bare",
                    "--no-local",
                    "--single-branch",
                    "--branch",
                    "main",
                    "-q"
                ])
                .arg(&source)
                .arg(&bare)
                .status()?
                .success(),
            "Cannot prepare disposable publication target."
        );
    }
    store.lock()?.execute_batch(
        r#"INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('task','project','Sample','backlog','now','now');
           INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
             preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
           VALUES('config','project',1,'active','{"guidance":[]}','{}','{}','{}','source','overlay','configuration','now');
           INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,active_config_revision_id,updated_at)
           VALUES('project','ready','','application','config','now');
           INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,
             executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
           VALUES('check','project','config','sample','test','structured_argv','/bin/sh','["./verify.sh"]',
             '.',15,'[]','["verify.sh","answer.txt"]','{}','Check the merged sample');"#,
    )?;
    if named {
        store.lock()?.execute(
            "INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at)
            VALUES('writer','task','implementer',1,'{}','now')",
            [],
        )?;
    }
    let setup_request = reservation::Request {
        starting_branch: None,
        task_id: "task".into(),
        expected_version: 1,
        files: vec!["setup.local".into()],
        commands: vec!["./setup.sh".into()],
    };
    let preview = reservation::preview(store, setup_request)?;
    if case == "signing"
        || (with_hook
            && super::git::Git::inspect(&repo, &temp, None)?
                .hook_client
                .is_none())
    {
        assert_eq!(preview["eligible"], false, "{preview}");
        assert!(
            preview["reason"]
                .as_str()
                .unwrap()
                .contains(if case == "signing" {
                    "signer"
                } else {
                    "git hook run"
                }),
            "{preview}"
        );
        assert_eq!(workspace::head(&source)?, repo.head);
        assert!(!source.join("local.properties").exists());
        fs::remove_dir_all(&temp)?;
        return Ok(());
    }
    assert_eq!(preview["eligible"], true, "{preview}");
    workflow::execute(
        store,
        &HumanCommand::ApproveWorkspaceSetup {
            allow_commit_hooks: !preview["commit_hooks"].as_array().unwrap().is_empty(),
            starting_branch: None,
            operation_id: "approve-private-input".into(),
            task_id: "task".into(),
            expected_version: 1,
            review_key: preview["review_key"].as_str().unwrap().into(),
            files: vec!["setup.local".into()],
            commands: vec!["./setup.sh".into()],
        },
    )?;
    let task_root = paths.artifacts.join("worktrees/attempt");
    {
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        reservation::queue(&tx, "task")?;
        reservation::reserve(&tx, "task", &repo.head)?;
        tx.execute(
            "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,selected_checks_revision,created_at,updated_at)
            VALUES('attempt','task','context','checks',?1,1,'workspace_reserved',1,'now','now')",
            [&repo.head],
        )?;
        tx.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
            policy_json,state,created_at,updated_at) VALUES('workspace','attempt',?1,?2,?3,?3,'{}','reserved','now','now')",
            params![repo.identity,task_root.to_str(),repo.head])?;
        tx.execute("INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
            VALUES('claim','task','attempt',?1,'reserved','now','now')", [&repo.identity])?;
        tx.execute_batch("UPDATE tasks SET lifecycle='in_progress' WHERE id='task';
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
                authority_generation,created_at,updated_at)
            VALUES('manager','attempt','manager','codex',1,1,'exited','generation','now','now');
            INSERT INTO trip_selected_checks(attempt_id,revision,check_id,selected_by_generation_id,created_at)
            VALUES('attempt',1,'check','manager','now');")?;
        if named {
            tx.execute("UPDATE workspaces SET policy_json=json_object('workspace_mode','isolated_worktree','workspace_ownership','owned_worktree')",[])?;
            workspace::branch::reserve(&tx, "attempt", None)?;
        }
        tx.commit()?;
    }
    workspace::create_detached_worktree(&repo, &task_root, &repo.head)?;
    let task_ref = format!("refs/heads/{}", workspace::branch::task_name("task"));
    let loose = repo.common_directory.join(&task_ref);
    if case == "round" {
        workspace::branch::INTERRUPT_AFTER.set("update-ref");
        let interrupted = workspace::branch::stage(store, "attempt", true).unwrap_err();
        assert!(interrupted.to_string().contains("Interrupted branch setup"));
        git(&source, &["pack-refs", "--all", "--prune"])?;
        assert!(!loose.try_exists()?);
        assert_eq!(git(&source, &["rev-parse", &task_ref])?, repo.head);
        workspace::branch::stage(store, "attempt", false)?;
    } else if named {
        workspace::branch::stage(store, "attempt", true)?;
    }
    setup::prepare(store, "attempt")?;
    fs::write(
        task_root.join("answer.txt"),
        base.replace("original", "task"),
    )?;
    if named {
        store.lock()?.execute_batch(r#"
            UPDATE claims SET state='running' WHERE id='claim';
            UPDATE workspaces SET state='ready' WHERE id='workspace';
            UPDATE attempts SET phase='implementation',status='running',plan_hash='plan',plan_approved_at='now' WHERE id='attempt';
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
                authority_generation,created_at,updated_at)
            VALUES('writer','attempt','implementer','codex',1,1,'exited','writer','now','now');
            UPDATE role_settings SET effective_generation_id='writer' WHERE id='writer';
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,executable_version,
                transcript_epoch,exit_json,created_at,updated_at)
            VALUES('session','writer','codex','exited','finished','{}','fixture','epoch','{"process_group_quiescent":true}','now','now');
            INSERT INTO role_results VALUES('result','result','session','writer','candidate_ready','Review task files','[]',
                '{"lane_yield":{"plan_hash":"plan"}}','now',NULL);"#)?;
        if !with_hook {
            fs::write(&staged, "unrelated staged edit\n")?;
            git(&source, &["add", "unrelated.txt"])?;
            fs::write(&staged, "unrelated working edit\n")?;
        }
        let primary = fs::read(&index)?;
        let version: i64 =
            store
                .lock()?
                .query_row("SELECT version FROM tasks WHERE id='task'", [], |r| {
                    r.get(0)
                })?;
        let read = |app: &Application| {
            round::read(
                &app.store,
                &app.paths.artifacts,
                serde_json::from_value(json!({"task_id":"task","expected_version":version}))?,
            )
        };
        if with_hook {
            let proposal = base.replace("before", "after");
            fs::write(task_root.join("answer.txt"), &proposal)?;
            assert!(app.reviews.freeze("attempt", "candidate").is_err());
            let held = read(&app)?;
            assert_eq!(held["state"], "review_changes", "{held}");
            assert!(held["action"].is_null() && held["preview"].is_null());
            assert!(held["rounds"].as_array().unwrap().is_empty());
            assert!(!held.to_string().contains("private-b1-value"));
            assert!(app.reviews.freeze("attempt", "candidate").is_err());
            assert_eq!(read(&app)?, held);
            assert_eq!(fs::read_to_string(task_root.join("answer.txt"))?, proposal);
            assert_eq!(workspace::head(&task_root)?, repo.head);
            assert_eq!(workspace::head(&source)?, repo.head);
            assert_eq!(fs::read(&index)?, primary);
            assert_eq!(fs::read_to_string(&sample)?, "protected\n");
            drop(app);
            fs::remove_dir_all(temp)?;
            return Ok(());
        }
        if case == "portable" {
            app.reviews.freeze("attempt", "candidate")?;
            publish_accepted(&app, &source, &workspace::head(&task_root)?, true)?;
            drop(app);
            fs::remove_dir_all(temp)?;
            return Ok(());
        }
        fs::remove_file(task_root.join("unrelated.txt"))?;
        let mut replacement = vec![0u8; 10 * 1024 * 1024];
        for (i, chunk) in replacement.chunks_exact_mut(32).enumerate() {
            chunk.copy_from_slice(&Sha256::digest(i.to_le_bytes()));
        }
        fs::write(task_root.join("existing.bin"), &replacement)?;
        fs::create_dir(task_root.join("nested"))?;
        fs::write(task_root.join("nested/new.txt"), "new file\n")?;
        fs::set_permissions(
            task_root.join("answer.txt"),
            fs::Permissions::from_mode(0o755),
        )?;
        let admin = PathBuf::from(git(&task_root, &["rev-parse", "--absolute-git-dir"])?);
        let lock = admin.join("index.lock");
        round::INTERRUPT_CREATING.set(true);
        assert!(app.reviews.freeze("attempt", "candidate").is_err());
        let creating = read(&app)?;
        assert_eq!(creating["action"], "retry", "{creating}");
        assert!(creating["progress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "Creating local commit object"));
        assert_eq!(workspace::head(&task_root)?, repo.head);
        assert!(round::unfinished(&*store.lock()?, "attempt")?);
        assert!(app
            .reviews
            .reserve_request("attempt", "code", "Review", json!({}))
            .is_err());
        let resume = |view: &Value| HumanCommand::ResumeReviewCommit {
            operation_id: Uuid::new_v4().to_string(),
            task_id: "task".into(),
            expected_version: version,
            action: "retry".into(),
            preview: view["preview"].as_str().unwrap().into(),
        };
        fs::write(&lock, "foreign")?;
        assert!(app.execute_human_command(&resume(&creating)).is_err());
        assert_eq!(fs::read_to_string(&lock)?, "foreign");
        let first = read(&app)?;
        assert!(
            first["progress"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "Verified local commit object"),
            "{first}"
        );
        assert!(!first.to_string().contains("private-b1-value"));
        fs::remove_file(lock)?;
        store
            .lock()?
            .execute("UPDATE attempts SET status='held' WHERE id='attempt'", [])?;
        let paused = read(&app)?;
        assert_eq!(paused["state"], "held");
        assert!(paused["action"].is_null() && paused["preview"].is_null());
        assert!(app.execute_human_command(&resume(&first)).is_err());
        assert_eq!(workspace::head(&task_root)?, repo.head);
        fs::write(task_root.join("nested/new.txt"), "late edit\n")?;
        store.lock()?.execute(
            "UPDATE attempts SET status='running' WHERE id='attempt'",
            [],
        )?;
        assert!(read(&app)?["action"].is_null());
        assert!(app.execute_human_command(&resume(&first)).is_err());
        fs::write(task_root.join("nested/new.txt"), "new file\n")?;
        assert_eq!(read(&app)?["preview"], first["preview"]);
        drop(app);
        let reopen = || {
            Application::new(
                paths.clone(),
                Store::open(&paths.database)?,
                std::env::current_exe()?,
            )
        };
        let reopened = reopen()?;
        assert!(crate::recovery::reconcile_prior_boot(&reopened.store)?
            .iter()
            .any(|row| row["attempt_id"] == "attempt" && row["state"] == "local_commit_pending"));
        reopened.store.lock()?.execute_batch(
            "CREATE TEMP TRIGGER stop_after_ref BEFORE UPDATE OF head ON task_branch_owners
            BEGIN SELECT RAISE(ABORT,'simulated lost ref response'); END;",
        )?;
        let retry = resume(&first);
        assert!(reopened.execute_human_command(&retry).is_err());
        let head = workspace::head(&task_root)?;
        assert_ne!(repo.head, head);
        assert_eq!(
            git(&task_root, &["log", "-1", "--format=%B"])?,
            "Record task changes for review"
        );
        assert_eq!(git(&task_root, &["rev-parse", "HEAD^"])?, repo.head);
        git(&source, &["pack-refs", "--all", "--prune"])?;
        assert!(!loose.try_exists()?);
        assert_eq!(git(&source, &["rev-parse", &task_ref])?, head);
        let second = read(&reopened)?;
        assert_eq!(second.as_object().unwrap().len(), 12);
        assert_eq!(second["state"], "retry", "{second}");
        assert_eq!(second["action"], "retry");
        assert_eq!(second["head"], repo.head);
        assert_eq!(second["rounds"], json!([]));
        assert!(second["preview"].is_string());
        assert_ne!(second["preview"], first["preview"]);
        let pending = admin.join("index.lock");
        let displaced = admin.join("displaced-test-index");
        fs::rename(&pending, &displaced)?;
        let held = read(&reopened)?;
        assert_eq!(held["state"], "held", "{held}");
        assert!(held["head"].is_null() && held["action"].is_null() && held["preview"].is_null());
        assert!(reopened.execute_human_command(&resume(&second)).is_err());
        fs::rename(displaced, pending)?;
        drop(reopened);
        let recovered = reopen()?;
        assert!(crate::recovery::reconcile_prior_boot(&recovered.store)?
            .iter()
            .any(|row| row["attempt_id"] == "attempt" && row["state"] == "local_commit_pending"));
        let state = workflow::state(&recovered.store)?;
        let plan = state
            .workspace_plans
            .iter()
            .find(|p| p.task_id == "task")
            .context("Missing task workspace")?;
        assert_eq!(plan.task_head.as_deref(), second["head"].as_str());
        assert_eq!(plan.version, version);
        assert_eq!(read(&recovered)?, second);
        assert!(recovered.execute_human_command(&resume(&first)).is_err());
        let finish = resume(&second);
        let receipt = recovered.execute_human_command(&finish)?;
        assert_eq!(receipt.state, "review_commit_recorded");
        assert_eq!(
            recovered.execute_human_command(&finish)?.detail,
            receipt.detail
        );
        let result = read(&recovered)?;
        assert_eq!(result["state"], "sealed", "{result}");
        assert_eq!(result["rounds"].as_array().unwrap().len(), 1);
        assert_eq!(result["rounds"][0].as_object().unwrap().len(), 7);
        assert_eq!(result["head"], head);
        assert!(recovered.store.lock()?.query_row("SELECT json_extract(detail_json,'$.matches_base')
            FROM audit_events WHERE event_code='candidate.index.compared' AND json_extract(detail_json,'$.attempt_id')='attempt'",
            [],|r|r.get::<_,bool>(0))?);
        assert_eq!(result["rounds"][0]["commit"], head);
        assert_eq!(result["rounds"][0]["parent"], repo.head);
        let blob = |spec: &str| -> Result<Vec<u8>> {
            let out = workspace::workspace_git_command(&task_root)?
                .args(["show", spec])
                .output()?;
            assert!(out.status.success());
            Ok(out.stdout)
        };
        assert!(blob("HEAD^:existing.bin")? == vec![0xff; 524_305]);
        assert!(blob("HEAD:existing.bin")? == replacement);
        assert!(blob(":existing.bin")? == replacement);
        assert!(fs::read(task_root.join("existing.bin"))? == replacement);
        assert_eq!(blob("HEAD:nested/new.txt")?, b"new file\n");
        assert_eq!(git(&task_root, &["status", "--porcelain"])?, "");
        assert!(
            git(&task_root, &["ls-tree", "HEAD", "--", "answer.txt"])?.starts_with("100755 blob ")
        );
        assert_eq!(
            git(
                &task_root,
                &[
                    "ls-tree",
                    "HEAD",
                    "--",
                    "setup.local",
                    "local.properties",
                    "unrelated.txt"
                ]
            )?,
            ""
        );
        assert_eq!(workspace::head(&source)?, repo.head);
        assert_eq!(fs::read(&index)?, primary);
        assert_eq!(fs::read_to_string(&answer)?, base);
        assert_eq!(fs::read_to_string(&staged)?, "unrelated working edit\n");
        assert_eq!(
            git(&source, &["show", ":unrelated.txt"])?,
            "unrelated staged edit"
        );
        assert!(fs::read(source.join("existing.bin"))? == vec![0xff; 524_305]);
        let symbolic = format!("ref: {task_ref}");
        let registered =
            || workspace::branch::registered(&task_root, &repo.common_directory, &admin, &symbolic);
        registered()?;
        fs::create_dir_all(loose.parent().unwrap())?;
        fs::write(&loose, format!("{}\n", repo.head))?;
        assert!(registered().is_err());
        let reader = recovered.store.independent_reader()?;
        assert!(workspace::branch::verify(&*reader.lock()?, "attempt").is_err());
        drop(reader);
        fs::remove_file(&loose)?;
        let alias = temp.join("same-head");
        fs::write(&alias, format!("{head}\n"))?;
        std::os::unix::fs::symlink(&alias, &loose)?;
        assert!(registered().is_err());
        fs::remove_file(&loose)?;
        let packed_lock = repo.common_directory.join("packed-refs.lock");
        fs::write(&packed_lock, "busy")?;
        assert!(registered().is_err());
        fs::remove_file(packed_lock)?;
        registered()?;
        round::live(&recovered.store, "attempt")?;
        let before_merge = publish_accepted(&recovered, &source, &head, false)?;
        assert_eq!(workspace::head(&source)?, repo.head);
        assert_eq!(fs::read(&index)?, primary);
        fs::write(task_root.join("nested/new.txt"), "staged only\n")?;
        git(&task_root, &["add", "nested/new.txt"])?;
        fs::write(task_root.join("nested/new.txt"), "new file\n")?;
        assert!(round::live(&recovered.store, "attempt").is_err());
        assert_eq!(blob(":nested/new.txt")?, b"staged only\n");
        {
            let mut db = recovered.store.lock()?;
            let tx = db.transaction()?;
            assert_eq!(
                tx.execute(
                    "DELETE FROM task_branch_owners WHERE attempt_id='attempt'",
                    []
                )?,
                1
            );
            assert!(round::require(&tx, "attempt").is_err());
            tx.rollback()?;
        }
        let accepted: String = recovered.store.lock()?.query_row(
            "SELECT accepted_snapshot_id FROM attempts WHERE id='attempt'",
            [],
            |r| r.get(0),
        )?;
        let parked = temp.join("parked-task");
        fs::rename(&task_root, &parked)?;
        reconcile::startup(&recovered.store, &recovered.paths)?;
        assert!(dependencies::recorded(
            &*recovered.store.lock()?,
            &accepted
        )?);
        drop(recovered);
        fs::rename(&parked, &task_root)?;
        crate::database::restore(&paths, &before_task.unwrap())?;
        let restored = reopen()?;
        assert!(summaries(&*restored.store.lock()?)?.is_empty());
        assert!(!restored.store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM claims WHERE attempt_id='attempt')",
            [],
            |row| row.get::<_, bool>(0),
        )?);
        assert!(!dependencies::recorded(
            &*restored.store.lock()?,
            &accepted
        )?);
        assert!(journal::entries(&paths)?
            .iter()
            .any(|r| r.target.snapshot_id == accepted && r.integration.is_some()));
        drop(restored);
        crate::database::release_hold(&paths)?;
        crate::database::restore(&paths, &before_merge)?;
        let restored = reopen()?;
        {
            let db = restored.store.lock()?;
            assert!(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM claims c JOIN attempts a ON a.id=c.attempt_id
                 WHERE a.id='attempt' AND a.accepted_snapshot_id=?1
                   AND a.status='needs_recovery' AND c.state='unknown')",
                [&accepted],
                |r| r.get::<_, bool>(0),
            )?);
            assert!(!dependencies::recorded(&db, &accepted)?);
            assert_eq!(summaries(&db)?[0]["state"], "blocked");
        }
        assert!(journal::entries(&paths)?
            .iter()
            .any(|r| r.target.snapshot_id == accepted && r.integration.is_some()));
        drop(restored);
        let held = crate::database::release_hold(&paths).unwrap_err();
        assert!(
            held.to_string().contains("restore hold cannot be released"),
            "{held}"
        );
        fs::remove_dir_all(temp)?;
        return Ok(());
    }
    let client = super::git::Git::inspect(&repo, &temp, None)?;
    fs::write(
        task_root.join("answer.txt"),
        base.replace("before", "after"),
    )?;
    assert!(runners::run(
        runners::check(&client, &task_root, "./verify.sh")?,
        Duration::from_secs(15),
        &AtomicBool::new(false),
        |_| Ok(())
    )?);
    assert_eq!(fs::read_to_string(&sample)?, "protected\n");
    fs::remove_dir_all(temp)?;
    Ok(())
}

fn publish_accepted(
    app: &Application,
    source: &Path,
    head: &str,
    portable: bool,
) -> Result<PathBuf> {
    let bare = app.paths.artifacts.join("publication-fixture.git");
    let branch = workspace::branch::task_name("task");
    let remote_head = || {
        git(
            &bare,
            &["branch", "--list", &branch, "--format=%(objectname)"],
        )
    };
    let candidate_id: String = {
        let db = app.store.lock()?;
        db.execute_batch("UPDATE attempts SET manager_conformance_revision=1,
            phase='awaiting_human_review' WHERE id='attempt';
            INSERT INTO trip_conformance_receipts(id,attempt_id,revision,candidate_hash,config_hash,acceptance_json,
                ownership_json,documentation_json,test_policy_json,readability_json,submitted_by_generation_id,created_at)
            SELECT 'conformance',id,1,candidate_hash,'configuration','[]','[]','[]','[]','[]','manager','now'
            FROM attempts WHERE id='attempt';
            INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,exit_code,
                created_at,finished_at,check_id,selected_check_revision,inputs_hash,freshness_state,launch_state)
            SELECT 'run',id,candidate_hash,'/bin/sh','[\"./verify.sh\"]','.','finished',0,'now','now','check',
                selected_checks_revision,'inputs','current','finished' FROM attempts WHERE id='attempt';")?;
        for (kind, role) in [("code", "code_reviewer"), ("final", "final_verifier")] {
            db.execute("INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
                authority_generation,created_at,updated_at) VALUES(?1,'attempt',?2,'codex',1,1,'exited',?1,'now','now')",params![kind,role])?;
            db.execute("INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,
                executable_version,transcript_epoch,exit_json,created_at,updated_at)
                VALUES(?1,?1,'codex','exited','finished','{}','fixture',?1,'{\"process_group_quiescent\":true}','now','now')",[kind])?;
            db.execute("INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
                prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at,session_id)
                SELECT ?1,id,?1,candidate_hash,?1,'prompt','handoff','finished','approved','now','now',?1
                FROM attempts WHERE id='attempt'",[kind])?;
        }
        db.query_row(
            "SELECT s.snapshot_id FROM sealed_local_candidates s JOIN attempts a
            ON a.id=s.attempt_id AND a.candidate_hash=s.candidate_hash WHERE a.id='attempt'",
            [],
            |row| row.get(0),
        )?
    };
    let accepted = app.reviews.freeze("attempt", "accepted")?;
    assert_ne!(accepted["snapshot_id"], candidate_id);
    {
        let mut connection = app.store.admission_connection()?;
        let db = connection.transaction()?;
        let owner = workspace::branch::prepare_acceptance(&db, "attempt")?;
        // Inspection must leave the writer available until acceptance starts settling.
        app.store
            .lock()?
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?
            .rollback()?;
        db.execute_batch(
            "UPDATE attempts SET status='done',human_acceptance_at='now' WHERE id='attempt';
            UPDATE tasks SET lifecycle='done',attention='none',version=version+1 WHERE id='task';",
        )?;
        workspace::branch::accept(&db, "attempt", "now", owner)?;
        db.commit()?;
    }
    let local = summaries(&*app.store.lock()?)?;
    assert_eq!(local[0]["state"], "local");
    let backup = crate::database::backup(&app.paths, Some(&source.with_file_name("backups")))?;
    let before_merge = PathBuf::from(
        backup["backup"]
            .as_str()
            .context("Missing accepted backup")?,
    );
    {
        let repository_query = json!({"project_id":"project"});
        let read = || request(app, "/api/delivery/repositories", repository_query.clone());
        assert_eq!(read()?["repositories"], json!([]));
        git(
            source,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/Owner/Project.git",
            ],
        )?;
        let repository_response = read()?;
        assert_eq!(
            repository_response["repositories"],
            json!(["Owner/Project"])
        );
        let choice = HumanCommand::SetDeliveryRepository {
            operation_id: Uuid::new_v4().to_string(),
            project_id: "project".into(),
            expected_version: 0,
            repository: "Owner/Project".into(),
        };
        let saved = app.execute_human_command(&choice)?;
        assert_eq!(saved.version, Some(1));
        assert_eq!(saved.detail, json!({"repository":"Owner/Project"}));
        assert_eq!(read()?["selected"], "Owner/Project");
        let stale = HumanCommand::SetDeliveryRepository {
            operation_id: Uuid::new_v4().to_string(),
            project_id: "project".into(),
            expected_version: 0,
            repository: "Owner/Project".into(),
        };
        assert!(app.execute_human_command(&stale).is_err());
        git(source, &["remote", "remove", "origin"])?;
        assert_eq!(read()?["selected"], "Owner/Project");
        assert_eq!(read()?["repositories"], json!([]));
        git(
            source,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/Owner/Project.git",
            ],
        )?;
        assert_eq!(read()?["reason"], "");
    }
    let target = &local[0]["target"];
    assert_eq!(target["snapshot_id"], accepted["snapshot_id"]);
    assert_eq!(target["candidate_hash"], accepted["manifest_hash"]);
    assert!(target.get("index").is_none());
    let selected: Request = serde_json::from_value(target.clone())?;
    let guard = Guard(app, true);
    if portable {
        use service::{Action::*, Capability, Outcome};
        let sample: Value =
            serde_json::from_str(include_str!("../../contracts/mobile/v1/examples.json"))?;
        let example = &sample["deliveryReady"]["value"]["review"];
        let mut inventory = service::Inventory::default();
        inventory.add(&guard, "sample.txt", None, Some(b""))?;
        let empty = serde_json::to_value(&inventory)?;
        assert_eq!(
            empty["changes"][0],
            json!({"path":"sample.txt","before":null,"after":0})
        );
        assert_eq!(empty["bodies"], json!([""]));
        for (path, bytes) in [
            (".hidden", b"text".as_slice()),
            ("visible.txt", b"hidden"),
            ("bad", b"\0"),
        ] {
            assert!(service::Inventory::default()
                .add(&guard, path, Some(bytes), None)
                .is_err());
        }
        assert!(inventory
            .add(&guard, "large.txt", None, Some(&vec![b'"'; 16384]))
            .is_err());
        let mut identified_open = None;
        for (action, permit) in [
            (Push, true),
            (Open, false),
            (Open, true),
            (Merge, false),
            (Merge, true),
        ] {
            let capability = if action == Merge {
                Capability::Merge
            } else {
                Capability::Publish
            };
            let approval = service::preview(app, selected.clone(), capability, &guard)?;
            assert_eq!(approval.action(), action);
            let review = serde_json::to_value(approval.review(&"a".repeat(64))?)?;
            assert_eq!(
                review.as_object().unwrap().len(),
                example.as_object().unwrap().len()
            );
            assert!(example
                .as_object()
                .unwrap()
                .keys()
                .all(|key| review.get(key).is_some()));
            assert_eq!(review["head"], head);
            assert_eq!(review["changes"], review["commits"][0]["files"]);
            assert_eq!(review["bodies"].as_array().unwrap().len(), 2);
            let stale = approval.clone();
            let reservation = service::reserve(app, approval, Uuid::new_v4())?;
            let link = reservation.admission()(&*app.store.lock()?, &guard)?;
            assert!(acquire(&app.paths.artifacts).is_err());
            let expected = if permit {
                Outcome::Applied
            } else {
                Outcome::Refused
            };
            if action == Open && permit {
                fs::write(bare.join("lose-create-reply"), "")?;
                assert_eq!(reservation.execute(app, &guard)?, Outcome::Unknown);
                reconcile::startup(&app.store, &app.paths)?;
                assert_eq!(service::recover(app, &link, true)?, Outcome::Unknown);
                assert!(service::preview(app, selected.clone(), capability, &guard).is_err());
                let saved_pr = fs::read(bare.join("fixture-pr.json"))?;
                let preview = || {
                    request(
                        app,
                        "/api/delivery/preview",
                        json!({"target":target,"live":true,"title":null,"body":null,"method":null}),
                    )
                };
                let refresh = |prior: &str| -> Result<Value> {
                    let view = preview()?;
                    assert_eq!(view["actions"], json!(["refresh"]));
                    Ok(json!({"kind":"pull_request",
                        "operation_id":Uuid::new_v4().to_string(),"target":target,"action":"refresh",
                        "preview":view["preview"],"title":view["title"],"body":view["body"],
                        "method":view["method"],"prior":prior,"feedback":null}))
                };
                let main = "refs/heads/main";
                let base = git(&bare, &["rev-parse", main])?;
                let advanced = git(
                    &bare,
                    &[
                        "commit-tree",
                        &format!("{base}^{{tree}}"),
                        "-p",
                        &base,
                        "-m",
                        "Advance the publication target",
                    ],
                )?;
                git(&bare, &["update-ref", main, &advanced, &base])?;
                let check_outcome = app.record_uncertain_delivery(&link)?;
                let stale_refresh = refresh(&link.id)?;
                let before = serde_json::to_value(journal::entries(&app.paths)?)?;
                let mut edited: Value = serde_json::from_slice(&saved_pr)?;
                edited["body"] = json!("Edited on GitHub");
                fs::write(bare.join("fixture-pr.json"), serde_json::to_vec(&edited)?)?;
                let held = preview()?;
                assert_eq!(held["state"], "blocked");
                assert_eq!(held["actions"], json!([]));
                assert!(held["preview"].is_null());
                let path = "/api/delivery/command";
                assert!(request(app, path, stale_refresh).is_err());
                assert_eq!(serde_json::to_value(journal::entries(&app.paths)?)?, before);
                assert!(check_outcome().is_err());
                fs::write(bare.join("fixture-pr.json"), &saved_pr)?;
                let command = refresh(&link.id)?;
                let receipt = request(app, path, command.clone())?;
                assert_eq!(request(app, path, command)?, receipt);
                assert_eq!(check_outcome()?[0]["state"], "applied");
                let observed = journal::entries(&app.paths)?.pop().unwrap();
                assert_eq!(observed.action, "refresh");
                assert_eq!(observed.target_head, advanced);
                assert_eq!(git(&bare, &["rev-parse", main])?, advanced);
                assert_eq!(fs::read(bare.join("fixture-pr.json"))?, saved_pr);
                assert!(app
                    .pending_delivery_link(&selected.task_id, &link.id)?
                    .is_none());
                reconcile::require_settled(&app.paths)?;
                git(&bare, &["update-ref", main, &base, &advanced])?;

                // Reuse the linked PR to model interrupted writes followed by an unmerged close.
                let mut closed: Value = serde_json::from_slice(&saved_pr)?;
                closed["state"] = json!("closed");
                fs::write(bare.join("fixture-pr.json"), serde_json::to_vec(&closed)?)?;
                for (action, state, old_tip, outcome) in [
                    ("open", "creating", head, Outcome::Applied),
                    ("update", "updating", base.as_str(), Outcome::Applied),
                    ("merge", "merging", head, Outcome::Refused),
                ] {
                    let mut pending = journal::entries(&app.paths)?.pop().unwrap();
                    pending.prior = Some(pending.id.clone());
                    pending.id = Uuid::new_v4().to_string();
                    pending.sequence += 1;
                    pending.progress.clear();
                    pending.target_head = base.clone();
                    pending.action = action.into();
                    pending.method = (action == "merge").then(|| "merge".into());
                    pending.published = Some(old_tip.to_owned());
                    pending.request = json_hash(&(&pending.id, action))?;
                    pending.save(app, state, "Awaiting confirmation.")?;
                    let mut marker = json!(link);
                    marker["id"] = json!(pending.id);
                    marker["prior"] = json!(pending.prior);
                    marker["action"] = json!(action);
                    marker["request"] = json!(pending.request);
                    marker["preview"] = json!(pending.preview);
                    marker["remote_head"] = json!(old_tip);
                    if action != "open" {
                        marker["pull"] = json!([pending.pr_id, pending.number, pending.pr_node]);
                    }
                    let linked: service::Link = serde_json::from_value(marker)?;
                    let readback = (action != "merge")
                        .then(|| app.record_uncertain_delivery(&linked))
                        .transpose()?;
                    assert_eq!(service::recover(app, &linked, true)?, Outcome::Unknown);
                    assert!(reconcile::require_settled(&app.paths).is_err());
                    if readback.is_some() {
                        edited["state"] = json!("closed");
                        fs::write(bare.join("fixture-pr.json"), serde_json::to_vec(&edited)?)?;
                        let held = preview()?;
                        assert_eq!(held["state"], "interrupted");
                        assert_eq!(held["actions"], json!([]));
                        assert_eq!(held.get("preview"), Some(&Value::Null));
                        fs::write(bare.join("fixture-pr.json"), serde_json::to_vec(&closed)?)?;
                    }
                    request(app, path, refresh(&linked.id)?)?;
                    let mut next = journal::entries(&app.paths)?.pop().unwrap();
                    assert_eq!(next.state, "closed");
                    assert_eq!(service::recover(app, &linked, true)?, outcome);
                    if let Some(readback) = readback {
                        assert_eq!(readback()?[0]["state"], "applied");
                    }
                    reconcile::require_settled(&app.paths)?;
                    next.published = Some(base.clone());
                    assert_eq!(linked.refresh_outcome(&pending, &next)?, Outcome::Unknown);
                    if action == "open" {
                        identified_open = Some((linked, pending));
                    }
                }
                fs::write(bare.join("fixture-pr.json"), &saved_pr)?;
            } else {
                assert_eq!(reservation.execute(app, &Guard(app, permit))?, expected);
            }
            reconcile::startup(&app.store, &app.paths)?;
            assert_eq!(service::recover(app, &link, true)?, expected);
            assert!(service::reserve(app, stale, Uuid::new_v4()).is_err());
            assert_eq!(remote_head()?, head);
            assert_eq!(
                bare.join("fixture-pr.json").exists(),
                action == Merge || action == Open && permit
            );
        }
        // Reuse the verified integration as the alternate observation after creation.
        let (linked, mut pending) = identified_open.context("Missing acknowledged Open")?;
        let mut merged = journal::entries(&app.paths)?.pop().unwrap();
        assert_eq!(merged.state, "merged");
        merged.action = "refresh".into();
        assert_eq!(linked.refresh_outcome(&pending, &merged)?, Outcome::Unknown);
        merged.prior = Some(pending.id.clone());
        assert_eq!(linked.refresh_outcome(&pending, &merged)?, Outcome::Applied);
        let proof = merged.integration.take();
        assert_eq!(linked.refresh_outcome(&pending, &merged)?, Outcome::Unknown);
        merged.integration = proof;
        pending.pr_node = Some("another-pr".into());
        assert_eq!(linked.refresh_outcome(&pending, &merged)?, Outcome::Unknown);
        pending.pr_id = None;
        pending.number = None;
        pending.pr_node = None;
        assert_eq!(linked.refresh_outcome(&pending, &merged)?, Outcome::Unknown);
        return Ok(before_merge);
    }
    assert!(service::preview(app, selected, service::Capability::Publish, &guard).is_err());
    let read_query = json!({"target":target,"title":"Reviewed change","body":"Ready for review","method":null,"live":true});
    let preview_path = "/api/delivery/preview";
    let command_path = "/api/delivery/command";
    assert!(remote_head()?.is_empty());
    let mut bare_candidate = read_query.clone();
    bare_candidate["target"]["snapshot_id"] = json!(candidate_id);
    assert_eq!(
        request(app, preview_path, bare_candidate)?["state"],
        "blocked"
    );
    let stored = app
        .paths
        .artifacts
        .join("snapshots")
        .join(
            target["snapshot_id"]
                .as_str()
                .context("Missing accepted ID")?,
        )
        .join("nested/new.txt");
    let original = fs::read(&stored)?;
    fs::write(&stored, b"new edit\n")?;
    let drift = request(app, preview_path, read_query.clone())?;
    fs::write(&stored, original)?;
    assert_eq!(drift["state"], "blocked");
    let raw_preview = request(app, preview_path, read_query.clone())?;
    if raw_preview["state"] == "blocked" {
        pull::preview(app, &serde_json::from_value(read_query.clone())?)
            .context("Inspect synthetic accepted publication preview")?;
    }
    assert_eq!(raw_preview["actions"], json!(["create"]), "{raw_preview}");
    assert_eq!(raw_preview["commits"][0]["commit"], head);
    assert_eq!(raw_preview["commits"][0]["files"], raw_preview["files"]);
    assert!(raw_preview["files"].as_array().unwrap().iter().any(|file| {
        file["path"] == "existing.bin"
            && file["binary"] == true
            && file["bytes"] == crate::snapshot::FILE_LIMIT
    }));
    assert!(!raw_preview.to_string().contains("private-b1-value"));
    let command = json!({"kind":"pull_request","operation_id":Uuid::new_v4().to_string(),"target":target,
        "action":"create","preview":raw_preview["preview"],"title":read_query["title"],"body":read_query["body"],
        "method":raw_preview["method"],"prior":null,"feedback":null});
    let mut changed = command.clone();
    changed["title"] = json!("Different text");
    assert!(request(app, command_path, changed).is_err());
    assert!(remote_head()?.is_empty() && !bare.join("fixture-pr.json").exists());
    let receipt = request(app, command_path, command.clone())?;
    assert_eq!(receipt["result"]["state"], "recorded");
    assert_eq!(receipt["result"]["operation_id"], command["operation_id"]);
    assert_eq!(remote_head()?, head);
    assert_eq!(request(app, command_path, command.clone())?, receipt);
    let mut stale = command.clone();
    stale["operation_id"] = json!(Uuid::new_v4().to_string());
    assert!(request(app, command_path, stale).is_err());
    let after_live_query =
        json!({"target":target,"title":null,"body":null,"method":null,"live":true});
    let after_live = request(app, preview_path, after_live_query.clone())?;
    assert_eq!(after_live["pr_head"], head, "{after_live}");
    assert_eq!(after_live["title"], command["title"]);
    assert_eq!(after_live["body"], command["body"]);
    assert_eq!(after_live["actions"], json!(["merge", "rework"]));
    {
        let mut rework = journal::entries(&app.paths)?.pop().unwrap();
        rework.id = Uuid::new_v4().to_string();
        rework.action = "rework".into();
        let mut db = app.store.lock()?;
        let tx = db.transaction()?;
        let target: Request = serde_json::from_value(target.clone())?;
        assert!(dependencies::lesson(&tx, &target)?.is_none());
        let feedback = "Keep the new file and revise the answer.";
        workflow::publication_rework(&app.store, &tx, &target, &rework.id, "request", feedback)?;
        assert!(reconcile::staged_rework(&tx, &rework)?);
        assert!(tx.query_row("SELECT EXISTS(SELECT 1 FROM rework_intents i JOIN attempts a ON a.id=i.new_attempt_id
            JOIN tasks t ON t.id=a.task_id JOIN claims c ON c.attempt_id=i.parent_attempt_id
            WHERE i.parent_attempt_id='attempt' AND i.snapshot_id=?1 AND i.feedback=?2 AND i.state='paused'
            AND a.status='held' AND t.attention='paused' AND c.state='running')",
            params![target.snapshot_id,feedback],|row|row.get::<_,bool>(0))?);
        tx.rollback()?;
        assert!(!reconcile::staged_rework(&db, &rework)?);
    }
    let mut stale_text = read_query.clone();
    stale_text["body"] = json!("Unsent edit");
    assert_eq!(request(app, preview_path, stale_text)?["state"], "blocked");
    let mut local_query = after_live_query.clone();
    local_query["live"] = json!(false);
    let local_status = request(app, preview_path, local_query.clone())?;
    let summary = summaries(&*app.store.lock()?)?;
    for value in [&after_live, &local_status, &summary[0]] {
        assert_eq!(value["operation_id"], command["operation_id"]);
        assert_eq!(value["state"], "open", "{value}");
    }
    assert_eq!(journal::entries(&app.paths)?.len(), 1);
    git(
        source,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/Owner/Other.git",
        ],
    )?;
    let stale_settings = request(app, preview_path, local_query.clone())?;
    git(
        source,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/Owner/Project.git",
        ],
    )?;
    assert_eq!(stale_settings["state"], "blocked");
    assert!(stale_settings["reason"]
        .as_str()
        .is_some_and(|s| s.contains("Git settings changed")));
    assert!(!stale_settings.to_string().contains("Owner/Other"));
    let saved = bare.join("fixture-pr.json");
    let mut edited: Value = serde_json::from_slice(&fs::read(&saved)?)?;
    let original_pr = edited.clone();
    // The PR keeps its creation-time base SHA while the target advances.
    let previous = original_pr["base"]["sha"].as_str().unwrap();
    let subject = "Advance the publication target";
    valid_message(subject)?;
    let advanced = git(
        &bare,
        &[
            "commit-tree",
            &format!("{previous}^{{tree}}"),
            "-p",
            previous,
            "-m",
            subject,
        ],
    )?;
    assert_eq!(
        git(&bare, &["log", "-1", "--format=%B", &advanced])?,
        subject
    );
    git(
        &bare,
        &["update-ref", "refs/heads/main", &advanced, previous],
    )?;
    edited["title"] = json!("Updated on GitHub");
    edited["body"] = Value::Null;
    fs::write(&saved, serde_json::to_vec(&edited)?)?;
    assert_eq!(
        request(app, preview_path, read_query.clone())?["state"],
        "blocked"
    );
    let refreshed = request(app, preview_path, after_live_query.clone())?;
    assert_eq!(refreshed["title"], edited["title"]);
    assert_eq!(refreshed["body"], "");
    edited.as_object_mut().unwrap().remove("body");
    fs::write(&saved, serde_json::to_vec(&edited)?)?;
    assert_eq!(
        request(app, preview_path, after_live_query.clone())?["state"],
        "blocked"
    );
    fs::write(&saved, serde_json::to_vec(&original_pr)?)?;
    let merge_query = after_live_query.clone();
    let merge_preview = request(app, preview_path, merge_query.clone())?;
    assert_eq!(after_live["target_head"], previous);
    assert_eq!(merge_preview["target_head"], advanced);
    assert_ne!(merge_preview["preview"], after_live["preview"]);
    assert_eq!(
        merge_preview["actions"],
        json!(["merge", "rework"]),
        "{merge_preview}"
    );
    let merge_command = json!({"kind":"pull_request","operation_id":Uuid::new_v4().to_string(),"target":target,
        "action":"merge","preview":merge_preview["preview"],"title":merge_preview["title"],"body":merge_preview["body"],
        "method":merge_preview["method"],"prior":merge_preview["operation_id"],"feedback":null});
    let mut foreign = original_pr.clone();
    foreign["head"]["sha"] = original_pr["base"]["sha"].clone();
    fs::write(&saved, serde_json::to_vec(&foreign)?)?;
    assert!(request(app, command_path, merge_command.clone()).is_err());
    fs::write(&saved, serde_json::to_vec(&original_pr)?)?;
    assert_eq!(git(&bare, &["rev-parse", "refs/heads/main"])?, advanced);
    let merge_receipt = request(app, command_path, merge_command.clone())?;
    assert_eq!(merge_receipt["result"]["detail"]["action"], "merge");
    assert_eq!(
        request(app, command_path, merge_command.clone())?,
        merge_receipt
    );
    let merged_status = request(app, preview_path, local_query.clone())?;
    assert_eq!(merged_status["state"], "merged", "{merged_status}");
    assert_eq!(
        merged_status["merged_commit"],
        git(&bare, &["rev-parse", "refs/heads/main"])?
    );
    assert_eq!(merged_status["operation_id"], merge_command["operation_id"]);
    assert_eq!(merged_status["pr_head"], head);
    assert_eq!(merged_status["preview"], Value::Null);
    assert_eq!(
        request(app, preview_path, merge_query.clone())?,
        merged_status
    );
    let merged_summary = summaries(&*app.store.lock()?)?;
    assert_eq!(merged_summary[0]["state"], "merged");
    assert_eq!(
        merged_summary[0]["operation_id"],
        merge_command["operation_id"]
    );
    app.store.lock()?.execute(
        "DELETE FROM operation_receipts WHERE operation_id=?1",
        [merge_command["operation_id"].as_str().unwrap()],
    )?;
    reconcile::startup(&app.store, &app.paths)?;
    assert_eq!(
        request(app, command_path, merge_command.clone())?,
        merge_receipt
    );
    assert_eq!(
        request(app, preview_path, local_query.clone())?,
        merged_status
    );
    let repo = workspace::inspect_for_registration(source)?;
    let record = journal::entries(&app.paths)?.pop().unwrap();
    let proof = record.integration.as_ref().unwrap();
    assert_eq!(proof.parent, advanced);
    assert!(dependencies::integrated(&repo, proof, &repo.head).is_err());
    let mut fetch = workspace::workspace_git_command(source)?;
    assert!(fetch
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(["fetch", "--no-write-fetch-head", "--no-tags"])
        .arg(&bare)
        .arg("refs/heads/main")
        .status()?
        .success());
    let db = app.store.lock()?;
    assert!(dependencies::verified(
        &db,
        &repo,
        &record.target.snapshot_id,
        &record.target.candidate_hash,
        &proof.commit
    )?
    .is_some());
    assert_eq!(
        dependencies::lesson(&db, &record.target)?,
        Some(Some(record.id.clone()))
    );
    Ok(before_merge)
}

#[test]
fn containment_refuses_partial_full_and_relocated_reverts() -> Result<()> {
    let root = std::env::temp_dir().join(format!("agentpane-containment-{}", Uuid::new_v4()));
    journal::directory(&root)?;
    let root = root.canonicalize()?;
    git(&root, &["init", "-q", "-b", "main"])?;
    let path = "proof.txt";
    let old = "top\n1\n2\n3\nold\nold two\n4\n5\n6\nend\n";
    let new = old.replace("old", "new");
    let write = |text: &str, message: &str| -> Result<String> {
        fs::write(root.join(path), text)?;
        git(&root, &["add", path])?;
        commit(&root, message)?;
        workspace::head(&root)
    };
    let parent = write(old, "Prepare the delivery sample")?;
    let accepted = write(&new, "Update the independent section")?;
    let entry = |id: &str| -> Result<String> {
        Ok(format!(
            "100644 blob {}",
            git(&root, &["rev-parse", &format!("{id}:{path}")])?
        ))
    };
    let proof = merge::Integration {
        tree: git(&root, &["rev-parse", &format!("{accepted}^{{tree}}")])?,
        before_tree: git(&root, &["rev-parse", &format!("{parent}^{{tree}}")])?,
        effects: vec![merge::Effect {
            path: path.into(),
            before: Some(entry(&parent)?),
            after: Some(entry(&accepted)?),
        }],
        commit: accepted.clone(),
        parent: parent.clone(),
        method: "squash".into(),
    };
    let repo = workspace::inspect_for_registration(&root)?;
    let check = |base: &str| dependencies::integrated(&repo, &proof, base);
    assert!(check(&parent).is_err());
    check(&accepted)?;
    assert!(check(&write(
        &format!("{new}{new}"),
        "Relocate the changed lines"
    )?)
    .is_err());
    check(&write(
        &new.replace("top", "elsewhere"),
        "Edit a separate paragraph",
    )?)?;
    assert!(check(&write(
        &new.replace("new two", "old two"),
        "Restore part of the change"
    )?)
    .is_err());
    assert!(check(&write(old, "Restore the original lines")?).is_err());
    assert!(check(&write(
        &format!("{old}{new}"),
        "Relocate the changed lines"
    )?)
    .is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

struct Guard<'a>(&'a Application, bool);

impl service::Policy for Guard<'_> {
    fn allowed(&self) -> bool {
        true
    }
    fn visible_path(&self, _: &str) -> bool {
        true
    }
    fn visible_image(&self, s: &str) -> bool {
        s != "hidden"
    }
    fn evidence(&self, _: &Connection, _: &Request) -> Result<service::Evidence> {
        Ok(service::Evidence {
            key: "fixture".into(),
            checks: vec!["Unit tests".into()],
        })
    }
    fn available(
        &self,
        _: &Connection,
        _: &service::Repository,
        _: Option<&service::Link>,
    ) -> Result<()> {
        Ok(())
    }
}

impl service::Worker for Guard<'_> {
    fn deadline(&self) -> std::time::Instant {
        std::time::Instant::now() + Duration::from_secs(5)
    }

    fn handoff(&self, launch: &mut dyn FnMut(&Connection) -> Result<()>) -> Result<()> {
        assert!(acquire(&self.0.paths.artifacts).is_err());
        ensure!(self.1, "Revoked.");
        launch(&*self.0.store.lock()?)
    }
}
