use crate::{
    domain::{HumanCommand, OperationResult},
    store::{json_hash, Store},
    workflow,
};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

fn linked(db: &Connection) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(
        "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
         VALUES('p','Project','/project','repo','base','t','t');
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
         VALUES('source','p','Task','in_progress','t','t'),('child','p','Task','backlog','t','t');
         INSERT INTO task_workspace_plans VALUES('source','main','base','{}',0,'base'),
           ('child','main',lower(hex(zeroblob(20))),'{}',0,NULL);
         INSERT INTO task_starting_branches SELECT task_id,branch,reviewed_base FROM task_workspace_plans;
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
           created_at,updated_at,candidate_hash)
           VALUES('a','source','ctx','planning','base',1,'held','t','t',lower(hex(zeroblob(32))));
         INSERT INTO workspaces VALUES('w','a','repo','/w','base','head','{}','ready','t','t');
         INSERT INTO delivery_workspaces VALUES('w',lower(hex(zeroblob(32))));
         INSERT INTO task_branch_owners VALUES('a','source','w',NULL,'task','head','gen','owned');
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
             created_at,candidate_head,workspace_id,workspace_hash)
           SELECT 'snap',id,'candidate','base',candidate_hash,'{}',1,'t','head','w',candidate_hash FROM attempts;
         INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
           VALUES('f','a','candidate','complete','snap','t','t');
         INSERT INTO local_review_rounds(freeze_id,attempt_id,draft_id,draft_json,parent,proof,
             snapshot_id,candidate_hash,commit_oid)
           SELECT 'f',id,'draft','{}','base','proof','snap',candidate_hash,'head' FROM attempts;
         INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,action,request_hash,state,created_at)
           VALUES('compare','source','a',1,'compare',lower(hex(zeroblob(32))),'applied','t');
         INSERT INTO target_proposals(proposal_id,task_id,attempt_id,task_version,checkpoint_hash,
             workspace_id,workspace_generation,branch,branch_generation,base_revision,head,round_id,
             snapshot_id,candidate_hash,cleared,target_branch,target_oid)
           SELECT 'compare',task_id,attempt_id,task_version,candidate_hash,workspace_id,workspace_generation,
             branch,branch_generation,base_revision,head,round_id,snapshot_id,candidate_hash,cleared,
             target_branch,lower(hex(zeroblob(20))) FROM target_source_heads;
         INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,action,proposal_id,
             request_hash,state,created_at)
           VALUES('link','source','a',1,'link','compare',lower(hex(zeroblob(32))),'applied','t');
         INSERT INTO target_links VALUES('link','compare','source','source','child',1,'held',NULL,0,0,NULL,0,0);",
    )?;
    workflow::project_setup::pin_default_trip(&tx, "child", "t")?;
    tx.commit()?;
    Ok(())
}

// Supply the completed queue decision without activating a provider profile.
// Withdrawal and revocation below use the production command transaction.
fn approve(db: &Connection, command: HumanCommand) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    let id = command.operation_id();
    let version: i64 = tx.query_row(
        "UPDATE tasks SET lifecycle='ready',version=version+1,ready_at='t' WHERE id='child' RETURNING version",
        [],
        |r| r.get(0),
    )?;
    let (state, detail) = match &command {
        HumanCommand::MakeReady { .. } => ("ready", json!({})),
        HumanCommand::StartTask { .. } => {
            tx.execute(
                "INSERT INTO task_start_requests(task_id,start_id,version,branch,scope_hash)
                 VALUES('child',?1,?2,'main',lower(hex(zeroblob(32))))",
                params![id, version],
            )?;
            ("start_requested", json!({"start_id":id}))
        }
        HumanCommand::AuthorizeTaskAccess { scope_hash, .. } => {
            tx.execute(
                "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,folder,scope_hash,state,created_at)
                 VALUES(?1,'child',?2,'reserved','/reserved',?3,'queued','t')",
                params![id, version, scope_hash],
            )?;
            (
                "ready",
                json!({"task_access":true,"grant_id":id,"scope_hash":scope_hash}),
            )
        }
        _ => unreachable!(),
    };
    let raw = serde_json::to_string(&OperationResult {
        operation_id: id.into(),
        entity_kind: "task".into(),
        entity_id: "child".into(),
        version: Some(version),
        state: state.into(),
        detail,
    })?;
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,new_version,detail_json,created_at)
         VALUES(?1,?1,'human','human.command.applied','task','child',?2,?3,'t')",
        params![id, version, raw],
    )?;
    tx.execute(
        "INSERT INTO operation_receipts VALUES(?1,'human_control','human_command',?2,?3,'t')",
        params![id, json_hash(&command)?, raw],
    )?;
    tx.commit()?;
    Ok(())
}

