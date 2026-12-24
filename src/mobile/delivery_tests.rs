use super::*;
use crate::mobile::{
    companion::Target,
    companion_tests::{call, intent},
    receipts,
    tests::scope,
};
use crate::server::web_operation_tests::server_test_application;

fn plan(step: Step) -> Plan {
    Plan {
        step,
        repo: "team/sample".into(),
        repository: "repo-ID".into(),
        branch: "agentpane/task".into(),
        target: "main".into(),
        base: "a".repeat(40),
        head: "b".repeat(40),
        tree: "c".repeat(40),
        pull: "pull-ID".into(),
        number: 8,
        account: "developer".into(),
        source: "d".repeat(64),
        proof: "e".repeat(64),
    }
}

#[test]
fn only_canonical_github_origins_and_closed_requests() -> Result<()> {
    for origin in [
        "https://github.com/team/sample.git",
        "git@github.com:team/sample",
    ] {
        assert_eq!(publication::repository(origin)?, "team/sample");
    }
    for origin in [
        "https://user@github.com/team/sample",
        "https://github.com/team/sample?x",
        "git@github.com:team/../sample",
        "https://github.com/team/a%2Fb",
        "https://github.com.evil/team/sample",
    ] {
        assert!(publication::repository(origin).is_err());
    }
    assert!(
        serde_json::from_value::<Request>(json!({"kind":"preview","repo":"other/project"}))
            .is_err()
    );
    Ok(())
}

#[test]
fn publish_cannot_merge_or_read_without_review() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope.config.features.push(Feature::Publish);
    let key = intent(
        &scope,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let request = || Request::Confirm {
        step: Step::Merge,
        source: "a".repeat(64),
        proof: "b".repeat(64),
    };
    let error = handle(&call(&app, &scope, &key), request()).unwrap_err();
    assert_eq!(
        error.downcast_ref::<Failure>(),
        Some(&Failure::Unauthorized)
    );
    scope
        .config
        .features
        .extend([Feature::Review, Feature::Merge]);
    let error = handle(&call(&app, &scope, &key), request()).unwrap_err();
    assert_eq!(error.downcast_ref::<Failure>(), Some(&Failure::Invalid));
    assert!(key.existing(&app, &scope)?.is_none());
    let db = app.store.lock()?;
    let rejection = publication::source(&db, "project", "task")
        .err()
        .context("Unaccepted task was admitted")?;
    assert!(matches!(
        rejection.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::QueryReturnedNoRows)
    ));
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn merge_requires_exact_head_tree_and_all_checks() {
    let plan = plan(Step::Merge);
    let mut r = json!({"id":plan.repository,"nameWithOwner":plan.repo,"mergeCommitAllowed":true,"viewerPermission":"WRITE",
        "ref":{"name":plan.branch,"target":{"oid":plan.head,"tree":{"oid":plan.tree},
            "parents":{"totalCount":1,"nodes":[{"oid":plan.base}]},"message":headline(&plan.branch)}}});
    let mut pr = json!({"number":8,"id":plan.pull,"url":"https://github.com/team/sample/pull/8",
        "title":headline(&plan.branch),"isCrossRepository":false,"headRepository":{"id":plan.repository},
        "baseRepository":{"id":plan.repository},"headRefName":plan.branch,"baseRefName":"main",
        "headRefOid":plan.head,"commits":{"totalCount":1,"nodes":[{"commit":{"oid":plan.head,
            "tree":{"oid":plan.tree},"message":headline(&plan.branch),"parents":{"totalCount":1,"nodes":[{"oid":plan.base}]},
            "statusCheckRollup":{"state":"SUCCESS","contexts":{"totalCount":1,
                "nodes":[{"id":"check","status":"COMPLETED","conclusion":"SUCCESS"}]}}}}]},
        "state":"OPEN","merged":false,"isDraft":false,"autoMergeRequest":null,
        "reviewDecision":"APPROVED","mergeable":"MERGEABLE","mergeStateStatus":"CLEAN"});
    assert!(plan.commit_matches(&r) && plan.pull_matches(&pr) && mergeable(&r, &pr));
    let (_, input) = plan.mutation(&r, &Content::default());
    assert_eq!(input["expectedHeadOid"], plan.head);
    pr["mergeable"] = json!("CONFLICTING");
    assert!(!mergeable(&r, &pr));
    pr["mergeable"] = json!("MERGEABLE");
    pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["totalCount"] = json!(2);
    assert!(!mergeable(&r, &pr));
    pr["headRefOid"] = json!("f".repeat(40));
    assert!(!plan.pull_matches(&pr));
    r["ref"]["target"]["tree"]["oid"] = json!("f".repeat(40));
    assert!(!plan.commit_matches(&r));
}

