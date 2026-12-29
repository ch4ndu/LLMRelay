use super::*;

pub(super) fn folders() -> Result<(Scratch, PathBuf, PathBuf)> {
    let dir = std::env::temp_dir().join(format!("replay-{}", Uuid::new_v4()));
    journal::directory(&dir)?;
    let scratch = Scratch(dir.canonicalize()?);
    let root = scratch.0.join("successor");
    let storage = scratch.0.join("storage");
    journal::directory(&root)?;
    journal::directory(&storage)?;
    Ok((scratch, root, storage))
}

#[test]
fn activation_requires_the_original_task_ref() -> Result<()> {
    let (_scratch, common, _) = folders()?;
    let branch = common.join("refs/heads").join(branch::task_name("source"));
    fs::create_dir_all(branch.parent().unwrap())?;
    let head = "a".repeat(40);
    let packed = common.join("packed-refs");
    let record = format!("{head} refs/heads/{}\n", branch::task_name("source"));
    fs::write(&packed, format!("# pack-refs with: sorted\n{record}"))?;
    branch::require_task_head(&common, "source", &head)?;
    fs::write(common.join("packed-refs.lock"), "")?;
    assert!(branch::require_task_head(&common, "source", &head).is_err());
    fs::remove_file(common.join("packed-refs.lock"))?;
    fs::write(&packed, record.repeat(2))?;
    assert!(branch::require_task_head(&common, "source", &head).is_err());
    fs::write(&packed, record)?;
    fs::write(&branch, format!("{head}\n"))?;
    branch::require_task_head(&common, "source", &head)?;
    assert!(branch::require_task_head(&common, "other", &head).is_err());
    fs::write(&branch, format!("{}\n", "b".repeat(40)))?;
    assert!(branch::require_task_head(&common, "source", &head).is_err());
    fs::write(&branch, "ref: refs/heads/another\n")?;
    assert!(branch::require_task_head(&common, "source", &head).is_err());
    Ok(())
}

#[test]
fn only_remote_replacements_require_the_original_selection_and_access() -> Result<()> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    let tx = db.unchecked_transaction()?;
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    let mut point = crate::delivery::target::tests::checkpoint();
    assert_eq!(activation::remote_access(&tx, &point)?, None);
    point.target.remote = Some(Remote {
        repository: "Owner/Project".into(),
        target: Observation::Commit(point.target.local.clone()),
        head: Observation::Absent,
    });
    assert!(activation::remote_access(&tx, &point).is_err());
    tx.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('task','project','Task','in_progress','t','t')",
    )?;
    tx.execute(
        "INSERT INTO delivery_repositories(project_id,registration,repository,version)
         VALUES('project',?1,'Owner/Project',1)",
        [&point.target.registration],
    )?;
    assert_eq!(activation::remote_access(&tx, &point)?, Some(1));
    point.target.remote.as_mut().unwrap().head = Observation::Commit("5".repeat(40));
    assert!(activation::remote_access(&tx, &point).is_err());
    point.target.remote.as_mut().unwrap().head = Observation::Commit(point.source.head.clone());
    assert_eq!(activation::remote_access(&tx, &point)?, Some(1));
    tx.execute(
        "UPDATE delivery_repositories SET repository='Owner/Other'",
        [],
    )?;
    assert!(activation::remote_access(&tx, &point).is_err());
    tx.execute_batch(
        "UPDATE delivery_repositories SET repository='Owner/Project';
         INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,
             folder,scope_hash,state,created_at)
         VALUES('grant','task',1,'attempt','attempt','folder','scope','revoked','t')",
    )?;
    assert!(activation::remote_access(&tx, &point).is_err());
    Ok(())
}