fn approval(db: &Connection) -> Result<Option<(i64, bool)>> {
    Ok(db
        .query_row(
            "SELECT approved_version,unused FROM target_link_versions WHERE link_id='link'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

#[test]
fn reinstalling_link_history_preserves_the_cursor_and_parking_views() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    let install = include_str!("../../../workflow/progression.sql");
    db.execute_batch(install)?;
    linked(&db)?;
    let cursor = || {
        db.query_row("SELECT revision FROM state_revision", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    let before = cursor()?;
    db.execute_batch(install)?;
    assert_eq!(cursor()?, before);
    assert_eq!(approval(&db)?, Some((1, true)));
    assert!(
        !db.query_row("SELECT EXISTS(SELECT 1 FROM parked_claims)", [], |r| {
            r.get::<_, bool>(0)
        })?
    );
    Ok(())
}

#[test]
fn queue_start_withdraw_and_requeue_require_contiguous_approvals() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("target-versions");
    std::fs::create_dir(&root)?;
    let store = Store::open(&root.join("state.db"))?;
    {
        let db = store.lock()?;
        linked(&db)?;
        assert_eq!(approval(&db)?, Some((1, true)));
        approve(
            &db,
            HumanCommand::MakeReady {
                operation_id: "queue".into(),
                task_id: "child".into(),
                expected_version: 1,
                checkout_authorization: None,
            },
        )?;
        assert_eq!(approval(&db)?, Some((2, false)));
        approve(
            &db,
            HumanCommand::StartTask {
                operation_id: "start".into(),
                task_id: "child".into(),
                expected_version: 2,
            },
        )?;
        assert_eq!(approval(&db)?, Some((3, false)));
    }
    let withdraw = HumanCommand::WithdrawStart {
        operation_id: "withdraw".into(),
        task_id: "child".into(),
        expected_version: 3,
    };
    assert_eq!(workflow::execute(&store, &withdraw)?.version, Some(4));
    assert_eq!(workflow::execute(&store, &withdraw)?.version, Some(4));
    let db = store.lock()?;
    assert_eq!(approval(&db)?, Some((4, true)));
    approve(
        &db,
        HumanCommand::StartTask {
            operation_id: "restart".into(),
            task_id: "child".into(),
            expected_version: 4,
        },
    )?;
    assert_eq!(approval(&db)?, Some((5, false)));
    for change in [
        "DELETE FROM operation_receipts WHERE operation_id='queue'",
        "UPDATE audit_events SET new_version=2 WHERE operation_id='start'",
        "UPDATE audit_events SET detail_json=json_set(detail_json,'$.detail.start_id','other')
         WHERE operation_id='withdraw';
         UPDATE operation_receipts SET result_json=json_set(result_json,'$.detail.start_id','other')
         WHERE operation_id='withdraw'",
        "UPDATE task_start_requests SET start_id='start'",
        "UPDATE task_workflow_selections SET allow_parallel=1",
        "UPDATE tasks SET version=version+1 WHERE id='child'",
    ] {
        db.execute_batch("SAVEPOINT invalid")?;
        db.execute_batch(change)?;
        assert_eq!(approval(&db)?, None, "{change}");
        db.execute_batch("ROLLBACK TO invalid; RELEASE invalid")?;
    }
    db.execute_batch(
        "UPDATE task_workspace_plans SET reserved_base=reviewed_base WHERE task_id='child';
         INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
           SELECT 'first','child','ctx','planning',reviewed_base,1,'workspace_reserved','t','t'
           FROM task_workspace_plans WHERE task_id='child';",
    )?;
    assert_eq!(approval(&db)?, Some((5, false)));
    db.execute_batch(
        "UPDATE target_links SET disposition='consumed',consumed_attempt_id='first';
         DELETE FROM task_start_requests WHERE start_id='restart';
         UPDATE tasks SET version=version+1,lifecycle='in_progress' WHERE id='child';",
    )?;
    assert_eq!(approval(&db)?, Some((5, false)));
    Ok(())
}

fn authorize_child(db: &Connection) -> Result<()> {
    linked(db)?;
    approve(
        db,
        HumanCommand::AuthorizeTaskAccess {
            operation_id: "access".into(),
            task_id: "child".into(),
            expected_version: 1,
            scope_hash: "a".repeat(64),
        },
    )?;
    assert_eq!(approval(db)?, Some((2, false)));
    Ok(())
}

fn revoke(id: &str, expected_version: i64, grant: &str) -> HumanCommand {
    HumanCommand::RevokeTaskAccess {
        operation_id: id.into(),
        task_id: "child".into(),
        expected_version,
        grant_id: grant.into(),
    }
}

#[test]
fn only_a_matching_unused_revocation_returns_the_link_to_backlog() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("target-access");
    std::fs::create_dir(&root)?;
    let store = Store::open(&root.join("state.db"))?;
    authorize_child(&*store.lock()?)?;
    assert!(workflow::execute(&store, &revoke("stale", 1, "access")).is_err());
    assert!(workflow::execute(&store, &revoke("wrong", 2, "other")).is_err());
    let command = revoke("revoke", 2, "access");
    assert_eq!(workflow::execute(&store, &command)?.version, Some(3));
    let db = store.lock()?;
    assert_eq!(approval(&db)?, Some((3, true)));
    db.execute_batch(
        "SAVEPOINT stale;
         UPDATE audit_events SET detail_json=json_set(detail_json,'$.detail.grant_id','other')
           WHERE operation_id='revoke';
         UPDATE operation_receipts SET result_json=json_set(result_json,'$.detail.grant_id','other')
           WHERE operation_id='revoke';",
    )?;
    assert_eq!(approval(&db)?, None);
    db.execute_batch("ROLLBACK TO stale; RELEASE stale")?;
    db.execute_batch("SAVEPOINT live; UPDATE task_access_grants SET state='queued'")?;
    assert_eq!(approval(&db)?, None);
    db.execute_batch("ROLLBACK TO live; RELEASE live")?;
    approve(
        &db,
        HumanCommand::MakeReady {
            operation_id: "queue-again".into(),
            task_id: "child".into(),
            expected_version: 3,
            checkout_authorization: None,
        },
    )?;
    assert_eq!(approval(&db)?, Some((4, false)));
    drop(db);
    assert_eq!(workflow::execute(&store, &command)?.version, Some(3));
    assert_eq!(approval(&*store.lock()?)?, Some((4, false)));
    Ok(())
}

#[test]
fn held_access_can_be_revoked_with_stale_setup_but_not_a_reserved_workspace() -> Result<()> {
    let (root, _cleanup) = crate::checks::temp_root("target-revoke");
    std::fs::create_dir(&root)?;
    let store = Store::open(&root.join("state.db"))?;
    {
        let db = store.lock()?;
        authorize_child(&db)?;
        db.execute(
            "UPDATE task_workspace_plans SET reserved_base=reviewed_base WHERE task_id='child'",
            [],
        )?;
    }
    assert!(workflow::execute(&store, &revoke("reserved", 2, "access")).is_err());
    {
        let db = store.lock()?;
        db.execute(
            "UPDATE task_workspace_plans SET reserved_base=NULL,explicit_review=1 WHERE task_id='child'",
            [],
        )?;
        assert_eq!(approval(&db)?, None);
    }
    let result = workflow::execute(&store, &revoke("withdraw", 2, "access"))?;
    assert_eq!(result.state, "task_access_revoked");
    let db = store.lock()?;
    assert!(db.query_row(
        "SELECT g.state='revoked' AND t.lifecycle='backlog' AND t.version=3
         FROM task_access_grants g JOIN tasks t ON t.id=g.task_id WHERE g.id='access'",
        [],
        |r| r.get::<_, bool>(0),
    )?);
    assert_eq!(approval(&db)?, None);
    Ok(())
}