#[test]
fn uncertain_delivery_blocks_other_grants_until_exact_readback() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = scope();
    scope
        .config
        .features
        .extend([Feature::Publish, Feature::Review]);
    let key = intent(
        &scope,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let plan = plan(Step::Branch);
    let marker = json!({"repo":plan.repo,"branch":plan.branch,"plan":plan,"step":"branch","boot":"earlier","proof":plan.proof});
    let result = json!({"operation_id":key.id,"entity_id":key.id,"entity_kind":"mobile_job","state":"mobile_pending",
        "detail":{"mobile":{"key":key.key,"actor":key.actor,"marker":marker}}});
    app.store.lock()?.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
        VALUES(?1,?2,?3,?4,?5,'earlier')",rusqlite::params![key.id,key.actor,receipts::KIND,key.hash,result.to_string()])?;
    assert_eq!(readback(&app, None)?[0]["state"], "unknown");
    assert_eq!(key.existing(&app, &scope)?.unwrap()["state"], "UNCERTAIN");
    let other = json!({"repo":"TEAM/Sample"});
    let mut remote = json!({"id":plan.repository,"nameWithOwner":plan.repo,"ref":{"name":plan.branch,"target":{"oid":plan.head}}});
    assert!(admin::settle(&app, &key.id, &plan, &remote).is_err());
    assert!(admin::reserve(&*app.store.lock()?, &other).is_err());
    remote["ref"]["target"]["oid"] = json!(plan.base);
    admin::settle(&app, &key.id, &plan, &remote)?;
    assert_eq!(key.existing(&app, &scope)?.unwrap()["state"], "APPLIED");
    admin::reserve(&*app.store.lock()?, &other)?;
    assert!(!admin::available(&*app.store.lock()?, &plan)?);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn delivery_rejects_hidden_paths_and_either_private_image() -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let private = br#"{"token":"example"}"#.to_vec();
    let mut content = Content::default();
    for (path, old, new) in [
        ("credentials.json", None, Some(b"{}".to_vec())),
        ("config.json", None, Some(private.clone())),
        ("deleted.json", Some(private.clone()), None),
        ("changed.json", Some(private), Some(b"{}".to_vec())),
    ] {
        assert!(content.add(path, old, new).is_err());
    }
    assert!(
        content.changes.is_empty() && content.additions.is_empty() && content.deletions.is_empty()
    );
    let bytes = b"\texact\nlast";
    content.add("file.txt", None, Some(bytes.to_vec()))?;
    assert_eq!(content.changes[0]["after"], "\texact\nlast");
    assert_eq!(content.additions[0]["contents"], STANDARD.encode(bytes));
    Ok(())
}

fn accepted(db: &Connection) -> Result<Source> {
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
    publication::source(db, "project", "task")
}

