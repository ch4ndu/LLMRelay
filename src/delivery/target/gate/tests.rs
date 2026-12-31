use super::*;
use crate::{
    delivery::Scratch,
    operations::target_admission,
    review::{ReviewDispatch, ReviewService},
    store::Store,
};

#[test]
fn legacy_reader_does_not_install_target_authority() -> Result<()> {
    let db = Connection::open_in_memory()?;
    assert_eq!(poll(&db, "attempt", Step::Accept), Status::Ordinary);
    assert!(inherited::context(&db, "attempt", false)?.is_none());
    assert!(!super::super::installed(&db)?);
    Ok(())
}

#[test]
fn first_round_cannot_authorize_another_paid_delivery() {
    use Status::{Changed, FinishRound};
    assert_eq!(
        before_review(Step::InitialWork, true, true, false),
        FinishRound
    );
    assert_eq!(
        before_review(Step::CodeReview, true, false, true),
        FinishRound
    );
    assert_eq!(before_review(Step::CodeReview, false, false, true), Changed);
    assert_eq!(before_review(Step::CodeReview, true, false, false), Changed);
    for step in [Step::FreshWork, Step::FinalReview, Step::Accept] {
        assert_eq!(before_review(step, true, false, true), Changed);
    }
}

#[test]
fn manual_confirmation_needs_a_proven_empty_suite() {
    assert!(verified(CheckOutcome::Passed, false, Some(1)));
    assert!(verified(CheckOutcome::NoChecks, true, Some(0)));
    assert!(!verified(CheckOutcome::NoChecks, true, None));
    assert!(!verified(CheckOutcome::NoChecks, false, Some(0)));
    assert!(!verified(CheckOutcome::Failed, true, Some(1)));
    assert!(!verified(CheckOutcome::Interrupted, true, Some(1)));
}

