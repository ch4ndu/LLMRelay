use super::*;
use crate::store::{read_state_revision, APPLICATION_ID, CURRENT_SCHEMA_VERSION};
use crate::workflow::task_access::{LocalResult, State, Status};
use crate::workflow::{start, task_access};
use serde_json::json;

#[test]
fn choices_keep_ordinary_rules_and_require_human_single_agent_review() -> Result<()> {
    let checks = Choices {
        checks: Checks::Reviewed,
        ..Choices::default()
    };
    checks.validate(WorkflowFamily::SingleAgent, TaskKind::Ordinary)?;
    assert_eq!(checks.start, Start::FollowQueue);
    assert!(!Access::Limited(checks).covers_commands());
    assert_eq!(checks.completion, Completion::Human);
    assert!(checks
        .validate(WorkflowFamily::Trip, TaskKind::Replacement)
        .is_err());
    Choices {
        start: Start::WhenEligible,
        ..checks
    }
    .validate(WorkflowFamily::Trip, TaskKind::Replacement)?;
    let local = Choices {
        completion: Completion::Local,
        ..checks
    };
    assert!(local
        .validate(WorkflowFamily::SingleAgent, TaskKind::Ordinary)
        .is_err());
    assert!(local
        .validate(WorkflowFamily::Trip, TaskKind::ReviewRequired)
        .is_err());
    assert_eq!(local.applicable_to(WorkflowFamily::SingleAgent), checks);
    let limited = Choices {
        start: Start::WhenEligible,
        commands: Commands::Covered,
        progression: Progression::ReviewedTrip,
        ..local
    };
    limited.validate(WorkflowFamily::Trip, TaskKind::Ordinary)?;
    assert!(!limited.resumes_automatically());
    let full = Choices {
        completion: Completion::LocalWithFullAccess,
        ..limited
    };
    full.validate(WorkflowFamily::Trip, TaskKind::Ordinary)?;
    assert!(full.resumes_automatically());
    assert!(Access::Limited(full).reserves_local_review());
    assert_eq!(
        full.applicable_to(WorkflowFamily::SingleAgent),
        Choices::default()
    );
    for (family, task, choices) in [
        (WorkflowFamily::SingleAgent, TaskKind::Ordinary, full),
        (WorkflowFamily::Trip, TaskKind::Replacement, full),
        (WorkflowFamily::Trip, TaskKind::ReviewRequired, full),
    ]
    .into_iter()
    .chain(
        [
            Choices {
                start: Start::FollowQueue,
                ..full
            },
            Choices {
                commands: Commands::Ordinary,
                ..full
            },
            Choices {
                checks: Checks::Ask,
                ..full
            },
            Choices {
                progression: Progression::Manual,
                ..full
            },
        ]
        .map(|partial| (WorkflowFamily::Trip, TaskKind::Ordinary, partial)),
    ) {
        assert!(choices.validate(family, task).is_err(), "{choices:?}");
    }
    let mut raw = serde_json::to_value(checks)?;
    raw["completion"] = json!(null);
    assert!(serde_json::from_value::<Choices>(raw).is_err());
    Ok(())
}

#[test]
fn readonly_schema_six_does_not_install_terms() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("prior-access");
    std::fs::create_dir(&root)?;
    let path = root.join("state.sqlite3");
    let mut db = Connection::open(&path)?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    db.pragma_update(None, "application_id", APPLICATION_ID)?;
    db.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
    let scope = reviewed_task(&db)?;
    let tx = db.transaction()?;
    queued_row(&tx, &scope, &scope.hash)?;
    tx.commit()?;
    drop(db);
    let count = |store: Store| -> Result<i64> {
        let db = store.lock()?;
        assert_eq!(queued(&db, &store, "g")?, Access::Legacy);
        assert!(crate::delivery::summaries(&db)?.is_empty());
        assert!(Status::saved(&db, &store, "t")?.is_none());
        Ok(db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN
               ('task_access_terms','task_local_acceptance','locally_accepted_results')",
            [],
            |row| row.get(0),
        )?)
    };
    assert_eq!(count(Store::open_current_readonly(&path)?)?, 0);
    assert_eq!(count(Store::open_current_writable(&path)?)?, 3);
    assert_eq!(count(Store::open_current_readonly(&path)?)?, 3);
    Ok(())
}

fn reviewed_task(db: &Connection) -> Result<Scope> {
    db.execute_batch(
        r#"INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
           VALUES('p','Project','/fixture','repo','base','now','now');
           INSERT INTO tasks(id,project_id,title,lifecycle,version,created_at,updated_at)
           VALUES('t','p','Task','ready',2,'now','now');
           INSERT INTO task_workflow_selections(task_id,family,selection_revision,selection_hash,admission_state,created_at,updated_at)
           VALUES('t','trip',1,'selection','draft','now','now');
           INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at)
           SELECT value,'t',value,1,'{"provider":"codex"}','now' FROM json_each(
             '["manager","explorer","plan_reviewer","implementer","code_reviewer","final_verifier"]');
           INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review)
           VALUES('t','main','base','{"branch":"main","base":"base","checkout":{},"policy":"local","inputs":{},"copies":[],"commands":[]}',0);"#,
    )?;
    Scope::load(db, "t", 2)
}

