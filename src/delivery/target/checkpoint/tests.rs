use super::*;
use crate::delivery::target::{tests::checkpoint, OperationState};
use serde_json::json;

#[cfg(target_os = "macos")]
fn reworked_point(db: &Connection, rework: &delivery::journal::Record) -> Result<Checkpoint> {
    let mut point = checkpoint();
    point.target.registration.clone_from(&rework.registration);
    point.target.branch.clone_from(&rework.target_branch);
    point.target.remote = Some(super::super::model::Remote {
        repository: rework.repository.clone(),
        target: Observation::Commit(point.target.local.clone()),
        head: Observation::Commit(rework.head.clone()),
    });
    let s = &mut point.source;
    s.attempt_id = db.query_row(
        "SELECT new_attempt_id FROM rework_intents WHERE operation_id=?1",
        [&rework.id],
        |row| row.get(0),
    )?;
    s.workspace_id = "revised".into();
    s.branch.clone_from(&rework.branch);
    s.branch_generation = uuid::Uuid::new_v4().to_string();
    s.base.clone_from(&rework.base);
    s.head = "e".repeat(40);
    s.accepted_snapshot_id = Some("revised-acceptance".into());
    s.cleared = false;
    s.prior_hold = None;
    s.review.as_mut().unwrap().verdict = Verdict::Approved;
    db.execute(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
            policy_json,state,created_at,updated_at)
         SELECT 'revised',i.new_attempt_id,w.repository_identity,w.path||'-revised',w.base_revision,
            o.head,json_set(w.policy_json,'$.lineage_snapshot_id',i.snapshot_id),'ready','t','t'
         FROM rework_intents i JOIN task_branch_owners o ON o.attempt_id=i.parent_attempt_id
         JOIN workspaces w ON w.id=o.workspace_id WHERE i.operation_id=?1",
        [&rework.id],
    )?;
    db.execute_batch(
        "UPDATE task_branch_owners SET state='retained' WHERE attempt_id='attempt';
         UPDATE attempts SET status='reworked' WHERE id='attempt'",
    )?;
    db.execute(
        "INSERT INTO task_branch_owners(attempt_id,task_id,workspace_id,parent,branch,head,generation,state)
         VALUES(?1,'task','revised','attempt',?2,?3,?4,'owned')",
        params![s.attempt_id, s.branch, s.head, s.branch_generation],
    )?;
    db.execute(
        "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,
            complete,created_at,original_base,candidate_head,workspace_id,workspace_hash)
         VALUES(?1,?2,'accepted',?3,?4,'{}',1,'t',?5,?3,'revised',?4)",
        params![
            s.accepted_snapshot_id,
            s.attempt_id,
            s.head,
            s.candidate_hash,
            s.base
        ],
    )?;
    db.execute(
        "UPDATE attempts SET status='done',human_acceptance_at='now',candidate_hash=?2,
            accepted_snapshot_id=?3 WHERE id=?1",
        params![s.attempt_id, s.candidate_hash, s.accepted_snapshot_id],
    )?;
    db.execute(
        "UPDATE tasks SET lifecycle='done',attention='none' WHERE id='task'",
        [],
    )?;
    Ok(point)
}