#[test]
fn latest_run_and_identical_refreeze_block_preview_and_confirmation() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let db = app.store.lock()?;
    let saved = accepted(&db)?;
    let source = json_hash(&saved)?;
    let view = Review {
        plan: plan(Step::Branch),
        remote: json!({"repository":{"defaultBranchRef":{"target":{"oid":saved.base}}}}),
        content: Content::default(),
        ready: true,
    };
    let preview = projection(&saved, &view, Feature::Publish, true)?;
    assert_eq!(
        preview["reviews"],
        json!([
            "Code · Changes requested",
            "Final · Needs rework",
            "Final · Approved"
        ])
    );
    current(&db, "project", "task", &source)?;
    for change in [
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
        assert!(current(&db,"project","task",&source).is_err());
        db.execute_batch("ROLLBACK TO evidence; RELEASE evidence")?;
    }
    drop(db);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn pending_mutation(app: &Application, plan: &Plan) -> Result<Job> {
    let mut scope = scope();
    scope
        .config
        .features
        .extend([Feature::Publish, Feature::Review]);
    let intent = intent(
        &scope,
        Feature::Publish,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let marker =
        json!({"repo":plan.repo,"proof":plan.proof,"branch":plan.branch,"guardedInput":true});
    let result = json!({"operation_id":intent.id,"entity_kind":"mobile_job","entity_id":intent.id,
        "state":"mobile_pending","detail":{"mobile":{"key":intent.key,"actor":intent.actor,"marker":marker}}});
    app.store.lock()?.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES(?1,?2,?3,?4,?5,'now')",
        rusqlite::params![intent.id,intent.actor,receipts::KIND,intent.hash,result.to_string()])?;
    Ok(Job {
        app: app.clone(),
        scope,
        intent,
        deadline: Instant::now() + Duration::from_secs(30),
    })
}

#[derive(Default)]
struct RecordingPipe {
    observed: Vec<u8>,
    capacity: usize,
}

#[test]
fn missing_plan_proves_nondelivery_only_for_guarded_input_after_restart() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let job = pending_mutation(&app, &plan(Step::Branch))?;
    let id = &job.intent.id;
    app.store.lock()?.execute(
        "UPDATE operation_receipts SET result_json=json_remove(
           json_set(result_json,'$.detail.mobile.marker.boot','earlier'),
           '$.detail.mobile.marker.guardedInput') WHERE operation_id=?1",
        [id],
    )?;
    assert!(readback(&app, Some(id)).is_err());
    assert_eq!(
        job.intent.existing(&app, &job.scope)?.unwrap()["state"],
        "UNCERTAIN"
    );
    app.store.lock()?.execute(
        "UPDATE operation_receipts SET result_json=json_set(
           result_json,'$.detail.mobile.marker.guardedInput',json('true')) WHERE operation_id=?1",
        [id],
    )?;
    assert_eq!(readback(&app, Some(id))?[0]["state"], "refused");
    std::fs::remove_dir_all(root)?;
    Ok(())
}

