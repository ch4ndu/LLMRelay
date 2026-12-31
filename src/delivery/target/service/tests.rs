use super::*;
use crate::checks::{seeded_drain_service, temp_root};
use uuid::Uuid;

const BOOT: &str = "00000000-0000-4000-8000-000000000001";
const NEXT_BOOT: &str = "00000000-0000-4000-8000-000000000002";

fn admitted(
    db: &Connection,
    version: i64,
    proposal: Option<&str>,
    decision: Value,
) -> Result<Command> {
    let command = wire::command(
        wire::COMMAND,
        &json!({
            "kind":"target_review","operation_id":Uuid::new_v4().to_string(),
            "target":{"project_id":"p","task_id":"t","attempt_id":"a","task_version":version},
            "authorization":"a".repeat(64),"proposal_id":proposal,"decision":decision
        }),
    )?;
    let tx = db.unchecked_transaction()?;
    assert!(matches!(
        history::admit(&tx, &command, BOOT)?,
        Admission::New
    ));
    tx.commit()?;
    Ok(command)
}

#[test]
fn pending_readback_and_stop_use_the_original_request_across_connections() -> Result<()> {
    let (root, _cleanup) = temp_root("target-stop");
    let (store, _checks) = seeded_drain_service(&root, "ordinary");
    let worker = store.admission_connection()?;
    let peer = store.admission_connection()?;
    let live = Some(store.compatibility_bundles.as_ref());
    let compare = admitted(&worker, 1, None, json!({"action":"compare","live":false}))?;
    let target = &compare.target;

    let query = wire::query(
        wire::QUERY,
        &json!({
            "kind":"target_review","target":target,"lookup_id":compare.operation_id
        }),
    )?;
    let view = readback(&peer, &query, live)?;
    assert_eq!(view["receipt"]["request"], json!(compare));
    assert_eq!(view["report"]["stage"], "pending");
    assert_eq!(view["report"]["active_operation_id"], compare.operation_id);
    let mut stop = wire::command(
        wire::COMMAND,
        &json!({
            "kind":"target_review","target":target,"operation_id":Uuid::new_v4().to_string(),
            "authorization":view["authorization"],"proposal_id":null,
            "decision":{"action":"stop","stops_operation_id":compare.operation_id}
        }),
    )?;
    let Reservation::Existing(receipt) = reserve(&peer, &stop, live, BOOT)? else {
        panic!("Stop must settle at admission")
    };
    assert_eq!(
        response(&peer, receipt, live)?["receipt"]["request"],
        json!(stop)
    );
    assert!(history::stopped(&worker, &compare)?);
    recovery::startup(&peer, BOOT)?;
    assert_eq!(
        history::matching(&worker, &compare)?.unwrap().receipt.state,
        State::Pending
    );
    drop(worker);
    recovery::startup(&peer, NEXT_BOOT)?;
    assert_eq!(
        readback(&peer, &query, None)?["receipt"]["state"],
        "stopped"
    );
    assert!(matches!(
        reserve(&peer, &compare, None, BOOT)?,
        Reservation::Existing(_)
    ));
    stop.authorization = "b".repeat(64);
    assert!(reserve(&peer, &stop, live, BOOT).is_err());
    Ok(())
}

#[test]
fn legacy_query_does_not_install_or_authorize_target_work() -> Result<()> {
    let db = Connection::open_in_memory()?;
    recovery::startup(&db, BOOT)?;
    let query = wire::query(
        wire::QUERY,
        &json!({
            "kind":"target_review","lookup_id":null,
            "target":{"project_id":"p","task_id":"t","attempt_id":null,"task_version":1}
        }),
    )?;
    let view = readback(&db, &query, Some(&BundleSet::embedded()))?;
    assert_eq!(view["report"]["stage"], "unavailable");
    assert_eq!(view["report"]["actions"], json!([]));
    assert!(!super::super::installed(&db)?);
    Ok(())
}

