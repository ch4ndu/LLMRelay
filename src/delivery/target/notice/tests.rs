use super::*;
use crate::delivery::Scratch;
use std::fs;
use uuid::Uuid;

#[test]
fn loose_ref_overrides_packed_and_invalid_data_never_falls_back() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("notice-{}", Uuid::new_v4()));
    fs::create_dir(&dir)?;
    let common = Scratch(dir.canonicalize()?);
    let read = || observe(&common.0, "release/main");
    let first = "1".repeat(40);
    let next = "2".repeat(40);
    assert_eq!(read()?, Observation::Absent);
    fs::write(
        common.0.join("packed-refs"),
        format!("# pack-refs with: sorted\n{first} refs/heads/release/main\n"),
    )?;
    assert_eq!(read()?, Observation::Commit(first));
    fs::create_dir_all(common.0.join("refs/heads/release"))?;
    let path = common.0.join("refs/heads/release/main");
    fs::write(&path, format!("{next}\n"))?;
    assert_eq!(read()?, Observation::Commit(next));
    fs::write(&path, "ref: refs/heads/other\n")?;
    assert!(read().is_err());
    fs::remove_file(&path)?;
    std::os::unix::fs::symlink(common.0.join("packed-refs"), path)?;
    assert!(read().is_err());
    assert!(observe(&common.0, "../main").is_err());
    Ok(())
}

#[test]
fn identity_requires_two_exact_direct_commits() -> Result<()> {
    let local = "refs/heads/main";
    let head = "refs/heads/task";
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    let target = format!("{local}\0{a}\0commit\0\n");
    let task = format!("{head}\0{b}\0commit\0\n");
    let pair = format!("{task}{target}");
    assert_eq!(exact_pair(&pair, local, head)?, (a, b));
    for invalid in [
        target.clone(),
        format!("{pair}{target}"),
        pair.replace("commit", "tag"),
        pair.replace("commit\0\n", "commit\0refs/heads/other\n"),
        pair.replace("main", "main/next"),
    ] {
        assert!(exact_pair(&invalid, local, head).is_err());
    }
    Ok(())
}

#[test]
fn movement_supersedes_history_without_hiding_pending_work() {
    let mut row = Binding {
        task_id: "task".into(),
        version: 1,
        attempt: Some("attempt".into()),
        head: Some("1".repeat(40)),
        pending: None,
        compared: None,
        history: false,
        held: false,
        child: None,
        parent: None,
        replacement: None,
    };
    let base = Some("base");
    assert_eq!(row.state(base, base, false), None);
    assert_eq!(row.state(base, None, false), Some(State::Unavailable));
    row.history = true;
    row.compared = Some("prior".into());
    assert_eq!(row.state(base, Some("prior"), true), Some(State::Held));
    row.held = true;
    assert_eq!(row.state(base, Some("prior"), false), Some(State::Held));
    row.child = Some("child".into());
    assert_eq!(row.state(base, Some("prior"), true), Some(State::Linked));
    assert_eq!(row.state(base, Some("next"), true), Some(State::Changed));
    row.pending = Some("pending".into());
    assert_eq!(row.state(base, Some("next"), true), Some(State::Checking));
    row.pending = Some("uncertain".into());
    assert_eq!(row.state(base, Some("next"), true), Some(State::Held));
    row.pending = None;
    row.child = None;
    row.attempt = None;
    row.parent = Some("parent".into());
    assert_eq!(row.state(None, None, false), Some(State::Successor));
}