#[test]
fn moving_back_does_not_reuse_the_pinned_ref() -> Result<()> {
    let path = std::env::temp_dir().join(format!("target-gate-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&path)?;
    let root = Scratch(path.canonicalize()?);
    let refs = root.0.join("refs/heads");
    fs::create_dir_all(&refs)?;
    let main = refs.join("main");
    let original = "1".repeat(40);
    fs::write(&main, &original)?;
    let pinned = reference(&root.0, "main")?;
    fs::rename(&main, refs.join("old"))?;
    fs::write(&main, "2".repeat(40))?;
    assert_ne!(reference(&root.0, "main")?.oid, original);
    fs::write(&main, &original)?;
    assert!(reference(&root.0, "main")? != pinned);
    fs::remove_file(main)?;
    fs::write(
        root.0.join("packed-refs"),
        format!("# pack-refs with: peeled fully-peeled sorted \n{original} refs/heads/main\n{original} refs/tags/tag\n^{original}\n"),
    )?;
    assert_eq!(reference(&root.0, "main")?.oid, original);
    fs::write(refs.join("main.lock"), "")?;
    assert!(reference(&root.0, "main").is_err());
    Ok(())
}

fn managed_reservation(
    allowance: i64,
) -> Result<(Scratch, Store, std::path::PathBuf, ReviewDispatch)> {
    use crate::coordinator::running_attempt_store;
    use crate::server::web_operation_tests::server_test_repository;

    let (root, _, store) = running_attempt_store("target-admission");
    let scratch = Scratch(root.canonicalize()?);
    let repo = server_test_repository(&scratch.0, 1);
    let workspace = scratch.0.join("workspaces/a");
    crate::workspace::create_detached_worktree(&repo, &workspace, &repo.head)?;
    let mut db = store.admission_connection()?;
    let tx = db.transaction()?;
    tx.execute(
        "UPDATE projects SET repository_identity=?1,repository_path=?2,base_revision=?3 WHERE id='p'",
        params![repo.identity, repo.root.to_str(), repo.head],
    )?;
    branch::register(&tx, "p", branch::registration_input(&repo)?)?;
    branch::record(&tx, "t", "main", &repo.head)?;
    assert_eq!(reservation::queue(&tx, "t")?.as_deref(), Some("main"));
    reservation::reserve(&tx, "t", &repo.head)?;
    let plan = "a".repeat(64);
    tx.execute(
        "UPDATE attempts SET base_revision=?1,plan_hash=?2,phase='plan_review' WHERE id='a'",
        params![repo.head, plan],
    )?;
    tx.execute(
        "INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance)
         VALUES('budget','a','plan',?1)",
        [allowance],
    )?;
    tx.execute(
        "INSERT INTO trip_review_limits(task_id,delivery_cap) VALUES('t',?1)",
        [allowance],
    )?;
    tx.execute(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
            policy_json,state,created_at,updated_at)
         VALUES('w','a',?1,?2,?3,?3,json_object('workspace_mode','isolated_worktree',
            'workspace_ownership','owned_worktree'),'ready','now','now')",
        params![repo.identity, workspace.to_str(), repo.head],
    )?;
    branch::reserve(&tx, "a", None)?;
    tx.execute(
        "UPDATE task_branch_owners SET state='owned' WHERE attempt_id='a'",
        [],
    )?;
    delivery::generation(&tx, "a", true)?;
    let refs = repo.common_directory.join("refs/heads");
    let task = refs.join(branch::task_name("t"));
    fs::create_dir_all(task.parent().unwrap())?;
    fs::write(task, &repo.head)?;
    tx.commit()?;

    let request = ReviewService::new(store.clone(), scratch.0.clone()).reserve_request(
        "a",
        "plan",
        "review",
        serde_json::json!({"plan_hash":plan}),
    )?;
    Ok((scratch, store, refs, request))
}

#[test]
fn managed_reservation_rechecks_move_task_edit_and_billed_delivery() -> Result<()> {
    let (_scratch, store, refs, request) = managed_reservation(1)?;
    let mut db = store.admission_connection()?;
    let tx = db.transaction()?;
    let dispatch = || request.require_reserved(&tx, &store.compatibility_bundles);
    dispatch()?;
    tx.execute_batch("SAVEPOINT edit; UPDATE tasks SET version=version+1 WHERE id='t';")?;
    assert!(held(&dispatch().unwrap_err()));
    tx.execute_batch(
        "ROLLBACK TO edit;
         UPDATE workspaces SET policy_json=json_set(policy_json,'$.task_profiles',json('[]'))
         WHERE id='w'",
    )?;
    assert!(held(&dispatch().unwrap_err()));
    tx.execute_batch("ROLLBACK TO edit; RELEASE edit;")?;
    dispatch()?;
    tx.execute(
        "UPDATE review_requests SET delivery_state='delivered',budget_spent_at='now'",
        [],
    )?;
    assert!(held(&dispatch().unwrap_err()));
    fs::write(refs.join("main"), "2".repeat(40))?;
    assert_eq!(poll(&tx, "a", Step::FreshWork), Status::Changed);
    assert_eq!(poll(&tx, "a", Step::InitialWork), Status::FinishRound);
    let charged: String = tx.query_row("SELECT budget_spent_at FROM review_requests", [], |r| {
        r.get(0)
    })?;
    assert_eq!(charged, "now");
    Ok(())
}

#[test]
fn unchanged_base_survives_a_refused_inspection_without_reviving_dispatch() -> Result<()> {
    use crate::delivery::target::wire;

    let (_scratch, store, refs, request) = managed_reservation(1)?;
    let mut db = store.admission_connection()?;
    let tx = db.transaction()?;
    let scope = local(&tx, "a")?.unwrap().scope;
    let comparison = wire::command(
        wire::COMMAND,
        &serde_json::json!({
            "kind":"target_review","operation_id":uuid::Uuid::new_v4().to_string(),
            "target":scope,"authorization":"a".repeat(64),"proposal_id":null,
            "decision":{"action":"compare","live":false}
        }),
    )?;
    history::admit(&tx, &comparison, &uuid::Uuid::new_v4().to_string())?;
    assert_eq!(poll(&tx, "a", Step::FreshWork), Status::Pending);
    history::finish(
        &tx,
        &comparison,
        OperationState::Refused,
        Some(wire::Reason::ChangedInputs),
        None,
    )?;
    assert_eq!(poll(&tx, "a", Step::FreshWork), Status::Ordinary);
    assert!(held(
        &request
            .require_reserved(&tx, &store.compatibility_bundles)
            .unwrap_err()
    ));
    fs::write(refs.join("main"), "2".repeat(40))?;
    assert_eq!(poll(&tx, "a", Step::InitialWork), Status::Changed);
    Ok(())
}

#[test]
fn proven_nondelivery_frees_capacity_without_reviving_the_old_dispatch() -> Result<()> {
    let (root, store, refs, old) = managed_reservation(1)?;
    let service = ReviewService::new(store.clone(), root.0.clone());
    old.require_reserved(&*store.lock()?, &store.compatibility_bundles)?;
    service.mark_delivery_failure(&old.request_id, None, false, "Launch refused")?;
    {
        let db = store.lock()?;
        assert!(held(
            &old.require_reserved(&db, &store.compatibility_bundles)
                .unwrap_err()
        ));
        assert!(latest_relevant(&db, "a", Some("plan"))?.is_none());
        assert!(progression::has_capacity(&db, "a", 1)?);
    }
    // With a moved target only the first plan delivery can still proceed.
    fs::write(refs.join("main"), "2".repeat(40))?;
    assert_eq!(poll(&*store.lock()?, "a", Step::FreshWork), Status::Changed);
    let fresh = service.reserve_request("a", "plan", &old.prompt, old.handoff.clone())?;
    assert_ne!(fresh.request_id, old.request_id);
    assert_eq!(fresh.candidate_hash, old.candidate_hash);
    assert_eq!(fresh.prompt, old.prompt);
    assert_eq!(fresh.handoff, old.handoff);
    let db = store.lock()?;
    assert!(!progression::has_capacity(&db, "a", 1)?);
    assert!(crate::review::reservation_current(
        &db,
        "a",
        &fresh.request_id,
        "plan"
    )?);
    fresh.require_reserved(&db, &store.compatibility_bundles)?;
    assert!(held(
        &old.require_reserved(&db, &store.compatibility_bundles)
            .unwrap_err()
    ));
    Ok(())
}

fn reserve_reviewer_session(store: &Store, request: &ReviewDispatch) -> Result<()> {
    let db = store.lock()?;
    request.require_reserved(&db, &store.compatibility_bundles)?;
    db.execute_batch(
        "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,
           status,authority_generation,created_at,updated_at)
         VALUES('g','a','plan_reviewer','codex',1,1,'launch_reserved','g','now','now');
         INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
           executable_version,transcript_epoch,created_at,updated_at)
         VALUES('s','g','codex','launch_reserved','{}','1','epoch','now','now')",
    )?;
    target_admission::bind_session(&db, &store.compatibility_bundles, "s", "epoch")
}