#[test]
fn restart_skips_restore_and_isolates_damaged_target_rows() -> Result<()> {
    let (root, _cleanup) = temp_root("target-restore");
    let (store, _checks) = seeded_drain_service(&root, "ordinary");
    let db = store.admission_connection()?;
    let command = admitted(&db, 1, None, json!({"action":"compare","live":true}))?;
    let missing = wire::query(
        wire::QUERY,
        &json!({"kind":"target_review","target":command.target,"lookup_id":NEXT_BOOT}),
    )?;
    let view = readback(&db, &missing, Some(store.compatibility_bundles.as_ref()))?;
    assert!(view["receipt"].is_null());
    assert_eq!(view["report"]["actions"], json!([]));
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(
        "UPDATE target_operations SET result_json=json_remove(result_json,'$.service_boot');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
            VALUES('other','p','Other','backlog','t','t');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,created_at,updated_at) VALUES('b','other','ctx','planning','base',1,'held','t','t');
         INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
            action,request_hash,state,result_json,created_at)
            VALUES('00000000-0000-4000-8000-000000000003','other','b',1,'compare',
                lower(hex(zeroblob(32))),'pending','{}','t');
         INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
            VALUES('database-restore-hold','attention_required','{}','t','t'),
              ('workspace','attention_required','{\"observed_filesystem\":{\"stage\":\"replacement_remote\"}}','t','t');",
    )?;
    tx.commit()?;
    let before = store.state_revision()?;
    recovery::startup(&db, NEXT_BOOT)?;
    assert_eq!(store.state_revision()?, before);
    db.execute(
        "UPDATE recovery_records SET state='resolved_quiescent',resolved_at='now',
          detail_json='{\"operation_id\":\"restore\"}' WHERE id='database-restore-hold'",
        [],
    )?;
    let reopened = store.admission_connection()?;
    recovery::startup(&reopened, NEXT_BOOT)?;
    let receipt = history::matching(&db, &command)?.unwrap().receipt;
    assert_eq!(receipt.state, State::Interrupted);
    assert_eq!(receipt.request, command);
    assert!(db.query_row(
        "SELECT (SELECT state FROM target_operations WHERE task_id='other')='pending'
            AND (SELECT state FROM recovery_records WHERE id='workspace')='attention_required'
            AND (SELECT status FROM check_runs WHERE id='ordinary')='launch_reserved'",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    let revision = store.state_revision()?;
    recovery::startup(&reopened, NEXT_BOOT)?;
    assert_eq!(store.state_revision()?, revision);
    Ok(())
}

#[test]
fn check_recovery_requires_session_exit_or_a_verified_system_reboot() -> Result<()> {
    let boot = format!("linux:{BOOT}");
    let next = format!("linux:{NEXT_BOOT}");
    let probe = |id| Ok(id == 45);
    assert!(!recovery::check_stopped(Some(&boot), &boot, None, probe)?);
    assert!(!recovery::check_stopped(
        Some(&boot),
        &boot,
        Some(44),
        probe
    )?);
    assert!(recovery::check_stopped(
        Some(&boot),
        &boot,
        Some(45),
        probe
    )?);
    assert!(recovery::check_stopped(Some(&boot), &next, None, probe)?);
    assert!(!recovery::check_stopped(None, &next, None, probe)?);
    assert!(!recovery::check_stopped(
        Some("legacy"),
        &next,
        Some(45),
        probe
    )?);
    assert!(recovery::check_stopped(Some(&boot), &boot, Some(45), |_| {
        anyhow::bail!("Inventory unavailable")
    })
    .is_err());
    Ok(())
}

fn saved_comparison(db: &Connection, live: bool) -> Result<(Command, model::Replay)> {
    let mut point = super::super::tests::checkpoint();
    point.source = super::super::source(db, "a", None)?.context("Missing sealed source")?;
    point.target.branch = db.query_row(
        "SELECT branch FROM task_workspace_plans WHERE task_id='t'",
        [],
        |r| r.get(0),
    )?;
    if live {
        point.target.remote = Some(model::Remote {
            repository: "Owner/Project".into(),
            target: model::Observation::Commit(point.target.local.clone()),
            head: model::Observation::Absent,
        });
        db.execute(
            "INSERT INTO delivery_repositories(project_id,registration,repository,version)
             VALUES('p',?1,'Owner/Project',1)",
            [&point.target.registration],
        )?;
    }
    record_comparison(db, point)
}

fn record_comparison(
    db: &Connection,
    point: model::Checkpoint,
) -> Result<(Command, model::Replay)> {
    use model::{Combination, Comparison, Replay, Revision};
    let live = point.target.remote.is_some();
    let version = point.source.task_version;
    let original = Revision {
        parent: point.source.base.clone(),
        commit: point.source.head.clone(),
        tree: "5".repeat(40),
        changes: vec![],
    };
    let replacement = Revision {
        parent: point.target.local.clone(),
        commit: "6".repeat(40),
        tree: point.combined_tree.clone().unwrap(),
        changes: vec![],
    };
    let comparison = Comparison {
        original: vec![original.clone()],
        target_changes: vec![],
        task_changes: vec![],
        affected_inputs: vec![],
        combined: Combination::Clean {
            tree: replacement.tree.clone(),
            changes: vec![],
        },
    };
    let compare = admitted(db, version, None, json!({"action":"compare","live":live}))?;
    let proof = Proof::Comparison(Box::new(Saved::capture(point, comparison, None)?));
    let tx = db.unchecked_transaction()?;
    history::finish(&tx, &compare, State::Applied, None, Some(&proof))?;
    tx.commit()?;
    Ok((
        compare,
        Replay {
            original,
            replacement: Some(replacement),
            conflicts: vec![],
        },
    ))
}

#[test]
fn release_of_an_explicit_hold_survives_refresh_interruption_and_lost_reply() -> Result<()> {
    let (root, _cleanup) = temp_root("release-target-hold");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "missing")?;
    let db = app.store.admission_connection()?;
    db.execute_batch(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            delivery_state,verdict,created_at,updated_at,budget_spent_at,handoff_json)
         SELECT 'rejected','a','code',s.candidate_hash,'prompt','handoff','finished','request_changes',
            f.updated_at,f.updated_at,f.updated_at,
            json_object('task_id','t','attempt_id','a','candidate_hash',s.candidate_hash)
         FROM target_source_heads s JOIN freeze_intents f ON f.id=s.round_id WHERE s.attempt_id='a';
         UPDATE attempts SET candidate_hash=NULL WHERE id='a';",
    )?;
    let mut point = super::super::tests::checkpoint();
    point.source = super::super::source(&db, "a", Some(model::HoldReason::NeedsInput))?
        .context("Missing rejected source")?;
    point.target.local.clone_from(&point.source.base);
    assert!(report::current_refs(&db, "p", &point)?);
    let (first, _) = record_comparison(&db, point.clone())?;
    let scope = &first.target;
    let activity = || {
        db.query_row(
            "SELECT (SELECT count(*) FROM sessions),(SELECT count(*) FROM review_requests),
                    (SELECT count(*) FROM task_access_grants)",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
    };
    let before = activity()?;
    let admit = |proposal: &str, action: &str| {
        admitted(
            &db,
            scope.task_version,
            Some(proposal),
            json!({"action":action}),
        )
    };
    let finish = |command: &Command| -> Result<()> {
        let tx = db.unchecked_transaction()?;
        history::finish(&tx, command, State::Applied, None, None)?;
        tx.commit()?;
        Ok(())
    };
    let hold = admit(&first.operation_id, "hold")?;
    finish(&hold)?;
    let (fresh, _) = record_comparison(&db, point.clone())?;
    assert!(history::held(&db, scope)?);
    let (id, comparison) = history::latest_comparison(&db, scope)?.unwrap();
    db.execute_batch(
        "SAVEPOINT changed_parent;
         UPDATE task_workspace_plans SET review_json=json_set(review_json,'$.input',
            json_object('parent','other')) WHERE task_id='t'",
    )?;
    assert!(!history::releasable(&db, &hold, &id, &comparison)?);
    db.execute_batch("ROLLBACK TO changed_parent; RELEASE changed_parent")?;
    assert!(admit(&first.operation_id, "release_hold").is_err());
    let pending = admit(&fresh.operation_id, "release_hold")?;
    recovery::startup(&db, NEXT_BOOT)?;
    assert_eq!(
        history::matching(&db, &pending)?.unwrap().receipt.state,
        State::Interrupted
    );
    assert!(history::held(&db, scope)?);
    let release = admit(&fresh.operation_id, "release_hold")?;
    finish(&release)?;
    let peer = app.store.admission_connection()?;
    recovery::startup(&peer, NEXT_BOOT)?;
    let Reservation::Existing(receipt) = reserve(&peer, &release, None, NEXT_BOOT)? else {
        panic!("The saved release must not be repeated")
    };
    assert_eq!(receipt.state, State::Applied);
    assert_eq!(activity()?, before);
    assert!(!history::held(&peer, scope)?);
    let (_, saved) = history::latest_comparison(&peer, scope)?.unwrap();
    assert_eq!(saved.point(), &point);
    assert_eq!(
        history::matching(&peer, &hold)?.unwrap().receipt.state,
        State::Applied
    );
    assert!(peer.query_row(
        "SELECT candidate_hash IS NULL AND (SELECT count(*) FROM review_requests
         WHERE attempt_id='a' AND verdict='request_changes' AND budget_spent_at IS NOT NULL)=1
         AND NOT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE attempt_id='a')
         AND NOT EXISTS(SELECT 1 FROM target_grants) FROM attempts WHERE id='a'",
        [],
        |row| row.get::<_, bool>(0)
    )?);

    db.execute_batch(
        "UPDATE attempts SET candidate_hash=(SELECT candidate_hash FROM review_requests WHERE id='rejected')
           WHERE id='a';
         UPDATE review_requests SET delivery_state='abandoned',verdict=NULL WHERE id='rejected'",
    )?;
    point.source = super::super::source(&db, "a", None)?.unwrap();
    let (unanswered, _) = record_comparison(&db, point.clone())?;
    let hold = admit(&unanswered.operation_id, "hold")?;
    finish(&hold)?;
    record_comparison(&db, point)?;
    let (id, saved) = history::latest_comparison(&db, scope)?.unwrap();
    assert!(saved.retired_request().is_none());
    assert!(serde_json::to_value(&saved)?.get("retirement").is_none());
    assert!(!history::releasable(&db, &hold, &id, &saved)?);
    Ok(())
}

