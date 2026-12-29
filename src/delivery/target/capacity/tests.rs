use super::*;
use crate::delivery::target::{wire, OperationState};
use crate::delivery::Scratch;
use crate::scheduler::run_controls;
use crate::store::{Store, APPLICATION_ID, CURRENT_SCHEMA_VERSION};
use serde_json::json;
use uuid::Uuid;

const PROPOSAL: &str = "11111111-1111-4111-a111-111111111111";
const BASE: &str = "1111111111111111111111111111111111111111";
const HEAD: &str = "2222222222222222222222222222222222222222";

fn operation(db: &Connection, decision: serde_json::Value) -> Result<wire::Receipt> {
    let version: i64 = db.query_row("SELECT version FROM tasks WHERE id='parent'", [], |r| {
        r.get(0)
    })?;
    let compare = decision["action"] == "compare";
    let id = if compare {
        PROPOSAL.to_owned()
    } else {
        Uuid::new_v4().to_string()
    };
    let request = wire::command(
        wire::COMMAND,
        &json!({
            "kind":"target_review","operation_id":id,"proposal_id":(!compare).then_some(PROPOSAL),
            "authorization":"a".repeat(64),
            "target":{"project_id":"p","task_id":"parent","attempt_id":"source","task_version":version},
            "decision":decision
        }),
    )?;
    db.execute(
        "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,action,
            proposal_id,request_hash,state,created_at,result_json)
         VALUES(?1,'parent','source',?2,?3,?4,?5,'pending','now',?6)",
        params![
            id,
            version,
            decision["action"].as_str(),
            request.proposal_id,
            request.request_hash()?,
            json!({"request":request}).to_string()
        ],
    )?;
    Ok(wire::Receipt {
        request,
        state: OperationState::Applied,
        reason: None,
    })
}

fn applied(db: &Connection, receipt: &wire::Receipt) -> Result<()> {
    assert_eq!(
        db.execute(
            "UPDATE target_operations SET state='applied',result_json=?2
             WHERE operation_id=?1 AND state='pending'",
            params![
                receipt.request.operation_id,
                serde_json::to_string(receipt)?
            ],
        )?,
        1
    );
    Ok(())
}

fn reserve(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "UPDATE tasks SET lifecycle='ready',version=version+1 WHERE id='child';
         UPDATE task_workspace_plans SET reserved_base=reviewed_base WHERE task_id='child';
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
              status,created_at,updated_at)
         SELECT 'first','child','ctx','planning',target_oid,1,'workspace_reserved','t','t'
         FROM target_proposals;",
    )?;
    Ok(())
}

fn comparison(tx: &Transaction<'_>) -> Result<()> {
    let compare = operation(tx, json!({"action":"compare","live":false}))?;
    tx.execute(
        "INSERT INTO target_proposals(proposal_id,task_id,attempt_id,task_version,checkpoint_hash,
            workspace_id,workspace_generation,branch,branch_generation,base_revision,head,round_id,
            snapshot_id,candidate_hash,accepted_snapshot_id,cleared,target_branch,target_oid,
            request_id,verdict,prior_hold)
         SELECT ?3,task_id,attempt_id,task_version,?1,workspace_id,workspace_generation,
            branch,branch_generation,base_revision,head,round_id,snapshot_id,candidate_hash,
            accepted_snapshot_id,cleared,target_branch,?2,request_id,verdict,
            CASE WHEN cleared THEN 'needs_review_budget' END FROM target_source_heads",
        params!["b".repeat(64), "c".repeat(40), PROPOSAL],
    )?;
    applied(tx, &compare)?;
    tx.execute(
        "INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review)
                SELECT 'child',target_branch,target_oid,'{}',1 FROM target_proposals",
        [],
    )?;
    Ok(())
}

