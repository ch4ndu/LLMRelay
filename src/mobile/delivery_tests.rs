use super::*;
use crate::delivery::service::Worker;
use crate::mobile::{
    companion::{self, Input},
    companion_tests::{call, intent},
    receipts::Intent,
    tests::scope,
};
use crate::server::web_operation_tests::server_test_application;

fn examples() -> Result<Value> {
    Ok(serde_json::from_str(include_str!(
        "../../contracts/mobile/v1/examples.json"
    ))?)
}

#[cfg(target_os = "macos")]
impl Application {
    pub(crate) fn record_uncertain_delivery(
        &self,
        link: &Link,
    ) -> Result<impl Fn() -> Result<Value> + '_> {
        let feature = permission(link.action);
        let mut grant = scope();
        grant.config.features.extend([feature, Feature::Review]);
        let mut write = intent(
            &grant,
            feature,
            Target::Task {
                task: link.target.task_id.clone(),
            },
        )?;
        (write.project_version, write.version) = check_target(
            &*self.store.lock()?,
            &grant,
            &write.key.project,
            &write.key.target,
            write.key.feature,
        )?;
        let marker = admin::marker(&write, self.service_boot_id(), link)?;
        call(self, &grant, &write).enqueue_with(
            |_| Ok(marker),
            |_| Ok(Outcome::Uncertain),
            |run| {
                run();
                Ok(())
            },
        )?;
        Ok(move || readback(self, Some(&write.id)))
    }
}