fn queued_row(tx: &Transaction<'_>, scope: &Scope, hash: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,folder,scope_hash,state,created_at)
         VALUES('g','t',2,?1,?2,?3,'queued','now')",
        params![scope.attempt, scope.folder, hash],
    )?;
    receipt(
        tx,
        &json_hash(&hash)?,
        json!({
            "operation_id":"g", "entity_kind":"task", "entity_id":"t", "version":2, "state":"ready",
            "detail":{"task_access":true,"grant_id":"g","scope_hash":hash}
        }),
    )
}

fn receipt(tx: &Transaction<'_>, hash: &str, result: serde_json::Value) -> Result<()> {
    let result = result.to_string();
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,new_version,detail_json,created_at)
         VALUES('audit-'||json_extract(?1,'$.operation_id'),json_extract(?1,'$.operation_id'),
           'human','human.command.applied','task','t',json_extract(?1,'$.version'),?1,'now')",
        [&result],
    )?;
    tx.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES(json_extract(?2,'$.operation_id'),'human_control','human_command',?1,?2,'now')",
        params![hash, result],
    )?;
    Ok(())
}

fn reserved_rows(tx: &Transaction<'_>, store: &Store) -> Result<task_access::CheckedGrant> {
    let start = start::Request::read(tx, "t")?;
    let checked =
        task_access::checked_grant(tx, &store.compatibility_bundles, "t", start.as_ref())?
            .expect("the grant must pass the original queue checks");
    tx.execute_batch(
        r#"UPDATE task_workspace_plans SET reserved_base='base';
           INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           SELECT reserved_attempt,task_id,'context','planning','base',1,'workspace_reserved','now','now' FROM task_access_grants;
           INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
           SELECT 'w',reserved_attempt,'repo',folder,'base','base',
             '{"workspace_ownership":"owned_worktree","workspace_mode":"isolated_worktree"}','reserved','now','now'
           FROM task_access_grants;"#,
    )?;
    crate::workspace::branch::reserve(tx, checked.attempt(), None)?;
    Ok(checked)
}

fn bind(tx: &Transaction<'_>, store: &Store, checked: &task_access::CheckedGrant) -> Result<()> {
    task_access::bind_attempt_in(
        tx,
        &store.compatibility_bundles,
        "t",
        checked.attempt(),
        checked,
    )
}

fn running_rows(tx: &Transaction<'_>, store: &Store) -> Result<()> {
    running_rows_after(tx, store, || Ok(()))
}

fn running_rows_after(
    tx: &Transaction<'_>,
    store: &Store,
    before_bind: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let checked = reserved_rows(tx, store)?;
    before_bind()?;
    bind(tx, store, &checked)?;
    tx.execute_batch(
        "DELETE FROM task_start_requests;
         UPDATE tasks SET lifecycle='in_progress',version=version+1;
         UPDATE attempts SET phase='checks',status='running';
         UPDATE workspaces SET state='ready',worktree_head='head';
         UPDATE task_branch_owners SET state='owned',head='head';
         INSERT INTO delivery_workspaces SELECT workspace_id,'physical-checkout' FROM task_branch_owners;",
    )?;
    Ok(())
}

fn decision(db: &Connection, store: &Store) -> Result<crate::domain::DecisionExplanation> {
    let (mut decisions, _) =
        crate::scheduler::read_only_decisions(db, &store.compatibility_bundles, &store.cleanup)?;
    assert_eq!(decisions.len(), 1);
    Ok(decisions.remove(0))
}

/// Occupies a task place. Insert it before any delivery hold, which refuses new claims.
const OTHER_TASK_RUNNING: &str =
    "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
       VALUES('busy','p','Busy','in_progress','now','now');
     INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
       VALUES('busy','busy','context','planning','base',1,'running','now','now');
     INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
       VALUES('busy','busy','busy','repo','running','now','now');";

fn hold_delivery(db: &Connection, repository: Option<&str>) -> Result<()> {
    db.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES('publication','published','pull_request_v5','hash',
           json_object('state','interrupted','sequence',1,'repository_identity',?1),'now')",
        [repository],
    )?;
    Ok(())
}

/// Checks the saved owner against the scheduler's own decision for the same rows.
fn assert_start_waits_on(
    db: &Connection,
    store: &Store,
    reason: Option<&str>,
    case: &str,
) -> Result<()> {
    let decision = decision(db, store)?;
    let by_person = match reason {
        Some(reason) => {
            assert_eq!(decision.reason_code, reason, "{case}");
            decision.primary_blocker.expect("a held start").owner
                == crate::domain::DecisionOwner::Human
        }
        None => {
            assert!(passed_queue(db, store)?, "{case}: {}", decision.reason_code);
            assert_ne!(decision.reason_code, "scheduler.delivery_pending", "{case}");
            false
        }
    };
    assert_eq!(Status::saved_ready(db, store, "t")?.1, by_person, "{case}");
    Ok(())
}