#[test]
fn held_grant_survives_reopen_and_only_the_successor_can_spend() -> Result<()> {
    let root = std::env::temp_dir().join(format!("capacity-{}", Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let temp = Scratch(root.canonicalize()?);
    let path = temp.0.join("state.db");
    {
        let db = Connection::open(&path)?;
        db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
        db.pragma_update(None, "application_id", APPLICATION_ID)?;
        db.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
        db.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
             VALUES('p','p','/p','repo','base','t','t');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
             VALUES('parent','p','Task','done','t','t'),('child','p','Next','backlog','t','t');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
                created_at,updated_at,candidate_hash,accepted_snapshot_id,human_acceptance_at)
             VALUES('source','parent','ctx','done','base',1,'done','t','t',lower(hex(zeroblob(32))),'snap','t');",
        )?;
    }
    let next = Next::LinkedTask;
    {
        let reader = Store::open_current_readonly(&path)?;
        let db = reader.lock()?;
        let bundles = crate::provider_compatibility::BundleSet::embedded();
        assert!(progression::projection(&db, "source", &bundles)?.is_null());
        assert!(!progression::has_capacity(&db, "source", 1)?);
        assert!(quote(&db, PROPOSAL, next)?.is_none());
        assert_eq!(run_controls::load(&db, "p")?.active_tasks, 0);
    }
    {
        let store = Store::open(&path)?;
        let mut db = store.lock()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(
            r#"INSERT INTO task_workspace_plans VALUES('parent','main','base','{}',1,'base');
            INSERT INTO workspaces VALUES('w','source','repo','/w','base','head',
              '{"workspace_mode":"isolated_worktree","workspace_ownership":"owned_worktree"}','ready','t','t');
            INSERT INTO delivery_workspaces VALUES('w',lower(hex(zeroblob(32))));
            INSERT INTO task_branch_owners VALUES('source','parent','w',NULL,'task','head','gen','owned');
            INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
                created_at,candidate_head,workspace_id,workspace_hash)
            SELECT 'snap',id,'candidate','base',candidate_hash,'{}',1,'t','head','w',candidate_hash FROM attempts;
            INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
            VALUES('f','source','candidate','complete','snap','t','t');
            INSERT INTO local_review_rounds(freeze_id,attempt_id,draft_id,draft_json,parent,proof,
                snapshot_id,candidate_hash,commit_oid)
            SELECT 'f',id,'draft','{}','base','proof','snap',candidate_hash,'head' FROM attempts;
            INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
            VALUES('place','parent','source','repo','running','t','t');
            INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
                authority_generation,created_at,updated_at)
            VALUES('g','source','manager','fixture',1,1,'launch_failed','gen','t','t');
            INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
                transcript_epoch,exit_json,launch_state,created_at,updated_at)
            VALUES('s','g','fixture','launch_failed','{}','1','epoch',
                '{"delivery":"proven_nondelivery"}','failed','t','t');
            INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,spent)
            VALUES('code','source','code',1,1),('final','source','final',1,0);
            INSERT INTO trip_review_limits VALUES('parent',2,1);
            INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
                delivery_state,budget_spent_at,created_at,updated_at)
            SELECT 'review',id,'code',candidate_hash,'p','h','ambiguous','t','t','t' FROM attempts;"#,
        )?;
        tx.execute("UPDATE attempts SET base_revision=?1", [BASE])?;
        tx.execute(
            "UPDATE task_workspace_plans SET reviewed_base=?1,reserved_base=?1",
            [BASE],
        )?;
        tx.execute(
            "UPDATE workspaces SET base_revision=?1,worktree_head=?2",
            params![BASE, HEAD],
        )?;
        tx.execute(
            "UPDATE task_branch_owners SET branch=?1,head=?2",
            params![crate::workspace::branch::task_name("parent"), HEAD],
        )?;
        tx.execute(
            "UPDATE snapshots SET original_base=?1,snapshot_base=?2,candidate_head=?2",
            params![BASE, HEAD],
        )?;
        tx.execute(
            "UPDATE local_review_rounds SET parent=?1,commit_oid=?2,changed=1",
            params![BASE, HEAD],
        )?;
        tx.execute_batch("SAVEPOINT unresolved")?;
        comparison(&tx)?;
        historical_balances(&tx)?;
        final_followup(&tx)?;
        replacement_evidence(&tx)?;
        let revision = quote(&tx, PROPOSAL, Next::Revision)?.unwrap();
        assert_eq!(revision.missing_total, 1);
        assert_eq!(
            revision.missing(),
            Rounds {
                plan: 0,
                code: 1,
                final_review: 0
            }
        );
        let q = quote(&tx, PROPOSAL, next)?.unwrap();
        assert_eq!((q.spent, q.reserved, q.missing_total), (1, 0, 2));
        assert_eq!(
            q.missing(),
            Rounds {
                plan: 1,
                ..revision.missing()
            }
        );
        assert_eq!(quote(&tx, PROPOSAL, Next::ScopeChange)?.unwrap(), q);
        assert_eq!(q.rounds.final_review.initial_left, 1);
        let handoff = operation(
            &tx,
            json!({"action":"link","changed_scope":false,
            "replay":"repair","revisions":[HEAD],"quote_version":1}),
        )?;
        assert!(
            link(&tx, &handoff.request.operation_id, &q, next, "child", 1)
                .unwrap_err()
                .to_string()
                .contains("Settle outstanding")
        );
        tx.execute_batch(
            "UPDATE review_requests SET delivery_state='abandoned',
             ambiguity_state='human_abandoned_after_verified_quiescence' WHERE id='review';",
        )?;
        assert_eq!(quote(&tx, PROPOSAL, next)?.unwrap(), q);
        link(&tx, &handoff.request.operation_id, &q, next, "child", 1)?;
        tx.execute_batch("ROLLBACK TO unresolved; RELEASE unresolved;")?;
        tx.execute_batch(
            "INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance)
             VALUES('plan','source','plan',0);
             UPDATE freeze_intents SET updated_at='2026-01-01';
             UPDATE role_generations SET role='code_reviewer',status='exited';
             UPDATE sessions SET status='exited',launch_state='finished',capture_state='complete',
                exit_json=json_object('process_group_quiescent',json('true')),
                recovery_root_pid=1234,recovery_process_group_id=1234,launch_boot_identity='fixture',
                recovery_anchor_json=json_object('pid',1234,'process_group_id',1234,
                    'native_start_marker','fixture','boot_identity','fixture'),
                process_identity_json=json_object('pid',1234,'process_group_id',1234,
                    'native_start_marker','fixture','observed_started_at','2026-01-01');
             INSERT INTO session_processes VALUES('s',1234,'fixture',1234,NULL,'t');
             UPDATE review_requests SET delivery_state='finished',verdict='approved',
                created_at='2026-01-02',session_id='s',role_generation_id='g',settings_revision=1,
                handoff_json=json_object('task_id','parent','attempt_id','source',
                    'candidate_hash',candidate_hash,'snapshot_id','snap','round_id','f');
             INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
                evidence_json,metadata_json,created_at,consumed_at)
             SELECT 'result','result','s','g',verdict,'','{}',json_object('review_request_id',id,
                'candidate_hash',candidate_hash,'review_kind',review_kind),'t','t' FROM review_requests;",
        )?;
        cleared_parking(&tx)?;
        crate::delivery::target::checkpoint::tests::retained_review(&tx)?;
        comparison(&tx)?;
        let q = quote(&tx, PROPOSAL, next)?.unwrap();
        let handoff = operation(
            &tx,
            json!({"action":"link","changed_scope":false,
            "replay":"repair","revisions":[HEAD],"quote_version":1}),
        )?;
        run_controls::settle_places(&tx)?;
        let proof: String = tx.query_row("SELECT proof FROM parked_claims", [], |r| r.get(0))?;
        link(&tx, &handoff.request.operation_id, &q, next, "child", 1)?;
        assert_eq!(
            tx.query_row("SELECT proof FROM parked_claims", [], |r| r
                .get::<_, String>(0))?,
            proof
        );
        let assert_seed_refused = |expected: &str| -> Result<()> {
            reserve(&tx)?;
            let error = progression::seed(&tx, "first").unwrap_err();
            assert_eq!(error.to_string(), expected);
            assert_eq!(
                tx.query_row(
                    "SELECT COUNT(*) FROM review_budgets WHERE attempt_id='first'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                0
            );
            Ok(())
        };
        let missing = "Check the parked source and the queued task before starting.";
        tx.execute_batch("SAVEPOINT missing_link")?;
        tx.execute(
            "UPDATE target_operations SET state='applied',result_json=NULL WHERE operation_id=?1",
            [&handoff.request.operation_id],
        )?;
        assert_seed_refused(missing)?;
        tx.execute_batch("ROLLBACK TO missing_link; RELEASE missing_link")?;
        applied(&tx, &handoff)?;
        assert_eq!(quote(&tx, PROPOSAL, next)?.unwrap(), q);
        assert_eq!(
            tx.query_row("SELECT proof FROM parked_claims", [], |r| r
                .get::<_, String>(0))?,
            proof
        );
        assert!(!progression::has_capacity(&tx, "source", 1)?);
        assert!(tx
            .execute(
                "UPDATE review_budgets SET spent=spent+1 WHERE id='final'",
                []
            )
            .is_err());
        let add = operation(
            &tx,
            json!({"action":"grant","quote_version":1,"rounds":q.missing()}),
        )?;
        grant_after_withdrawal(&tx, &add.request.operation_id, &q)?;
        let after = grant(
            &tx,
            &add.request.operation_id,
            &q,
            next,
            Grant::Add(q.missing()),
        )?;
        assert_eq!(after.missing(), Rounds::default());
        assert_eq!(after.missing_total, 2);
        applied(&tx, &add)?;
        let limit = operation(
            &tx,
            json!({"action":"set_limit","quote_version":2,"delivery_cap":4}),
        )?;
        assert!(grant(
            &tx,
            &limit.request.operation_id,
            &q,
            next,
            Grant::SetLimit(4)
        )
        .is_err());
        assert_eq!(
            grant(
                &tx,
                &limit.request.operation_id,
                &after,
                next,
                Grant::SetLimit(4)
            )?
            .missing_total,
            0
        );
        tx.execute_batch("SAVEPOINT missing_receipt")?;
        tx.execute(
            "UPDATE target_operations SET state='applied',result_json=NULL WHERE operation_id=?1",
            [&limit.request.operation_id],
        )?;
        assert_seed_refused(missing)?;
        tx.execute_batch("ROLLBACK TO missing_receipt; RELEASE missing_receipt")?;

        // A pending request envelope is not an applied receipt.
        tx.execute_batch("SAVEPOINT malformed_receipt")?;
        tx.execute(
            "UPDATE target_operations SET state='applied' WHERE operation_id=?1",
            [&limit.request.operation_id],
        )?;
        assert_seed_refused("Invalid saved target receipt.")?;
        tx.execute_batch("ROLLBACK TO malformed_receipt; RELEASE malformed_receipt")?;
        applied(&tx, &limit)?;
        let funded = quote(&tx, PROPOSAL, Next::ScopeChange)?.unwrap();
        assert_eq!(funded.rounds, after.rounds);
        assert_eq!((funded.delivery_cap, funded.missing_total), (Some(4), 0));
        let roles: i64 = tx.query_row("SELECT COUNT(*) FROM role_generations", [], |r| r.get(0))?;
        assert_eq!(roles, 1);
        assert_eq!(run_controls::load(&tx, "p")?.active_tasks, 0);
        // Reopen with the previous attempt-only writer rule installed.
        tx.execute_batch(
            "DROP TRIGGER target_materialization_writer;
             CREATE TRIGGER target_materialization_writer BEFORE INSERT ON implementation_lanes
             WHEN EXISTS(SELECT 1 FROM target_links WHERE consumed_attempt_id=NEW.attempt_id)
             BEGIN SELECT RAISE(ABORT,'Use the default writer for inherited changes.'); END;",
        )?;
        tx.commit()?;
    }
    let store = Store::open(&path)?;
    let mut db = store.lock()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    reserve(&tx)?;
    assert!(!progression::can_spend(&tx, "first")?);
    tx.execute_batch("SAVEPOINT reservation")?;
    progression::seed(&tx, "first")?;
    inherited_writer(&tx)?;
    tx.execute_batch("ROLLBACK TO reservation; RELEASE reservation")?;
    assert!(!progression::can_spend(&tx, "first")?);
    progression::seed(&tx, "first")?;
    progression::seed(&tx, "first")?;
    assert_eq!(run_controls::load(&tx, "p")?.active_tasks, 0);
    assert!(progression::has_capacity(&tx, "first", 3)?);
    assert!(!progression::has_capacity(&tx, "first", 4)?);
    assert!(tx.query_row(
        "SELECT COUNT(*)=3 AND SUM(spent)=0
         AND SUM(review_kind IN ('plan','code') AND initial_allowance=0 AND extension_allowance=1)=2
         AND SUM(review_kind='final' AND initial_allowance=1 AND extension_allowance=0)=1
         AND (SELECT COUNT(*) FROM target_grants WHERE consumed_attempt_id='first')=2
         FROM review_budgets WHERE attempt_id='first'",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    tx.commit()?;
    Ok(())
}

fn grant_after_withdrawal(tx: &Transaction<'_>, operation: &str, q: &Quote) -> Result<()> {
    tx.execute_batch(
        "SAVEPOINT withdrawal;
         UPDATE task_workspace_plans SET explicit_review=0 WHERE task_id='child';
         INSERT INTO task_starting_branches SELECT task_id,branch,reviewed_base
            FROM task_workspace_plans WHERE task_id='child';
         UPDATE tasks SET version=3 WHERE id='child';
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,
             new_version,detail_json,created_at)
         SELECT op,op,'human','human.command.applied','task','child',version,
             json_object('operation_id',op,'entity_id','child','entity_kind','task','version',version,
                 'state',state,'detail',json_object('start_id','start')),'t'
         FROM (SELECT 'start' AS op,2 AS version,'start_requested' AS state
               UNION ALL SELECT 'withdraw',3,'start_withdrawn') ORDER BY version;
         INSERT INTO operation_receipts
            SELECT operation_id,'human_control','human_command',lower(hex(zeroblob(32))),detail_json,'t'
            FROM audit_events WHERE id IN ('start','withdraw');",
    )?;
    crate::workflow::project_setup::pin_default_trip(tx, "child", "t")?;
    let apply = || grant(tx, operation, q, Next::LinkedTask, Grant::Add(q.missing()));
    tx.execute_batch(
        "SAVEPOINT incomplete; DELETE FROM operation_receipts WHERE operation_id='start';",
    )?;
    assert_eq!(
        apply().unwrap_err().to_string(),
        "Check the saved request before changing review capacity."
    );
    tx.execute_batch("ROLLBACK TO incomplete; RELEASE incomplete")?;
    assert_eq!(apply()?.missing(), Rounds::default());
    tx.execute_batch("ROLLBACK TO withdrawal; RELEASE withdrawal")?;
    Ok(())
}

