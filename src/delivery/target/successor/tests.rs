use super::*;
use crate::delivery::target::tests::checkpoint as saved_checkpoint;

#[cfg(target_os = "macos")]
pub(in crate::delivery::target) fn prior_pr_link(
    db: &Connection,
    point: &Checkpoint,
    published_head: &str,
) -> Result<()> {
    use super::super::materialize::activation::remote_access;

    let s = &point.source;
    let revisions = vec![published_head.to_owned(), s.head.clone()];
    let link = |replay, changed_scope, revisions| Decision::Link {
        replay,
        changed_scope,
        revisions,
        quote_version: Some(s.task_version),
    };
    let confirm = |point: &Checkpoint, conflict, decision: &Decision| {
        confirms_replay(point, kind(db, point, true, conflict), decision)
    };
    let mode = kind(db, point, true, false).unwrap();
    assert_eq!(mode, ReplayKind::Replacement);
    let replacement = link(mode, true, revisions.clone());
    assert!(confirm(point, false, &replacement));
    assert_eq!(remote_access(db, point)?, Some(1));
    assert!(!confirm(point, true, &replacement));
    let repair = link(ReplayKind::Repair, true, revisions.clone());
    assert!(confirm(point, true, &repair));
    for refused in [
        link(ReplayKind::Unpublished, true, revisions.clone()),
        link(ReplayKind::Replacement, false, revisions),
        link(ReplayKind::Replacement, true, vec![s.head.clone()]),
    ] {
        assert!(!confirm(point, false, &refused));
    }
    for head in [
        Observation::Commit(s.head.clone()),
        Observation::Commit("6".repeat(40)),
        Observation::Absent,
    ] {
        let mut foreign = point.clone();
        foreign.target.remote.as_mut().unwrap().head = head;
        assert!(!confirm(&foreign, false, &replacement));
        assert!(remote_access(db, &foreign).is_err());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(in crate::delivery) fn check_review_source(app: &Application, scope: Scope) -> Result<()> {
    let db = app.store.admission_connection()?;
    let checkpoint::Eligibility::Ready(ready) = checkpoint::read(&db, &scope, None)? else {
        anyhow::bail!("Missing the sealed human review.");
    };
    let (_, saved) = history::latest_comparison(&db, &scope)?.unwrap();
    assert!(!ready.accepted);
    assert_eq!(
        replay(&db, &ready, saved.point()).unwrap(),
        ReplayKind::Replacement
    );
    verify_pending_seal(app, &db, &ready)?;
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "UPDATE projects SET settings_json=json_remove(settings_json,'$.trip_config_revision_id')
         WHERE id=?1",
        [&ready.project],
    )?;
    assert!(matches!(
        replay(&tx, &ready, saved.point()),
        Err(Reason::ReviewSetup)
    ));
    tx.rollback()?;

    let tx = db.unchecked_transaction()?;
    assert_eq!(
        tx.execute(
            "UPDATE snapshots SET complete=0 WHERE id=?1",
            [&ready.source.accepted_snapshot_id],
        )?,
        1
    );
    assert!(matches!(
        source_mode(&tx, &ready, saved.point()),
        Err(Reason::WaitForRound)
    ));
    tx.rollback()?;
    Ok(())
}

#[test]
fn replacement_checks_the_generated_task_ref_and_selected_target() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("replacement-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)?;
    let common = delivery::Scratch(dir.canonicalize()?);
    let mut point = saved_checkpoint();
    let heads = common.0.join("refs/heads");
    let task_ref = heads.join(&point.source.branch);
    std::fs::create_dir_all(heads.join("agentpane"))?;
    std::fs::write(heads.join("main"), format!("{}\n", point.target.local))?;
    std::fs::write(
        common.0.join("packed-refs"),
        format!("{} refs/heads/{}\n", point.source.head, point.source.branch),
    )?;
    require_branch_heads(&common.0, &point, Action::Link)?;
    std::fs::write(&task_ref, format!("{}\n", point.source.base))?;
    assert!(require_branch_heads(&common.0, &point, Action::Link).is_err());
    assert!(require_branch_heads(&common.0, &point, Action::CancelLink).is_err());
    std::fs::write(&task_ref, format!("{}\n", point.source.head))?;
    require_branch_heads(&common.0, &point, Action::Link)?;
    point.source.branch = branch::task_name("other");
    assert!(require_branch_heads(&common.0, &point, Action::Link).is_err());
    assert!(require_branch_heads(&common.0, &point, Action::CancelLink).is_err());
    point.source.branch = branch::task_name(&point.source.task_id);
    std::fs::write(heads.join("main"), format!("{}\n", point.source.base))?;
    for action in [Action::Link, Action::Grant, Action::SetLimit] {
        assert!(require_branch_heads(&common.0, &point, action).is_err());
    }
    std::fs::write(heads.join("main"), format!("{}\n", "5".repeat(40)))?;
    require_branch_heads(&common.0, &point, Action::CancelLink)?;
    std::fs::write(heads.join("main"), "ref: refs/heads/other\n")?;
    assert!(require_branch_heads(&common.0, &point, Action::CancelLink).is_err());
    std::fs::remove_file(heads.join("main"))?;
    assert!(require_branch_heads(&common.0, &point, Action::CancelLink).is_err());
    Ok(())
}

#[test]
fn cleared_revision_can_be_replayed_but_cannot_claim_acceptance() {
    let db = Connection::open_in_memory().unwrap();
    let mut point = saved_checkpoint();
    assert_eq!(
        kind(&db, &point, false, false).unwrap(),
        ReplayKind::Unpublished
    );
    assert_eq!(kind(&db, &point, false, true).unwrap(), ReplayKind::Repair);

    point.source.accepted_snapshot_id = Some("accepted".into());
    assert!(kind(&db, &point, false, false).is_err());
    point.source.cleared = false;
    assert!(kind(&db, &point, false, false).is_err());
    point.source.review.as_mut().unwrap().verdict = Verdict::Approved;
    assert_eq!(
        kind(&db, &point, false, false).unwrap(),
        ReplayKind::Replacement
    );
    assert_eq!(kind(&db, &point, false, true).unwrap(), ReplayKind::Repair);
    point.target.local = point.source.head.clone();
    assert!(kind(&db, &point, false, false).is_err());
    point.target.local = point.source.base.clone();
    assert!(kind(&db, &point, false, false).is_err());
}

#[test]
fn publication_requires_current_target_and_task_branch() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    let mut point = saved_checkpoint();
    assert!(kind(&db, &point, true, false).is_err());
    point.target.remote = Some(Remote {
        repository: "example/project".into(),
        target: Observation::Commit(point.target.local.clone()),
        head: Observation::Absent,
    });
    assert!(kind(&db, &point, true, false).is_err());
    point.target.remote.as_mut().unwrap().head = Observation::Commit("6".repeat(40));
    assert!(kind(&db, &point, true, false).is_err());
    point.target.remote.as_mut().unwrap().head = Observation::Commit(point.source.head.clone());
    assert_eq!(
        kind(&db, &point, true, false).unwrap(),
        ReplayKind::Replacement
    );
    assert_eq!(
        kind(&db, &point, false, false).unwrap(),
        ReplayKind::Replacement
    );
    point.target.remote.as_mut().unwrap().target = Observation::Commit("5".repeat(40));
    assert!(kind(&db, &point, true, true).is_err());
    Ok(())
}
