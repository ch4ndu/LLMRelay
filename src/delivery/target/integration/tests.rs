use super::*;
use crate::delivery::target::model::Change;

#[test]
fn available_repository_does_not_authorize_unlinked_setup_recovery() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    db.execute_batch(include_str!("../../../workflow/progression.sql"))?;
    let point = crate::delivery::target::tests::checkpoint();
    let comparison = Comparison {
        task_changes: vec![],
        target_changes: vec![],
        affected_inputs: vec![],
        original: vec![],
        combined: Combination::Conflict { paths: vec![] },
    };
    let request = crate::delivery::target::materialize::Request {
        point: &point,
        comparison: &comparison,
        steps: &[],
        tree: "",
        task_id: "child",
        attempt_id: "next",
        link_id: "missing",
        workspace_id: "workspace",
        workspace_generation: "generation",
        branch_generation: "branch",
        setup_binding: "setup",
    };
    journal::require_available(&db, "repo", request.task_id)?;
    let error = remote::recovery_project(&db, &request).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::QueryReturnedNoRows)
    ));
    Ok(())
}

#[test]
fn replacement_read_rechecks_github_refs_and_respects_cancellation() -> Result<()> {
    use crate::server::web_operation_tests::server_test_repository;
    use crate::snapshot::gitlink_tests::git;

    let (root, _cleanup) = crate::checks::temp_root("replacement-read");
    std::fs::create_dir(&root)?;
    let paths = crate::config::InstancePaths::for_workspace_review(&root.canonicalize()?)?;
    std::fs::create_dir(&paths.artifacts)?;
    let repo = server_test_repository(&paths.root, 1);
    let bare = paths.artifacts.join("publication-fixture.git");
    git(
        &repo.root,
        &[
            "clone",
            "--local",
            "--bare",
            "-q",
            ".",
            bare.to_str().unwrap(),
        ],
    );
    let name = "Owner/Project";
    let client = Transport::new(&repo, &paths, name)?;
    let policy = round::Policy::inspect(&client.git)?.key()?;
    let mut point = crate::delivery::target::tests::checkpoint();
    point.git_hash.clone_from(&client.git.fingerprint);
    point.target.local.clone_from(&repo.head);
    point.target.remote = Some(Remote {
        repository: name.into(),
        target: Observation::Commit(repo.head.clone()),
        head: Observation::Absent,
    });
    let mut registration = delivery::RepositoryChoices {
        settings: serde_json::json!({"selected":name,"reason":""}),
        registration: point.target.registration.clone(),
        repo,
        config_hash: "a".repeat(64),
    };
    let read = |selection: &delivery::RepositoryChoices, allowed: bool| {
        observe(
            &paths,
            selection,
            &point,
            &point.target.local,
            &policy,
            &|| allowed,
        )
    };
    assert_eq!(Some(read(&registration, true)?), point.target.remote);
    assert!(read(&registration, false).is_err());
    registration.settings["selected"] = "Owner/Other".into();
    assert!(read(&registration, true).is_err());
    registration.settings["selected"] = name.into();
    git(&bare, &["branch", &point.source.branch, "main"]);
    assert!(read(&registration, true).is_err());
    Ok(())
}

#[test]
fn squash_requires_the_exact_parent_and_tree_even_after_advancement() -> Result<()> {
    let parent = "1".repeat(40);
    let commit = "2".repeat(40);
    let tree = "3".repeat(40);
    let tip = "4".repeat(40);
    let history = format!("{tip} {tip} {commit}\n{commit} {tree} {parent}\n");
    assert_eq!(squash(&history, &parent, &tree)?, commit);
    assert!(squash(&history, &tip, &tree).is_err());
    assert!(squash(&history, &parent, &tip).is_err());
    let merge = format!("{commit} {tree} {parent} {tip}\n");
    assert!(squash(&merge, &parent, &tree).is_err());
    Ok(())
}

#[test]
fn saved_squash_rechecks_packed_task_head_and_current_target_effects() -> Result<()> {
    use crate::server::web_operation_tests::server_test_repository;
    use crate::snapshot::gitlink_tests::git;

    let (root, _cleanup) = crate::checks::temp_root("local-integration");
    std::fs::create_dir(&root)?;
    let repo = server_test_repository(&root.canonicalize()?, 1);
    let mut point = crate::delivery::target::tests::checkpoint();
    point.target.registration = json_hash(&(&repo.identity, workspace::checkout_identity(&repo)?))?;
    point.target.local.clone_from(&repo.head);
    let run = |args: &[&str]| {
        let mut command = vec![
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
        ];
        command.extend_from_slice(args);
        git(&repo.root, &command)
    };
    let write = |text: &str, subject: &str| -> Result<String> {
        std::fs::write(repo.root.join("file-0"), text)?;
        run(&["commit", "-qm", subject, "--", "file-0"]);
        workspace::head(&repo.root)
    };
    let original = std::fs::read_to_string(repo.root.join("file-0"))?;
    let result = write("reviewed\n", "Apply reviewed changes")?;
    let tree = run(&["rev-parse", "HEAD^{tree}"]);
    point.source.head = run(&[
        "commit-tree",
        &tree,
        "-p",
        &repo.head,
        "-m",
        "Prepare changes",
    ]);
    run(&["branch", &point.source.branch, &point.source.head]);
    run(&["pack-refs", "--all"]);
    let entry = |id: &str| {
        format!(
            "100644 blob {}",
            run(&["rev-parse", &format!("{id}:file-0")])
        )
    };
    let proof = Integration {
        parent: repo.head.clone(),
        commit: result.clone(),
        before_tree: run(&["rev-parse", "HEAD~1^{tree}"]),
        tree,
        method: "squash".into(),
        effects: vec![Effect {
            path: "file-0".into(),
            before: Some(entry(&repo.head)),
            after: Some(entry(&result)),
        }],
    };
    let verify = |p: &Checkpoint, base| verify_effects(&repo, p, &proof, None, base);
    verify(&point, Some(&result))?;
    assert!(verify(&point, Some(&repo.head)).is_err());
    let mut wrong = point.clone();
    wrong.source.head.clone_from(&result);
    assert!(verify(&wrong, None).is_err());
    wrong = point.clone();
    wrong.target.registration = "f".repeat(64);
    assert!(verify(&wrong, None).is_err());
    wrong = point.clone();
    wrong.target.branch = "another".into();
    assert!(verify(&wrong, None).is_err());
    run(&["commit", "--allow-empty", "-qm", "Advance the branch"]);
    verify(&point, None)?;
    write(&original, "Revert the reviewed changes")?;
    assert!(verify(&point, Some(&result)).is_err());
    assert!(verify(&point, None).is_err());
    Ok(())
}