#[test]
fn superseded_comparison_is_hidden_without_losing_its_receipt() -> Result<()> {
    let (root, _cleanup) = temp_root("superseded-target");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "missing")?;
    let db = app.store.admission_connection()?;
    let (compare, _) = saved_comparison(&db, false)?;
    let query = wire::query(
        wire::QUERY,
        &json!({
            "kind":"target_review","target":compare.target,"lookup_id":compare.operation_id
        }),
    )?;
    assert!(readback(&db, &query, None)?["report"]["checkpoint"].is_object());
    db.execute(
        "UPDATE task_branch_owners SET head=?1 WHERE attempt_id='a'",
        ["9".repeat(40)],
    )?;
    for live in [None, Some(app.store.compatibility_bundles.as_ref())] {
        let view = readback(&db, &query, live)?;
        assert_eq!(view["receipt"]["request"], json!(compare));
        for field in ["proposal_id", "checkpoint", "comparison"] {
            assert!(view["report"][field].is_null(), "{field}");
        }
    }
    Ok(())
}

#[test]
fn target_rules_and_selected_guides_require_a_plan_but_check_inputs_do_not() -> Result<()> {
    let (root, _cleanup) = temp_root("target-scope");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "missing")?;
    let db = app.store.admission_connection()?;
    let (command, _) = saved_comparison(&db, false)?;
    let (_, saved) = history::latest_comparison(&db, &command.target)?.unwrap();
    db.execute(
        "UPDATE trip_config_revisions SET config_json=json_set(config_json,'$.guidance',
         json_array('docs/team.md')) WHERE id='config'",
        [],
    )?;
    let needs_plan = |before: Option<&str>, after: Option<&str>| -> Result<bool> {
        let mut comparison = saved.comparison().clone();
        comparison.target_changes.push(model::Change {
            path: after.or(before).unwrap().into(),
            previous_path: before
                .filter(|_| after.is_some() && before != after)
                .map(str::to_owned),
            old_mode: if before.is_some() { "100644" } else { "000000" }.into(),
            new_mode: if after.is_some() { "100644" } else { "000000" }.into(),
            before: before.map(|_| "5".repeat(40)),
            after: after.map(|_| "6".repeat(40)),
        });
        comparison.affected_inputs = super::super::tree::changed_paths(&comparison.target_changes)
            .cloned()
            .collect();
        let proposal = Saved::capture(saved.point().clone(), comparison, None)?;
        super::super::requires_plan(&db, &proposal)
    };
    assert!(!super::super::requires_plan(&db, &saved)?);
    assert!(!needs_plan(Some("Cargo.lock"), Some("Cargo.lock"))?);
    assert!(!needs_plan(None, Some("input"))?);
    assert!(needs_plan(None, Some("AGENTS.md"))?);
    assert!(needs_plan(Some("docs/team.md"), None)?);
    assert!(needs_plan(Some("policy/guide"), Some("notes"))?);
    assert!(needs_plan(Some("notes"), Some("src/AGENTS.override.md"))?);
    assert!(needs_plan(Some(".codex/rules/team.rules"), None)?);
    Ok(())
}