#[test]
fn released_request_cannot_dispatch_or_hide_the_prior_verdict() -> Result<()> {
    let (root, store, _, paid) = managed_reservation(2)?;
    let service = ReviewService::new(store.clone(), root.0.clone());
    reserve_reviewer_session(&store, &paid)?;
    store.bind_invocation_input("s", &paid.invocation_prompt(), Some(&paid.request_id))?;
    service.bind_launch_intent(&paid.request_id, "s", "g", 1)?;
    service.bind_delivery(&paid.request_id, "s", "g", 1)?;
    store.lock()?.execute_batch(
        "UPDATE sessions SET status='exited',exit_json=json_object('process_group_quiescent',1)
         WHERE id='s';
         UPDATE role_generations SET status='exited' WHERE id='g';
         UPDATE review_requests SET delivery_state='finished',verdict='needs_rework'
         WHERE session_id='s'",
    )?;
    let released = service.reserve_request("a", "plan", &paid.prompt, paid.handoff.clone())?;
    service.mark_delivery_failure(&released.request_id, None, false, "Launch refused")?;
    let db = store.lock()?;
    assert!(held(
        &released
            .require_reserved(&db, &store.compatibility_bundles)
            .unwrap_err()
    ));
    assert!(held(
        &paid
            .require_reserved(&db, &store.compatibility_bundles)
            .unwrap_err()
    ));
    assert_eq!(latest_relevant(&db, "a", None)?, Some(paid.request_id));
    db.execute_batch("SAVEPOINT invalid_handoff")?;
    db.execute(
        "UPDATE review_requests SET handoff_json='{}',handoff_hash=?1 WHERE id=?2",
        params![json_hash(&serde_json::json!({}))?, released.request_id],
    )?;
    assert_eq!(
        latest_relevant(&db, "a", Some("plan"))?.as_ref(),
        Some(&released.request_id)
    );
    db.execute_batch("ROLLBACK TO invalid_handoff; RELEASE invalid_handoff")?;
    db.execute(
        "UPDATE review_requests SET budget_spent_at='now' WHERE id=?1",
        [&released.request_id],
    )?;
    assert_eq!(latest_relevant(&db, "a", None)?, Some(released.request_id));
    Ok(())
}

#[test]
fn managed_review_requires_exact_input_at_binding_and_spawn() -> Result<()> {
    let (root, store, _, request) = managed_reservation(1)?;
    let service = ReviewService::new(store.clone(), root.0.clone());
    let bind = || service.bind_launch_intent(&request.request_id, "s", "g", 1);
    assert!(held(&bind().unwrap_err()));
    reserve_reviewer_session(&store, &request)?;
    assert!(held(&bind().unwrap_err()));
    store.lock()?.execute(
        "UPDATE sessions SET invocation_input_json='{' WHERE id='s'",
        [],
    )?;
    assert!(held(&bind().unwrap_err()));
    let prompt = request.invocation_prompt();
    store.bind_invocation_input("s", &prompt, Some("other"))?;
    assert!(held(&bind().unwrap_err()));
    store.bind_invocation_input("s", &prompt, Some(&request.request_id))?;
    bind()?;
    let spawn =
        || target_admission::spawn(&*store.lock()?, &store.compatibility_bundles, "s", "epoch");
    spawn()?;
    let supervisor = crate::supervisor::Supervisor::new(store.clone(), root.0.clone());
    let final_check = || supervisor.check_spawn_target("s", "epoch", Some("boot"));
    store.lock()?.execute(
        "UPDATE sessions SET launch_state='spawning',launch_boot_identity='boot' WHERE id='s'",
        [],
    )?;
    final_check()?;
    store.lock()?.execute(
        "UPDATE sessions SET launch_boot_identity='other' WHERE id='s'",
        [],
    )?;
    assert!(held(&final_check().unwrap_err()));
    store.lock()?.execute(
        "UPDATE sessions SET launch_boot_identity='boot' WHERE id='s'",
        [],
    )?;
    final_check()?;
    store.bind_invocation_input("s", "changed", Some(&request.request_id))?;
    assert!(held(&spawn().unwrap_err()));
    assert!(held(&final_check().unwrap_err()));
    Ok(())
}
