use super::*;
use crate::delivery::service::Worker;
use crate::mobile::{
    companion::{self, Input},
    companion_tests::{call, intent},
    receipts::Intent,
    tests::scope,
};
use crate::server::web_operation_tests::server_test_application;
use std::sync::mpsc;

fn examples() -> Result<Value> {
    Ok(serde_json::from_str(include_str!(
        "../../contracts/mobile/v1/examples.json"
    ))?)
}

#[test]
fn measured_review_leaves_time_for_a_separate_confirmed_repeat() -> Result<()> {
    assert_eq!(
        examples()?["deliveryPreparationSeconds"],
        READ_LIMIT.as_secs()
    );
    let start = Instant::now();
    for seconds in [90, 91, 130] {
        assert!(repeat_budget(start, start + Duration::from_secs(seconds)).is_none());
    }
    let fast = start + READ_LIMIT - Duration::from_millis(1);
    let reserve = repeat_budget(start, fast).unwrap();
    assert_eq!(reserve, JOB_LIMIT - Duration::from_millis(1));
    let hard = fast + LIFETIME;
    assert_eq!(confirmation_ms(fast, hard, reserve), 60001);
    assert_eq!(confirmation_ms(hard - reserve, hard, reserve), 0);
    assert_eq!(
        confirmation_ms(hard - reserve - Duration::from_micros(999), hard, reserve),
        0
    );
    assert_eq!(confirmation_ms(hard, hard, reserve), 0);
    assert!(repeat_deadline(fast, fast + reserve, hard, reserve).is_none());
    assert!(repeat_deadline(hard - reserve, hard + JOB_LIMIT, hard, reserve).is_none());
    Ok(())
}

// Only the shared engine boundary is synthetic. The host still admits the
// review, takes the slot, checks the proof and commits the exact receipt.
#[derive(Default, Debug, PartialEq)]
struct Counts {
    previews: usize,
    reservations: usize,
    repeats: usize,
    launches: usize,
}

pub(crate) struct TransferScript {
    action: Action,
    started: mpsc::Sender<()>,
    finish: Mutex<mpsc::Receiver<()>>,
    repeat: Duration,
    clock: Mutex<Instant>,
    counts: Mutex<Counts>,
}

impl TransferScript {
    pub(super) fn now(&self) -> Instant {
        *self.clock.lock().unwrap()
    }

    fn advance(&self, duration: Duration) {
        *self.clock.lock().unwrap() += duration;
    }
}

#[derive(Clone)]
pub(super) enum Approval {
    Real(Box<service::Approval>),
    Scripted(Action, comparison::Request, String),
}

impl Approval {
    pub(super) fn identity(&self) -> &str {
        match self {
            Self::Real(a) => a.identity(),
            Self::Scripted(_, _, id) => id,
        }
    }

    pub(super) fn action(&self) -> Action {
        match self {
            Self::Real(a) => a.action(),
            Self::Scripted(action, ..) => *action,
        }
    }

    pub(super) fn target(&self) -> &comparison::Request {
        match self {
            Self::Real(a) => a.target(),
            Self::Scripted(_, target, _) => target,
        }
    }

    pub(super) fn review(&self, proof: &str) -> Result<Value> {
        match self {
            Self::Real(a) => Ok(serde_json::to_value(a.review(proof)?)?),
            Self::Scripted(action, target, _) => {
                let mut review = examples()?["deliveryReady"]["value"]["review"].clone();
                review["branch"] = json!(crate::workspace::branch::task_name(&target.task_id));
                review["attempt"] = json!(target.attempt_id);
                review["snapshot"] = json!(target.snapshot_id);
                review["candidate"] = json!(target.candidate_hash);
                review["state"] = json!(match action {
                    Action::Push => "ready",
                    Action::Open => "pushed",
                    Action::Update => "revised",
                    Action::Merge => "open",
                });
                if *action == Action::Update {
                    review["remoteHead"] = json!("f".repeat(40));
                    review["commits"][0]["parent"] = review["remoteHead"].clone();
                } else if *action != Action::Push {
                    review["remoteHead"] = review["head"].clone();
                }
                if matches!(action, Action::Update | Action::Merge) {
                    review["pullUrl"] = json!("https://github.com/team/sample/pull/2");
                }
                if *action == Action::Merge {
                    review["method"] = json!("merge");
                }
                review["action"] = json!(action);
                review["proof"] = json!(proof);
                Ok(review)
            }
        }
    }
}