#[test]
fn changed_instructions_bind_a_held_replacement_but_refuse_automatic_setup() -> Result<()> {
    use crate::snapshot::gitlink_tests::git;
    use crate::workspace::{branch, reservation};

    let (root, _cleanup) = temp_root("target-draft");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "missing")?;
    let mut db = app.store.admission_connection()?;
    let (repo, _) = reservation::project(&db, "t")?;
    std::fs::write(repo.root.join("AGENTS.md"), "Review the new scope.")?;
    git(&repo.root, &["add", "--", "AGENTS.md"]);
    git(
        &repo.root,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Add instructions",
        ],
    );
    let choice = branch::draft_choice(&db, "p", Some("main"))?;
    for lifecycle in ["ready", "backlog"] {
        let inspection = reservation::inspect_new_trip(&db, "next", "p", &choice)?;
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO tasks(id,project_id,title,lifecycle,ready_at,created_at,updated_at)
             VALUES('next','p','Next',?1,CASE WHEN ?1='ready' THEN 'now' END,'now','now')",
            [lifecycle],
        )?;
        crate::workflow::project_setup::pin_default_trip(&tx, "next", "now")?;
        branch::record(&tx, "next", &choice.0, &choice.1)?;
        let bound = inspection.queue_new_trip(&tx, "next");
        if lifecycle == "ready" {
            assert!(bound.is_err());
        } else {
            bound?;
            assert!(tx.query_row(
                "SELECT reserved_base IS NULL AND reviewed_base=?1
                 FROM task_workspace_plans WHERE task_id='next'",
                [&choice.1],
                |row| row.get::<_, bool>(0)
            )?);
        }
        tx.rollback()?;
    }
    Ok(())
}