/// Checks delivery, capacity and restore holds for a start that would otherwise leave the queue.
/// A limited grant names the restore it was reviewed under, so a later one leaves it stale.
fn assert_requested_start_holds(
    tx: &mut Transaction<'_>,
    store: &Store,
    after_restore: Option<&str>,
) -> Result<()> {
    for (busy, repository, reason) in [
        (
            false,
            Some(Some("repo")),
            Some("scheduler.delivery_pending"),
        ),
        (false, Some(None), Some("scheduler.delivery_pending")),
        (false, Some(Some("other")), None),
        (false, None, None),
        (
            true,
            Some(Some("repo")),
            Some("scheduler.project_capacity_full"),
        ),
    ] {
        let held = tx.savepoint()?;
        if busy {
            held.execute_batch(OTHER_TASK_RUNNING)?;
            held.execute("INSERT INTO project_capacity VALUES('p',1)", [])?;
        }
        if let Some(repository) = repository {
            hold_delivery(&held, repository)?;
        }
        let case = format!("requested {busy} {repository:?}");
        assert_start_waits_on(&held, store, reason, &case)?;
    }
    let held = tx.savepoint()?;
    held.execute(
        "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
         VALUES('database-restore-hold','attention_required',
           '{\"operation_id\":\"00000000-0000-4000-8000-000000000001\"}','now','now')",
        [],
    )?;
    assert!(Status::saved_ready(&held, store, "t")?.1);
    held.execute(
        "UPDATE recovery_records SET state='resolved_quiescent',resolved_at='now'
         WHERE id='database-restore-hold' AND state='attention_required'",
        [],
    )?;
    assert_start_waits_on(&held, store, after_restore, "restore released")
}

fn passed_queue(db: &Connection, store: &Store) -> Result<bool> {
    Ok(decision(db, store)?
        .prerequisites
        .iter()
        .any(|p| p.code == "scheduler.queue_admission"))
}

#[test]
fn eligible_start_obeys_holds_and_expired_access_cannot_fall_back_to_automatic() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("eligible-start");
    std::fs::create_dir_all(root.join("state"))?;
    let store = Store::open(&root.join("state/state.sqlite3"))?;
    let mut db = store.lock()?;
    let scope = reviewed_task(&db)?;
    let choices = Choices {
        start: Start::WhenEligible,
        ..Choices::default()
    };
    let terms = Terms::review(&db, &store.compatibility_bundles, "t", &scope, choices)?;
    let tx = db.transaction()?;
    queued_row(&tx, &scope, &terms.scope_hash)?;
    terms.save(&tx, "g", &json_hash(&terms.scope_hash)?)?;
    assert!(passed_queue(&tx, &store)?);
    assert!(start::require_available(&tx, &store.compatibility_bundles, "t").is_err());
    tx.execute("UPDATE tasks SET attention='paused'", [])?;
    assert!(!passed_queue(&tx, &store)?);
    tx.execute_batch(
        "UPDATE tasks SET attention='none';
         UPDATE projects SET queue_paused=0;
         UPDATE task_access_grants SET state='expired';",
    )?;
    assert_eq!(
        decision(&tx, &store)?.reason_code,
        "scheduler.task_access_stale"
    );
    Ok(())
}