#[tokio::test]
async fn companion_delivery_examples_are_closed_and_poll_never_starts_work() -> Result<()> {
    let sample = examples()?;
    for name in ["deliveryReview", "deliveryPoll", "deliveryConfirm"] {
        let input: Input = serde_json::from_value(sample[name].clone())?;
        assert_eq!(serde_json::to_value(input)?, sample[name]);
        let mut extra = sample[name].clone();
        extra["body"]["payload"]["repository"] = json!("other/repo");
        assert!(serde_json::from_value::<Input>(extra).is_err());
    }
    let (root, app, ..) = server_test_application();
    let mut grant = scope();
    grant.config.features.push(Feature::Publish);
    let poll = |scope: &Scope| {
        companion::dispatch(
            &app,
            scope,
            &|| Ok(()),
            serde_json::from_value(sample["deliveryPoll"].clone())?,
        )
    };
    assert_eq!(
        poll(&grant).unwrap_err().downcast_ref::<Failure>(),
        Some(&Failure::Unauthorized)
    );
    grant.config.features.push(Feature::Review);
    app.store
        .lock()?
        .execute("UPDATE tasks SET version=7", [])?;
    let write = intent(
        &grant,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let mut read = call(&app, &grant, &write);
    let wrong_action = Request::Approve {
        id: Uuid::new_v4(),
        action: Action::Merge,
        proof: "a".repeat(64),
    };
    assert_eq!(
        handle(&read, wrong_action)
            .unwrap_err()
            .downcast_ref::<Failure>(),
        Some(&Failure::Invalid)
    );
    read.intent = None;
    let id = serde_json::from_value(sample["deliveryReady"]["value"]["id"].clone())?;
    let selection = Selection::new(&read, id, (1, 7));
    let generation = Uuid::new_v4();
    assert_ne!(
        selection.proof(generation, "same")?,
        selection.proof(Uuid::new_v4(), "same")?
    );
    assert_eq!(poll(&grant)?["value"], held(id, "stale"));
    let cache = app.mobile.access.lock().unwrap().reviews.clone();
    *cache.lock().unwrap() = Some(Entry {
        selection,
        generation,
        expires: Instant::now() + READ_LIMIT,
        phase: Phase::Pending,
        timer: None,
    });
    discard(&cache, Uuid::new_v4());
    assert_eq!(poll(&grant)?, sample["deliveryPending"]);
    cache.lock().unwrap().as_mut().unwrap().expires = Instant::now();
    assert_eq!(poll(&grant)?["value"], held(id, "stale"));
    assert!(cache.lock().unwrap().is_none());
    let request = serde_json::from_value(sample["deliveryReview"].clone())?;
    assert_eq!(
        companion::dispatch(&app, &grant, &|| Ok(()), request)?,
        sample["deliveryPending"]
    );
    app.mobile.jobs.wait()?;
    assert_eq!(poll(&grant)?, sample["deliveryHeld"]);
    let review = &sample["deliveryReady"]["value"]["review"];
    assert_eq!(
        read.read(|_, _, _| Ok(ready(id, 180000, review)))?,
        sample["deliveryReady"]
    );
    app.store
        .lock()?
        .execute("UPDATE tasks SET version=8", [])?;
    assert_eq!(poll(&grant)?["value"], held(id, "stale"));
    assert!(cache.lock().unwrap().is_none());
    assert_eq!(app.mobile.jobs.count()?, 0);
    *grant.active.write().unwrap() = false;
    assert!(poll(&grant).is_err());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn accepted(db: &Connection) -> Result<publication::Source> {
    db.execute_batch(
        "UPDATE tasks SET lifecycle='done';
         UPDATE attempts SET status='done',phase='awaiting_human_review',human_acceptance_at='2026-01-03',
           base_revision=lower(hex(zeroblob(20))),candidate_hash='hash',selected_checks_revision=1;
         UPDATE sessions SET status='exited',process_identity_json=NULL;
         UPDATE role_generations SET role='final_verifier' WHERE role='explorer';
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
           SELECT 'workspace',id,'server-boundary-project','isolated',base_revision,base_revision,'{}','ready',created_at,updated_at FROM attempts;
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,workspace_id,workspace_hash)
           SELECT '00000000-0000-4000-8000-000000000001',id,'accepted',base_revision,'hash',
             json_object('candidate_head',base_revision,'total_bytes',1,'entries',json('[{}]')),1,created_at,base_revision,base_revision,'workspace','hash' FROM attempts;
         UPDATE attempts SET accepted_snapshot_id=(SELECT id FROM snapshots);
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,workspace_id,workspace_hash)
           SELECT 'candidate',attempt_id,'candidate',snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,workspace_id,workspace_hash
           FROM snapshots WHERE kind='accepted';
         INSERT INTO trip_conformance_receipts(id,attempt_id,revision,candidate_hash,config_hash,acceptance_json,ownership_json,
           documentation_json,test_policy_json,readability_json,submitted_by_generation_id,created_at)
           SELECT 'conformance','attempt',0,'hash','config','{}','{}','{}','{}','{}',id,created_at FROM role_generations WHERE role='manager';
         INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
           VALUES('config','project',1,'active','{}','{}','{}','{}','source','overlay','config','2026-01-01');
         INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
           VALUES('check','project','config','Unit tests','unit','direct','.',10,'[1]','[]','[]','unit');
         INSERT INTO trip_selected_checks(attempt_id,revision,check_id,required,selected_by_generation_id,created_at)
           SELECT 'attempt',1,'check',1,id,created_at FROM role_generations WHERE role='manager';
         INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,exit_code,created_at,finished_at,check_id,selected_check_revision,inputs_hash,acceptance_coverage_json,freshness_state)
           VALUES('run','attempt','hash','fixture','[]','.','finished',0,'2026-01-02','2026-01-02','check',1,'inputs','[1]','current');
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at)
           VALUES('first','attempt','code','prior','p','h','finished','request_changes','2026-01-01','2026-01-01'),
                 ('second','attempt','final','prior','p','h','finished','needs_rework','2026-01-01','2026-01-01');
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at,session_id,role_generation_id)
           SELECT 'last','attempt','final','hash','p','h','finished','approved',s.created_at,s.updated_at,s.id,g.id
           FROM sessions s JOIN role_generations g ON s.role_generation_id=g.id WHERE g.role='final_verifier';
         INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at,consumed_at)
           SELECT 'result','op',session_id,role_generation_id,'approved','done','{}',
             json_object('review_request_id',id,'review_kind',review_kind,'candidate_hash',candidate_hash),created_at,updated_at
           FROM review_requests WHERE id='last';"
    )?;
    db.execute_batch(
        "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
           VALUES('claim','task','attempt','server-boundary-project','running','now','now');",
    )?;
    let head = "b".repeat(40);
    db.execute(
        "UPDATE snapshots SET snapshot_base=?1,candidate_head=?1,
        manifest_json=json_set(manifest_json,'$.candidate_head',?1)",
        [&head],
    )?;
    db.execute("INSERT INTO task_branch_owners(attempt_id,task_id,workspace_id,branch,head,generation,state)
        VALUES('attempt','task','workspace',?1,?2,'generation','owned')",
        rusqlite::params![crate::workspace::branch::task_name("task"),head])?;
    publication::source(db, "project", "task")
}