#[test]
fn combined_effects_require_both_rename_paths_and_the_exact_overlapping_edit() -> Result<()> {
    let tree = "1".repeat(40);
    let old = "2".repeat(40);
    let merged = "3".repeat(40);
    let zero = "0".repeat(40);
    let combined = Combination::Clean {
        tree: tree.clone(),
        changes: vec![
            Change {
                path: "new".into(),
                previous_path: Some("old".into()),
                old_mode: "100644".into(),
                new_mode: "100644".into(),
                before: Some(old.clone()),
                after: Some(old.clone()),
            },
            Change {
                path: "shared".into(),
                previous_path: None,
                old_mode: "100644".into(),
                new_mode: "100755".into(),
                before: Some(old.clone()),
                after: Some(merged.clone()),
            },
        ],
    };
    let expected = effects(&combined, &tree)?;
    let rename =
        format!(":100644 000000 {old} {zero} D\0old\0:000000 100644 {zero} {old} A\0new\0");
    let delta = format!("{rename}:100644 100755 {old} {merged} M\0shared\0");
    verify_delta(&expected, &delta)?;
    assert!(verify_delta(&expected, &rename).is_err());
    assert!(verify_delta(&expected, &delta.replace("old", "other")).is_err());
    assert!(verify_delta(&expected, &delta.replace("100755", "100644")).is_err());
    assert!(verify_delta(&expected, &delta.replace(&merged, &old)).is_err());
    assert!(verify_delta(&expected, &format!("{delta}{rename}")).is_err());
    Ok(())
}

#[test]
fn stored_inspection_binds_record_and_accepted_comparison() -> Result<()> {
    let mut point = crate::delivery::target::tests::checkpoint();
    point.source.cleared = false;
    point.source.accepted_snapshot_id = Some("accepted".into());
    point.source.review.as_mut().unwrap().verdict = Verdict::Approved;
    let tree = point.combined_tree.clone().unwrap();
    let change = Change {
        path: "source".into(),
        previous_path: None,
        old_mode: "100644".into(),
        new_mode: "100644".into(),
        before: Some("5".repeat(40)),
        after: Some("6".repeat(40)),
    };
    let comparison = Comparison {
        target_changes: vec![],
        task_changes: vec![change.clone()],
        affected_inputs: vec![],
        original: vec![crate::delivery::target::model::Revision {
            parent: point.source.base.clone(),
            commit: point.source.head.clone(),
            tree: "7".repeat(40),
            changes: vec![change.clone()],
        }],
        combined: Combination::Clean {
            tree: tree.clone(),
            changes: vec![change],
        },
    };
    let mut inspection = Inspection {
        operation_id: "inspect".into(),
        proposal_id: "proposal".into(),
        registration: point.target.registration.clone(),
        checkpoint_hash: point.identity()?,
        comparison_hash: json_hash(&comparison)?,
        accepted_snapshot_id: "accepted".into(),
        record_id: None,
        proof: Integration {
            parent: point.target.local.clone(),
            commit: "8".repeat(40),
            before_tree: "9".repeat(40),
            method: "squash".into(),
            effects: effects(&comparison.combined, &tree)?,
            tree,
        },
    };
    inspection.validate(None, "inspect", "proposal", &point, &comparison)?;
    assert!(!inspection.view().recorded);
    assert!(inspection
        .recorded("record", "inspect", "proposal", &point, &comparison)
        .is_err());
    inspection.record_id = Some("record".into());
    let restored: Inspection = serde_json::from_slice(&serde_json::to_vec(&inspection)?)?;
    restored.recorded("record", "inspect", "proposal", &point, &comparison)?;
    let view = restored.view();
    assert!(view.recorded);
    assert_eq!(view.operation_id, "inspect");
    assert_eq!(view.commit, "8".repeat(40));
    assert_eq!(view.first_parent, point.target.local);
    assert_eq!(Some(view.tree), point.combined_tree.as_deref());
    inspection.proof.commit.clone_from(&point.source.head);
    assert!(inspection
        .recorded("record", "inspect", "proposal", &point, &comparison)
        .is_err());
    assert!(restored
        .recorded("record", "other", "proposal", &point, &comparison)
        .is_err());
    point.source.accepted_snapshot_id = Some("later".into());
    assert!(restored
        .recorded("record", "inspect", "proposal", &point, &comparison)
        .is_err());
    Ok(())
}
