use super::*;
use crate::{domain::HumanCommand, operations::Application, workflow, workspace::reservation};
use rusqlite::params;
use std::os::unix::fs::PermissionsExt;

mod target_review;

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
fn selected_versions_require_remote_equivalence_and_explicit_publication() -> Result<()> {
    accepted_delivery("input")
}

#[test]
fn approved_same_file_squash_recovers_after_publication() -> Result<()> {
    accepted_delivery("combined")
}

#[test]
fn local_squash_releases_the_claim_and_rechecks_dependency_effects() -> Result<()> {
    accepted_delivery("local-squash")
}

mod cleanup {
    use super::*;

    #[test]
    fn discard() -> Result<()> {
        accepted_delivery("discard")
    }

    #[test]
    fn automatic_cleanup() -> Result<()> {
        accepted_delivery("automatic-cleanup")
    }

    #[test]
    fn archive_inspecting() -> Result<()> {
        accepted_delivery("archive-inspecting")
    }

    #[test]
    fn drain_inspecting() -> Result<()> {
        accepted_delivery("drain-inspecting")
    }

    #[test]
    fn drain_removing() -> Result<()> {
        accepted_delivery("drain-removing")
    }

    #[test]
    fn rework_removing() -> Result<()> {
        accepted_delivery("rework-removing")
    }

    #[test]
    fn legacy_settlement() -> Result<()> {
        accepted_delivery("legacy-settlement")
    }

    #[test]
    fn settling_delete() -> Result<()> {
        accepted_delivery("settling-delete")
    }

    #[test]
    fn settling_discard() -> Result<()> {
        accepted_delivery("settling-discard")
    }

    #[test]
    fn settling_held() -> Result<()> {
        accepted_delivery("settling-held")
    }

    #[test]
    fn cleanup() -> Result<()> {
        accepted_delivery("cleanup")
    }
}

fn deferred_sibling_rework(app: &Application) -> Result<()> {
    use crate::operations::{ReworkPreparation, ReworkSource};

    // Model a continuation whose human receipt already exists when the
    // coordinator sees the removal owner. Neither entry may move the claim.
    let db = app.store.admission_connection()?;
    db.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('continuation','project','Rework','in_progress','now','now');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
              status,created_at,updated_at,parent_attempt_id)
           VALUES('parent','continuation','old','awaiting_human','base',1,'rework_staging','now','now',NULL),
                 ('child','continuation','new','implementation','base',1,'materialization_pending','now','now','parent');
         INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
           SELECT 'retained','continuation','parent',repository_identity,'running','now','now'
           FROM projects WHERE id='project';
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
           VALUES('basis','parent','candidate','base','candidate','{}',1,'now');
         INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,
              feedback,carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at)
           VALUES('continue','accepted','parent','child','basis','Review',0,'scope','config','reserved','now','now');",
    )?;
    for source in [ReworkSource::HumanReceipt, ReworkSource::Coordinator] {
        assert!(matches!(
            app.prepare_rework_from("child", source)?,
            ReworkPreparation::Deferred
        ));
        assert!(db.query_row(
            "SELECT i.state='reserved' AND c.attempt_id=i.parent_attempt_id AND c.state='running'
                AND NOT EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=i.new_attempt_id)
                AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=i.new_attempt_id)
             FROM rework_intents i JOIN claims c ON c.id='retained' WHERE i.id='continue'",
            [],
            |row| row.get::<_, bool>(0),
        )?);
    }
    Ok(())
}

fn delete_dependent() -> HumanCommand {
    HumanCommand::DeleteDraftTask {
        operation_id: Uuid::new_v4().to_string(),
        task_id: "dependent".into(),
        expected_version: 1,
    }
}