fn inherited_writer(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('ordinary','p','Ordinary','in_progress','t','t');
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,created_at,updated_at)
         SELECT 'later',task_id,context_id,'implementation',base_revision,1,'running','u','u'
         FROM attempts WHERE id='first'
         UNION ALL SELECT 'other','ordinary','ctx','implementation','base',1,'running','u','u';",
    )?;
    progression::seed(tx, "later")?;
    let admit = |attempt: &str| {
        tx.execute(
            "INSERT INTO implementation_lanes(id,attempt_id,lane_key,owned_paths_json,shared_paths_json,
                protected_paths_json,dependencies_json,source_hashes_json,frozen_seams_hash,state,created_at,updated_at)
             VALUES(?1,?1,'parallel','[]','[]','[]','[]','{}','seams','admitted','t','t')",
            [attempt],
        )
    };
    for attempt in ["first", "later"] {
        assert_eq!(
            admit(attempt).unwrap_err().to_string(),
            "Use the default writer for inherited changes.",
            "{attempt}"
        );
    }
    assert_eq!(admit("other")?, 1);
    Ok(())
}

fn cleared_parking(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "SAVEPOINT cleared;
         UPDATE tasks SET lifecycle='in_progress',attention='paused' WHERE id='parent';
         UPDATE attempts SET status='held',phase='needs_input',candidate_hash=NULL,
            accepted_snapshot_id=NULL,human_acceptance_at=NULL WHERE id='source';
         UPDATE review_requests SET verdict='request_changes' WHERE id='review';
         UPDATE role_results SET outcome='request_changes' WHERE id='result';
         INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
         VALUES('pause','source','pause_now','finished',1,'{}','2026-01-03','2026-01-03');",
    )?;
    comparison(tx)?;
    let next = Next::LinkedTask;
    let q = quote(tx, PROPOSAL, next)?.unwrap();
    let handoff = operation(
        tx,
        json!({"action":"link","changed_scope":false,"replay":"repair",
            "revisions":[HEAD],"quote_version":1}),
    )?;
    let active = || run_controls::load(tx, "p").map(|controls| controls.active_tasks);
    run_controls::settle_places(tx)?;
    assert_eq!(active()?, 1);
    link(tx, &handoff.request.operation_id, &q, next, "child", 1)?;
    run_controls::settle_places(tx)?;
    assert_eq!(active()?, 0);
    applied(tx, &handoff)?;
    assert_eq!(active()?, 0);
    assert!(tx.query_row(
        "SELECT a.candidate_hash IS NULL AND a.accepted_snapshot_id IS NULL
            AND pc.proof=json_array('gen',lower(hex(zeroblob(32))),?1,'snap',s.manifest_hash)
         FROM parked_claims pc JOIN attempts a ON a.id=pc.attempt_id
         JOIN snapshots s ON s.attempt_id=a.id WHERE pc.id='place'",
        [HEAD],
        |r| r.get::<_, bool>(0),
    )?);
    for change in [
        "UPDATE controls SET state='draining' WHERE id='pause'",
        "UPDATE review_requests SET verdict='approved' WHERE id='review'",
        "UPDATE sessions SET capture_state='capturing' WHERE id='s'",
        "UPDATE task_branch_owners SET generation='different' WHERE attempt_id='source'",
        "UPDATE snapshots SET complete=0 WHERE id='snap'",
    ] {
        tx.execute_batch("SAVEPOINT drift")?;
        tx.execute(change, [])?;
        assert_eq!(active()?, 1, "{change}");
        tx.execute_batch("ROLLBACK TO drift; RELEASE drift")?;
    }
    assert!(run_controls::reacquire(tx, "source").is_err());
    let cancel = operation(
        tx,
        json!({"action":"cancel_link","link_id":handoff.request.operation_id}),
    )?;
    run_controls::reacquire(tx, "source")?;
    tx.execute(
        "UPDATE target_links SET disposition='retired' WHERE link_id=?1",
        [&handoff.request.operation_id],
    )?;
    applied(tx, &cancel)?;
    run_controls::settle_places(tx)?;
    assert_eq!(active()?, 1);
    tx.execute_batch("ROLLBACK TO cleared; RELEASE cleared")?;
    Ok(())
}