#[test]
fn latest_run_and_identical_refreeze_block_preview_and_confirmation() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let db = app.store.lock()?;
    let saved = accepted(&db)?;
    assert_eq!(saved.evidence()?.checks, vec!["Unit tests"]);
    for change in [
        "INSERT INTO workspace_cleanup VALUES('task','cleanup_held','pending',1,NULL,'intent')",
        "UPDATE task_branch_owners SET head=lower(hex(zeroblob(20)))",
        "UPDATE claims SET state='complete'",
        "UPDATE role_results SET consumed_at=NULL",
        "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,created_at,check_id,selected_check_revision)
         VALUES('newer','attempt','another','fixture','[]','.','finished','2026-01-03','check',2)",
        "UPDATE check_runs SET inputs_hash=NULL",
        "UPDATE check_runs SET acceptance_coverage_json='[]'",
        "INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
         SELECT 'again','attempt','candidate','complete',id,'2026-01-03','2026-01-03' FROM snapshots WHERE kind='candidate'",
    ] {
        db.execute_batch("SAVEPOINT evidence")?;
        db.execute(change, [])?;
        assert!(publication::source(&db,"project","task").is_err());
        db.execute_batch("ROLLBACK TO evidence; RELEASE evidence")?;
    }
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn push() -> Result<Link> {
    let link: Link = serde_json::from_value(json!({
        "id":Uuid::new_v4(), "action":"push",
        "target":{"project_id":"project","task_id":"task","attempt_id":"attempt",
            "snapshot_id":Uuid::new_v4(),"candidate_hash":"d".repeat(64)},
        "repository":{"name":"team/sample","id":12,"node":"repo-node"},
        "branch":crate::workspace::branch::task_name("task"),"head":"b".repeat(40),
        "prior":null,"request":"c".repeat(64),"preview":"e".repeat(64),
        "remote_head":null,"pull":null,"destination":"f".repeat(64)
    }))?;
    link.validate()?;
    Ok(link)
}