pub(super) fn preview(
    app: &Application,
    target: comparison::Request,
    capability: Capability,
    policy: &dyn Policy,
) -> Result<Approval> {
    let Some(script) = app.mobile.transfers.get() else {
        return Ok(Approval::Real(Box::new(service::preview(
            app, target, capability, policy,
        )?)));
    };
    assert_eq!(
        capability == Capability::Merge,
        script.action == Action::Merge
    );
    script.counts.lock().unwrap().previews += 1;
    script.started.send(())?;
    script
        .finish
        .lock()
        .unwrap()
        .recv_timeout(Duration::from_secs(10))?;
    let identity = json_hash(&(&target, script.action))?;
    Ok(Approval::Scripted(script.action, target, identity))
}

pub(super) enum Reservation {
    Real(service::Reservation),
    Scripted(Link),
}

pub(super) fn reserve(app: &Application, approval: Approval, id: Uuid) -> Result<Reservation> {
    match approval {
        Approval::Real(real) => Ok(Reservation::Real(service::reserve(app, *real, id)?)),
        Approval::Scripted(action, target, identity) => {
            let script = app.mobile.transfers.get().unwrap();
            script.counts.lock().unwrap().reservations += 1;
            let mut link = serde_json::to_value(push()?)?;
            link["id"] = json!(id);
            link["action"] = json!(action);
            link["preview"] = json!(identity);
            link["target"] = json!(target);
            link["head"] = json!("c".repeat(40));
            if action != Action::Push {
                link["prior"] = json!(Uuid::new_v4());
                let head = if action == Action::Update { "f" } else { "c" };
                link["remote_head"] = json!(head.repeat(40));
            }
            if matches!(action, Action::Update | Action::Merge) {
                link["pull"] = json!([1, 2, "pull-node"]);
            }
            let link: Link = serde_json::from_value(link)?;
            link.validate()?;
            Ok(Reservation::Scripted(link))
        }
    }
}

impl Reservation {
    pub(super) fn link(&self) -> &Link {
        match self {
            Self::Real(real) => real.link(),
            Self::Scripted(link) => link,
        }
    }