#[cfg(target_os = "macos")]
pub(in crate::delivery) fn published_rework(
    db: &Connection,
    opened: delivery::journal::Record,
    mut rework: delivery::journal::Record,
) -> Result<()> {
    use super::super::{evidence, materialize::activation::remote_access, successor};
    use crate::delivery::reconcile;

    rework.prior = Some(opened.id.clone());
    rework.sequence += 1;
    rework.request = "request".into();
    rework.state = "rework".into();
    let project = opened.target.project_id.clone().unwrap();
    let repository = opened.repository_identity.clone().unwrap();
    let point = reworked_point(db, &rework)?;
    let s = &point.source;
    let mut records = vec![opened, rework];
    let check = |records: &[delivery::journal::Record]| -> Result<()> {
        ensure!(published(db, s, &project, &point.target.branch)?);
        evidence::history(db, records, &project, &point, &repository)
    };
    let complete = || {
        db.execute(
            "UPDATE rework_intents SET state='completed' WHERE parent_attempt_id='attempt'",
            [],
        )
    };
    db.execute_batch("SAVEPOINT first_request")?;
    reconcile::write(db, &records[1])?;
    assert!(check(&records).is_err());
    assert!(successor::kind(db, &point, true, false).is_err());
    complete()?;
    check(&records)?;
    assert!(successor::kind(db, &point, true, false).is_ok());
    db.execute_batch("ROLLBACK TO first_request; RELEASE first_request")?;

    let mut failed = records[1].clone();
    failed.id = uuid::Uuid::new_v4().to_string();
    failed.request = json_hash(&failed.id)?;
    failed.state = "failed".into();
    records[1].prior = Some(failed.id.clone());
    records[1].sequence += 1;
    reconcile::write(db, &failed)?;
    reconcile::write(db, &records[1])?;
    records.insert(1, failed);
    complete()?;
    check(&records)?;
    successor::tests::prior_pr_link(db, &point, &records[0].head)?;
    for (field, value) in [
        ("$.action", "update"),
        ("$.state", "interrupted"),
        ("$.pr_node", "foreign"),
        ("$.prior", "unrelated"),
    ] {
        db.execute_batch("SAVEPOINT conflicting_request")?;
        db.execute(
            "UPDATE operation_receipts SET result_json=json_set(result_json,?2,?3)
             WHERE operation_id=?1 AND operation_kind='pull_request_v5'",
            params![records[1].id, field, value],
        )?;
        assert!(successor::kind(db, &point, true, false).is_err(), "{field}");
        assert!(remote_access(db, &point).is_err(), "{field}");
        db.execute_batch("ROLLBACK TO conflicting_request; RELEASE conflicting_request")?;
    }
    db.execute_batch("SAVEPOINT withdrawn_acceptance")?;
    db.execute(
        "UPDATE attempts SET human_acceptance_at=NULL WHERE id=?1",
        [&s.attempt_id],
    )?;
    assert!(successor::kind(db, &point, true, false).is_err());
    assert!(remote_access(db, &point).is_err());
    db.execute_batch("ROLLBACK TO withdrawn_acceptance; RELEASE withdrawn_acceptance")?;

    let mut update = records[2].clone();
    update.prior = Some(update.id.clone());
    update.sequence += 1;
    update.id = uuid::Uuid::new_v4().to_string();
    update.action = "update".into();
    update.target.attempt_id.clone_from(&s.attempt_id);
    update.target.snapshot_id = s.accepted_snapshot_id.clone().unwrap();
    update.target.candidate_hash.clone_from(&s.candidate_hash);
    update.request = json_hash(&update.target)?;
    update.generation.clone_from(&s.branch_generation);
    update.head.clone_from(&s.head);
    update.state = "updating".into();
    reconcile::write(db, &update)?;
    assert!(published(db, s, &project, &point.target.branch).is_err());
    assert!(remote_access(db, &point).is_err());
    update.state = "open".into();
    update.published = Some(update.head.clone());
    update.reason = "Confirmed the update.".into();
    update.progress.push(update.reason.clone());
    reconcile::write(db, &update)?;
    records.push(update);
    check(&records)?;
    assert!(successor::kind(db, &point, true, false).is_err());
    assert!(remote_access(db, &point).is_err());
    let mut updated = point.clone();
    updated.target.remote.as_mut().unwrap().head = Observation::Commit(s.head.clone());
    assert!(successor::kind(db, &updated, true, false).is_ok());
    assert_eq!(remote_access(db, &updated)?, Some(1));
    let mut stale = point.clone();
    stale.source.head.clone_from(&records[0].head);
    assert!(published(db, &stale.source, &project, &stale.target.branch).is_err());
    assert!(evidence::history(db, &records, &project, &stale, &repository).is_err());
    for change in [
        "UPDATE task_branch_owners SET state='reserved' WHERE attempt_id='attempt'",
        "UPDATE task_branch_owners SET generation='other' WHERE attempt_id='attempt'",
        "UPDATE workspaces SET repository_identity='other' WHERE id='workspace'",
        "UPDATE workspaces SET policy_json='{}' WHERE id='revised'",
        "UPDATE rework_intents SET state='recovery_required' WHERE parent_attempt_id='attempt'",
    ] {
        db.execute_batch("SAVEPOINT prior_publication")?;
        db.execute(change, [])?;
        assert!(check(&records).is_err(), "{change}");
        db.execute_batch("ROLLBACK TO prior_publication; RELEASE prior_publication")?;
    }
    Ok(())
}