#[test]
fn saved_start_waits_for_a_person_only_when_the_scheduler_does() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("saved-start");
    std::fs::create_dir_all(root.join("state"))?;
    let store = Store::open(&root.join("state/state.sqlite3"))?;
    let mut db = store.lock()?;
    let scope = reviewed_task(&db)?;
    db.execute_batch(
        "INSERT INTO project_run_controls(project_id,started_at,paused,start_limit,failure_limit,
           concurrency_limit,hold_checks) VALUES('p','now',0,10,3,1,0)",
    )?;
    let set = |db: &Connection, manual: bool, stopped: bool, attention: &str| -> Result<()> {
        db.execute("UPDATE projects SET queue_paused=?1", [manual])?;
        db.execute("UPDATE project_run_controls SET paused=?1", [stopped])?;
        db.execute("UPDATE tasks SET attention=?1", [attention])?;
        Ok(())
    };
    // None is no grant and Some(None) is a legacy Full grant.
    for (grant, waits_in_manual) in [
        (None, true),
        (Some(None), false),
        (Some(Some(Start::FollowQueue)), true),
        (Some(Some(Start::WhenEligible)), false),
    ] {
        let terms = match grant.flatten() {
            Some(start) => {
                let choices = Choices {
                    start,
                    checks: Checks::Reviewed,
                    ..Choices::default()
                };
                Some(Terms::review(
                    &db,
                    &store.compatibility_bundles,
                    "t",
                    &scope,
                    choices,
                )?)
            }
            None => None,
        };
        let mut tx = db.transaction()?;
        if grant.is_some() {
            let hash = terms
                .as_ref()
                .map_or(&scope.hash, |terms| &terms.scope_hash);
            queued_row(&tx, &scope, hash)?;
            if let Some(terms) = &terms {
                terms.save(&tx, "g", &json_hash(hash)?)?;
            }
        }
        for (manual, stopped, attention, expected) in [
            (true, false, "none", waits_in_manual),
            (false, false, "none", false),
            (false, false, "queued_capacity", false),
            (false, true, "none", true),
            // One queue step is available only to a task without its own grant.
            (true, true, "run_next_requested", grant.is_some()),
        ] {
            set(&tx, manual, stopped, attention)?;
            let (status, needs_person) = Status::saved_ready(&tx, &store, "t")?;
            assert_eq!(needs_person, expected, "{manual} {stopped} {attention}");
            assert_eq!(status, Status::saved(&tx, &store, "t")?);
        }
        let delivery = "scheduler.delivery_pending";
        // Run limits apply only to a start that leaves the queue by itself.
        let (manual_held, manual_full) = if waits_in_manual {
            ("scheduler.queue_paused", "scheduler.global_capacity_full")
        } else {
            (delivery, "scheduler.project_capacity_full")
        };
        for (setup, queue_manual, stopped, repository, reason) in [
            ("", false, false, Some("repo"), Some(delivery)),
            ("", false, false, None, Some(delivery)),
            ("", false, false, Some("other"), None),
            ("", true, false, Some("repo"), Some(manual_held)),
            ("", false, true, Some("repo"), Some("scheduler.run_paused")),
            (
                OTHER_TASK_RUNNING,
                false,
                false,
                Some("repo"),
                Some("scheduler.project_capacity_full"),
            ),
            (
                OTHER_TASK_RUNNING,
                false,
                true,
                Some("repo"),
                Some("scheduler.run_paused"),
            ),
            (
                OTHER_TASK_RUNNING,
                true,
                false,
                Some("repo"),
                Some(manual_full),
            ),
        ] {
            let held = tx.savepoint()?;
            set(&held, queue_manual, stopped, "none")?;
            held.execute_batch(setup)?;
            held.execute("UPDATE task_capacity SET global_limit=1", [])?;
            hold_delivery(&held, repository)?;
            let case = format!("{waits_in_manual} {queue_manual} {stopped} {repository:?}");
            assert_start_waits_on(&held, &store, reason, &case)?;
            if reason == Some(delivery) {
                held.execute(
                    "UPDATE operation_receipts SET result_json=json_set(result_json,'$.state','merged')
                     WHERE operation_kind='pull_request_v5'",
                    [],
                )?;
                assert_start_waits_on(&held, &store, None, &case)?;
            }
            held.execute(
                "UPDATE task_workflow_selections SET workspace_mode='main_checkout'",
                [],
            )?;
            assert_start_waits_on(
                &held,
                &store,
                Some("scheduler.main_checkout_retired"),
                &case,
            )?;
        }
        set(&tx, true, true, "run_next_requested")?;
        if grant.is_some() {
            let held = tx.savepoint()?;
            held.execute_batch(OTHER_TASK_RUNNING)?;
            held.execute("UPDATE task_capacity SET global_limit=1", [])?;
            assert_start_waits_on(
                &held,
                &store,
                Some("scheduler.task_access_stale"),
                "a stale grant precedes capacity",
            )?;
        } else {
            assert_requested_start_holds(&mut tx, &store, None)?;
        }
        set(&tx, false, false, "none")?;
        tx.execute("UPDATE task_access_grants SET state='expired'", [])?;
        let needs_person =
            |db: &Connection| -> Result<bool> { Ok(Status::saved_ready(db, &store, "t")?.1) };
        assert_eq!(needs_person(&tx)?, terms.is_some());
        // A later queue entry makes the ended grant history.
        tx.execute("UPDATE tasks SET version=version+2", [])?;
        assert!(!needs_person(&tx)?);
        if grant.is_none() {
            let reviewed = Scope::reviewed(&tx, "t", 5, true, None)?;
            tx.execute("UPDATE tasks SET version=5", [])?;
            start::record(
                &tx,
                &store.compatibility_bundles,
                reviewed,
                "t",
                5,
                "start",
                Some("main"),
            )?;
            assert_requested_start_holds(&mut tx, &store, None)?;
        }
        tx.rollback()?;
    }
    Ok(())
}