#[test]
fn interrupted_check_keeps_the_exact_launch_until_exit_is_proven() -> Result<()> {
    let (root, _cleanup) = temp_root("target-launched");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "missing")?;
    let lock = crate::database::InstanceLock::acquire(&app.paths)?;
    let db = app.store.admission_connection()?;
    let (compare, _) = saved_comparison(&db, false)?;
    let verify = || {
        admitted(
            &db,
            compare.target.task_version,
            Some(&compare.operation_id),
            json!({"action":"verify"}),
        )
    };
    let before_spawn = verify()?;
    db.execute(
        "UPDATE target_operations SET result_json=json_set(result_json,
          '$.launching',json('true'),'$.system_boot','legacy') WHERE operation_id=?1",
        [&before_spawn.operation_id],
    )?;
    recover(&app, &lock)?;
    assert_eq!(
        history::matching(&db, &before_spawn)?
            .unwrap()
            .receipt
            .state,
        State::Interrupted
    );
    let running = verify()?;
    let prior = history::matching(&db, &running)?.unwrap();
    db.execute(
        "UPDATE target_operations SET result_json=json_set(result_json,
          '$.launching',json('true'),'$.system_boot','legacy','$.check_index',0,'$.session',44)
          WHERE operation_id=?1",
        [&running.operation_id],
    )?;
    assert!(recovery::reconcile(&db, &prior).is_err());
    recover(&app, &lock)?;
    let entry = history::matching(&db, &running)?.unwrap();
    assert_eq!(entry.receipt.state, State::Uncertain);
    assert_eq!(entry.service_boot.as_deref(), Some(BOOT));
    assert_eq!(
        entry.progress,
        Some(history::Progress::Check {
            index: 0,
            session: Some(44)
        })
    );
    assert!(require_quiet(&app.store).is_err());
    let query = wire::query(
        wire::QUERY,
        &json!({
            "kind":"target_review","target":running.target,"lookup_id":running.operation_id
        }),
    )?;
    let result = super::query(&app, query)?;
    assert_eq!(result["receipt"]["request"], json!(running));
    assert_eq!(result["report"]["stage"], "uncertain");
    assert_eq!(result["report"]["actions"], json!([]));
    Ok(())
}