#[test]
fn desktop_observes_single_agent_target_movement_without_a_task_update() -> Result<()> {
    use crate::server::web_operation_tests::{server_test_application, server_test_repository};
    use crate::workspace::{self, reservation, setup};
    use rusqlite::params;

    let (root, app, _, _) = server_test_application();
    let scratch = Scratch(root.canonicalize()?);
    let repo = server_test_repository(&scratch.0, 1);
    let worktrees = scratch.0.join("artifacts/worktrees");
    fs::create_dir_all(&worktrees)?;
    let task_root = worktrees.join("attempt");
    let registration = branch::registration_input(&repo)?;
    let policy = serde_json::json!({
        "workspace_mode": "isolated_worktree",
        "workspace_ownership": "owned_worktree"
    });
    let now = "2026-01-01T00:00:00Z";
    {
        let mut connection = app.store.lock()?;
        let db = connection.transaction()?;
        let (definition, hash) = crate::workflow::ensure_single_agent_definition(&db, now)?;
        db.execute(
            "INSERT INTO task_workflow_selections(task_id,family,definition_id,selection_revision,
                 selection_hash,admission_state,admitted_task_version,created_at,updated_at)
             VALUES('task','single_agent',?1,1,'selection','admitted',1,?2,?2)",
            params![definition, now],
        )?;
        db.execute(
            "UPDATE projects SET repository_path=?1,repository_identity=?2,base_revision=?3
             WHERE id='project'",
            params![repo.root.to_str(), repo.identity, repo.head],
        )?;
        db.execute(
            "UPDATE attempts SET base_revision=?1,phase='agent_execution',status='workspace_reserved',
                 workflow_version=?2,workflow_hash=?3,legacy_migration_required=0 WHERE id='attempt'",
            params![repo.head, definition, hash],
        )?;
        branch::register(&db, "project", registration)?;
        branch::record(&db, "task", "main", &repo.head)?;
        assert_eq!(reservation::queue(&db, "task")?.as_deref(), Some("main"));
        assert_eq!(reservation::reserve(&db, "task", &repo.head)?, repo.head);
        db.execute(
            "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,
                 worktree_head,policy_json,state,created_at,updated_at)
             VALUES('workspace','attempt',?1,?2,?3,?3,?4,'reserved',?5,?5)",
            params![
                repo.identity,
                task_root.to_str(),
                repo.head,
                policy.to_string(),
                now
            ],
        )?;
        branch::reserve(&db, "attempt", None)?;
        assert!(!crate::workflow::task_allows_parallel(&db, "task")?);
        db.execute(
            "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
             VALUES('claim','task','attempt',?1,'reserved',?2,?2)",
            params![repo.identity, now],
        )
        .context("Reserve the Run alone claim")?;
        db.commit()?;
    }
    workspace::create_detached_worktree(&repo, &task_root, &repo.head)
        .context("Create the isolated task worktree")?;
    branch::stage(&app.store, "attempt", true).context("Attach the reserved task branch")?;
    setup::prepare(&app.store, "attempt").context("Prepare the reviewed workspace")?;
    let binding = setup::ready_binding(&app.store, "attempt")?
        .context("Missing prepared workspace binding")?;
    {
        let mut connection = app.store.lock()?;
        let db = connection.transaction()?;
        crate::workflow::validate_workspace_checkout(&db, "task", &policy)?;
        assert_eq!(reservation::setup_binding(&db, "attempt")?, Some(binding));
        assert!(crate::workflow::task_access::dispatch_allowed_in(
            &db,
            &app.store.compatibility_bundles,
            "attempt"
        )?);
        for transition in [
            "UPDATE workspaces SET state='ready' WHERE id='workspace' AND state='reserved'",
            "UPDATE claims SET state='running' WHERE id='claim' AND state='reserved'",
            "UPDATE attempts SET status='running' WHERE id='attempt' AND status='workspace_reserved'",
        ] {
            assert_eq!(db.execute(transition, []).context(transition)?, 1);
        }
        db.commit()?;
    }
    let read = || -> Result<_> {
        let mut attention = serde_json::to_value(app.desktop_snapshot()?)?;
        let state = crate::server::desktop::desktop_state(&app, Ok(()))?;
        assert_eq!(attention["state"], "complete");
        assert_eq!(attention["revision"], state["revision"]);
        assert_eq!(attention["incarnation"], state["incarnation"]);
        let observation = attention
            .as_object_mut()
            .and_then(|reply| reply.remove("target_observation"))
            .context("Missing native target observation")?;
        assert!(observation.as_str().is_some_and(super::super::model::hash));
        assert_eq!(observation, state["target_observation"]);
        Ok((state, attention))
    };
    let (before, baseline) = read().context("Read desktop state before target movement")?;
    let legacy: crate::domain::DesktopSnapshot = serde_json::from_value(baseline.clone())?;
    assert_eq!(serde_json::to_value(legacy)?, baseline);
    assert_eq!(before["tasks"][0]["workflow"]["family"], "single_agent");
    assert_eq!(before["workspace_plans"][0]["task_head"], repo.head);
    assert!(before.get("target_notices").is_none());
    let git = |args: &[&str]| -> Result<String> {
        let output = reservation::bounded_status(
            workspace::workspace_git_command(&repo.root)?.args(args),
            4096,
        )?;
        ensure!(output.status.success(), "Fixture Git command failed");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    let message = "Advance target";
    assert!(!message.contains(['\n', '\r', ':']));
    git(&[
        "-c",
        "user.useConfigOnly=true",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-qm",
        message,
    ])?;
    assert_eq!(git(&["log", "-1", "--format=%B"])?, message);
    let (state, attention) = read().context("Read desktop state after target movement")?;
    assert_eq!(attention, baseline);
    assert_ne!(state["target_observation"], before["target_observation"]);
    let notice = &state["target_notices"][0];
    assert_eq!(notice["state"], "changed");
    assert_eq!(notice["task_id"], "task");
    assert_eq!(notice["task_version"], 1);
    assert_eq!(notice["attempt_id"], "attempt");
    assert_eq!(notice["base"], repo.head);
    assert_eq!(notice["head"], repo.head);
    let advanced = git(&["rev-parse", "HEAD"])?;
    assert_eq!(notice["local"], advanced);
    git(&["update-ref", "refs/heads/main", &repo.head, &advanced])?;
    let (restored, attention) = read().context("Read desktop state after restoring the target")?;
    assert_eq!(attention, baseline);
    assert_eq!(restored["target_observation"], before["target_observation"]);
    assert!(restored.get("target_notices").is_none());
    assert_eq!(
        workspace::inspect_for_registration(&task_root)?.head,
        repo.head
    );
    drop(app);
    Ok(())
}