fn historical_balances(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "SAVEPOINT history;
         UPDATE review_requests SET delivery_state='finished',verdict='approved',
             review_kind='plan',budget_spent_at=NULL;
         UPDATE review_budgets SET review_kind='plan',initial_allowance=5 WHERE id='code';",
    )?;
    settled(tx, PROPOSAL)?;
    let plan = allowance(tx, "parent", "source", "plan", 1)?;
    assert_eq!((plan.spent, plan.reserved, plan.initial_left), (1, 0, 4));
    tx.execute_batch(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,created_at,updated_at)
         SELECT 'later',task_id,'ctx','planning',base_revision,1,'workspace_reserved','u','u' FROM attempts;",
    )?;
    progression::seed(tx, "later")?;
    assert_eq!(allowance(tx, "parent", "later", "plan", 1)?.initial_left, 4);
    tx.execute_batch("ROLLBACK TO history; RELEASE history")?;
    Ok(())
}

fn approved_recheck(tx: &Transaction<'_>, now: &str) -> Result<String> {
    tx.execute_batch(
        "UPDATE trip_review_limits SET delivery_cap=6;
         UPDATE role_generations SET role='code_reviewer' WHERE id='g';
         UPDATE review_requests SET delivery_state='finished',verdict='approved',candidate_hash='prior';
         UPDATE tasks SET lifecycle='in_progress' WHERE id='parent';
         UPDATE attempts SET final_repair_round=1,phase='checks',status='running',plan_hash='plan',
            accepted_snapshot_id=NULL,human_acceptance_at=NULL;
         UPDATE review_budgets SET spent=1 WHERE id='final';
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            delivery_state,verdict,budget_spent_at,created_at,updated_at)
         VALUES('prior','source','final','prior','p','h','finished','request_changes','t','t','t');
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            delivery_state,role_generation_id,session_id,settings_revision,budget_spent_at,created_at,updated_at)
         SELECT 'recheck',id,'code',candidate_hash,'p','h','delivered','g','s',1,'t','t','t' FROM attempts;
         INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
            evidence_json,metadata_json,created_at,consumed_at)
         VALUES('result','op','s','g','request_changes','','{}','{}','t','t');
         INSERT INTO final_repair_rechecks(attempt_id,task_id,provenance_kind,operation_id,request_hash,
            authorized_task_version,plan_hash,approved_code_request_id,prior_candidate_hash,final_request_id,
            final_result_id,reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,
            reviewer_profile_hash,detail_json,state,candidate_hash,candidate_snapshot_id,review_request_id,
            spent_at,verdict,created_at,updated_at)
         SELECT id,task_id,'normal_final_request_changes','repair','hash',1,'plan','review','prior','prior',
            'result','g','s',1,'profile','{}','spent',candidate_hash,'snap','recheck','t',NULL,
            '2026-01-01','2026-01-02' FROM attempts;
         INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('phase','advance','service','attempt.phase.changed','attempt','source',
            json_object('phase','final_review'),'2026-01-03');",
    )?;
    tx.execute(
        "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0",
        params![
            crate::workflow_resources::WORKFLOW_VERSION,
            crate::workflow_resources::workflow_hash()
        ],
    )?;
    assert!(crate::review::settle_final_repair_recheck(
        tx, "recheck", "approved", now
    )?);
    Ok(tx.query_row(
        "UPDATE review_requests SET delivery_state='finished',verdict='approved'
         WHERE id='recheck' RETURNING candidate_hash",
        [],
        |r| r.get(0),
    )?)
}