fn record_link(tx: &Transaction<'_>, link: &Command, replay: &Proof) -> Result<()> {
    tx.execute(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('next','p','Next','backlog','now','now')",
        [],
    )?;
    tx.execute(
        "INSERT INTO target_links(link_id,proposal_id,root_task_id,source_task_id,successor_task_id,
            successor_version,disposition,spent,reserved,used_repairs,extra_repairs)
         VALUES(?1,?2,'t','t','next',1,'held',0,0,0,0)",
        rusqlite::params![link.operation_id, link.proposal_id],
    )?;
    history::finish(tx, link, State::Applied, None, Some(replay))?;
    Ok(())
}

#[test]
fn linked_full_access_expires_atomically_and_only_proves_the_retained_source() -> Result<()> {
    check_linked_access(true)?;
    check_linked_access(false)
}

fn check_linked_access(live: bool) -> Result<()> {
    use super::super::{gate::inherited::source_binding, materialize::activation::remote_access};
    use crate::workflow::task_access;

    let (root, _cleanup) = temp_root("linked-access");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "task")?;
    let db = app.store.admission_connection()?;
    let (compare, replay) = saved_comparison(&db, live)?;
    let (_, saved) = history::latest_comparison(&db, &compare.target)?.unwrap();
    let point = saved.point();
    let source = successor::grant::Identity::from_point(point)?;
    let selection = live.then_some(1);
    let version = compare.target.task_version;
    let link = admitted(
        &db,
        version,
        Some(&compare.operation_id),
        json!({"action":"link","quote_version":version,
            "changed_scope":true,"replay":"unpublished","revisions":[replay.original.commit]}),
    )?;
    let replay = Proof::Replay(vec![replay]);
    let pin = |db: &Connection| source_binding(db, &link.operation_id, live, &source);
    let apply = |tx: &Transaction<'_>| -> Result<()> {
        record_link(tx, &link, &replay)?;
        successor::grant::end(tx, &link.operation_id, point)
    };
    let original = checkpoint::access(&db, "a", true)?.unwrap();
    let tx = db.unchecked_transaction()?;
    apply(&tx)?;
    assert!(checkpoint::access(&tx, "a", true).is_err());
    tx.rollback()?;
    assert_eq!(checkpoint::access(&db, "a", true)?, Some(original));
    assert_eq!(
        history::matching(&db, &link)?.unwrap().receipt.state,
        State::Pending
    );
    let tx = db.unchecked_transaction()?;
    apply(&tx)?;
    let held = pin(&tx)?.context("Missing retained access pin")?;
    tx.commit()?;
    drop(db);

    let db = app.store.admission_connection()?;
    let revision = app.store.state_revision()?;
    let Reservation::Existing(receipt) = reserve(&db, &link, None, NEXT_BOOT)? else {
        panic!("An applied link must not end access twice")
    };
    assert_eq!(receipt.state, State::Applied);
    assert_eq!(app.store.state_revision()?, revision);
    assert_eq!(remote_access(&db, point)?, selection);
    assert_eq!(pin(&db)?.as_ref(), Some(&held));
    assert!(source_binding(&db, &compare.operation_id, live, &source).is_err());
    let (binding, active) = successor::grant::retained(&db, point)?;
    assert!(binding.is_some() && !active);
    let mut different = point.clone();
    if live {
        different.target.remote = None;
    } else {
        different.target.local = "7".repeat(40);
    }
    assert!(remote_access(&db, &different).is_err());
    let stale = successor::grant::Identity::from_point(&different)?;
    assert!(source_binding(&db, &link.operation_id, live, &stale).is_err());
    assert!(task_access::check_access_binding(&db, "a")?.is_none());
    assert!(checkpoint::access(&db, "a", true).is_err());
    assert!(db.query_row(
        "SELECT (SELECT version FROM tasks WHERE id='t')=?1
           AND (SELECT state FROM task_access_grants WHERE id='grant')='expired'
           AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id='next')",
        [version],
        |row| row.get::<_, bool>(0),
    )?);

    let tx = db.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,created_at,updated_at) VALUES('child','next','ctx','planning',?1,1,'workspace_reserved','t','t')",
        [&point.target.local],
    )?;
    tx.execute(
        "UPDATE target_links SET disposition='consumed',consumed_attempt_id='child' WHERE link_id=?1",
        [&link.operation_id],
    )?;
    assert_eq!(remote_access(&tx, point)?, selection);
    assert_eq!(pin(&tx)?.as_ref(), Some(&held));
    tx.execute(
        "DELETE FROM audit_events WHERE event_code='target.link.access_expired'",
        [],
    )?;
    assert!(pin(&tx).is_err());
    tx.execute("DELETE FROM task_access_grants WHERE id='grant'", [])?;
    assert_ne!(pin(&tx)?.as_ref(), Some(&held));
    tx.rollback()?;

    for change in [
        "DELETE FROM audit_events WHERE event_code='target.link.access_expired'",
        "UPDATE audit_events SET operation_id='wrong' WHERE event_code='target.link.access_expired'",
        "UPDATE audit_events SET detail_json=json_set(detail_json,'$.successor_task_id','other')
         WHERE event_code='target.link.access_expired'",
        "UPDATE task_access_grants SET id='another' WHERE id='grant'",
        "UPDATE task_access_grants SET state='revoked' WHERE id='grant'",
        "UPDATE task_access_grants SET state='active' WHERE id='grant'",
        "DELETE FROM task_access_grants WHERE id='grant'",
        "UPDATE workspaces SET repository_identity='other' WHERE attempt_id='a'",
        "UPDATE tasks SET title='Changed scope' WHERE id='t'",
        "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
         VALUES('database-restore-hold','resolved_quiescent',json_object('operation_id','later'),'t','t')",
    ] {
        let tx = db.unchecked_transaction()?;
        assert_eq!(tx.execute(change, [])?, 1);
        assert!(remote_access(&tx, point).is_err(), "{change}");
        assert!(pin(&tx).is_err(), "{change}");
        tx.rollback()?;
    }
    let cancel = admitted(
        &db,
        version,
        Some(&compare.operation_id),
        json!({"action":"cancel_link","link_id":link.operation_id}),
    )?;
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "UPDATE target_links SET disposition='retired' WHERE link_id=?1",
        [&link.operation_id],
    )?;
    history::finish(&tx, &cancel, State::Applied, None, None)?;
    tx.commit()?;
    assert!(remote_access(&db, point).is_err());
    assert!(pin(&db).is_err());
    assert!(checkpoint::access(&db, "a", true).is_err());
    assert_eq!(
        task_access::restart_allowed_in(&db, &app.store.compatibility_bundles, "a", false)?,
        Some(false)
    );
    Ok(())
}