#[test]
fn running_grant_separates_agent_commands_from_reviewed_checks() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("access-execution");
    std::fs::create_dir_all(root.join("state"))?;
    let store = Store::open(&root.join("state/state.sqlite3"))?;
    let mut db = store.lock()?;
    reviewed_task(&db)?;
    db.execute_batch(
        "UPDATE projects SET queue_paused=0;
         INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
             preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
           VALUES('config','p',1,'active','{}','{}','{}','{}','source','overlay','configuration','now');
         INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,active_config_revision_id,updated_at)
           VALUES('p','ready','','application','config','now');
         INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,
             executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
           VALUES('local','p','config','local','test','structured_argv','/fixture/check','[]','.',10,'[]','[]','{}','Local');",
    )?;
    let scope = Scope::load(&db, "t", 2)?;
    let bundles = &store.compatibility_bundles;
    let mut bindings = std::collections::BTreeSet::new();
    for (commands, checks, progression) in [
        (Commands::Covered, Checks::Ask, Progression::Manual),
        (Commands::Ordinary, Checks::Reviewed, Progression::Manual),
        (Commands::Ordinary, Checks::Ask, Progression::ReviewedTrip),
    ] {
        let choices = Choices {
            commands,
            checks,
            progression,
            ..Choices::default()
        };
        let terms = Terms::review(&db, bundles, "t", &scope, choices)?;
        let tx = db.transaction()?;
        queued_row(&tx, &scope, &terms.scope_hash)?;
        terms.save(&tx, "g", &json_hash(&terms.scope_hash)?)?;
        running_rows(&tx, &store)?;
        let current = || task_access::LimitedAccess::saved(&tx, bundles, &scope.attempt);
        let proof = current()?.expect("bound limited grant");
        assert_eq!(
            proof.command_grant(),
            (commands == Commands::Covered).then_some("g")
        );
        assert_eq!(proof.allows_command_rules(), commands == Commands::Ordinary);
        assert_eq!(
            proof.check_grant(false, "local"),
            (checks == Checks::Reviewed).then_some("g")
        );
        assert!(proof.check_grant(true, "local").is_none());
        assert!(proof.check_grant(false, "other").is_none());
        assert_eq!(
            proof.progression_grant(),
            (progression == Progression::ReviewedTrip).then_some("g")
        );
        assert!(matches!(
            task_access::pause_evidence(&tx, bundles, &scope.attempt)?,
            task_access::PauseEvidence::RequiresInspection { .. }
        ));
        assert!(task_access::check_access_binding(&tx, &scope.attempt)?.is_none());
        let target = || task_access::LimitedAccess::target_binding(&tx, bundles, &scope.attempt);
        assert_eq!(target()?.as_deref(), Some(proof.binding()));
        assert!(bindings.insert(proof.binding().to_owned()));
        if progression == Progression::ReviewedTrip {
            tx.execute("UPDATE tasks SET version=version+1", [])?;
            assert_ne!(target()?.expect("updated target"), proof.binding());
            tx.execute("UPDATE task_access_grants SET attempt_id=NULL", [])?;
            assert!(target().is_err());
            assert!(task_access::recheck_prepared_access(&tx, bundles, &scope.attempt).is_err());
            assert_eq!(
                task_access::restart_allowed_in(&tx, bundles, &scope.attempt, false)?,
                Some(false)
            );
        } else if checks == Checks::Reviewed {
            tx.execute("UPDATE trip_verification_checks SET timeout_seconds=11", [])?;
            assert!(target().is_err());
        } else {
            tx.execute("UPDATE task_access_grants SET state='revoked'", [])?;
            assert!(target()?.is_none());
        }
        assert!(current().is_err());
        assert!(task_access::LimitedAccess::invocation_link(&tx, &scope.attempt)?.is_some());
        tx.rollback()?;
    }
    Ok(())
}