#[test]
fn exact_receipt_guards_handoff_and_lost_reply_replays_without_a_review() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut grant = scope();
    grant
        .config
        .features
        .extend([Feature::Publish, Feature::Review]);
    let mut confirm = examples()?["deliveryConfirm"].clone();
    confirm["version"] = json!(1);
    let Input::Write { key, body, .. } = serde_json::from_value(confirm.clone())? else {
        unreachable!()
    };
    let write = Intent::new(&grant, &key, 1, 1, json_hash(&(&key, 1, 1, &body))?)?;
    let call = call(&app, &grant, &write);
    let link = push()?;
    let marker = admin::marker(&write, app.service_boot_id(), &link)?;
    let selected = Selection::new(&call, Uuid::new_v4(), (1, 1));
    let replay = |grant: &Scope| {
        companion::dispatch(
            &app,
            grant,
            &|| Ok(()),
            serde_json::from_value(confirm.clone())?,
        )
    };
    let mut work = None;
    call.enqueue_with(
        |_| Ok(marker),
        move |job| {
            let guard = Guard { app:&job.app, scope:&job.scope, selection:&selected, deadline:job.deadline,
                reading:None, job:Some(job) };
            assert!(!guard.visible_path("credentials.json"));
            assert!(!guard.visible_image(r#"{"token":"example"}"#));
            let launch = || guard.handoff(&mut |db| guard.available(db, &link.repository, Some(&link)));
            launch()?;
            job.app.store.lock()?.execute("UPDATE tasks SET version=2", [])?;
            assert!(launch().is_err());
            job.app.store.lock()?.execute("UPDATE tasks SET version=1", [])?;
            *job.scope.active.write().unwrap() = false;
            assert!(launch().is_err());
            *job.scope.active.write().unwrap() = true;
            job.app.store.lock()?.execute_batch(
                "SAVEPOINT drift;
                 UPDATE operation_receipts SET result_json=json_set(result_json,'$.detail.mobile.marker.link.action','merge')
                 WHERE operation_kind='mobile_companion';")?;
            assert!(launch().is_err());
            job.app.store.lock()?.execute_batch("ROLLBACK TO drift; RELEASE drift")?;
            Ok(Outcome::Uncertain)
        },
        |run| { work = Some(run); Ok(()) },
    )?;
    assert_eq!(replay(&grant)?["state"], "PENDING");
    app.require_delivery_available("elsewhere")?;
    {
        let db = app.store.lock()?;
        db.execute(
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
            VALUES('sibling','project','Other','backlog','now','now')",
            [],
        )?;
        db.execute_batch("INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
            VALUES('other','Other','/tmp/other','other-repo','base','now','now');
            INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
            VALUES('unrelated','other','Other','backlog','now','now')")?;
        let changed = Repository {
            name: "different/destination".into(),
            node: "other-node".into(),
            id: 99,
        };
        assert!(admin::available(&db, &changed, "sibling", None)
            .unwrap_err()
            .is::<service::Pending>());
        assert!(admin::available(&db, &changed, "sibling", Some("another-operation")).is_err());
        admin::available(&db, &changed, "unrelated", None)?;
        admin::available(&db, &push()?.repository, "task", Some(&write.id))?;
        assert!(Application::require_mobile_settled(&db, None).is_err());
        assert!(
            Application::require_mobile_destination(&db, &push()?.repository, "sibling").is_err()
        );
        assert!(crate::delivery::reconcile::cleanup_binding(&db, &app.paths, "sibling").is_err());
    }
    assert!(app.require_delivery_available("sibling").is_err());
    assert!(app.require_delivery_available("task").is_err());
    let mut replacement = grant.clone();
    replacement.grant = Uuid::new_v4().to_string();
    assert!(replay(&replacement).is_err());
    work.unwrap()();
    assert_eq!(replay(&grant)?["state"], "UNCERTAIN");
    assert_eq!(readback(&app, None)?[0]["step"], "push");
    assert!(readback(&app, Some(&write.id)).is_err());
    assert!(app.require_delivery_available("task").is_err());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn prior_boot_requires_complete_history_and_reservations_survive_renames() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut grant = scope();
    grant
        .config
        .features
        .extend([Feature::Publish, Feature::Review]);
    let write = intent(
        &grant,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let link = push()?;
    let marker = admin::marker(&write, &Uuid::new_v4().to_string(), &link)?;
    call(&app, &grant, &write).enqueue_with(
        |_| Ok(marker),
        |_| Ok(Outcome::Uncertain),
        |run| {
            run();
            Ok(())
        },
    )?;
    let mut repo = link.repository;
    let blocked = |repo: &Repository| admin::available(&*app.store.lock()?, repo, "other", None);
    repo.name = "renamed/project".into();
    repo.node = "new-node".into();
    assert!(blocked(&repo).is_err());
    repo.id = 20;
    blocked(&repo)?;
    repo.node = "repo-node".into();
    assert!(blocked(&repo).is_err());
    repo.node = "another-node".into();
    repo.name = "TEAM/Sample".into();
    assert!(blocked(&repo).is_err());
    let conflict = app.paths.root.join("delivery");
    std::fs::create_dir(&conflict)?;
    assert!(readback(&app, Some(&write.id)).is_err());
    std::fs::remove_dir(&conflict)?;
    assert_eq!(readback(&app, Some(&write.id))?[0]["state"], "refused");
    app.require_delivery_available("task")?;
    blocked(&repo)?;
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn old_missing_plan_proves_nondelivery_only_for_guarded_input_after_restart() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut grant = scope();
    grant
        .config
        .features
        .extend([Feature::Publish, Feature::Review]);
    let write = intent(
        &grant,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let marker = json!({"boot":Uuid::new_v4(),"repo":"team/sample","step":"branch",
        "branch":"agentpane/0123456789ab-00000000-0000-4000-8000-000000000001"});
    call(&app, &grant, &write).enqueue_with(
        |_| Ok(marker),
        |_| Ok(Outcome::Uncertain),
        |run| {
            run();
            Ok(())
        },
    )?;
    assert!(readback(&app, Some(&write.id)).is_err());
    assert!(app.require_delivery_available("task").is_err());
    assert_eq!(write.existing(&app, &grant)?.unwrap()["state"], "UNCERTAIN");
    assert!(
        crate::delivery::reconcile::cleanup_binding(&*app.store.lock()?, &app.paths, "task")
            .is_err()
    );
    let repo = push()?.repository;
    assert!(admin::available(&*app.store.lock()?, &repo, "other", None).is_err());
    app.store.lock()?.execute(
        "UPDATE operation_receipts SET result_json=json_set(
           result_json,'$.detail.mobile.marker.guardedInput',json('true')) WHERE operation_id=?1",
        [&write.id],
    )?;
    assert_eq!(readback(&app, Some(&write.id))?[0]["state"], "refused");
    app.require_delivery_available("task")?;
    assert!(
        !crate::delivery::reconcile::cleanup_binding(&*app.store.lock()?, &app.paths, "task")?.1
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}