#[test]
fn restart_retires_reservations_and_preserves_committed_grant_and_link() -> Result<()> {
    use rusqlite::params;
    let (root, _cleanup) = temp_root("target-reopen");
    let app = crate::checks::sealed_check(&root, false, "/usr/bin/true", "missing")?;
    let lock = crate::database::InstanceLock::acquire(&app.paths)?;
    let db = app.store.admission_connection()?;
    let live = Some(app.store.compatibility_bundles.as_ref());
    let (compare, replay) = saved_comparison(&db, false)?;
    let proposal = &compare.operation_id;
    let version = compare.target.task_version;
    let add = json!({"action":"grant","quote_version":version,
        "rounds":{"plan":0,"code":1,"final_review":0}});
    for decision in [
        add.clone(),
        json!({"action":"hold"}),
        json!({"action":"verify"}),
        json!({"action":"approve","manual":true,"verification_id":NEXT_BOOT}),
        json!({"action":"inspect_integration"}),
        json!({"action":"record_integration","inspection_id":NEXT_BOOT}),
    ] {
        let request = admitted(&db, version, Some(proposal), decision)?;
        if matches!(request.decision, Decision::Grant { .. }) {
            let tx = db.unchecked_transaction()?;
            history::mark_uncertain(&tx, &history::matching(&tx, &request)?.unwrap(), None)?;
            tx.commit()?;
        }
        recover(&app, &lock)?;
        assert_eq!(
            history::matching(&db, &request)?.unwrap().receipt.state,
            State::Interrupted
        );
        if matches!(request.decision, Decision::RecordIntegration { .. }) {
            let Reservation::Existing(receipt) = reserve(&db, &request, live, NEXT_BOOT)? else {
                panic!("An interrupted recording must not run again")
            };
            let result = response(&db, receipt, None)?;
            assert_eq!(result["receipt"]["state"], "interrupted");
            assert!(result["report"]["inspection"].is_null());
            assert!(integration::recorded(&db, &request.target)?.is_none());
            assert!(db.query_row(
                "SELECT state='running' FROM claims WHERE task_id='t' AND attempt_id='a'",
                [],
                |r| r.get::<_, bool>(0),
            )?);
            let mut other = request;
            other.target.attempt_id = Some("other".into());
            assert!(reserve(&db, &other, live, NEXT_BOOT).is_err());
        }
    }
    let grant = admitted(&db, version, Some(proposal), add)?;
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO target_grants(operation_id,proposal_id,quote_version,code,disposition)
         VALUES(?1,?2,?3,1,'proposed')",
        params![grant.operation_id, proposal, version],
    )?;
    tx.execute("UPDATE tasks SET version=version+1 WHERE id='t'", [])?;
    history::finish(&tx, &grant, State::Applied, None, None)?;
    tx.commit()?;
    let link = admitted(
        &db,
        version + 1,
        Some(proposal),
        json!({"action":"link","quote_version":version+1,
            "changed_scope":true,"replay":"unpublished","revisions":[replay.original.commit]}),
    )?;
    let tx = db.unchecked_transaction()?;
    record_link(&tx, &link, &Proof::Replay(vec![replay]))?;
    tx.commit()?;
    drop(db);
    let revision = app.store.state_revision()?;
    recover(&app, &lock)?;
    let reopened = app.store.admission_connection()?;
    for request in [&grant, &link] {
        let Reservation::Existing(receipt) = reserve(&reopened, request, None, NEXT_BOOT)? else {
            panic!("A committed request must not run again")
        };
        let result = response(&reopened, receipt, None)?;
        assert_eq!(result["receipt"]["request"], json!(request));
        assert_eq!(result["receipt"]["state"], "applied");
        assert_eq!(result["report"]["target"]["task_version"], version + 1);
        assert_eq!(result["report"]["proposal_id"], *proposal);
        assert_eq!(result["report"]["actions"], json!([]));
    }
    assert_eq!(app.store.state_revision()?, revision);
    Ok(())
}