#[test]
fn first_review_skips_only_a_proven_unclaimed_refusal() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    assert!(review_proof(&db, &checkpoint().source)?.is_none());
    db.execute_batch(include_str!("../../../workflow/progression.sql"))?;
    let tx = db.unchecked_transaction()?;
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    tx.execute_batch(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,created_at,updated_at,candidate_hash)
         VALUES('a','task','ctx','code_review','base',1,'running','t','t','candidate');
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            delivery_state,created_at,updated_at)
         VALUES('first','a','code','candidate','p','h','reserved','t','t')",
    )?;
    let first = || {
        tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM target_relevant_requests WHERE attempt_id='a')",
            [],
            |r| r.get::<_, bool>(0),
        )
    };
    assert!(!first()?);
    tx.execute(
        "UPDATE review_requests SET delivery_state='abandoned',ambiguity_state='proven_nondelivery'",
        [],
    )?;
    assert!(first()?);
    for change in [
        "UPDATE review_requests SET verdict='approved'",
        "UPDATE review_requests SET candidate_hash='different'",
        "UPDATE review_requests SET handoff_json='{'",
        "INSERT INTO launch_permits(id,attempt_id,role,settings_revision,state,created_at)
         VALUES('permit','a','code_reviewer',1,'issued','t')",
    ] {
        tx.execute_batch("SAVEPOINT refusal")?;
        tx.execute(change, [])?;
        assert!(!first()?, "{change}");
        tx.execute_batch("ROLLBACK TO refusal; RELEASE refusal")?;
    }
    Ok(())
}

#[test]
fn plan_refusal_keeps_a_prior_paid_review_visible() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    db.execute_batch(include_str!("../../../workflow/progression.sql"))?;
    let tx = db.unchecked_transaction()?;
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    tx.execute_batch(
        "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
            status,created_at,updated_at,plan_hash)
         VALUES('a','task','ctx','plan_review','base',1,'running','t','t','plan');
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            handoff_json,delivery_state,ambiguity_state,created_at,updated_at)
         VALUES('first','a','plan','plan','p','h',json_object('plan_hash','plan'),
            'nondelivered','proven_nondelivery','t','t')",
    )?;
    let history = || -> rusqlite::Result<(Option<String>, i64, i64, bool)> {
        tx.query_row(
            "SELECT (SELECT id FROM target_latest_requests WHERE attempt_id='a'),spent,reserved,
                EXISTS(SELECT 1 FROM trip_unsettled_reviews WHERE attempt_id='a')
             FROM trip_review_usage WHERE task_id='task'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
    };
    assert_eq!(history()?, (None, 0, 0, false));
    for handoff in [
        "{",
        "{}",
        r#"{"plan_hash":"old"}"#,
        r#"{"plan_hash":"plan","task_id":"other"}"#,
        r#"{"plan_hash":"plan","attempt_id":"other"}"#,
        r#"{"plan_hash":"plan","candidate_hash":"other"}"#,
        r#"{"plan_hash":"plan","unexpected":true}"#,
    ] {
        tx.execute("UPDATE review_requests SET handoff_json=?1", [handoff])?;
        assert_eq!(history()?.0.as_deref(), Some("first"), "{handoff}");
    }
    tx.execute_batch(
        "UPDATE review_requests SET handoff_json=json_object('plan_hash','plan'),
            delivery_state='finished',ambiguity_state='none',verdict='request_changes',budget_spent_at='t';
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            handoff_json,delivery_state,ambiguity_state,created_at,updated_at)
         SELECT 'later',id,'plan',plan_hash,'p','h',json_object('task_id',task_id,'attempt_id',id,
            'phase',phase,'plan_hash',plan_hash,'candidate_hash',candidate_hash),
            'nondelivered','proven_nondelivery','u','u' FROM attempts WHERE id='a'",
    )?;
    assert_eq!(history()?, (Some("first".into()), 1, 0, false));
    tx.execute(
        "UPDATE review_requests SET candidate_hash='old' WHERE id='later'",
        [],
    )?;
    assert_eq!(history()?.0.as_deref(), Some("later"));
    Ok(())
}