#[test]
fn limited_scope_keeps_its_reservation_through_start_and_blocks_uncovered_execution() -> Result<()>
{
    let (root, _cleanup) = crate::checks::temp_root("access-terms");
    std::fs::create_dir_all(root.join("state"))?;
    let path = root.join("state/state.sqlite3");
    let store = Store::open(&path)?;
    let mut db = store.lock()?;
    let scope = reviewed_task(&db)?;
    let attempt = scope.attempt.as_str();
    start::require_available(&db, &store.compatibility_bundles, "t")?;
    assert_eq!(decision(&db, &store)?.reason_code, "scheduler.queue_paused");
    let tx = db.transaction()?;
    queued_row(&tx, &scope, &scope.hash)?;
    assert_eq!(queued(&tx, &store, "g")?, Access::Legacy);
    assert!(start::require_available(&tx, &store.compatibility_bundles, "t").is_err());
    assert!(passed_queue(&tx, &store)?);
    running_rows(&tx, &store)?;
    task_access::recheck_grant_in(&tx, attempt, "g")?;
    let row = task_access::grant_row(&tx, attempt, true)?.unwrap();
    task_access::PermissionGrant::review(&tx, &row)?;
    assert!(task_access::check_access_binding(&tx, attempt)?.is_some());
    tx.rollback()?;

    let choices = Choices {
        completion: Completion::Local,
        ..Choices::default()
    };
    let terms = Terms::review(&db, &store.compatibility_bundles, "t", &scope, choices)?;
    let request = json_hash(&terms.scope_hash)?;
    let tx = db.transaction()?;
    queued_row(&tx, &scope, &terms.scope_hash)?;
    assert!(queued(&tx, &store, "g").is_err());
    tx.execute(
        "INSERT INTO task_access_terms(grant_id,terms_version,choices_json,request_hash)
         VALUES('g',?1,?2,?3)",
        params![
            VERSION,
            serde_json::to_string(&Choices::default())?,
            request
        ],
    )?;
    assert!(queued(&tx, &store, "g").is_err());
    tx.rollback()?;
    let state = |db: &Connection| -> Result<Option<State>> {
        Ok(Status::saved(db, &store, "t")?.map(|status| status.state))
    };
    let tx = db.transaction()?;
    queued_row(&tx, &scope, &terms.scope_hash)?;
    let revision = read_state_revision(&tx)?;
    terms.save(&tx, "g", &request)?;
    let saved = read_state_revision(&tx)?;
    assert!(saved > revision);
    terms.replay(&tx, &store, "g", &request)?;
    assert!(terms
        .replay(&tx, &store, "g", &json_hash(&"other")?)
        .is_err());
    assert_eq!(read_state_revision(&tx)?, saved);
    assert!(tx
        .execute("UPDATE task_access_terms SET choices_json='{}'", [])
        .is_err());
    start::require_available(&tx, &store.compatibility_bundles, "t")?;
    assert!(reservation::prepare_reviewed_start(&tx, "t").is_err());
    let waiting = decision(&tx, &store)?;
    assert_eq!(waiting.reason_code, "scheduler.queue_paused");
    assert!(!waiting
        .control_policy
        .allowed_controls
        .iter()
        .any(|c| c == "run_next"));
    assert_eq!(state(&tx)?, Some(State::Waiting));
    tx.commit()?;
    let tx = db.transaction()?;
    assert!(running_rows(&tx, &store).is_err());
    tx.rollback()?;
    let tx = db.transaction()?;
    tx.execute("UPDATE projects SET queue_paused=0", [])?;
    assert!(passed_queue(&tx, &store)?);
    running_rows(&tx, &store)?;
    tx.rollback()?;
    for edit in [
        "UPDATE tasks SET version=version+1",
        "UPDATE tasks SET description='different'",
        "UPDATE task_access_grants SET reserved_attempt='other'",
        "UPDATE task_access_grants SET state='revoked'",
        "UPDATE tasks SET lifecycle='backlog',version=version+1",
        "DELETE FROM operation_receipts",
    ] {
        let tx = db.transaction()?;
        tx.execute(edit, [])?;
        assert!(terms.replay(&tx, &store, "g", &request).is_err(), "{edit}");
        assert_ne!(state(&tx)?, Some(State::Waiting), "{edit}");
        tx.rollback()?;
    }
    let mut tx = db.transaction()?;
    let reviewed = Scope::reviewed(&tx, "t", 3, true, None)?;
    task_access::advance_start_in(&tx, &store.compatibility_bundles, "t")?;
    tx.execute("UPDATE tasks SET version=3", [])?;
    start::record(
        &tx,
        &store.compatibility_bundles,
        reviewed,
        "t",
        3,
        "start",
        Some("main"),
    )?;
    assert_eq!(
        decision(&tx, &store)?.reason_code,
        "scheduler.task_access_stale"
    );
    assert_eq!(state(&tx)?, Some(State::Blocked));
    assert!(Status::saved_ready(&tx, &store, "t")?.1);
    receipt(
        &tx,
        &json_hash(&"start")?,
        json!({
            "operation_id":"start", "entity_kind":"task", "entity_id":"t", "version":3,
            "state":"start_requested", "detail":{"start_id":"start"}
        }),
    )?;
    assert!(passed_queue(&tx, &store)?);
    assert_eq!(state(&tx)?, Some(State::Waiting));
    assert!(!Status::saved_ready(&tx, &store, "t")?.1);
    assert_requested_start_holds(&mut tx, &store, Some("scheduler.task_access_stale"))?;
    tx.commit()?;
    let tx = db.transaction()?;
    let checked = reserved_rows(&tx, &store)?;
    tx.execute("UPDATE task_access_grants SET state='revoked'", [])?;
    assert!(bind(&tx, &store, &checked).is_err());
    tx.rollback()?;
    let tx = db.transaction()?;
    tx.execute("UPDATE task_start_requests SET branch='other'", [])?;
    assert!(!passed_queue(&tx, &store)?);
    assert_eq!(state(&tx)?, Some(State::Blocked));
    start::withdraw(&tx, "withdraw", "t", 3, "now")?;
    assert!(!task_access::has_grant(&tx, "t")?);
    assert!(!start::pending(&tx, "t")?);
    tx.rollback()?;
    let tx = db.transaction()?;
    running_rows(&tx, &store)?;
    assert_eq!(
        running(&tx, &store, "g", attempt)?,
        Access::Limited(choices)
    );
    assert!(task_access::recheck_grant_in(&tx, attempt, "g").is_err());
    let row = task_access::grant_row(&tx, attempt, true)?.unwrap();
    assert!(task_access::PermissionGrant::review(&tx, &row).is_err());
    assert!(task_access::check_access_binding(&tx, attempt)?.is_none());
    task_access::recheck_prepared_access(&tx, &store.compatibility_bundles, attempt)?;
    let active =
        task_access::LimitedAccess::target_binding(&tx, &store.compatibility_bundles, attempt)?
            .unwrap();
    assert_eq!(state(&tx)?, Some(State::Active));
    tx.execute("UPDATE tasks SET attention='pause_requested'", [])?;
    let paused =
        task_access::LimitedAccess::target_binding(&tx, &store.compatibility_bundles, attempt)?
            .unwrap();
    assert_ne!(paused, active);
    assert_eq!(state(&tx)?, Some(State::Paused));
    assert!(
        task_access::recheck_prepared_access(&tx, &store.compatibility_bundles, attempt).is_err()
    );
    tx.execute("UPDATE tasks SET attention='none'", [])?;
    assert_eq!(
        task_access::restart_allowed_in(&tx, &store.compatibility_bundles, attempt, true)?,
        Some(false)
    );
    tx.execute_batch(
        "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,workspace_id,candidate_head)
         SELECT 's',id,'accepted','base','candidate','{}',1,'now','w','head' FROM attempts;
         UPDATE attempts SET phase='awaiting_human_review',accepted_snapshot_id='s',candidate_hash='candidate';",
    )?;
    tx.commit()?;
    let handoff = Handoff {
        grant: "g",
        attempt,
        review_version: 5,
        snapshot: "s",
        candidate: "candidate",
        evidence_hash: &json_hash(&"review")?,
    };
    let review =
        "UPDATE tasks SET lifecycle='awaiting_review',attention='needs_human_review',version=5";
    let tx = db.transaction()?;
    tx.execute(review, [])?;
    assert!(!handoff.pending(&tx, &store)?);
    assert!(handoff.bind(&tx, &store).is_err());
    tx.rollback()?;
    let tx = db.transaction()?;
    handoff.bind(&tx, &store)?;
    tx.execute(review, [])?;
    assert!(running(&tx, &store, "g", attempt).is_err());
    tx.commit()?;
    drop(db);
    drop(store);

    let store = Store::open_current_writable(&path)?;
    let mut db = store.lock()?;
    assert!(handoff.pending(&db, &store)?);
    let different = Handoff {
        evidence_hash: "changed",
        ..handoff
    };
    assert!(!different.pending(&db, &store)?);
    let status = |db: &Connection| -> Result<Status> {
        Status::saved(db, &store, "t")?.context("missing status")
    };
    assert_eq!(status(&db)?.state, State::Blocked);
    let tx = db.transaction()?;
    assert!(task_access::revoke_in(&tx, "withdraw", "t", 4, "g", "now").is_err());
    let withdrawn = task_access::revoke_in(&tx, "withdraw", "t", 5, "g", "now")?;
    assert_eq!(withdrawn.version, Some(5));
    receipt(
        &tx,
        &json_hash(&"withdraw")?,
        serde_json::to_value(&withdrawn)?,
    )?;
    assert_eq!(status(&tx)?.state, State::Withdrawn);
    assert!(!handoff.pending(&tx, &store)?);
    assert!(LocalResult::next(&tx)?.is_none());
    assert!(task_access::revoke_in(&tx, "again", "t", 5, "g", "now").is_err());
    tx.rollback()?;
    let tx = db.transaction()?;
    let result = LocalResult::next(&tx)?.context("missing result")?;
    assert!(result.decline(&tx, Refusal::Files, "now")?);
    let declined = status(&tx)?;
    assert_eq!(declined.state, State::Declined);
    assert_eq!(declined.reason, Some(Refusal::Files));
    tx.execute(
        "UPDATE audit_events SET detail_json=json_set(detail_json,'$.reason','private')
         WHERE event_code='task_access.local_declined'",
        [],
    )?;
    assert_eq!(status(&tx)?.state, State::Expired);
    tx.rollback()?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "INSERT INTO task_local_acceptance_receipts
         SELECT 'accepted',grant_id,task_id,reserved_attempt,snapshot_id,candidate_hash,evidence_hash,
           'service',task_version,task_version+1,'now' FROM task_local_acceptance;
         UPDATE task_local_acceptance SET disposition='retired';
         UPDATE tasks SET lifecycle='done',attention='none',version=version+1;
         UPDATE attempts SET status='done';",
    )?;
    assert_eq!(status(&tx)?.state, State::Blocked);
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,
           old_version,new_version,detail_json,created_at)
         SELECT operation_id,operation_id,'service','task_access.local_accepted','task',task_id,
           reviewed_version,accepted_version,json_object('grant_id',grant_id,'attempt_id',attempt_id,
             'snapshot_id',snapshot_id,'candidate_hash',candidate_hash,'evidence_hash',evidence_hash),'now'
         FROM task_local_acceptance_receipts",
        [],
    )?;
    assert_eq!(status(&tx)?.state, State::AcceptedLocally);
    tx.execute("UPDATE attempts SET human_acceptance_at='now'", [])?;
    assert!(Status::saved(&tx, &store, "t")?.is_none());
    tx.rollback()?;
    let tx = db.transaction()?;
    tx.execute_batch(
        r#"INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
           VALUES('database-restore-hold','attention_required','{"operation_id":"00000000-0000-4000-8000-000000000001"}','now','now');
           UPDATE recovery_records SET state='resolved_quiescent';"#,
    )?;
    assert!(handoff.pending(&tx, &store).is_err());
    tx.rollback()?;
    db.execute_batch(
        "UPDATE tasks SET attention='paused'; UPDATE tasks SET attention='needs_human_review';",
    )?;
    drop(db);
    drop(store);
    let store = Store::open_current_readonly(&path)?;
    let db = store.lock()?;
    assert!(!handoff.pending(&db, &store)?);
    let ended = Status::saved(&db, &store, "t")?.context("missing status")?;
    assert_eq!(ended.state, State::Expired);
    Ok(())
}