    pub(super) fn admission(
        &self,
    ) -> impl FnOnce(&Connection, &dyn Policy) -> Result<Link> + 'static {
        let real = match self {
            Self::Real(real) => Some(real.admission()),
            Self::Scripted(_) => None,
        };
        let link = self.link().clone();
        move |db, policy| {
            if let Some(admit) = real {
                return admit(db, policy);
            }
            policy.available(db, &link.repository, None)?;
            policy.evidence(db, &link.target)?;
            Ok(link)
        }
    }

    pub(super) fn execute(
        self,
        app: &Application,
        worker: &dyn Worker,
    ) -> Result<service::Outcome> {
        match self {
            Self::Real(real) => real.execute(app, worker),
            Self::Scripted(link) => {
                let script = app.mobile.transfers.get().unwrap();
                script.counts.lock().unwrap().repeats += 1;
                script.advance(script.repeat);
                // Try the actual handoff even for a late transfer. Only the
                // host's guards can prevent the synthetic launch.
                let handoff = worker.handoff(&mut |db| {
                    worker.available(db, &link.repository, Some(&link))?;
                    script.counts.lock().unwrap().launches += 1;
                    Ok(())
                });
                match handoff {
                    Ok(()) => Ok(service::Outcome::Applied),
                    Err(error) if error.downcast_ref::<Failure>() == Some(&Failure::Blocked) => {
                        Ok(service::Outcome::Refused)
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }
}

#[tokio::test]
async fn scripted_transfers_run_through_review_consent_handoff_and_receipts() -> Result<()> {
    for action in [Action::Push, Action::Open, Action::Update, Action::Merge] {
        for (prepare, repeat) in [(90, 1), (130, 130), (1, 0), (1, 130), (1, 1)] {
            let (root, app, ..) = server_test_application();
            let mut grant = scope();
            let feature = permission(action);
            grant.config.features.extend([feature, Feature::Review]);
            accepted(&*app.store.lock()?)?;
            let mut write = intent(
                &grant,
                feature,
                Target::Task {
                    task: "task".into(),
                },
            )?;
            (write.project_version, write.version) = check_target(
                &*app.store.lock()?,
                &grant,
                "project",
                &write.key.target,
                feature,
            )?;
            let (started, entered) = mpsc::channel();
            let (release, finish) = mpsc::channel();
            let script = app.mobile.transfers.get_or_init(|| TransferScript {
                action,
                started,
                finish: Mutex::new(finish),
                repeat: Duration::from_secs(repeat),
                clock: Mutex::new(Instant::now()),
                counts: Mutex::default(),
            });
            let mut reader = call(&app, &grant, &write);
            reader.intent = None;
            let id = Uuid::new_v4();
            let start = || handle(&reader, Request::Review { id });
            let poll = || handle(&reader, Request::Poll { id });
            let confirm = |proof| {
                let approval = Request::Approve { id, action, proof };
                companion::dispatch(
                    &app,
                    &grant,
                    &|| Ok(()),
                    Input::Write {
                        key: write.key.clone(),
                        project_version: write.project_version,
                        version: write.version,
                        body: if action == Action::Merge {
                            companion::Body::Merge(approval)
                        } else {
                            companion::Body::Publish(approval)
                        },
                    },
                )
            };
            assert_eq!(start()?["value"], pending(id));
            entered.recv_timeout(Duration::from_secs(10))?;
            if prepare >= 90 {
                let tick = Duration::from_micros(1);
                script.advance(READ_LIMIT - tick);
                assert_eq!(poll()?["value"], pending(id));
                assert_eq!(start()?["value"], pending(id));
                script.advance(tick);
                assert_eq!(poll()?["value"], held(id, "review_on_mac"));
                assert_eq!(start()?["value"], held(id, "review_on_mac"));
                assert!(confirm("0".repeat(64)).is_err());
                script.advance(Duration::from_secs(prepare) - READ_LIMIT);
                assert_eq!(poll()?["value"], held(id, "review_on_mac"));
                assert_eq!(app.mobile.jobs.count()?, 1);
            } else {
                script.advance(Duration::from_secs(prepare));
            }
            release.send(())?;
            app.mobile.jobs.wait()?;
            let view = poll()?["value"].clone();
            assert_eq!(start()?["value"], view);
            assert!(confirm("0".repeat(64)).is_err());
            assert!(write.existing(&app, &grant)?.is_none());
            assert_eq!(
                *script.counts.lock().unwrap(),
                Counts {
                    previews: 1,
                    ..Counts::default()
                }
            );
            if prepare >= 90 {
                assert_eq!(view, held(id, "review_on_mac"));
                script.advance(Duration::from_secs(40));
                assert_eq!(poll()?["value"], view);
                assert_eq!(start()?["value"], view);
                assert_eq!(app.mobile.jobs.count()?, 0);
                assert_eq!(
                    *script.counts.lock().unwrap(),
                    Counts {
                        previews: 1,
                        ..Counts::default()
                    }
                );
                assert_eq!(app.store.lock()?.query_row(
                    "SELECT count(*) FROM operation_receipts WHERE operation_kind='mobile_companion'",
                    [], |row| row.get::<_, i64>(0),
                )?, 0);
            } else {
                assert_eq!(view["phase"], "ready");
                assert_eq!(view["validForMs"], 149000);
                assert_eq!(view["review"]["action"], json!(action));
                let proof = view["review"]["proof"].as_str().unwrap().to_owned();
                if repeat == 0 {
                    // Less than one whole millisecond remains for consent.
                    script.advance(Duration::from_secs(149) - Duration::from_micros(999));
                    assert_eq!(poll()?["value"], held(id, "stale"));
                    assert!(confirm(proof).is_err());
                    assert!(write.existing(&app, &grant)?.is_none());
                    assert_eq!(
                        *script.counts.lock().unwrap(),
                        Counts {
                            previews: 1,
                            ..Counts::default()
                        }
                    );
                    std::fs::remove_dir_all(root)?;
                    continue;
                }
                assert_eq!(confirm(proof.clone())?["state"], "PENDING");
                app.mobile.jobs.wait()?;
                let status = companion::dispatch(
                    &app,
                    &grant,
                    &|| Ok(()),
                    Input::Status {
                        key: write.key.clone(),
                    },
                )?;
                assert_eq!(
                    status["state"],
                    if repeat == 130 { "REFUSED" } else { "APPLIED" }
                );
                assert_eq!(confirm(proof)?, status);
                assert_eq!(poll()?["value"], held(id, "stale"));
                assert_eq!(
                    *script.counts.lock().unwrap(),
                    Counts {
                        previews: 1,
                        reservations: 1,
                        repeats: 1,
                        launches: usize::from(repeat == 1),
                    }
                );
            }
            std::fs::remove_dir_all(root)?;
        }
    }
    Ok(())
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
        started: Instant::now(),
        reserve: Duration::ZERO,
        expires: Instant::now() + READ_LIMIT,
        phase: Phase::Pending,
        timer: None,
    });
    discard(&cache, Uuid::new_v4());
    assert_eq!(poll(&grant)?, sample["deliveryPending"]);
    {
        let mut cache = cache.lock().unwrap();
        let entry = cache.as_mut().unwrap();
        entry.started = Instant::now() - Duration::from_secs(130);
        entry.expires = entry.started + READ_LIMIT;
    }
    assert_eq!(poll(&grant)?["value"], held(id, "review_on_mac"));
    assert_eq!(poll(&grant)?["value"], held(id, "review_on_mac"));
    assert_eq!(app.mobile.jobs.count()?, 0);
    discard(&cache, generation);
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
           base_revision=replace(hex(zeroblob(20)),'0','a'),candidate_hash=lower(hex(zeroblob(32))),
           selected_checks_revision=1;
         UPDATE sessions SET status='exited',process_identity_json=NULL;
         UPDATE role_generations SET role='final_verifier' WHERE role='explorer';
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
           SELECT 'workspace',id,'server-boundary-project','isolated',base_revision,base_revision,'{}','ready',created_at,updated_at FROM attempts;
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,workspace_id,workspace_hash)
           SELECT '00000000-0000-4000-8000-000000000001',id,'accepted',base_revision,candidate_hash,
             json_object('candidate_head',base_revision,'total_bytes',1,'entries',json('[{}]')),1,created_at,base_revision,base_revision,'workspace',candidate_hash FROM attempts;
         UPDATE attempts SET accepted_snapshot_id=(SELECT id FROM snapshots);
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,workspace_id,workspace_hash)
           SELECT 'candidate',attempt_id,'candidate',snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,workspace_id,workspace_hash
           FROM snapshots WHERE kind='accepted';
         INSERT INTO trip_conformance_receipts(id,attempt_id,revision,candidate_hash,config_hash,acceptance_json,ownership_json,
           documentation_json,test_policy_json,readability_json,submitted_by_generation_id,created_at)
           SELECT 'conformance','attempt',0,lower(hex(zeroblob(32))),'config','{}','{}','{}','{}','{}',id,created_at FROM role_generations WHERE role='manager';
         INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
           VALUES('config','project',1,'active','{}','{}','{}','{}','source','overlay','config','2026-01-01');
         INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
           VALUES('check','project','config','Unit tests','unit','direct','.',10,'[1]','[]','[]','unit');
         INSERT INTO trip_selected_checks(attempt_id,revision,check_id,required,selected_by_generation_id,created_at)
           SELECT 'attempt',1,'check',1,id,created_at FROM role_generations WHERE role='manager';
         INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,exit_code,created_at,finished_at,check_id,selected_check_revision,inputs_hash,acceptance_coverage_json,freshness_state)
           VALUES('run','attempt',lower(hex(zeroblob(32))),'fixture','[]','.','finished',0,'2026-01-02','2026-01-02','check',1,'inputs','[1]','current');
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at)
           VALUES('first','attempt','code','prior','p','h','finished','request_changes','2026-01-01','2026-01-01'),
                 ('second','attempt','final','prior','p','h','finished','needs_rework','2026-01-01','2026-01-01');
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at,session_id,role_generation_id)
           SELECT 'last','attempt','final',lower(hex(zeroblob(32))),'p','h','finished','approved',s.created_at,s.updated_at,s.id,g.id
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
    let head = "c".repeat(40);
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
        "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,action,request_hash,state,created_at)
         VALUES('comparison','task','attempt',1,'compare',hex(zeroblob(32)),'pending','2026-01-03')",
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