fn check_retired_dependencies(app: &Application) -> Result<()> {
    let db = app.store.admission_connection()?;
    let delete = delete_dependent();
    let error = app.execute_human_command(&delete).unwrap_err();
    assert!(format!("{error:#}").contains("Cleanup is still in progress"));
    let redirect = HumanCommand::RedirectDependency {
        operation_id: Uuid::new_v4().to_string(),
        task_id: "dependent".into(),
        expected_version: 1,
        from_task_id: "task".into(),
        to_task_id: "alternate".into(),
    };
    let error = app.execute_human_command(&redirect).unwrap_err();
    assert!(format!("{error:#}").contains("Cleanup is still in progress"));
    let rename = HumanCommand::UpdateTask {
        operation_id: Uuid::new_v4().to_string(),
        task_id: "dependent".into(),
        expected_version: 1,
        title: "Changed".into(),
        description: "Dependent draft".into(),
        acceptance_criteria: vec!["Keep this copy".into()],
        priority: 1,
        manual_order: 1,
        role_overrides: serde_json::Value::Null,
    };
    let error = app.execute_human_command(&rename).unwrap_err();
    assert!(format!("{error:#}").contains("Cleanup is still in progress"));
    for refused in [&delete, &redirect, &rename] {
        assert!(!db.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1)",
            [refused.operation_id()],
            |row| row.get::<_, bool>(0),
        )?);
    }
    for change in [
        "UPDATE tasks SET title='Changed' WHERE id='dependent'",
        "UPDATE task_dependencies SET depends_on_task_id='alternate' WHERE task_id='dependent'",
        "UPDATE task_dependencies SET task_id='alternate' WHERE task_id='dependent'",
        "INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at) VALUES('alternate','task','now')",
    ] {
        assert!(db.execute(change, []).unwrap_err().to_string().contains("Wait for cleanup"));
    }
    assert!(db.query_row(
        "SELECT title='Dependent' AND version=1 FROM tasks t JOIN task_dependencies d
         ON t.id=d.task_id WHERE t.id='dependent' AND d.depends_on_task_id='task'",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    Ok(())
}

fn during_cleanup<T>(
    app: &Application,
    phase: &'static str,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    use std::time::{Duration, Instant};
    let runtime = &app.store.cleanup;
    let (ready, resume) = runtime.pause_at(phase);
    let (result, observer) = std::thread::scope(|scope| {
        let observer = scope.spawn(move || -> Result<()> {
            ready.recv_timeout(Duration::from_secs(30))?;
            let start = Instant::now();
            assert_eq!(runtime.observation()?["quiescent"],false);
            // Exercise the same admission path another task uses, without
            // borrowing any of the cleanup reader's locks.
            let db = app.store.admission_connection()?;
            db.execute("INSERT OR IGNORE INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                VALUES('sibling','project','Sibling','backlog','now','now')",[])?;
            db.execute_batch("INSERT OR IGNORE INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                VALUES('independent','Independent','/synthetic','git:/synthetic/.git','base','now','now');
                INSERT OR IGNORE INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                VALUES('other-task','independent','Other task','backlog','now','now');")?;
            let comment = HumanCommand::AddTaskComment {
                operation_id: Uuid::new_v4().to_string(),
                task_id: "other-task".into(),
                body: "Independent decision".into(),
            };
            assert_eq!(app.execute_human_command(&comment)?.state, "comment_added");
            let version: i64 = db.query_row(
                "SELECT version FROM tasks WHERE id='other-task'", [], |row| row.get(0),
            )?;
            let archive = HumanCommand::Archive {
                operation_id: Uuid::new_v4().to_string(),
                task_id: "other-task".into(),
                expected_version: version,
            };
            assert_eq!(app.execute_human_command(&archive)?.state, "archived");
            let restore = HumanCommand::Restore {
                operation_id: Uuid::new_v4().to_string(),
                task_id: "other-task".into(),
                expected_version: version + 1,
            };
            assert_eq!(app.execute_human_command(&restore)?.version, Some(version + 2));
            assert!(app.intake_lock.try_lock().is_ok());
            assert!(app.rework_lock.try_lock().is_ok());
            assert!(app.store.try_root_preparation_guard().is_ok());
            let identity: String = db.query_row("SELECT repository_identity FROM projects WHERE id='project'",[],|r|r.get(0))?;
            if matches!(phase,"removing"|"settling") {
                assert!(runtime.prepare(&identity)?.is_none());
                check_retired_dependencies(app)?;
                db.execute("UPDATE tasks SET lifecycle='ready' WHERE id='sibling'",[])?;
                for _ in 0..2 {
                    let decision = app.scheduler.claim_next_with_decision()?;
                    assert!(decision.plan.is_none());
                    assert_eq!(decision.decision.unwrap().reason_code,"scheduler.cleanup_in_progress");
                    let reader = app.store.independent_reader()?;
                    let projected = crate::scheduler::read_only_decisions(&*reader.lock()?,
                        &app.store.compatibility_bundles,&reader.cleanup)?.0;
                    assert!(projected.iter().any(|d|d.reason_code=="scheduler.cleanup_in_progress"));
                }
                assert!(db.query_row("SELECT version=1 AND updated_at='now' AND attention='none'
                    AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id='sibling')
                    FROM tasks WHERE id='sibling'",[],|row|row.get::<_,bool>(0))?);
                assert!(db.execute("UPDATE tasks SET version=version+1 WHERE id='task'",[]).is_err());
            } else {
                assert!(runtime.prepare(&identity)?.is_some());
            }
            assert!(start.elapsed()<Duration::from_secs(5));
            if phase == "inspecting" {
                std::thread::sleep(Duration::from_millis(5100).saturating_sub(start.elapsed()));
            }
            resume.send(())?;
            Ok(())
        });
        (operation(), observer.join().unwrap())
    });
    observer?;
    if matches!(phase, "removing" | "settling") {
        let db = app.store.admission_connection()?;
        assert_eq!(
            db.query_row("SELECT lifecycle FROM tasks WHERE id='sibling'", [], |r| {
                r.get::<_, String>(0)
            })?,
            "ready"
        );
        let decisions =
            crate::scheduler::read_only_decisions(&db, &app.store.compatibility_bundles, runtime)?
                .0;
        assert!(!decisions
            .iter()
            .any(|d| d.reason_code == "scheduler.cleanup_in_progress"));
    }
    result
}

#[test]
fn local_review_stops_on_hook_edits() -> Result<()> {
    accepted_delivery("round-hook")
}

#[test]
fn required_signing_holds_before_task_setup() -> Result<()> {
    accepted_delivery("signing")
}

fn bind_combined_policy(db: &Connection) -> Result<()> {
    use crate::trip;
    let hash = crate::workflow_resources::workflow_hash();
    let profiles = [
        "manager",
        "explorer",
        "plan_reviewer",
        "implementer",
        "code_reviewer",
        "final_verifier",
    ]
    .map(|role| {
        json!({
            "role":role,"settings_revision":1,"profile":{},"source":"project_default",
            "profile_hash":hash,"project_config_revision_id":"config","project_configuration_hash":"configuration",
            "adapter":"codex","adapter_hash":hash,"capability_key":hash,"first_use_id":role
        })
    });
    let policy = json!({
        "kind":"activated_project","workflow_storage":"application","workflow_id":trip::WORKFLOW_ID,
        "upstream_source_hash":trip::source_hash(),"overlay_hash":trip::overlay_hash(),
        "manifest_hash":hash,"files":{},"task_profiles":profiles,"base_project_configuration_distinct":true
    });
    db.execute(
        "UPDATE workspaces SET policy_json=json_patch(policy_json,?1) WHERE id='workspace'",
        [policy.to_string()],
    )?;
    db.execute(
        "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0,
         configuration_hash='configuration' WHERE id='attempt'",
        params![trip::WORKFLOW_ID, hash],
    )?;
    Ok(())
}

fn accepted_delivery(case: &str) -> Result<()> {
    let rework = case == "rework-removing";
    let legacy = case == "legacy-settlement";
    let settling = matches!(
        case,
        "settling-delete" | "settling-discard" | "settling-held"
    );
    let issued_hold = case == "settling-held";
    let case = match case {
        "settling-delete" => "cleanup",
        "settling-discard" | "settling-held" => "discard",
        other => other,
    };
    let interruption = match case {
        "archive-inspecting" => Some(("inspecting", true)),
        "drain-inspecting" => Some(("inspecting", false)),
        "drain-removing" | "rework-removing" => Some(("removing", false)),
        _ => None,
    };
    let automatic = case == "automatic-cleanup";
    let case = if automatic || legacy || interruption.is_some() {
        "cleanup"
    } else {
        case
    };
    let cleanup = matches!(case, "discard" | "cleanup");
    let selected = case == "input";
    let combined = matches!(case, "combined" | "local-squash");
    let one_commit = combined || case == "portable";
    let named = cleanup || selected || one_commit || matches!(case, "round" | "round-hook");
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
    let before_task = if case == "round" || selected {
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
    let check = if combined {
        r#"set -eu
while IFS= read -r line; do
    [ "$line" != 'task second' ] || exit 0
done < answer.txt
exit 1
"#
    } else {
        &script
    };
    fs::write(source.join("verify.sh"), check)?;
    if case == "round" || cleanup || selected {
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
    if cleanup || selected || matches!(case, "round" | "portable" | "combined") {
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
    if combined {
        use crate::trip;
        let mut db = store.lock()?;
        db.execute_batch(
            r#"UPDATE trip_config_revisions SET state='activated',
               config_json='{"guidance":[],"workflow_storage":"application"}' WHERE id='config';"#,
        )?;
        db.execute(
            "UPDATE trip_project_state SET workflow_id=?1,package_version=?2,
             upstream_source_hash=?3,overlay_hash=?4,manifest_hash=?5 WHERE project_id='project'",
            params![
                trip::WORKFLOW_ID,
                trip::PACKAGE_VERSION,
                trip::source_hash(),
                trip::overlay_hash(),
                crate::workflow_resources::workflow_hash()
            ],
        )?;
        if case == "local-squash" {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE projects SET settings_json=json_set(settings_json,'$.trip_config_revision_id','config')
                 WHERE id='project'",
                [],
            )?;
            workflow::project_setup::pin_default_trip(&tx, "task", "now")?;
            tx.commit()?;
        }
    }
    let edits = if selected {
        use crate::domain::{EditSource, WorkspaceEdit};
        fs::write(&staged, "selected index\n")?;
        fs::write(
            source.join("large-unselected.bin"),
            vec![0; 9 * 1024 * 1024],
        )?;
        git(&source, &["add", "unrelated.txt", "large-unselected.bin"])?;
        fs::write(&staged, "unselected working\n")?;
        fs::write(source.join("shared.txt"), "first preview\n")?;
        fs::write(source.join("omitted.txt"), "not shared\n")?;
        vec![
            WorkspaceEdit {
                path: "unrelated.txt".into(),
                source: EditSource::Index,
            },
            WorkspaceEdit {
                path: "shared.txt".into(),
                source: EditSource::Working,
            },
        ]
    } else {
        vec![]
    };
    let (files, commands) = if combined {
        (vec![], vec![])
    } else {
        (vec!["setup.local".into()], vec!["./setup.sh".into()])
    };
    let setup_request = || reservation::Request {
        edits: edits.clone(),
        starting_branch: None,
        task_id: "task".into(),
        expected_version: 1,
        files: files.clone(),
        commands: commands.clone(),
    };
    let mut preview = reservation::preview(store, setup_request())?;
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
    let approve = |preview: &Value| HumanCommand::ApproveWorkspaceSetup {
        edits: edits.clone(),
        allow_commit_hooks: !preview["commit_hooks"].as_array().unwrap().is_empty(),
        starting_branch: None,
        operation_id: "approve-private-input".into(),
        task_id: "task".into(),
        expected_version: 1,
        review_key: preview["review_key"].as_str().unwrap().into(),
        files: files.clone(),
        commands: commands.clone(),
    };
    if selected {
        let mut omitted = setup_request();
        omitted.edits.clear();
        let committed = reservation::preview(store, omitted)?;
        assert_eq!(committed["eligible"], true);
        assert_ne!(committed["review_key"], preview["review_key"]);
        assert!(!committed.to_string().contains("selected index"));
        assert!(!committed.to_string().contains("first preview"));
        let mut alternate = setup_request();
        alternate.edits[0].source = crate::domain::EditSource::Working;
        let working = reservation::preview(store, alternate)?;
        let choice = |response: &Value, source: &str| {
            response["edit_choices"]
                .as_array()
                .unwrap()
                .iter()
                .find(|v| v["path"] == "unrelated.txt" && v["source"] == source)
                .unwrap()
                .clone()
        };
        for source in ["index", "working"] {
            let discovery = choice(&committed, source);
            assert_eq!(discovery.as_object().unwrap().len(), 10);
            assert_eq!(discovery["eligible"], true);
            assert_eq!(discovery.get("digest"), Some(&Value::Null));
            assert_eq!(
                discovery["detail"],
                "Select this version to preview the change."
            );
            let key = discovery["version_key"].as_str().unwrap();
            assert_eq!(key.len(), 64);
            assert!(key
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            let staged = choice(&preview, source);
            let alternate = choice(&working, source);
            assert_eq!(staged["version_key"], key);
            assert_eq!(alternate["version_key"], key);
            assert_eq!(alternate["digest"], staged["digest"]);
        }
        assert!(choice(&working, "working")["detail"]
            .as_str()
            .unwrap()
            .contains("-committed\n+unselected working\n"));
        fs::write(source.join("shared.txt"), "later edit\n")?;
        assert!(workflow::execute(store, &approve(&preview)).is_err());
        fs::write(source.join("shared.txt"), "selected working\n")?;
        let current = reservation::preview(store, setup_request())?;
        assert_ne!(current["review_key"], preview["review_key"]);
        preview = current;
    }
    workflow::execute(store, &approve(&preview))?;
    let task_root = paths.artifacts.join("worktrees/attempt");
    let task_base;
    {
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        reservation::queue(&tx, "task")?;
        if selected {
            let choices = preview["edit_choices"].as_array().unwrap();
            assert!(choices.iter().any(|v| v["path"] == "unrelated.txt"
                && v["source"] == "index"
                && v["detail"]
                    .as_str()
                    .is_some_and(|s| s.contains("-committed\n+selected index\n"))));
            assert!(!preview.to_string().contains("unselected working"));
            assert!(!preview.to_string().contains("private-b1-value"));
            for (version, content) in [
                ("index", "selected index\n"),
                ("working", "unselected working\n"),
            ] {
                assert!(choices.iter().any(|v| v["path"] == "unrelated.txt"
                    && v["source"] == version
                    && v["eligible"] == true
                    && v["digest"] == digest(content.as_bytes())));
            }
            for version in ["index", "working"] {
                assert!(choices.iter().any(|v| v["path"] == "large-unselected.bin"
                    && v["source"] == version
                    && v["bytes"] == 9 * 1024 * 1024
                    && v["eligible"] == true
                    && v.get("digest") == Some(&Value::Null)
                    && v["detail"] == "Select this version to preview the change."));
            }
            git(&source, &["branch", "-m", "other"])?;
            assert!(reservation::reserve(&tx, "task", &repo.head).is_err());
            git(&source, &["branch", "-m", "main"])?;
        }
        task_base = reservation::reserve(&tx, "task", &repo.head)?;
        tx.execute(
            "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,selected_checks_revision,created_at,updated_at)
            VALUES('attempt','task','context','checks',?1,1,'workspace_reserved',1,'now','now')",
            [&task_base],
        )?;
        tx.execute("INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
            policy_json,state,created_at,updated_at) VALUES('workspace','attempt',?1,?2,?3,?3,'{}','reserved','now','now')",
            params![repo.identity,task_root.to_str(),task_base])?;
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
            if combined {
                bind_combined_policy(&tx)?;
            }
            workspace::branch::reserve(&tx, "attempt", None)?;
        }
        tx.commit()?;
    }
    if selected {
        let original_index = fs::read(&index)?;
        reservation::materialize_input(
            &*store.independent_reader()?.lock()?,
            &store.compatibility_bundles,
            "attempt",
        )?;
        assert_eq!(fs::read(&index)?, original_index);
        assert_eq!(
            git(&source, &["log", "-1", "--format=%B", &task_base])?,
            round::INPUT_SUBJECT
        );
        assert_eq!(
            git(&source, &["rev-parse", &format!("{task_base}^")])?,
            repo.head
        );
    } else {
        assert_eq!(task_base, repo.head);
    }
    if cleanup {
        let lock = crate::snapshot::comparison::delivery::repository_lock(&repo.common_directory)?;
        let busy = workspace::create_detached_worktree(&repo, &task_root, &task_base).unwrap_err();
        assert!(busy.is::<workspace::BeforeAddBusy>());
        workspace::branch::unregistered(&repo, &task_root)?;
        drop(lock);
    }
    workspace::create_detached_worktree(&repo, &task_root, &task_base)?;
    let task_ref = format!("refs/heads/{}", workspace::branch::task_name("task"));
    let loose = repo.common_directory.join(&task_ref);
    if case == "round" || cleanup {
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
    if selected {
        assert_eq!(
            fs::read_to_string(task_root.join("unrelated.txt"))?,
            "selected index\n"
        );
        assert_eq!(
            fs::read_to_string(task_root.join("shared.txt"))?,
            "selected working\n"
        );
        assert!(!task_root.join("omitted.txt").exists());
        assert!(!task_root.join("large-unselected.bin").exists());
    }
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
        if !with_hook && !combined {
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
        if one_commit {
            app.reviews.freeze("attempt", "candidate")?;
            let head = workspace::head(&task_root)?;
            if case == "local-squash" {
                target_review::local_squash(app, &source, &head)?;
            } else {
                publish_accepted(&app, &source, &head, case)?;
                drop(app);
            }
            fs::remove_dir_all(temp)?;
            return Ok(());
        }
        fs::remove_file(task_root.join("unrelated.txt"))?;
        static REPLACEMENT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let replacement: &[u8] = REPLACEMENT.get_or_init(|| {
            let mut bytes = vec![0u8; 10 * 1024 * 1024];
            for (i, chunk) in bytes.chunks_exact_mut(32).enumerate() {
                chunk.copy_from_slice(&Sha256::digest(i.to_le_bytes()));
            }
            bytes
        });
        fs::write(task_root.join("existing.bin"), replacement)?;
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
        assert_eq!(workspace::head(&task_root)?, task_base);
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
        assert_eq!(workspace::head(&task_root)?, task_base);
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
        assert_eq!(git(&task_root, &["rev-parse", "HEAD^"])?, task_base);
        git(&source, &["pack-refs", "--all", "--prune"])?;
        assert!(!loose.try_exists()?);
        assert_eq!(git(&source, &["rev-parse", &task_ref])?, head);
        let second = read(&reopened)?;
        assert_eq!(second.as_object().unwrap().len(), 12);
        assert_eq!(second["state"], "retry", "{second}");
        assert_eq!(second["action"], "retry");
        assert_eq!(second["head"], task_base);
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
        assert_eq!(result["rounds"][0]["parent"], task_base);
        if selected {
            let raw:String = recovered.store.lock()?.query_row(
                "SELECT s.manifest_json FROM snapshots s JOIN local_review_rounds r ON r.snapshot_id=s.id
                 WHERE r.attempt_id='attempt' AND r.commit_oid=?1",[&head],|r|r.get(0))?;
            let saved: crate::snapshot::SnapshotManifest = serde_json::from_str(&raw)?;
            assert_eq!(saved.original_base, task_base);
            assert!(saved.baseline_snapshot_id.is_some());
            assert!(saved
                .task_changed_paths
                .iter()
                .any(|p| p == "unrelated.txt"));
            assert!(!saved.task_changed_paths.iter().any(|p| p == "shared.txt"));
        }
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
        assert_eq!(
            git(
                &task_root,
                &["--no-optional-locks", "status", "--porcelain"]
            )?,
            ""
        );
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
        // The pre-merge backup must contain the same dependency evidence
        // that recovery will compare against the permanent cleanup plan.
        if case == "cleanup" {
            recovered.store.lock()?.execute_batch(
                "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at) VALUES
                   ('dependent','project','Dependent','backlog','now','now'),
                   ('alternate','project','Alternate','backlog','now','now');
                 INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at)
                   VALUES('dependent','task','now');",
            )?;
        }
        let before_merge = publish_accepted(&recovered, &source, &head, case)?;
        assert_eq!(workspace::head(&source)?, repo.head);
        assert_eq!(fs::read(&index)?, primary);
        if cleanup {
            use workspace::cleanup::{preview, Query};
            let discard = case == "discard";
            let recovered = if discard {
                drop(recovered);
                crate::database::restore(&paths, &before_merge)?;
                crate::database::release_hold(&paths)?;
                let restored = reopen()?;
                let places = crate::scheduler::run_controls::capacity(&*restored.store.lock()?)?;
                assert_eq!(places["active"], 0);
                assert_eq!(
                    places["parked"],
                    json!([{"task_id":"task","attempt_id":"attempt"}])
                );
                restored
            } else {
                recovered
            };
            let version = recovered.store.lock()?.query_row(
                "SELECT version FROM tasks WHERE id='task'",
                [],
                |r| r.get(0),
            )?;
            if let Some((phase, archive)) = interruption {
                let (paused, resume) = recovered.store.cleanup.pause_at(phase);
                workspace::cleanup::schedule(&recovered)?;
                paused.recv_timeout(std::time::Duration::from_secs(30))?;
                if rework {
                    deferred_sibling_rework(&recovered)?;
                }
                if archive {
                    let archived = recovered.execute_human_command(&HumanCommand::Archive {
                        operation_id: Uuid::new_v4().to_string(),
                        task_id: "task".into(),
                        expected_version: version,
                    })?;
                    assert_eq!(archived.version, Some(version + 1));
                } else {
                    recovered.request_drain();
                    let status = recovered.drain_status()?;
                    assert_eq!(status["cleanup"]["jobs"]["task"], phase);
                    assert_eq!(status["quiescent"], false);
                }
                resume.send(())?;
                recovered.store.cleanup.join_scheduled()?;
                recovered.store.cleanup.finish()?;
                assert!(task_root.is_dir() && admin.is_dir());
                assert_eq!(git(&source, &["rev-parse", &task_ref])?, head);
                drop(recovered);

                let reopened = reopen()?;
                if phase == "removing" && !rework {
                    // Model a crash between publishing the plan and committing its key.
                    reopened.store.lock()?.execute(
                        "DELETE FROM workspace_cleanup WHERE task_id='task' AND state='cleanup_held'", [],
                    )?;
                    let refused = reopened
                        .execute_human_command(&delete_dependent())
                        .unwrap_err();
                    assert!(format!("{refused:#}").contains("Cleanup is still in progress"));
                }
                workspace::cleanup::startup(&reopened.store, &paths)?;
                if archive {
                    reopened.execute_human_command(&HumanCommand::Restore {
                        operation_id: Uuid::new_v4().to_string(),
                        task_id: "task".into(),
                        expected_version: version + 1,
                    })?;
                }
                let retiring = phase == "removing";
                if retiring {
                    check_retired_dependencies(&reopened)?;
                }
                let (state, has_intent): (String, bool) = reopened.store.lock()?.query_row(
                    "SELECT state,intent IS NOT NULL FROM workspace_cleanup WHERE task_id='task'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(has_intent, retiring);
                assert_eq!(
                    state,
                    if retiring {
                        "cleanup_held"
                    } else {
                        "workspace_retained"
                    }
                );
                workspace::cleanup::automatic(&reopened)?;
                assert!(task_root.is_dir() && admin.is_dir());
                assert!(reopened.store.cleanup.prepare(&repo.identity)?.is_some());
                let current = preview(
                    &reopened,
                    Query {
                        task_id: "task".into(),
                        expected_version: if archive { version + 2 } else { version },
                    },
                )?;
                if rework {
                    assert_eq!(current["actions"], json!([]));
                    assert!(reopened.store.lock()?.query_row(
                        "SELECT attempt_id='parent' AND state='running' FROM claims WHERE id='retained'",
                        [], |row| row.get::<_, bool>(0),
                    )?);
                } else if retiring {
                    assert_eq!(current["actions"], json!(["retry"]));
                    let retry = HumanCommand::CleanupWorkspace {
                        operation_id: Uuid::new_v4().to_string(),
                        task_id: "task".into(),
                        expected_version: version,
                        action: "retry".into(),
                        review_key: current["review_key"].as_str().unwrap().into(),
                    };
                    let result = reopened.execute_human_command(&retry)?;
                    assert_eq!(result.state, "workspace_cleaned");
                    assert_eq!(
                        reopened.execute_human_command(&retry)?.version,
                        result.version
                    );
                    assert!(!task_root.try_exists()? && !admin.try_exists()?);
                    reopened.execute_human_command(&delete_dependent())?;
                    workspace::cleanup::startup(&reopened.store, &paths)?;
                } else {
                    assert_eq!(current["actions"], json!(["delete"]));
                }
                drop(reopened);
                fs::remove_dir_all(temp)?;
                return Ok(());
            }
            if automatic {
                let (paused, resume) = recovered.store.cleanup.pause_at("preview");
                std::thread::scope(|scope| -> Result<()> {
                    let read = scope.spawn(|| {
                        preview(
                            &recovered,
                            Query {
                                task_id: "task".into(),
                                expected_version: version,
                            },
                        )
                    });
                    paused.recv_timeout(std::time::Duration::from_secs(30))?;
                    recovered.request_drain();
                    let draining = recovered.drain_status()?;
                    assert_eq!(draining["cleanup"]["cancel_requested"], true);
                    assert_eq!(draining["quiescent"], false);
                    resume.send(())?;
                    assert!(read.join().unwrap()?["review_key"].is_null());
                    Ok(())
                })?;
                recovered.store.cleanup.finish()?;
                assert!(task_root.is_dir() && admin.is_dir());
                assert_eq!(
                    recovered.store.lock()?.query_row(
                        "SELECT count(*) FROM workspace_cleanup",
                        [],
                        |r| r.get::<_, i64>(0)
                    )?,
                    0
                );
                drop(recovered);
                let reopened = reopen()?;
                during_cleanup(&reopened, "removing", || {
                    workspace::cleanup::schedule(&reopened)?;
                    reopened.store.cleanup.join_scheduled()
                })?;
                assert!(!task_root.try_exists()? && !admin.try_exists()?);
                assert!(reopened.store.cleanup.prepare(&repo.identity)?.is_some());
                assert_eq!(git(&source, &["rev-parse", &task_ref])?, head);
                let db = reopened.store.lock()?;
                assert!(db.query_row(
                    "SELECT state='workspace_cleaned' AND remaining_count=0 AND intent IS NOT NULL
                     FROM workspace_cleanup WHERE task_id='task'",
                    [],
                    |r| r.get::<_, bool>(0)
                )?);
                assert_eq!(
                    db.query_row("SELECT version FROM tasks WHERE id='task'", [], |r| r
                        .get::<_, i64>(0))?,
                    version + 1
                );
                drop(db);
                drop(reopened);
                let settled = reopen()?;
                settled.execute_human_command(&delete_dependent())?;
                workspace::cleanup::startup(&settled.store, &paths)?;
                let archived = settled.execute_human_command(&HumanCommand::Archive {
                    operation_id: Uuid::new_v4().to_string(),
                    task_id: "task".into(),
                    expected_version: version + 1,
                })?;
                assert_eq!(archived.version, Some(version + 2));
                workspace::cleanup::startup(&settled.store, &paths)?;
                let restored = settled.execute_human_command(&HumanCommand::Restore {
                    operation_id: Uuid::new_v4().to_string(),
                    task_id: "task".into(),
                    expected_version: version + 2,
                })?;
                assert_eq!(restored.version, Some(version + 3));
                workspace::cleanup::startup(&settled.store, &paths)?;
                assert_eq!(git(&source, &["rev-parse", &task_ref])?, head);
                assert!(!task_root.try_exists()? && !admin.try_exists()?);
                drop(settled);
                fs::remove_dir_all(temp)?;
                return Ok(());
            }
            let query = || {
                preview(
                    &recovered,
                    Query {
                        task_id: "task".into(),
                        expected_version: version,
                    },
                )
            };
            if !discard {
                fs::write(task_root.join("user-note"), "keep until confirmed")?;
                during_cleanup(&recovered, "inspecting", || {
                    workspace::cleanup::automatic(&recovered)
                })?;
                assert_eq!(
                    fs::read_to_string(task_root.join("user-note"))?,
                    "keep until confirmed"
                );
            }
            let view = if discard || settling {
                query()?
            } else {
                during_cleanup(&recovered, "preview", query)?
            };
            if discard {
                assert!(view["workspaces"][0]["unexpected"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|reason| reason
                        .as_str()
                        .is_some_and(|s| s.contains("last verified review"))));
            } else {
                assert!(view["workspaces"][0]["unexpected"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|name| name == "user-note"));
            }
            let action = if discard { "discard" } else { "delete" };
            assert_eq!(view["actions"], json!([action]), "{view}");
            assert!(!view.to_string().contains("private-b1-value"));
            let mut command = HumanCommand::CleanupWorkspace {
                operation_id: Uuid::new_v4().to_string(),
                task_id: "task".into(),
                expected_version: version,
                action: (if discard { "delete" } else { "discard" }).into(),
                review_key: view["review_key"].as_str().unwrap().into(),
            };
            assert_eq!(
                recovered.execute_human_command(&command)?.state,
                "cleanup_held"
            );
            assert!(task_root.is_dir());
            if let HumanCommand::CleanupWorkspace {
                operation_id,
                action: choice,
                ..
            } = &mut command
            {
                *operation_id = Uuid::new_v4().to_string();
                *choice = action.to_owned();
            }
            if settling {
                workspace::branch::INTERRUPT_AFTER.set("cleanup-before-plan-rewrite");
                assert!(recovered.execute_human_command(&command).is_err());
                assert_eq!(workspace::branch::INTERRUPT_AFTER.get(), "");
                assert!(!task_root.try_exists()? && !admin.try_exists()?);
                assert!(recovered.store.lock()?.query_row(
                    "SELECT c.state='cleanup_held' AND t.version=?1 AND c.intent IS NOT NULL
                     AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?2)
                     FROM tasks t JOIN workspace_cleanup c ON c.task_id=t.id WHERE t.id='task'",
                    params![version, command.operation_id()],
                    |row| row.get::<_, bool>(0),
                )?);
                if issued_hold {
                    // Retrying before startup already returned an exact hold.
                    assert_eq!(
                        recovered.execute_human_command(&command)?.state,
                        "cleanup_held"
                    );
                }
                drop(recovered);
                let (state, expected) = if issued_hold {
                    ("cleanup_held", version)
                } else if discard {
                    ("result_discarded", version + 1)
                } else {
                    ("workspace_cleaned", version + 1)
                };
                let mut first = None;
                for _ in 0..2 {
                    let app = reopen()?;
                    workspace::cleanup::startup(&app.store, &paths)?;
                    let replay = app.execute_human_command(&command)?;
                    assert_eq!(replay.state, state);
                    assert_eq!(replay.version, Some(expected));
                    assert_eq!(replay.operation_id, command.operation_id());
                    let saved = serde_json::to_value(&replay)?;
                    assert_eq!(&*first.get_or_insert_with(|| saved.clone()), &saved);
                    assert_eq!(
                        serde_json::to_value(app.execute_human_command(&command)?)?,
                        saved
                    );
                    assert!(app.store.lock()?.query_row(
                        "SELECT c.state=?1 AND t.version=?2 AND c.intent IS NOT NULL
                         AND (c.remaining_count=0)=?3 AND (t.lifecycle='cancelled')=?4
                         AND json_extract(r.result_json,'$.version')=t.version
                         AND json_extract(r.result_json,'$.state')=c.state
                         FROM tasks t JOIN workspace_cleanup c ON c.task_id=t.id
                         JOIN operation_receipts r ON r.operation_id=?5 WHERE t.id='task'",
                        params![
                            state,
                            expected,
                            !issued_hold,
                            discard && !issued_hold,
                            command.operation_id()
                        ],
                        |row| row.get::<_, bool>(0),
                    )?);
                    if issued_hold {
                        let review = preview(
                            &app,
                            Query {
                                task_id: "task".into(),
                                expected_version: version,
                            },
                        )?;
                        assert_eq!(review["actions"], json!(["retry"]));
                        assert_eq!(review["bytes"], 0);
                    }
                    assert!(!task_root.try_exists()? && !admin.try_exists()?);
                    assert_eq!(git(&source, &["rev-parse", &task_ref])?, head);
                }
                if issued_hold {
                    let app = reopen()?;
                    let review = preview(
                        &app,
                        Query {
                            task_id: "task".into(),
                            expected_version: version,
                        },
                    )?;
                    let retry = HumanCommand::CleanupWorkspace {
                        operation_id: Uuid::new_v4().to_string(),
                        task_id: "task".into(),
                        expected_version: version,
                        action: "retry".into(),
                        review_key: review["review_key"].as_str().unwrap().into(),
                    };
                    let result = app.execute_human_command(&retry)?;
                    assert_eq!(result.state, "result_discarded");
                    assert_eq!(result.version, Some(version + 1));
                    workspace::cleanup::startup(&app.store, &paths)?;
                    assert_eq!(
                        serde_json::to_value(app.execute_human_command(&command)?)?,
                        first.unwrap()
                    );
                    assert_eq!(
                        serde_json::to_value(app.execute_human_command(&retry)?)?,
                        serde_json::to_value(result)?
                    );
                    assert!(!task_root.try_exists()? && !admin.try_exists()?);
                }
                fs::remove_dir_all(temp)?;
                return Ok(());
            }
            if !discard {
                if !legacy {
                    let lock = admin.join("locked");
                    let original = fs::read(&lock)?;
                    let (ready, resume) = recovered.store.cleanup.pause_at("before-publication");
                    std::thread::scope(|scope| -> Result<()> {
                        let lock = &lock;
                        let update = scope.spawn(move || -> Result<()> {
                            ready.recv_timeout(std::time::Duration::from_secs(30))?;
                            fs::write(lock, "personal")?;
                            resume.send(())?;
                            Ok(())
                        });
                        let result = recovered.execute_human_command(&command)?;
                        update.join().unwrap()?;
                        assert_eq!(result.state, "cleanup_held");
                        Ok(())
                    })?;
                    assert_eq!(fs::read(&lock)?, b"personal");
                    assert!(task_root.join("user-note").is_file());
                    workspace::cleanup::require_live(&*recovered.store.lock()?, "task")?;
                    fs::write(&lock, original)?;
                    let renewed = query()?;
                    assert_eq!(renewed["actions"], json!(["delete"]));
                    command = HumanCommand::CleanupWorkspace {
                        operation_id: Uuid::new_v4().to_string(),
                        task_id: "task".into(),
                        expected_version: version,
                        action: "delete".into(),
                        review_key: renewed["review_key"].as_str().unwrap().into(),
                    };
                }
                workspace::branch::INTERRUPT_AFTER.set("workspace-root");
                assert_eq!(
                    during_cleanup(&recovered, "removing", || recovered
                        .execute_human_command(&command))?
                    .state,
                    "cleanup_held"
                );
                assert!(recovered.store.cleanup.prepare(&repo.identity)?.is_some());
                assert!(!task_root.try_exists()? && admin.is_dir());
                let before = fs::read(admin.join("locked")).ok();
                assert!(workspace::cleanup::protect_registrations(&recovered).is_err());
                assert_eq!(fs::read(admin.join("locked")).ok(), before);
                let archive = HumanCommand::Archive {
                    operation_id: Uuid::new_v4().to_string(),
                    task_id: "task".into(),
                    expected_version: version,
                };
                let refusal = recovered.execute_human_command(&archive).unwrap_err();
                assert!(format!("{refusal:#}").contains("Cleanup is still in progress"));
                let other = recovered.store.admission_connection()?;
                assert!(other
                    .execute("UPDATE tasks SET version=version+1 WHERE id='task'", [])
                    .is_err());
                assert_eq!(
                    other.query_row("SELECT version FROM tasks WHERE id='task'", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                    version
                );
                assert!(!other.query_row(
                    "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1)",
                    [archive.operation_id()],
                    |row| row.get::<_, bool>(0)
                )?);
                drop(other);
                workspace::cleanup::startup(&recovered.store, &paths)?;
                check_retired_dependencies(&recovered)?;
                fs::create_dir(&task_root)?;
                fs::write(task_root.join("mine"), "user copy")?;
                assert!(query()?["review_key"].is_null());
                assert_eq!(
                    recovered.execute_human_command(&command)?.state,
                    "cleanup_held"
                );
                assert_eq!(fs::read_to_string(task_root.join("mine"))?, "user copy");
                fs::rename(&task_root, temp.join("saved-user-copy"))?;
                let again = query()?;
                assert_eq!(again["actions"], json!(["retry"]), "{again}");
                command = HumanCommand::CleanupWorkspace {
                    operation_id: Uuid::new_v4().to_string(),
                    task_id: "task".into(),
                    expected_version: version,
                    action: "retry".into(),
                    review_key: again["review_key"].as_str().unwrap().into(),
                };
            }
            workspace::branch::INTERRUPT_AFTER.set("cleanup-final-gate");
            assert!(during_cleanup(
                &recovered,
                if discard { "inspecting" } else { "settling" },
                || recovered.execute_human_command(&command)
            )
            .is_err());
            assert!(!task_root.try_exists()? && !admin.try_exists()?);
            assert_eq!(query()?["bytes"], 0);
            assert!(!recovered.store.lock()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1)",
                [command.operation_id()],
                |r| r.get::<_, bool>(0)
            )?);
            if legacy {
                // A prior release could save a changed draft while removal was
                // in progress. Model that database before a fresh Store opens.
                drop(recovered);
                assert_eq!(
                    rusqlite::Connection::open(&paths.database)?.execute(
                        "UPDATE tasks SET title='Changed during removal' WHERE id='dependent'",
                        [],
                    )?,
                    1
                );
                let reopened = reopen()?;
                workspace::cleanup::startup(&reopened.store, &paths)?;
                assert!(reopened.store.lock()?.query_row(
                    "SELECT c.state='cleanup_held' AND c.intent IS NOT NULL AND t.version=?1
                       AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?2)
                     FROM workspace_cleanup c JOIN tasks t ON t.id=c.task_id WHERE t.id='task'",
                    params![version, command.operation_id()],
                    |row| row.get::<_, bool>(0),
                )?);
                assert_eq!(
                    reopened
                        .execute_human_command(&HumanCommand::AddTaskComment {
                            operation_id: Uuid::new_v4().to_string(),
                            task_id: "other-task".into(),
                            body: "Unrelated decision after recovery".into(),
                        })?
                        .state,
                    "comment_added"
                );
                drop(reopened);
                fs::remove_dir_all(temp)?;
                return Ok(());
            }
            if discard {
                // Startup reconciles the exact completed journal in this case.
                workspace::cleanup::startup(&recovered.store, &paths)?;
            } else {
                fs::create_dir(&task_root)?;
                fs::write(task_root.join("new"), "replacement")?;
                assert!(query()?["review_key"].is_null());
                assert!(recovered.execute_human_command(&command).is_err());
                assert_eq!(fs::read_to_string(task_root.join("new"))?, "replacement");
                fs::rename(&task_root, temp.join("second-user-copy"))?;
            }
            let result = recovered.execute_human_command(&command)?;
            assert_eq!(result.version, Some(version + 1));
            assert_eq!(
                recovered.execute_human_command(&command)?.version,
                result.version
            );
            assert_eq!(
                result.state,
                if discard {
                    "result_discarded"
                } else {
                    "workspace_cleaned"
                }
            );
            assert!(!task_root.try_exists()? && !admin.try_exists()?);
            assert_eq!(git(&source, &["rev-parse", &task_ref])?, head);
            drop(recovered);
            crate::database::restore(&paths, &before_merge)?;
            crate::database::release_hold(&paths)?;
            let restored = reopen()?;
            assert_eq!(
                restored.execute_human_command(&command)?.state,
                result.state
            );
            let db = restored.store.lock()?;
            assert!(!db.query_row(
                "SELECT EXISTS(SELECT 1 FROM claims WHERE state='running')",
                [],
                |r| r.get::<_, bool>(0)
            )?);
            if discard {
                assert!(journal::entries(&paths)?.is_empty());
                assert!(summaries(&db)?.is_empty());
            } else {
                let merged = journal::entries(&paths)?.pop().unwrap();
                fs::create_dir(&task_root)?;
                fs::write(task_root.join("mine"), "unrelated")?;
                assert_eq!(
                    dependencies::lesson(&db, &merged.target)?,
                    Some(Some(merged.id.clone()))
                );
                assert!(dependencies::verified(
                    &db,
                    &repo,
                    &merged.target.snapshot_id,
                    &merged.target.candidate_hash,
                    &merged.integration.unwrap().commit
                )?
                .is_some());
                assert_eq!(fs::read_to_string(task_root.join("mine"))?, "unrelated");
            }
            drop(db);
            drop(restored);
            fs::remove_dir_all(temp)?;
            return Ok(());
        }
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

fn advance_target(bare: &Path, previous: &str) -> Result<String> {
    let subject = "Advance the publication target";
    valid_message(subject)?;
    let next = git(
        bare,
        &[
            "commit-tree",
            &format!("{previous}^{{tree}}"),
            "-p",
            previous,
            "-m",
            subject,
        ],
    )?;
    assert_eq!(git(bare, &["log", "-1", "--format=%B", &next])?, subject);
    git(bare, &["update-ref", "refs/heads/main", &next, previous])?;
    Ok(next)
}

fn edit_answer(source: &Path, contents: &str, message: &str) -> Result<String> {
    fs::write(source.join("answer.txt"), contents)?;
    git(source, &["add", "answer.txt"])?;
    commit(source, message)?;
    workspace::head(source)
}

fn claim_state(db: &Connection) -> Result<String> {
    db.query_row("SELECT state FROM claims WHERE id='claim'", [], |r| {
        r.get(0)
    })
    .context("Missing retained claim")
}

fn publication_command(view: &Value, action: &str) -> Value {
    assert!(
        view["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == action),
        "{view}"
    );
    json!({"kind":"pull_request","operation_id":Uuid::new_v4().to_string(),"target":view["target"],
        "action":action,"preview":view["preview"],"title":view["title"],"body":view["body"],
        "method":view["method"],"prior":view["operation_id"],"feedback":null})
}

fn publish_combined(
    app: &Application,
    source: &Path,
    bare: &Path,
    target: &Value,
    head: &str,
) -> Result<()> {
    target_review::unchanged_publication(app, source, target, head)?;
    let answer = source.join("answer.txt");
    let newer = fs::read_to_string(&answer)?.replace("before", "after");
    let base = edit_answer(source, &newer, "Update the independent section")?;
    let main = "refs/heads/main";
    assert!(workspace::workspace_git_command(bare)?
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(["fetch", "-q"])
        .arg(source)
        .arg("main:main")
        .status()?
        .success());
    assert_eq!(git(bare, &["rev-parse", main])?, base);
    fs::write(bare.join("allow-squash"), "")?;
    let preview = || {
        request(
            app,
            "/api/delivery/preview",
            json!({"target":target,"title":"Reviewed change",
                "body":"Ready for review","method":null,"live":true}),
        )
    };
    let send = |command: &Value| request(app, "/api/delivery/command", command.clone());
    let blocked = preview()?;
    assert_eq!(blocked["state"], "blocked");
    assert!(blocked.get("creation_mode").is_none());
    let approved = target_review::approve_combination(app, &base, head, true)?;
    let report = &approved["report"];
    assert!(service::preview(
        app,
        serde_json::from_value(target.clone())?,
        service::Capability::Publish,
        &Guard::new(app, true)
    )
    .is_err());
    let branch = workspace::branch::task_name("task");
    assert!(git(bare, &["branch", "--list", &branch])?.is_empty());
    assert!(journal::entries(&app.paths)?.is_empty());
    let ready = preview()?;
    assert_eq!(ready["actions"], json!(["create"]), "{ready}");
    assert_eq!(ready["creation_mode"], "push_only");
    assert_eq!(ready["methods"], json!(["squash"]));
    assert_eq!(ready["commits"].as_array().unwrap().len(), 1);
    let expected = newer.replace("original", "task");
    assert_eq!(ready["files"][0]["hash"], digest(expected.as_bytes()));
    assert_ne!(ready["files"], ready["commits"][0]["files"]);
    let confirm = |view: &Value, action: &str, state: &str| -> Result<()> {
        let command = publication_command(view, action);
        let receipt = send(&command)?;
        assert_eq!(receipt["result"]["operation_id"], command["operation_id"]);
        assert_eq!(send(&command)?, receipt);
        let history = reconcile::verified(app)?;
        let saved = history.last().context("Missing publication")?;
        let db = app.store.lock()?;
        assert!(journal::matches_saved(&db, saved)?);
        assert!(history.iter().all(|r| r.combined == saved.combined));
        assert_eq!(saved.id, command["operation_id"]);
        assert_eq!(saved.preview, command["preview"]);
        assert_eq!(saved.state, state, "{}", saved.reason);
        assert_eq!(saved.published.as_deref(), Some(head));
        assert_eq!(saved.method.as_deref(), Some("squash"));
        assert_eq!(saved.target_head, base);
        let proof = json!(saved.combined);
        assert_eq!(proof["point"], report["checkpoint"]);
        assert_eq!(proof["approval"], report["approval_id"]);
        assert_eq!(proof["proposal"], report["proposal_id"]);
        if matches!(state, "pushed" | "open" | "merging") {
            assert_eq!(claim_state(&db)?, "running");
            assert!(!reconcile::can_record_local(&db, "task")?);
        }
        if state == "merging" {
            let identity = saved.repository_identity.as_deref().unwrap();
            journal::require_available(&db, identity, "task")?;
            assert!(journal::require_available(&db, identity, "other").is_err());
        }
        Ok(())
    };
    confirm(&ready, "create", "pushed")?;
    assert_eq!(git(bare, &["rev-parse", &branch])?, head);
    assert!(!bare.join("fixture-pr.json").exists());
    let pushed = preview()?;
    assert!(pushed.get("creation_mode").is_none());
    confirm(&pushed, "open", "open")?;
    let open = preview()?;
    assert!(open.get("creation_mode").is_none());
    assert_eq!(open["pr_head"], head);
    assert_eq!(open["actions"], json!(["merge"]));
    let stale = publication_command(&open, "merge");
    let mut feedback = stale.clone();
    feedback["action"] = json!("rework");
    feedback["feedback"] = json!("Revise the answer.");
    assert!(valid_command(&feedback));
    assert!(send(&feedback).is_err());
    let next = advance_target(bare, &base)?;
    assert!(send(&stale).is_err());
    assert_eq!(preview()?["state"], "blocked");
    assert_eq!(journal::entries(&app.paths)?.len(), 2);
    git(bare, &["update-ref", main, &base, &next])?;
    fs::write(bare.join("lose-merge-reply"), "")?;
    confirm(&preview()?, "merge", "merging")?;
    let reopened = Store::open_current_writable(&app.paths.database)?;
    reconcile::startup(&reopened, &app.paths)?;
    assert!(reconcile::require_settled(&app.paths).is_err());
    let snapshot = target["snapshot_id"].as_str().unwrap();
    assert!(!dependencies::recorded(&*reopened.lock()?, snapshot)?);
    let result = git(bare, &["rev-parse", main])?;
    assert_eq!(git(bare, &["log", "-1", "--format=%P", main])?, base);
    assert_eq!(
        git(bare, &["show", "main:answer.txt"])?,
        expected.trim_end()
    );
    let recovery = preview()?;
    assert_eq!(recovery["actions"], json!(["refresh"]), "{recovery}");
    assert!(recovery.get("creation_mode").is_none());
    let linked = fs::read(bare.join("fixture-pr.json"))?;
    fetch_main(source, bare)?;
    git(
        source,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "merge",
            "--ff-only",
            &result,
        ],
    )?;
    assert_eq!(workspace::head(source)?, result);
    let observed = preview()?;
    assert_eq!(observed["actions"], json!(["refresh"]), "{observed}");
    assert_ne!(observed["preview"], recovery["preview"]);
    let stale = publication_command(&observed, "refresh");
    let other = advance_target(source, &result)?;
    assert!(preview()?["actions"].as_array().unwrap().is_empty());
    assert!(send(&stale).is_err());
    assert_eq!(journal::entries(&app.paths)?.len(), 3);
    assert_eq!(claim_state(&*reopened.lock()?)?, "running");
    assert!(!dependencies::recorded(&*reopened.lock()?, snapshot)?);
    git(source, &["update-ref", main, &result, &other])?;
    confirm(&preview()?, "refresh", "merged")?;
    assert_eq!(journal::entries(&app.paths)?.len(), 4);
    assert_eq!(git(bare, &["rev-parse", main])?, result);
    assert_eq!(fs::read(bare.join("fixture-pr.json"))?, linked);
    reconcile::require_settled(&app.paths)?;
    assert_eq!(claim_state(&*reopened.lock()?)?, "complete");
    assert!(dependencies::recorded(&*reopened.lock()?, snapshot)?);
    assert!(dependencies::remote_recorded(&*reopened.lock()?, snapshot)?);
    let repo = workspace::inspect_for_registration(source)?;
    assert!(dependencies::verified(
        &*reopened.lock()?,
        &repo,
        snapshot,
        target["candidate_hash"].as_str().unwrap(),
        &result,
    )?
    .is_some());
    dependencies::verify_cleanup(&*reopened.lock()?, "task", &repo)?;
    let merged = preview()?;
    assert_eq!(merged["state"], "merged", "{merged}");
    assert_eq!(merged["merged_commit"], result);
    assert_eq!(merged["actions"], json!([]));
    assert!(merged.get("creation_mode").is_none());
    assert_eq!(summaries(&*app.store.lock()?)?[0]["state"], "merged");
    Ok(())
}

fn prepare_review(app: &Application, combined: bool) -> Result<(String, Value)> {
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
        if combined {
            let now = chrono::Utc::now().to_rfc3339();
            let hash: String = db.query_row(
                "SELECT candidate_hash FROM attempts WHERE id='attempt'",
                [],
                |r| r.get(0),
            )?;
            let handoff = json!({"task_id":"task","attempt_id":"attempt","candidate_hash":hash});
            db.execute(
                "UPDATE review_requests SET handoff_json=?1,handoff_hash=?2,settings_revision=1,
                 budget_spent_at=?3,created_at=?3,updated_at=?3 WHERE attempt_id='attempt'",
                params![handoff.to_string(), json_hash(&handoff)?, now],
            )?;
            db.execute(
                "UPDATE role_results SET consumed_at=?1 WHERE id='result'",
                [&now],
            )?;
            db.execute(
                "INSERT INTO role_results SELECT id,id,session_id,role_generation_id,verdict,
                 'Reviewed changes','[]',json_object('review_request_id',id,'review_kind',review_kind,
                 'candidate_hash',candidate_hash),?1,?1 FROM review_requests WHERE attempt_id='attempt'",
                [&now],
            )?;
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
    Ok((candidate_id, accepted))
}

fn prove_exit(app: &Application) -> Result<Value> {
    let db = app.store.lock()?;
    assert!(crate::workflow::end::cleanup_evidence(&db, "task").is_err());
    assert_eq!(crate::scheduler::run_controls::capacity(&db)?["active"], 1);
    db.execute(r#"INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,
        launch_config_json,executable_version,transcript_epoch,exit_json,created_at,updated_at)
        VALUES('manager-session','manager','codex','exited','finished','{}','fixture','manager-epoch',
            '{"process_group_quiescent":true}','now','now')"#, [])?;
    let boot = crate::supervisor::system_boot_identity()?;
    let anchor = json!({"pid":429496729,"process_group_id":429496729,
        "native_start_marker":"observed","boot_identity":boot});
    db.execute(
        "UPDATE sessions SET capture_state='complete',recovery_root_pid=429496729,
        recovery_process_group_id=429496729,recovery_anchor_json=?1,launch_boot_identity=?2,
        process_identity_json=json_set(?1,'$.observed_started_at','2026-01-01T00:00:00Z')",
        params![anchor.to_string(), boot],
    )?;
    db.execute("INSERT INTO session_processes SELECT id,429496729,'observed',429496729,1,'now' FROM sessions",[])?;
    let evidence = json!({"capture_incomplete":false,"descendants_remained_after_kill":false,
        "tracked_processes":1,"process_group_id":429496729,
        "observed_stop":{"pid":429496729,"check_id":"run","native_start_marker":"observed",
            "members_quiet":true,"reaped":true},
        "capture_settlement":{"source":"retained_output_eof","check_id":"run","stdout_eof":true,
            "stderr_eof":true,"launch_boot_identity":boot,"observed_at":"2026-01-01T00:00:00Z"}});
    db.execute(
        "UPDATE check_runs SET recovery_root_pid=429496729,recovery_process_group_id=429496729,
        recovery_anchor_json=?1,launch_boot_identity=?2,evidence_json=?3 WHERE id='run'",
        params![anchor.to_string(), boot, evidence.to_string()],
    )?;
    db.execute("INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
        VALUES('run',429496729,'observed',429496729,1,'now')",[])?;
    crate::workflow::end::cleanup_evidence(&db, "task")?;
    drop(db);
    crate::scheduler::run_controls::refresh_places(&app.store)?;
    let capacity = crate::scheduler::run_controls::capacity(&*app.store.lock()?)?;
    assert_eq!(capacity["active"], 0);
    assert_eq!(
        capacity["parked"],
        json!([{"task_id":"task","attempt_id":"attempt"}])
    );
    Ok(capacity)
}

fn publish_accepted(app: &Application, source: &Path, head: &str, case: &str) -> Result<PathBuf> {
    let bare = app.paths.artifacts.join("publication-fixture.git");
    let branch = workspace::branch::task_name("task");
    let remote_head = || {
        git(
            &bare,
            &["branch", "--list", &branch, "--format=%(objectname)"],
        )
    };
    let (candidate_id, accepted) = prepare_review(app, case == "combined")?;
    let accept = || -> Result<()> {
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
        Ok(())
    };
    if case == "discard" {
        // A sealed candidate may lack a deletion inventory even after all actors exit.
        assert_eq!(
            app.store.lock()?.execute(
                "DELETE FROM cleanup_baselines WHERE attempt_id='attempt'",
                []
            )?,
            1
        );
        app.store.lock()?.execute(
            "UPDATE tasks SET lifecycle='awaiting_review' WHERE id='task'",
            [],
        )?;
    } else {
        accept()?;
    }
    if matches!(case, "cleanup" | "discard") {
        let capacity = prove_exit(app)?;
        if case == "discard" {
            accept()?;
            let db = app.store.lock()?;
            let identity: String = db.query_row(
                "SELECT repository_identity FROM claims WHERE id='claim'",
                [],
                |r| r.get(0),
            )?;
            journal::require_available(&db, &identity, "task")?;
            assert_eq!(
                crate::scheduler::run_controls::capacity(&db)?["parked"],
                capacity["parked"]
            );
        }
    }
    let local = summaries(&*app.store.lock()?)?;
    assert_eq!(local[0]["state"], "local");
    let backup = crate::database::backup(&app.paths, Some(&source.with_file_name("backups")))?;
    let before_merge = PathBuf::from(
        backup["backup"]
            .as_str()
            .context("Missing accepted backup")?,
    );
    if case == "discard" {
        return Ok(before_merge);
    }
    if matches!(case, "round" | "input" | "portable" | "combined") {
        // Keep the backup's unresolved actors, then prove exit before publishing.
        prove_exit(app)?;
    }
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
    let guard = Guard::new(app, true);
    if case == "combined" {
        publish_combined(app, source, &bare, target, head)?;
        return Ok(before_merge);
    }
    if case == "portable" {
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
            (Push, false),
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
            assert!(review.get("creation_mode").is_none());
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
            if action == Push && !permit {
                let mut db = app.store.lock()?;
                let tx = db.transaction()?;
                tx.execute("INSERT INTO workspace_cleanup VALUES('task','cleanup_held','pending',1,NULL,'intent')", [])?;
                assert!(reservation.admission()(&tx, &guard).is_err());
                tx.rollback()?;
            }
            let link = reservation.admission()(&*app.store.lock()?, &guard)?;
            if action == Push && !permit {
                let check = app.record_uncertain_delivery(&link)?;
                assert!(app.require_delivery_available("task").is_err());
                let backup =
                    crate::database::backup(&app.paths, Some(&source.with_file_name("backups")));
                assert!(backup.unwrap_err().to_string().contains("Mobile access"));
                assert!(
                    reconcile::cleanup_binding(&*app.store.lock()?, &app.paths, "task").is_err()
                );
                let denied = Guard::new(app, false);
                assert_eq!(reservation.execute(app, &denied)?, Outcome::Refused);
                assert_eq!(denied.handoffs.get(), 1);
                assert!(crate::snapshot::comparison::delivery::RELEASE_ON_CONTENTION
                    .take()
                    .is_none());
                assert_eq!(service::recover(app, &link, true)?, Outcome::Refused);
                assert!(remote_head()?.is_empty());
                assert!(journal::entries(&app.paths)?
                    .last()
                    .unwrap()
                    .proven_unpublished());
                assert!(
                    reconcile::cleanup_binding(&*app.store.lock()?, &app.paths, "task").is_err()
                );
                assert_eq!(check()?[0]["state"], "refused");
                assert!(!reconcile::cleanup_binding(&*app.store.lock()?, &app.paths, "task")?.1);
                assert!(service::reserve(app, stale, Uuid::new_v4()).is_err());

                // A Mac save during the next phone inventory must succeed and invalidate that review.
                let mut competing = journal::entries(&app.paths)?.pop().unwrap();
                competing.prior = Some(competing.id.clone());
                competing.id = Uuid::new_v4().to_string();
                competing.request = json_hash(&competing.id)?;
                competing.sequence += 1;
                competing.progress.clear();
                guard.during_inventory.set(Some(competing));
                let stale = service::preview(app, selected.clone(), capability, &guard)?;
                assert!(service::reserve(app, stale, Uuid::new_v4()).is_err());
                continue;
            }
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
                let pending = journal::entries(&app.paths)?.pop().unwrap();
                let identity = pending.repository_identity.as_deref().unwrap();
                let db = app.store.admission_connection()?;
                journal::require_available(&db, identity, "task")?;
                assert!(journal::require_available(&db, identity, "other").is_err());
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
                let advanced = advance_target(&bare, &base)?;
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
                    let readback = app.record_uncertain_delivery(&linked)?;
                    assert_eq!(service::recover(app, &linked, true)?, Outcome::Unknown);
                    assert!(reconcile::require_settled(&app.paths).is_err());
                    {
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
                    assert_eq!(
                        readback()?[0]["state"],
                        if action == "merge" {
                            "refused"
                        } else {
                            "applied"
                        }
                    );
                    reconcile::require_settled(&app.paths)?;
                    next.published = Some(base.clone());
                    assert_eq!(linked.refresh_outcome(&pending, &next)?, Outcome::Unknown);
                    if action == "open" {
                        identified_open = Some((linked, pending));
                    }
                }
                fs::write(bare.join("fixture-pr.json"), &saved_pr)?;
            } else {
                assert_eq!(
                    reservation.execute(app, &Guard::new(app, permit))?,
                    expected
                );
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
    if case == "input" {
        use crate::snapshot::comparison::{self, View};
        let input = git(source, &["rev-parse", &format!("{head}^")])?;
        let mut query: Request = serde_json::from_value(target.clone())?;
        query.project_id = None;
        let list = comparison::read(
            &app.store,
            &app.paths.artifacts,
            query.clone(),
            View::Comparison,
        )?;
        assert_eq!(list["baseline"], input);
        let files = list["files"].as_array().context("Missing worker changes")?;
        assert!(!files.iter().any(|file| file["path"] == "shared.txt"));
        let deleted = files
            .iter()
            .find(|file| file["path"] == "unrelated.txt")
            .context("Missing deletion of selected input")?;
        assert_eq!(deleted["status"], "deleted");
        query.index = Some(serde_json::from_value(deleted["index"].clone())?);
        let detail = comparison::read(&app.store, &app.paths.artifacts, query, View::Comparison)?;
        assert_eq!(detail["baseline"], input);
        assert_eq!(
            detail["content"],
            json!({"kind":"text","before":"selected index\n","after":""})
        );
    }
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
    if case == "input" {
        let missing = request(app, preview_path, read_query.clone())?;
        assert_eq!(missing["state"], "blocked");
        assert!(missing["reason"]
            .as_str()
            .unwrap()
            .contains("remote target"));
        assert!(remote_head()?.is_empty());
        let parent = git(&bare, &["rev-parse", "main"])?;
        git(&bare, &["read-tree", &parent])?;
        let file = bare.join("independent");
        for (path, text) in [
            ("unrelated.txt", "selected index\n"),
            ("shared.txt", "selected working\n"),
        ] {
            fs::write(&file, text)?;
            let blob = git(&bare, &["hash-object", "-w", file.to_str().unwrap()])?;
            git(
                &bare,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    "100644",
                    &blob,
                    path,
                ],
            )?;
        }
        let tree = git(&bare, &["write-tree"])?;
        let subject = "Commit the selected versions independently";
        valid_message(subject)?;
        let equivalent = git(&bare, &["commit-tree", &tree, "-p", &parent, "-m", subject])?;
        assert_eq!(
            git(&bare, &["log", "-1", "--format=%B", &equivalent])?,
            subject
        );
        git(
            &bare,
            &["update-ref", "refs/heads/main", &equivalent, &parent],
        )?;
    }
    let raw_preview = request(app, preview_path, read_query.clone())?;
    if raw_preview["state"] == "blocked" {
        pull::preview(app, &serde_json::from_value(read_query.clone())?)
            .context("Inspect synthetic accepted publication preview")?;
    }
    assert_eq!(raw_preview["actions"], json!(["create"]), "{raw_preview}");
    assert_eq!(raw_preview["creation_mode"], "push_and_open");
    let worker = usize::from(case == "input");
    assert_eq!(raw_preview["commits"][worker]["commit"], head);
    assert_eq!(
        raw_preview["commits"][worker]["files"],
        raw_preview["files"]
    );
    if case == "input" {
        let input = &raw_preview["selected_input"];
        assert_eq!(raw_preview["commits"][0]["commit"], input["commit"]);
        assert_eq!(input["files"].as_array().unwrap().len(), 2);
        let delta = raw_preview["files"].as_array().unwrap();
        assert!(!delta.iter().any(|f| f["path"] == "shared.txt"));
        assert!(delta
            .iter()
            .any(|f| f["path"] == "unrelated.txt" && f["status"] == "deleted"));
    }
    assert!(raw_preview["files"].as_array().unwrap().iter().any(|file| {
        file["path"] == "existing.bin"
            && file["binary"] == true
            && file["bytes"] == crate::snapshot::FILE_LIMIT
    }));
    assert!(!raw_preview.to_string().contains("private-b1-value"));
    let mut command = publication_command(&raw_preview, "create");
    if case == "input" {
        assert!(request(app, command_path, command.clone()).is_err());
        assert!(remote_head()?.is_empty() && journal::entries(&app.paths)?.is_empty());
        command["allow_input"] = json!(true);
    }
    let mut changed = command.clone();
    changed["title"] = json!("Different text");
    assert!(request(app, command_path, changed).is_err());
    assert!(remote_head()?.is_empty() && !bare.join("fixture-pr.json").exists());
    if case == "cleanup" {
        let db = app.store.lock()?;
        db.execute("UPDATE claims SET state='unknown' WHERE id='claim'", [])?;
        drop(db);
        assert!(request(app, command_path, command.clone()).is_err());
        assert!(remote_head()?.is_empty() && journal::entries(&app.paths)?.is_empty());
        app.store
            .lock()?
            .execute("UPDATE claims SET state='running' WHERE id='claim'", [])?;
        crate::scheduler::run_controls::refresh_places(&app.store)?;
    }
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
    assert!(after_live.get("creation_mode").is_none());
    assert_eq!(after_live["pr_head"], head, "{after_live}");
    assert_eq!(after_live["title"], command["title"]);
    assert_eq!(after_live["body"], command["body"]);
    assert_eq!(after_live["actions"], json!(["merge", "rework"]));
    if case == "cleanup" {
        crate::service::reset_tests::assert_retained_review(app, true)?;
        app.store
            .lock()?
            .execute("UPDATE claims SET state='unknown' WHERE id='claim'", [])?;
        crate::service::reset_tests::assert_retained_review(app, false)?;
        app.store
            .lock()?
            .execute("UPDATE claims SET state='running' WHERE id='claim'", [])?;
        crate::scheduler::run_controls::refresh_places(&app.store)?;
    }
    {
        let opened = journal::entries(&app.paths)?.pop().unwrap();
        let mut rework = opened.clone();
        rework.id = Uuid::new_v4().to_string();
        rework.action = "rework".into();
        let mut db = app.store.lock()?;
        let tx = db.transaction()?;
        let target: Request = serde_json::from_value(target.clone())?;
        assert!(dependencies::lesson(&tx, &target)?.is_none());
        let feedback = "Keep the new file and revise the answer.";
        if case == "cleanup" {
            let identity = rework.repository_identity.as_deref().unwrap();
            journal::require_available(&tx, identity, "task")?;
            tx.execute_batch("SAVEPOINT conflicting_work")?;
            tx.execute(
                "UPDATE workspace_setup_runs SET state='preparing' WHERE workspace_id='workspace'",
                [],
            )?;
            assert!(journal::require_available(&tx, identity, "task").is_err());
            tx.execute_batch("ROLLBACK TO conflicting_work")?;
            tx.execute("INSERT INTO chats(id,epoch,title,folder,folder_key,repository_identity,boot,state,reason)
                VALUES('chat','epoch','Task','/alias','folder',?1,'boot','held','Check chat')", [identity])?;
            assert!(journal::require_available(&tx, identity, "task").is_err());
            tx.execute_batch("ROLLBACK TO conflicting_work; RELEASE conflicting_work")?;
            tx.execute_batch("SAVEPOINT pending_merge")?;
            let mut pending = rework.clone();
            pending.id = Uuid::new_v4().to_string();
            pending.sequence += 1;
            pending.action = "merge".into();
            pending.state = "merging".into();
            reconcile::write(&tx, &pending)?;
            assert!(crate::scheduler::run_controls::reacquire(&tx, "attempt").is_err());
            assert!(workspace::branch::before_materialization(&tx, "attempt").is_err());
            assert!(tx
                .execute(
                    "UPDATE check_runs SET status='launch_reserved' WHERE id='run'",
                    []
                )
                .is_err());
            assert!(tx
                .execute(
                    "INSERT INTO freeze_intents(id,attempt_id,kind,state,created_at,updated_at)
                VALUES('competing','attempt','candidate','reserved','now','now')",
                    []
                )
                .unwrap_err()
                .to_string()
                .contains("pending publication"));
            assert!(tx.execute("INSERT OR REPLACE INTO workspace_setup_runs VALUES('workspace','preparing','{}')", [])
                .unwrap_err().to_string().contains("pending publication"));
            assert!(workflow::publication_rework(
                &app.store, &tx, &target, &rework.id, "request", feedback
            )
            .is_err());
            tx.execute_batch("ROLLBACK TO pending_merge; RELEASE pending_merge")?;
            for id in ["busy-one", "busy-two"] {
                tx.execute("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                    VALUES(?1,?1,'/synthetic/'||?1,?1,'base','now','now')", [id])?;
                tx.execute(
                    "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                    VALUES(?1,?1,?1,'in_progress','now','now')",
                    [id],
                )?;
                tx.execute("INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                    VALUES(?1,?1,?1,'implementation','base',1,'running','now','now')",[id])?;
                tx.execute("INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                    VALUES(?1,?1,?1,?1,'running','now','now')",[id])?;
            }
        }
        workflow::publication_rework(&app.store, &tx, &target, &rework.id, "request", feedback)?;
        assert!(reconcile::staged_rework(&tx, &rework)?);
        assert!(tx.query_row("SELECT EXISTS(SELECT 1 FROM rework_intents i JOIN attempts a ON a.id=i.new_attempt_id
            JOIN tasks t ON t.id=a.task_id JOIN claims c ON c.attempt_id=i.parent_attempt_id
            WHERE i.parent_attempt_id='attempt' AND i.snapshot_id=?1 AND i.feedback=?2 AND i.state='paused'
            AND a.status='held' AND t.attention='paused' AND c.state='running')",
            params![target.snapshot_id,feedback],|row|row.get::<_,bool>(0))?);
        if case == "cleanup" {
            use crate::scheduler::run_controls::{capacity, reacquire, wait_reason};
            assert!(wait_reason(&tx, "task")?.unwrap().contains("global"));
            assert!(tx
                .execute(
                    "UPDATE sessions SET status='launch_reserved' WHERE id='session'",
                    []
                )
                .unwrap_err()
                .to_string()
                .contains("global active-work limit"));
            assert!(reacquire(&tx, "attempt").is_err());
            assert_eq!(capacity(&tx)?["parked"][0]["attempt_id"], "attempt");
            tx.execute("UPDATE claims SET state='released' WHERE id='busy-one'", [])?;
            assert!(wait_reason(&tx, "task")?.is_none());
            reacquire(&tx, "attempt")?;
            assert_eq!(capacity(&tx)?["active"], 2);
            assert_eq!(capacity(&tx)?["parked"], json!([]));
            let mut failed = rework.clone();
            failed.id = Uuid::new_v4().to_string();
            failed.prior = Some(opened.id.clone());
            failed.sequence += 1;
            failed.state = "failed".into();
            failed.target_head = "e".repeat(40);
            let mut retry = rework.clone();
            retry.prior = Some(failed.id.clone());
            retry.sequence += 2;
            retry.state = "rework".into();
            tx.execute_batch("SAVEPOINT retries")?;
            reconcile::write(&tx, &failed)?;
            reconcile::write(&tx, &retry)?;
            let original = settled_rework(&tx, "task", &retry.id)?;
            assert!(original.is_some());
            for (id, change, eligible) in [
                (&failed.id, r#"{"text_hash":"changed"}"#, true),
                (&failed.id, r#"{"action":"merge"}"#, true),
                (&failed.id, r#"{"action":"merge","state":"queued"}"#, false),
                (&opened.id, r#"{"action":"rework"}"#, false),
            ] {
                tx.execute_batch("SAVEPOINT changed")?;
                tx.execute(
                    "UPDATE operation_receipts SET result_json=json_patch(result_json,?2)
                     WHERE operation_id=?1",
                    params![id, change],
                )?;
                let current = settled_rework(&tx, "task", &retry.id)?;
                assert_eq!(current.is_some(), eligible, "{change}");
                assert_ne!(current, original, "{change}");
                tx.execute_batch("ROLLBACK TO changed; RELEASE changed")?;
            }
            tx.execute_batch("ROLLBACK TO retries; RELEASE retries")?;
            target::checkpoint::tests::published_rework(&tx, opened, rework.clone())?;
        }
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
    let advanced = advance_target(&bare, previous)?;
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
    let mut merge_preview = request(app, preview_path, merge_query.clone())?;
    assert_eq!(after_live["target_head"], previous);
    assert_eq!(merge_preview["target_head"], advanced);
    assert_ne!(merge_preview["preview"], after_live["preview"]);
    assert_eq!(
        merge_preview["actions"],
        json!(["merge", "rework"]),
        "{merge_preview}"
    );
    if case == "round" {
        fs::write(bare.join("refuse-merge"), "")?;
        let merge = publication_command(&merge_preview, "merge");
        request(app, command_path, merge)?;
        fs::remove_file(bare.join("refuse-merge"))?;
        fs::write(&saved, serde_json::to_vec(&original_pr)?)?;
        assert_eq!(journal::entries(&app.paths)?[1].state, "failed");
        let refused = request(app, preview_path, merge_query.clone())?;
        let mut rework = publication_command(&refused, "rework");
        rework["feedback"] = json!("Revise the answer.");
        app.store.lock()?.execute_batch(
            "CREATE TEMP TRIGGER stop_staging BEFORE INSERT ON main.rework_intents
             BEGIN SELECT RAISE(ABORT,'Stopped before staging'); END",
        )?;
        let stopped = request(app, command_path, rework).unwrap_err();
        assert!(format!("{stopped:#}").contains("Stopped before staging"));
        app.store
            .lock()?
            .execute_batch("DROP TRIGGER temp.stop_staging")?;
        let entries = journal::entries(&app.paths)?;
        assert_eq!((entries.len(), entries[1].state.as_str()), (2, "open"));
        merge_preview = request(app, preview_path, merge_query.clone())?;
    }
    let merge_command = publication_command(&merge_preview, "merge");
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
    assert!(json!(record).get("combined").is_none());
    assert!(journal::matches_saved(&*app.store.lock()?, &record)?);
    let proof = record.integration.as_ref().unwrap();
    assert_eq!(proof.parent, advanced);
    assert!(dependencies::integrated(&repo, proof, &repo.head).is_err());
    fetch_main(source, &bare)?;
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

fn fetch_main(source: &Path, bare: &Path) -> Result<()> {
    assert!(workspace::workspace_git_command(source)?
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args(["fetch", "--no-write-fetch-head", "--no-tags"])
        .arg(bare)
        .arg("refs/heads/main")
        .status()?
        .success());
    Ok(())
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

struct Guard<'a> {
    app: &'a Application,
    permit: bool,
    during_inventory: std::cell::Cell<Option<journal::Record>>,
    handoffs: std::cell::Cell<usize>,
}

impl<'a> Guard<'a> {
    fn new(app: &'a Application, permit: bool) -> Self {
        Self {
            app,
            permit,
            during_inventory: Default::default(),
            handoffs: Default::default(),
        }
    }
}

impl service::Policy for Guard<'_> {
    fn allowed(&self) -> bool {
        true
    }
    fn visible_path(&self, _: &str) -> bool {
        if let Some(mut record) = self.during_inventory.take() {
            record
                .save(self.app, "failed", "Stopped before sending.")
                .unwrap();
        }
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
        let journal_lock = acquire(&self.app.paths.artifacts)?;
        let entries = journal::entries(&self.app.paths)?;
        let intent = entries.last().context("Missing launch intent.")?;
        assert!(intent.pending());
        assert_eq!(
            self.app
                .delivery_runner
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .view["operation_id"],
            intent.id
        );
        let common = intent
            .repository_identity
            .as_deref()
            .and_then(|s| s.strip_prefix("git:"))
            .unwrap();
        assert!(crate::snapshot::comparison::delivery::repository_lock(Path::new(common)).is_err());
        self.handoffs.set(self.handoffs.get() + 1);
        if !self.permit && intent.state == "pushing" {
            assert!(acquire(&self.app.paths.artifacts).is_err());
            crate::snapshot::comparison::delivery::RELEASE_ON_CONTENTION.set(Some(journal_lock));
            bail!("Revoked.");
        }
        drop(journal_lock);
        ensure!(self.permit, "Revoked.");
        launch(&*self.app.store.lock()?)
    }
}