#[test]
fn recovery_requires_the_staged_file_and_retained_original() -> Result<()> {
    let (_scratch, root, storage) = folders()?;
    let point = crate::delivery::target::tests::checkpoint();
    let tree = point.combined_tree.as_deref().unwrap();
    let comparison = Comparison {
        target_changes: vec![],
        task_changes: vec![],
        affected_inputs: vec![],
        original: vec![],
        combined: crate::delivery::target::model::Combination::Clean {
            tree: tree.into(),
            changes: vec![],
        },
    };
    let mut request = Request {
        link_id: "link",
        point: &point,
        comparison: &comparison,
        steps: &[],
        tree,
        task_id: "replacement",
        attempt_id: "next",
        workspace_id: "copy",
        workspace_generation: "workspace-generation",
        branch_generation: "branch-generation",
        setup_binding: "reviewed",
    };
    let path = root.join("file");
    let new = storage.join("new-0");
    fs::write(&path, "original")?;
    fs::write(&new, "replacement")?;
    fs::set_permissions(&new, fs::Permissions::from_mode(0o755))?;
    let edit = Edit {
        old: Some(Proof::read(&path)?),
        new: Some(Proof::read(&new)?),
    };
    let intent = Intent {
        binding: json_hash(&request)?,
        storage: Uuid::new_v4().to_string(),
        root_id: Directory::read(&root)?,
        storage_id: Directory::read(&storage)?,
        before: String::new(),
        after: String::new(),
        policy: policy::Overlay::default(),
        files: BTreeMap::from([("file".into(), edit)]),
    };
    let digest = json_hash(&intent)?;
    assert!(serde_json::to_value(&intent)?.get("policy").is_none());
    let intent: Intent = serde_json::from_str(&serde_json::to_string(&intent)?)?;
    assert_eq!(json_hash(&intent)?, digest);
    intent.require_binding(&request, &digest)?;
    request.setup_binding = "changed";
    assert!(intent.require_binding(&request, &digest).is_err());
    assert!(intent.matches(&root, &storage, false)?);
    let saved = intent.storage_id.open(&storage)?;
    fs::rename(&path, storage.join("old-0"))?;
    assert!(!intent.matches(&root, &storage, false)?);
    assert!(!intent.matches(&root, &storage, true)?);
    fs::rename(storage.join("old-0"), &path)?;
    publish(
        intent.root_id.open(&root)?,
        &root,
        &storage,
        &saved,
        0,
        "file",
        &intent.files["file"],
    )?;
    assert!(intent.matches(&root, &storage, true)?);
    assert_eq!(fs::read(storage.join("old-0"))?, b"original");
    assert_eq!(path.metadata()?.mode() & 0o777, 0o755);

    fs::rename(&path, root.join("retained"))?;
    fs::write(&path, "replacement")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    assert!(!intent.matches(&root, &storage, true)?);
    assert!(!intent.matches(&root, &storage, false)?);
    Ok(())
}

#[test]
fn changed_destination_and_linked_parent_preserve_both_copies() -> Result<()> {
    let (scratch, root, storage) = folders()?;
    let path = root.join("file");
    let new = storage.join("new-0");
    fs::write(&path, "original")?;
    fs::write(&new, "replacement")?;
    let mut edit = Edit {
        old: Some(Proof::read(&path)?),
        new: Some(Proof::read(&new)?),
    };
    let saved = Directory::read(&storage)?.open(&storage)?;
    let id = Directory::read(&root)?;
    fs::write(&path, "user edit")?;
    assert!(publish(id.open(&root)?, &root, &storage, &saved, 0, "file", &edit).is_err());
    assert_eq!(fs::read(&path)?, b"user edit");
    assert!(!storage.join("old-0").try_exists()?);

    std::os::unix::fs::symlink(&scratch.0, root.join("linked"))?;
    edit.old = None;
    assert!(publish(
        id.open(&root)?,
        &root,
        &storage,
        &saved,
        0,
        "linked/file",
        &edit
    )
    .is_err());
    assert!(!scratch.0.join("file").try_exists()?);
    assert_eq!(fs::read(new)?, b"replacement");
    Ok(())
}