pub(in crate::delivery::target) fn retained_review(db: &Connection) -> Result<()> {
    let source = || super::super::source(db, "source", None)?.context("Missing sealed source");
    let original = source()?;
    let handoff: String = db.query_row(
        "SELECT handoff_json FROM review_requests WHERE id='review'",
        [],
        |r| r.get(0),
    )?;
    db.execute(
        "UPDATE review_requests SET handoff_hash=?1 WHERE id='review'",
        [json_hash(&serde_json::from_str::<serde_json::Value>(
            &handoff,
        )?)?],
    )?;
    let proof = review_proof(db, &original)?;
    assert!(proof.is_some());
    crate::workflow::end::cleanup_evidence(db, "parent")?;
    db.execute_batch(
        "SAVEPOINT unfinished;
         UPDATE sessions SET capture_state='capturing',launch_state='started' WHERE id='s'",
    )?;
    assert!(crate::workflow::end::cleanup_evidence(db, "parent").is_err());
    assert!(super::super::settlement::parking_evidence(db, "parent", false).is_err());
    db.execute_batch(
        "ROLLBACK TO unfinished; UPDATE claims SET state='released' WHERE id='place'",
    )?;
    delivery::journal::require_available(db, "repo", "child")?;
    db.execute_batch(
        "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,
            capability_key,capability_identity_json,state,created_at,updated_at)
            VALUES('unknown','s',1,'epoch','{}','fixture','{}','delivery_unknown','t','t')",
    )?;
    assert!(delivery::journal::require_available(db, "repo", "child").is_err());
    db.execute_batch("ROLLBACK TO unfinished; RELEASE unfinished")?;
    db.execute_batch(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            handoff_json,delivery_state,created_at,updated_at)
         SELECT 'final',attempt_id,'final',candidate_hash,'p',handoff_hash,handoff_json,
            'reserved','2026-01-03','2026-01-03' FROM review_requests WHERE id='review'",
    )?;
    assert!(source()?.review.is_none());
    assert!(review_proof(db, &original)?.is_none());
    db.execute_batch(
        "UPDATE review_requests SET delivery_state='nondelivered',ambiguity_state='proven_nondelivery'
         WHERE id='final'",
    )?;
    assert_eq!(source()?, original);
    assert_eq!(review_proof(db, &original)?, proof);
    for change in [
        "UPDATE review_requests SET budget_spent_at='paid' WHERE id='final'",
        "UPDATE review_requests SET ambiguity_state='delivery_unknown' WHERE id='final'",
        "UPDATE review_requests SET role_generation_id='g' WHERE id='final'",
        "UPDATE attempts SET plan_hash='changed' WHERE id='source'",
        "UPDATE sessions SET invocation_input_json=json_object('review_request_id','final') WHERE id='s'",
    ] {
        db.execute_batch("SAVEPOINT refused_final")?;
        db.execute(change, [])?;
        let current = source()?;
        assert!(current.review.is_none(), "{change}");
        assert!(review_proof(db, &current)?.is_none(), "{change}");
        db.execute_batch("ROLLBACK TO refused_final; RELEASE refused_final")?;
    }
    db.execute_batch(
        "UPDATE review_requests SET delivery_state='reserved',ambiguity_state='none' WHERE id='final'",
    )?;
    assert!(review_proof(db, &original)?.is_none());
    db.execute_batch(
        "UPDATE review_requests SET delivery_state='abandoned',ambiguity_state='proven_nondelivery'
         WHERE id='final'",
    )?;
    assert_eq!(review_proof(db, &original)?, proof);
    db.execute_batch(
        "SAVEPOINT retired;
         DELETE FROM role_results WHERE id='result';
         UPDATE review_requests SET delivery_state='abandoned',verdict=NULL WHERE id='review'",
    )?;
    let retired = source()?;
    assert!(retired.review.is_none());
    assert!(review_proof(db, &retired)?.is_none());
    let retire = |id: &str| {
        db.execute(
            "INSERT INTO trip_progression_decisions(operation_id,task_id,attempt_id,action,gate,detail_json,created_at)
             SELECT 'retire-'||id,'parent',attempt_id,'retire','acceptance',
                json_object('effect',json_object('outcome','review_retired'),
                  'latest_review',json_object('id',id,'kind',review_kind,'candidate_hash',candidate_hash,
                    'session_id',session_id,'generation_id',role_generation_id,
                    'settings_revision',settings_revision,'delivery_state','delivered'),
                  'candidate',json_object('freeze_id','f','snapshot_id','snap','manifest_hash',candidate_hash)),
                '2026-01-04' FROM review_requests WHERE id=?1",
            [id],
        )
    };
    retire("review")?;
    let proof = review_proof(db, &retired)?.unwrap().retirement.unwrap();
    assert!(serde_json::to_value(&proof)?.get("turn").is_none());
    for change in [
        "UPDATE review_requests SET budget_spent_at=NULL WHERE id='review'",
        "UPDATE review_requests SET ambiguity_state='human_abandoned_after_verified_quiescence'
         WHERE id='review'",
        "UPDATE attempts SET final_repair_round=1 WHERE id='source'",
    ] {
        db.execute_batch("SAVEPOINT changed")?;
        db.execute(change, [])?;
        assert!(review_proof(db, &retired)?.is_none(), "{change}");
        db.execute_batch("ROLLBACK TO changed; RELEASE changed")?;
    }
    db.execute_batch(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
            handoff_json,delivery_state,budget_spent_at,session_id,role_generation_id,settings_revision,
            created_at,updated_at)
         SELECT 'later',attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,handoff_json,
            delivery_state,budget_spent_at,session_id,role_generation_id,settings_revision,created_at,updated_at
         FROM review_requests WHERE id='review'",
    )?;
    assert_eq!(source()?, retired);
    assert!(review_proof(db, &retired)?.is_none());
    retire("later")?;
    assert_ne!(review_proof(db, &retired)?.unwrap().retirement, Some(proof));
    db.execute_batch("ROLLBACK TO retired; RELEASE retired")?;
    Ok(())
}

