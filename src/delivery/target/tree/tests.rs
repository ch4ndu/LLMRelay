use super::*;
use crate::delivery::target::model::Target;
use crate::snapshot::gitlink_tests::git;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn fixture(conflict_step: Option<usize>) -> Result<(Scratch, Checkpoint, History)> {
    let storage = std::env::temp_dir().join(format!("target-tree-{}", Uuid::new_v4()));
    journal::directory(&storage)?;
    let scratch = Scratch(storage.canonicalize()?);
    let root = scratch.0.join("source");
    journal::directory(&root)?;
    git(&root, &["init", "-q", "-b", "main", "--template="]);
    for key in ["user.name", "user.email"] {
        let value = git(Path::new(env!("CARGO_MANIFEST_DIR")), &["config", key]);
        git(&root, &["config", key, &value]);
    }
    let commit = |message: &str| {
        git(&root, &["add", "-A"]);
        git(
            &root,
            &["-c", "commit.gpgsign=false", "commit", "-qm", message],
        );
        git(&root, &["rev-parse", "HEAD"])
    };
    let shared = |first: &str, last: &str| -> Result<()> {
        for n in 0..5 {
            fs::write(
                root.join(format!("file{n}")),
                format!("{first}\n1\n2\n3\n4\n{last}\n"),
            )?;
        }
        Ok(())
    };
    shared("top", "bottom")?;
    fs::write(root.join("api"), "old")?;
    fs::write(root.join("old-name"), "move me")?;
    fs::write(root.join("guide.md"), "reviewed instructions")?;
    fs::write(root.join("check"), "check definition")?;
    fs::write(root.join("obsolete"), "old tracked file")?;
    let base = commit("Prepare the delivery sample");
    let branch = workspace::branch::task_name("task");
    git(&root, &["checkout", "-qb", &branch]);
    let save = || -> Result<Round> {
        let commit = commit(SUBJECT);
        let tree = git(&root, &["rev-parse", "HEAD^{tree}"]);
        let repo = workspace::inspect(&root)?;
        let (manifest, _) = snapshot::capture(&repo, &root, &scratch.0.join(&commit))?;
        Ok(Round {
            commit,
            tree,
            manifest,
        })
    };
    fs::write(root.join("common"), "already applied")?;
    if conflict_step.is_some() {
        fs::write(root.join("prefix"), "first step")?;
    }
    let first = save()?;
    shared("task", "bottom")?;
    fs::write(root.join("caller"), "old")?;
    fs::remove_file(root.join("obsolete"))?;
    let second = save()?;
    let mut rounds = vec![first, second];
    if conflict_step.is_some() {
        fs::write(root.join("later"), "pending step")?;
        rounds.push(save()?);
    }
    let last = rounds.last().unwrap();
    let head = last.commit.clone();
    git(&root, &["checkout", "-q", "main"]);
    let first_line = if conflict_step == Some(2) {
        "target"
    } else {
        "top"
    };
    shared(first_line, "target")?;
    let common = if conflict_step == Some(1) {
        "target"
    } else {
        "already applied"
    };
    fs::write(root.join("common"), common)?;
    fs::write(root.join("api"), "new")?;
    fs::write(root.join("Cargo.lock"), "changed")?;
    fs::remove_file(root.join("guide.md"))?;
    fs::set_permissions(root.join("check"), fs::Permissions::from_mode(0o755))?;
    fs::rename(root.join("old-name"), root.join("new-name"))?;
    let local = commit("Update the independent section");
    let repo = workspace::inspect(&root)?;
    let client = git::Git::inspect(&repo, &scratch.0, None)?;
    let point = Checkpoint {
        source: Source {
            task_id: "task".into(),
            attempt_id: "attempt".into(),
            task_version: 1,
            workspace_id: "workspace".into(),
            workspace_generation: "a".repeat(64),
            branch,
            branch_generation: "generation".into(),
            base,
            head,
            round_id: "round".into(),
            snapshot_id: "snapshot".into(),
            candidate_hash: json_hash(&last.manifest)?,
            accepted_snapshot_id: None,
            review: None,
            cleared: false,
            prior_hold: None,
        },
        target: Target {
            registration: "b".repeat(64),
            branch: "main".into(),
            local,
            remote: None,
        },
        method: Method::Squash,
        git_hash: client.fingerprint,
        selected_input_hash: None,
        configuration_hash: "c".repeat(64),
        checks: Vec::new(),
        combined_tree: None,
    };
    let history = History {
        repo,
        policy: String::new(),
        selected: None,
        baseline: None,
        excluded: Exclusions::default(),
        watched: BTreeSet::from(["guide.md".into(), "check".into()]),
        rounds,
    };
    Ok((scratch, point, history))
}