// The signed catalog tests own the signing fixture and call these grant steps.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(crate) mod signed {
    use super::*;

    fn single_writer(db: &Connection, version: &str) -> Result<()> {
        db.execute_batch(
            r#"INSERT INTO workflow_definitions(id,family,version,content_hash,definition_text,evaluator_id,
                 evaluator_revision,result_schema_revision,check_requirement,provenance,created_at)
               VALUES('definition','single_agent','test','hash','{}','single_agent',1,1,'selected','fixture','now');
               INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
               VALUES('config','p',1,'{}','config-hash','now','now');
               INSERT INTO agent_profiles(id,project_id,display_name,current_revision_id,version,created_at,updated_at)
               VALUES('profile','p','Writer',NULL,1,'now','now');
               INSERT INTO agent_profile_revisions(id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,
                 instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,
                 profile_hash,created_at)
               VALUES('writer','profile',1,'claude','adapter','adapter-hash','model','medium','','instructions',
                 'policy',1,'policy-hash','workspace_write','retained','profile-hash','now');
               INSERT INTO profile_admissions(id,project_id,profile_revision_id,execution_config_revision_id,
                 policy_hash,adapter_hash,session_contract,prepared_scope_hash,state,capability_key,proof_hash,
                 activated_at,created_at,updated_at)
               VALUES('admission','p','writer','config','policy-hash','adapter-hash','retained','prepared',
                 'activated','capability','proof','now','now','now');
               UPDATE task_workflow_selections SET family='single_agent',definition_id='definition',
                 execution_config_revision_id='config',profile_revision_id='writer',check_ids_json='[]';"#,
        )?;
        db.execute(
            "INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,checked_at,proof_json)
             VALUES('capability','claude',?1,'single_agent','single_agent_writer','capability','supported','now','{}')",
            [version],
        )?;
        Ok(())
    }

    pub(crate) fn queue(
        store: &Store,
        single_writer_version: Option<&str>,
        when_eligible: bool,
    ) -> Result<()> {
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        reviewed_task(&tx)?;
        if let Some(version) = single_writer_version {
            single_writer(&tx, version)?;
        }
        let scope = Scope::load(&tx, "t", 2)?;
        let choices = Choices {
            start: if when_eligible {
                Start::WhenEligible
            } else {
                Start::FollowQueue
            },
            checks: Checks::Reviewed,
            ..Choices::default()
        };
        let terms = Terms::review(&tx, &store.compatibility_bundles, "t", &scope, choices)?;
        queued_row(&tx, &scope, &terms.scope_hash)?;
        terms.save(&tx, "g", &json_hash(&terms.scope_hash)?)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn queued_current(store: &Store) -> Result<bool> {
        let db = store.lock()?;
        let request = start::Request::read(&db, "t")?;
        let bundles = &store.compatibility_bundles;
        Ok(task_access::checked_grant(&db, bundles, "t", request.as_ref())?.is_some())
    }

    pub(crate) fn request_start(
        store: &Store,
        before_hash: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let bundles = &store.compatibility_bundles;
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        start::require_available(&tx, bundles, "t")?;
        let reviewed = Scope::reviewed(&tx, "t", 3, true, None)?;
        task_access::advance_start_in(&tx, bundles, "t")?;
        tx.execute("UPDATE tasks SET version=3", [])?;
        before_hash()?;
        start::record(&tx, bundles, reviewed, "t", 3, "start", Some("main"))?;
        receipt(
            &tx,
            &json_hash(&"start")?,
            json!({
                "operation_id":"start", "entity_kind":"task", "entity_id":"t", "version":3,
                "state":"start_requested", "detail":{"start_id":"start"}
            }),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn start_running(
        store: &Store,
        before_bind: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        running_rows_after(&tx, store, before_bind)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn running_current(store: &Store) -> Result<bool> {
        use task_access::{LimitedAccess, LimitedCheck, PauseEvidence};
        let bundles = &store.compatibility_bundles;
        let mut db = store.lock()?;
        let tx = db.transaction()?;
        let attempt: String = tx.query_row(
            "SELECT attempt_id FROM task_access_grants WHERE id='g'",
            [],
            |row| row.get(0),
        )?;
        let current = task_access::recheck_prepared_access(&tx, bundles, &attempt).is_ok();
        let target = LimitedAccess::target_binding(&tx, bundles, &attempt);
        assert_eq!(target.is_ok_and(|binding| binding.is_some()), current);
        let check = LimitedAccess::saved_check(&tx, bundles, &attempt);
        assert_eq!(matches!(check, Ok(Some(LimitedCheck::Live(_)))), current);
        let evidence = task_access::pause_evidence(&tx, bundles, &attempt)?;
        assert_eq!(
            matches!(evidence, PauseEvidence::RequiresInspection { .. }),
            current
        );
        // Withdrawal ends the permission, not the saved link to the grant.
        assert!(LimitedAccess::invocation_link(&tx, &attempt)?.is_some());
        Ok(current)
    }
}