fn final_followup(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("SAVEPOINT repaired")?;
    let now = "2026-01-03";
    let hash = approved_recheck(tx, now)?;
    let advance =
        || crate::coordinator::advance_to_final_review(tx, "source", "parent", &hash, 1, now);
    let balance = || allowance(tx, "parent", "source", "final", 1);
    let available = || crate::review::review_available(tx, "source", "final");
    let buy = || {
        let version = tx.query_row("SELECT version FROM tasks WHERE id='parent'", [], |r| {
            r.get(0)
        })?;
        progression::extend_review_budget(tx, "parent", "source", version, "final", 1)
    };
    tx.execute_batch(
        "SAVEPOINT legacy;
         DELETE FROM audit_events WHERE event_code='attempt.final_recheck.approved';
         UPDATE review_budgets SET extension_allowance=2,version=3 WHERE id='final';",
    )?;
    assert!(advance()?);
    assert!(!available()?);
    assert_eq!(buy()?, 4);
    assert_eq!(balance()?.extension_left, 1);
    tx.execute_batch("ROLLBACK TO legacy; RELEASE legacy")?;
    tx.execute_batch("SAVEPOINT interrupted")?;
    assert!(advance()?);
    tx.execute_batch("ROLLBACK TO interrupted; RELEASE interrupted")?;
    assert!(!available()?);
    assert!(advance()?);
    tx.execute_batch("UPDATE attempts SET phase='checks'")?;
    assert!(advance()?);
    assert!(available()?);
    assert_eq!(balance()?.missing, 1);
    assert_eq!(allowance(tx, "parent", "source", "code", 1)?.spent, 2);
    tx.execute_batch(
        "SAVEPOINT stale;
         UPDATE audit_events SET entity_id='older' WHERE event_code='attempt.phase.changed'
           AND operation_id='repair';",
    )?;
    assert!(!available()?);
    assert_eq!(balance()?.missing, 1);
    tx.execute_batch("ROLLBACK TO stale; RELEASE stale")?;
    tx.execute_batch("SAVEPOINT changed; UPDATE attempts SET candidate_hash='other'")?;
    assert!(!available()?);
    assert!(tx
        .execute(
            "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,
                handoff_hash,delivery_state,created_at,updated_at)
             VALUES('changed','source','final','other','p','h','reserved','t','t')",
            [],
        )
        .unwrap_err()
        .to_string()
        .contains("Add a final review"));
    assert_eq!(buy()?, 3);
    assert!(available()?);
    assert_eq!(balance()?.extension_left, 1);
    tx.execute_batch("ROLLBACK TO changed; RELEASE changed")?;
    tx.execute_batch(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            delivery_state,ambiguity_state,created_at,updated_at)
         SELECT 'retry',id,'final',candidate_hash,'p','h','nondelivered','proven_nondelivery','t','t'
         FROM attempts;
         UPDATE attempts SET phase='checks';",
    )?;
    assert!(advance()?);
    assert!(available()?);
    assert_eq!(balance()?.missing, 1);
    assert_eq!(buy()?, 3);
    tx.execute_batch("UPDATE review_requests SET delivery_state='launching' WHERE id='retry'")?;
    let pending = balance()?;
    assert_eq!((pending.reserved, pending.extension_left), (1, 1));
    tx.execute_batch(
        "UPDATE review_requests SET delivery_state='finished',verdict='approved',budget_spent_at='u'
         WHERE id='retry';
         UPDATE review_budgets SET spent=spent+1 WHERE id='final';",
    )?;
    crate::review::archive_repair(tx, "source", 1)?;
    let paid = balance()?;
    assert_eq!((paid.spent, paid.reserved, paid.extension_left), (2, 0, 1));
    tx.execute_batch("ROLLBACK TO repaired; RELEASE repaired")?;
    Ok(())
}