impl Write for RecordingPipe {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.capacity == 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        let n = bytes.len().min(self.capacity);
        self.observed.extend_from_slice(&bytes[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn no_mutation_bytes_before_authorization_and_durable_plan() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut plan = plan(Step::Branch);
    plan.source = json_hash(&accepted(&*app.store.lock()?)?)?;
    let job = pending_mutation(&app, &plan)?;
    let mut release = Release::Unstarted;
    let mut pipe = Some(RecordingPipe {
        capacity: 32,
        ..Default::default()
    });
    let mut remaining = br#"{"contents":"c2FtcGxl"}"#.as_slice();
    let attempt =
        |pipe: &mut Option<RecordingPipe>, remaining: &mut &[u8], release: &mut Release| {
            write_input(
                pipe,
                remaining,
                Some(&mut Mutation {
                    job: &job,
                    plan: &plan,
                    release,
                }),
            )
        };
    *job.scope.active.write().unwrap() = false;
    assert!(attempt(&mut pipe, &mut remaining, &mut release).is_err());
    *job.scope.active.write().unwrap() = true;
    app.store
        .lock()?
        .execute("UPDATE attempts SET human_acceptance_at='replacement'", [])?;
    assert!(attempt(&mut pipe, &mut remaining, &mut release).is_err());
    app.store
        .lock()?
        .execute("UPDATE attempts SET human_acceptance_at='2026-01-03'", [])?;
    app.store.lock()?.execute_batch(
        "CREATE TEMP TRIGGER prevent_launch BEFORE UPDATE ON operation_receipts
         BEGIN SELECT RAISE(ABORT,'journal unavailable'); END;",
    )?;
    assert!(attempt(&mut pipe, &mut remaining, &mut release).is_err());
    assert!(pipe.as_ref().unwrap().observed.is_empty());
    assert!(matches!(release.failure(), Outcome::Refused));
    app.store
        .lock()?
        .execute_batch("DROP TRIGGER prevent_launch")?;
    pipe.as_mut().unwrap().capacity = 0;
    attempt(&mut pipe, &mut remaining, &mut release)?;
    admin::check_launch(&*app.store.lock()?, &job, &plan)?;
    assert!(pipe.as_ref().unwrap().observed.is_empty());
    assert!(matches!(release.failure(), Outcome::Refused));
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn partial_mutation_stops_on_revocation_or_source_change_and_remains_uncertain() -> Result<()> {
    for revoke in [true, false] {
        let (root, app, ..) = server_test_application();
        let mut plan = plan(Step::Branch);
        plan.source = json_hash(&accepted(&*app.store.lock()?)?)?;
        let job = pending_mutation(&app, &plan)?;
        let mut release = Release::Unstarted;
        let bytes = br#"{"contents":"c2FtcGxl","expectedHeadOid":"example"}"#;
        let mut remaining = bytes.as_slice();
        let capacity = if revoke { 22 } else { bytes.len() - 1 };
        let mut pipe = Some(RecordingPipe {
            capacity,
            ..Default::default()
        });
        let mut mutation = Mutation {
            job: &job,
            plan: &plan,
            release: &mut release,
        };
        write_input(&mut pipe, &mut remaining, Some(&mut mutation))?;
        admin::check_launch(&*app.store.lock()?, &job, &plan)?;
        if revoke {
            *job.scope.active.write().unwrap() = false;
        } else {
            app.store
                .lock()?
                .execute("UPDATE attempts SET human_acceptance_at='replacement'", [])?;
        }
        assert!(write_input(&mut pipe, &mut remaining, Some(&mut mutation)).is_err());
        assert_eq!(pipe.take().unwrap().observed, &bytes[..capacity]);
        assert!(matches!(release.failure(), Outcome::Uncertain));
        assert!(!admin::available(&*app.store.lock()?, &plan)?);
        std::fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[test]
fn complete_input_still_needs_exact_readback() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut plan = plan(Step::Branch);
    plan.source = json_hash(&accepted(&*app.store.lock()?)?)?;
    let job = pending_mutation(&app, &plan)?;
    let mut release = Release::Unstarted;
    let mut observed = Vec::new();
    let mut pipe = Some(&mut observed);
    let bytes = br#"{"query":"fixture"}"#;
    let mut remaining = bytes.as_slice();
    let mut mutation = Mutation {
        job: &job,
        plan: &plan,
        release: &mut release,
    };
    write_input(&mut pipe, &mut remaining, Some(&mut mutation))?;
    assert_eq!(remaining, b"}");
    write_input(&mut pipe, &mut remaining, Some(&mut mutation))?;
    assert!(pipe.is_none());
    assert_eq!(observed.as_slice(), bytes);
    assert!(matches!(release.failure(), Outcome::Uncertain));
    let remote = json!({"id":plan.repository,"nameWithOwner":plan.repo,
        "ref":{"name":plan.branch,"target":{"oid":plan.base}}});
    admin::settle(&app, &job.intent.id, &plan, &remote)?;
    assert_eq!(
        job.intent.existing(&app, &job.scope)?.unwrap()["state"],
        "APPLIED"
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}