#[test]
fn withdrawn_access_cannot_become_an_ordinary_prompted_task() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    let tx = db.unchecked_transaction()?;
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    assert_eq!(access(&tx, "attempt", true)?, None);
    tx.execute_batch(
        "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,
            folder,scope_hash,state,created_at)
         VALUES('grant','task',1,'attempt','attempt','folder','scope','revoked','t')",
    )?;
    assert!(access(&tx, "attempt", true).is_err());
    tx.execute("UPDATE task_access_grants SET state='expired'", [])?;
    assert!(access(&tx, "attempt", true).is_err());
    assert_eq!(access(&tx, "attempt", false)?, None);
    Ok(())
}

#[test]
fn pending_comparison_excludes_only_the_original_live_request() -> Result<()> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../../../../migrations/001_initial.sql"))?;
    db.execute_batch(include_str!("../../../workflow/progression.sql"))?;
    let tx = db.unchecked_transaction()?;
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    let mut request = json!({
        "kind":"target_review","operation_id":"11111111-1111-4111-8111-111111111111",
        "target":{"project_id":"project","task_id":"task","attempt_id":"attempt","task_version":1},
        "authorization":"a".repeat(64),"proposal_id":"22222222-2222-4222-8222-222222222222",
        "decision":{"action":"compare","live":true}
    });
    let command = wire::command(wire::COMMAND, &request)?;
    tx.execute(
        "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,action,
            request_hash,state,result_json,created_at)
         VALUES(?1,'task','attempt',1,'compare',?2,'pending',?3,'t')",
        params![
            command.operation_id,
            command.request_hash()?,
            json!({"request":request}).to_string()
        ],
    )?;
    assert!(!pending(&tx, &command.target, None)?);
    assert!(pending(&tx, &command.target, Some(&command))?);
    request["decision"]["live"] = false.into();
    tx.execute(
        "UPDATE target_operations SET result_json=?1",
        [json!({"request":request}).to_string()],
    )?;
    assert!(!pending(&tx, &command.target, Some(&command))?);
    Ok(())
}

#[test]
fn applied_live_comparison_requires_its_own_receipt_and_version() -> Result<()> {
    let db = Connection::open_in_memory()?;
    let mut source = checkpoint().source;
    let request = wire::command(
        wire::COMMAND,
        &json!({
            "kind":"target_review","operation_id":"11111111-1111-4111-8111-111111111111",
            "target":{"project_id":"project","task_id":source.task_id,
                "attempt_id":source.attempt_id,"task_version":source.task_version},
            "authorization":"b".repeat(64),"proposal_id":null,"decision":{"action":"compare","live":true}
        }),
    )?;
    let receipt = wire::Receipt {
        request,
        state: OperationState::Applied,
        reason: None,
    };
    let mut statement = db.prepare("SELECT ?1 AS request_hash,?2 AS result_json")?;
    let mut rows = statement.query(params![
        receipt.request.request_hash()?,
        serde_json::to_string(&receipt)?
    ])?;
    let row = rows.next()?.unwrap();
    let id = &receipt.request.operation_id;
    assert!(comparison_receipt(row, &source, id, "project")?);
    source.task_version += 1;
    assert!(comparison_receipt(row, &source, id, "project").is_err());
    Ok(())
}