fn replacement_evidence(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "SAVEPOINT replacement;
         UPDATE review_requests SET delivery_state='replaced',ambiguity_state='interrupted_replacement',
            role_generation_id='g',session_id='s';
         UPDATE role_generations SET status='replaced',role='code_reviewer';
         UPDATE sessions SET status='exited',exit_json=json_object('process_group_quiescent',1);
         INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,
            authority_generation,created_at,updated_at)
         VALUES('new','source','code_reviewer','fixture',2,2,'exited','next','t','t');
         INSERT INTO switch_intents(id,attempt_id,role,old_generation_id,requested_settings_revision,
            handoff_json,state,created_at,updated_at)
         VALUES('switch','source','code_reviewer','g',2,'{}','ready_for_dispatch','t','t');",
    )?;
    assert!(settled(tx, PROPOSAL).is_err());
    tx.execute_batch(
        "UPDATE switch_intents SET state='dispatched',new_generation_id='new';
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            role_generation_id,delivery_state,budget_spent_at,created_at,updated_at)
         SELECT 'replacement',id,'code',candidate_hash,'p','h','new','delivered','u','u','u' FROM attempts;",
    )?;
    assert!(settled(tx, PROPOSAL).is_err());
    tx.execute_batch(
        "UPDATE review_requests SET delivery_state='finished',verdict='approved'
                      WHERE id='replacement'",
    )?;
    settled(tx, PROPOSAL)?;
    assert_eq!(allowance(tx, "parent", "source", "code", 1)?.spent, 2);
    tx.execute_batch(
        "UPDATE review_requests SET delivery_state='superseded_after_rejected_resume',
             ambiguity_state='none' WHERE id='review';",
    )?;
    assert!(settled(tx, PROPOSAL).is_err());
    tx.execute_batch(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES('reject','reject','service','session.resume.rejected','session','s',
             json_object('review_request_id','review','role_generation_id','g','attempt_id','source',
                         'transcript_epoch','epoch','resume_count',1),'t'),
           ('route','route','human','session.resume.fresh_route.reserved','session','s',
             json_object('rejection_event_id','reject','role_generation_id','g','attempt_id','source',
                         'transcript_epoch','epoch','resume_count',1,'fresh_dispatch','coordinator'),'u');",
    )?;
    settled(tx, PROPOSAL)?;
    assert_eq!(allowance(tx, "parent", "source", "code", 1)?.spent, 2);
    tx.execute_batch("ROLLBACK TO replacement; RELEASE replacement")?;
    Ok(())
}
