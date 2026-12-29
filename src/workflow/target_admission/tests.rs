use super::*;
use crate::domain::WorkflowCommand;
use crate::server::web_operation_tests::{seed_binding, server_test_application};
use crate::workflow::{ensure_single_agent_definition, execute, execute_workflow_command};
use rusqlite::params;

fn require_branch_owner(db: &Connection) -> Result<()> {
    db.execute_batch(
        "INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review,reserved_base)
           VALUES('task','main','base','{}',0,'base');
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
             policy_json,state,created_at,updated_at)
           VALUES('work','attempt','identity','work','base','base',
             json_object('workspace_mode','isolated_worktree','workspace_ownership','owned_worktree'),
             'ready','now','now');",
    )?;
    Ok(())
}

#[test]
fn trip_acceptance_rechecks_ownership_after_inspection() -> Result<()> {
    let (root, app, _, _) = server_test_application();
    let reviewer = seed_binding(&app, "final_verifier", 1, "reviewer");
    {
        let db = app.store.lock()?;
        db.execute_batch(
            "UPDATE tasks SET lifecycle='awaiting_review';
             UPDATE attempts SET phase='awaiting_human_review',candidate_hash='candidate';
             UPDATE role_generations SET status='exited';
             UPDATE sessions SET status='exited',exit_json=json_object('process_group_quiescent',1);",
        )?;
        db.execute(
            "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
             session_id,settings_revision,prompt_hash,handoff_hash,delivery_state,verdict,
             budget_spent_at,created_at,updated_at)
             VALUES('final','attempt','final','candidate',?1,?2,1,'prompt','handoff',
                     'finished','approved','now','now','now')",
            params![reviewer.role_generation_id, reviewer.session_id],
        )?;
    }
    let proof = Proof::read(&app.store, "attempt", Step::Accept)?;
    {
        let mut db = app.store.admission_connection()?;
        require_branch_owner(&db)?;
        let tx = db.transaction()?;
        let error = proof.recheck(&tx, "attempt", Step::Accept).unwrap_err();
        assert!(gate::held(&error));
    }
    let command = HumanCommand::HumanReview {
        operation_id: "accept-trip".into(),
        task_id: "task".into(),
        attempt_id: "attempt".into(),
        expected_version: 1,
        decision: "accept".into(),
        feedback: String::new(),
        carry_plan_approval: false,
    };
    assert!(gate::held(&execute(&app.store, &command).unwrap_err()));
    assert!(app.store.lock()?.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id='accept-trip')
         AND EXISTS(SELECT 1 FROM review_requests WHERE id='final' AND verdict='approved')
         AND EXISTS(SELECT 1 FROM trip_review_usage WHERE task_id='task' AND spent=1 AND reserved=0)",
        [],
        |row| row.get::<_, bool>(0),
    )?);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn single_agent_acceptance_replays_before_workspace_inspection() -> Result<()> {
    let (root, app, _, _) = server_test_application();
    let writer = seed_binding(&app, "single_agent", 1, "writer");
    {
        let db = app.store.lock()?;
        let (definition, hash) = ensure_single_agent_definition(&db, "now")?;
        db.execute_batch(
            "UPDATE role_generations SET status='exited';
             UPDATE sessions SET status='exited',exit_json=json_object('process_group_quiescent',1);
             UPDATE attempts SET candidate_hash='stale',phase='awaiting_human';
             UPDATE tasks SET lifecycle='awaiting_review';
             INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
               VALUES('snapshot','attempt','candidate','base','candidate','{}',1,'now');",
        )?;
        db.execute(
            "INSERT INTO workflow_run_bindings(attempt_id,family,definition_id,definition_hash,
             definition_state,evaluator_revision,selection_hash,scope_hash,created_at)
             VALUES('attempt','single_agent',?1,?2,'available',1,'selection','scope','now')",
            params![definition, hash],
        )?;
        db.execute(
            "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
             evidence_json,metadata_json,created_at,consumed_at)
             VALUES('report','report',?1,?2,'result_ready','Done','[]','{}','now','now')",
            params![writer.session_id, writer.role_generation_id],
        )?;
        db.execute(
            "INSERT INTO workflow_result_bindings(id,attempt_id,role_result_id,role_generation_id,
             session_id,transcript_epoch,criteria_hash,evidence_hash,profile_binding_hash,selected_check_revision,
             snapshot_id,candidate_hash,state,created_at,updated_at)
             VALUES('result','attempt','report',?1,?2,?3,'criteria','evidence','profile',0,
                 'snapshot','candidate','awaiting_human','now','now')",
            params![writer.role_generation_id, writer.session_id, writer.transcript_epoch],
        )?;
    }
    let command = WorkflowCommand::AcceptResult {
        operation_id: "accept-single".into(),
        task_id: "task".into(),
        attempt_id: "attempt".into(),
        expected_version: 1,
        result_binding_id: "result".into(),
        candidate_hash: "candidate".into(),
        guidance_change_hash: None,
    };
    assert!(execute_workflow_command(&app.store, &command).is_err());
    app.store.lock()?.execute(
        "UPDATE attempts SET candidate_hash='candidate' WHERE id='attempt'",
        [],
    )?;
    assert_eq!(
        execute_workflow_command(&app.store, &command)?.state,
        "accepted"
    );
    require_branch_owner(&*app.store.lock()?)?;
    assert_eq!(
        execute_workflow_command(&app.store, &command)?.state,
        "accepted"
    );
    assert_eq!(
        app.store.lock()?.query_row(
            "SELECT count(*) FROM workflow_result_acceptances WHERE result_binding_id='result'",
            [],
            |r| r.get::<_, i64>(0),
        )?,
        1
    );
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