#[test]
fn held_history_accepts_only_its_reserved_grant_or_limit() -> Result<()> {
    let (root, _cleanup) = temp_root("held-grant-read");
    let (store, _checks) = seeded_drain_service(&root, "ordinary");
    let db = store.admission_connection()?;
    let mut source = super::super::tests::checkpoint().source;
    source.task_id = "t".into();
    source.attempt_id = "a".into();
    let proposal = Uuid::new_v4().to_string();
    for decision in [
        json!({"action":"grant","quote_version":1,"rounds":{"plan":0,"code":1,"final_review":0}}),
        json!({"action":"set_limit","quote_version":1,"delivery_cap":7}),
        json!({"action":"cancel_link","link_id":Uuid::new_v4().to_string()}),
    ] {
        let tx = db.unchecked_transaction()?;
        tx.pragma_update(None, "defer_foreign_keys", true)?;
        let body = json!({
            "kind":"target_review","operation_id":Uuid::new_v4().to_string(),
            "target":{"project_id":"p","task_id":"t","attempt_id":"a","task_version":1},
            "proposal_id":proposal,"authorization":"a".repeat(64),"decision":decision
        });
        let mut request = wire::command(wire::COMMAND, &body)?;
        let allowed = |own: Option<&Command>, lifecycle: &str| {
            checkpoint::retained_read(&tx, own, &proposal, "p", &source, lifecycle)
        };
        assert!(allowed(None, "backlog")?);
        tx.execute(
            "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
                action,proposal_id,request_hash,state,result_json,created_at)
             VALUES(?1,'t','a',1,?2,?3,?4,'pending',?5,'now')",
            rusqlite::params![
                request.operation_id,
                decision["action"].as_str(),
                proposal,
                request.request_hash()?,
                json!({"request":body}).to_string()
            ],
        )?;
        assert_eq!(
            allowed(Some(&request), "backlog")?,
            decision["action"] != "cancel_link"
        );
        assert!(!allowed(None, "backlog")?);
        assert!(!allowed(Some(&request), "ready")?);
        let entry = history::matching(&tx, &request)?.unwrap();
        request.authorization = "b".repeat(64);
        assert!(!allowed(Some(&request), "backlog")?);
        request.operation_id = Uuid::new_v4().to_string();
        assert!(!allowed(Some(&request), "backlog")?);
        history::mark_uncertain(&tx, &entry, None)?;
        assert!(!allowed(Some(&entry.receipt.request), "backlog")?);
        assert!(!allowed(None, "backlog")?);
    }
    Ok(())
}