#[test]
fn five_shared_files_preserve_semantic_mismatch_and_empty_replay() -> Result<()> {
    let (scratch, mut point, history) = fixture(None)?;
    let private = Private::new(&scratch.0, &history.repo, &point.git_hash)?;
    private.refs(&history.repo, &point)?;
    let result = comparison(&private, &point, &history)?;
    assert_eq!(result.affected_inputs, ["Cargo.lock", "check", "guide.md"]);
    assert!(result
        .target_changes
        .iter()
        .any(|c| c.path == "guide.md" && c.after.is_none()));
    assert!(result
        .target_changes
        .iter()
        .any(|c| { c.path == "check" && c.old_mode == "100644" && c.new_mode == "100755" }));
    assert!(result
        .target_changes
        .iter()
        .any(|c| { c.path == "new-name" && c.previous_path.as_deref() == Some("old-name") }));
    let Combination::Clean { tree, changes } = result.combined else {
        panic!("expected an isolated clean merge");
    };
    assert_eq!(changes.len(), 7);
    let files = private.export(&tree)?;
    assert!(!files.join(".git").exists());
    for n in 0..5 {
        assert_eq!(
            fs::read_to_string(files.join(format!("file{n}")))?,
            "task\n1\n2\n3\n4\ntarget\n"
        );
    }
    assert_ne!(
        fs::read(files.join("api"))?,
        fs::read(files.join("caller"))?
    );
    let replay = Private::new(&scratch.0, &history.repo, &point.git_hash)?;
    point.combined_tree = Some(tree.clone());
    let complete = replay_steps(replay, &point, &history, &result.original)?;
    assert!(complete.repair.is_none());
    assert_eq!(complete.changes, changes);
    assert_eq!(complete.tree, tree);
    assert!(!complete.checkout.unwrap().files().join("obsolete").exists());
    let mut deletion = changes
        .iter()
        .find(|c| c.path == "obsolete")
        .unwrap()
        .clone();
    assert!(deletion.after.is_none());
    deletion.before = Some("f".repeat(40));
    assert!(check_removals(&result.task_changes, &[deletion]).is_err());
    let steps = complete.steps;
    let first = steps[0].replacement.as_ref().unwrap();
    let second = steps[1].replacement.as_ref().unwrap();
    assert_eq!(first.parent, point.target.local);
    assert!(first.changes.is_empty());
    assert_eq!(second.parent, first.commit);
    assert_eq!(second.tree, tree);
    assert_eq!(steps[1].original.commit, point.source.head);
    point.combined_tree = Some(history.rounds[0].tree.clone());
    let changed = Private::new(&scratch.0, &history.repo, &point.git_hash)?;
    assert!(replay_steps(changed, &point, &history, &result.original).is_err());
    private.refs(&history.repo, &point)?;
    assert_eq!(git(&history.repo.root, &["status", "--porcelain"]), "");
    assert_eq!(
        git(&history.repo.root, &["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
    drop(private);
    assert!(!files.exists());
    Ok(())
}

#[test]
fn conflicts_stop_replay_and_changed_refs_or_foreign_commits_are_refused() -> Result<()> {
    let (scratch, mut point, history) = fixture(Some(2))?;
    let private = Private::new(&scratch.0, &history.repo, &point.git_hash)?;
    let result = comparison(&private, &point, &history)?;
    let Combination::Conflict { paths } = result.combined else {
        panic!("expected conflicts");
    };
    assert_eq!(paths, ["file0", "file1", "file2", "file3", "file4"]);
    let retry = || {
        let replay = Private::new(&scratch.0, &history.repo, &point.git_hash)?;
        replay_steps(replay, &point, &history, &result.original)
    };
    let partial = retry()?;
    assert!(partial.checkout.is_none());
    assert_eq!(partial.checkpoint_hash, point.identity()?);
    let steps = &partial.steps;
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[1].conflicts, paths);
    assert!(steps[1].replacement.is_none());
    let repair = partial.repair.as_ref().unwrap();
    assert_eq!(repair.remaining, result.original[2..]);
    assert_eq!(
        partial.changes,
        steps[0].replacement.as_ref().unwrap().changes
    );
    let files = repair.files();
    assert_eq!(fs::read_to_string(files.join("prefix"))?, "first step");
    assert_eq!(
        fs::read_to_string(files.join("file0"))?,
        "target\n1\n2\n3\n4\ntarget\n"
    );
    assert!(files.join("obsolete").is_file());
    for absent in [".git", "later", "caller"] {
        assert!(!files.join(absent).exists());
    }
    let repeated = retry()?;
    assert_eq!(repeated.steps, partial.steps);
    assert_eq!(repeated.tree, partial.tree);
    assert_ne!(repeated.repair.unwrap().files(), files);
    point.target.local.clone_from(&point.source.head);
    assert!(private.refs(&history.repo, &point).is_err());
    assert!(private.load(&point, &history).is_err());

    let (scratch, point, history) = fixture(Some(1))?;
    let private = Private::new(&scratch.0, &history.repo, &point.git_hash)?;
    let expected = comparison(&private, &point, &history)?;
    let replay = Private::new(&scratch.0, &history.repo, &point.git_hash)?;
    let stopped = replay_steps(replay, &point, &history, &expected.original)?;
    assert!(stopped.checkout.is_none() && stopped.changes.is_empty());
    assert_eq!(stopped.steps[0].conflicts, ["common"]);
    let repair = stopped.repair.unwrap();
    assert_eq!(repair.remaining, expected.original[1..]);
    assert_eq!(fs::read_to_string(repair.files().join("common"))?, "target");
    assert!(!repair.files().join("prefix").exists());
    Ok(())
}
