use super::*;
use agentpane::review::ReviewDispatch;
use anyhow::{Context, Result};
use serde_json::{json, Value};

fn version(fixture: &Fixture, task: &str) -> i64 {
    fixture.scalar(&format!("SELECT version FROM tasks WHERE id='{task}'"))
}

fn query(fixture: &Fixture, app: &Application, parent: &DispatchPlan) -> Result<Value> {
    app.synthetic_local_target_review_for_tests(json!({
        "kind":"target_review","lookup_id":null,
        "target":{"project_id":parent.project_id,"task_id":parent.task_id,
            "attempt_id":parent.attempt_id,"task_version":version(fixture, &parent.task_id)}
    }))
}

fn command(view: &Value, decision: Value) -> Value {
    json!({"kind":"target_review","target":view["report"]["target"],
        "operation_id":uuid::Uuid::new_v4().to_string(),"authorization":view["authorization"],
        "proposal_id":view["report"]["proposal_id"],"decision":decision})
}

fn apply(app: &Application, view: &Value, decision: Value) -> Result<Value> {
    let request = command(view, decision);
    let next = app
        .synthetic_local_target_review_for_tests(request.clone())
        .with_context(|| {
            format!(
                "{} with choices {} ({})",
                request["decision"], view["report"]["actions"], view["report"]["reason"]
            )
        })?;
    assert_eq!(next["receipt"]["request"], request);
    assert_eq!(next["receipt"]["state"], "applied", "{}", next["receipt"]);
    Ok(next)
}

fn stopped_roles(fixture: &Fixture, parent: &DispatchPlan) -> Result<()> {
    for (role, generation, session) in [
        ("manager", "g-manager", "s-manager"),
        ("code_reviewer", "g-reviewer", "s-reviewer"),
    ] {
        seed_session(
            fixture,
            &parent.attempt_id,
            role,
            generation,
            session,
            "exited",
        );
        fixture.execute(
            "UPDATE role_settings SET effective_generation_id=?1 WHERE task_id=?2 AND role=?3",
            params![generation, parent.task_id, role],
        );
    }
    fixture.execute(
        "UPDATE role_generations SET status='exited' WHERE attempt_id=?1",
        [&parent.attempt_id],
    );
    record_stopped_processes(
        fixture,
        &[
            ("round-session", 2_000_000_001),
            ("s-manager", 2_000_000_002),
            ("s-reviewer", 2_000_000_003),
        ],
    )
}

fn record_stopped_processes(fixture: &Fixture, processes: &[(&str, i64)]) -> Result<()> {
    let boot = agentpane::supervisor::system_boot_identity()?;
    for &(session, pid) in processes {
        fixture.execute(
            "UPDATE sessions SET desired_running=0,capture_state='complete',launch_state='finished',
             recovery_root_pid=?2,recovery_process_group_id=?2,launch_boot_identity=?3,
             recovery_anchor_json=json_object('pid',?2,'process_group_id',?2,
                'native_start_marker',?1,'boot_identity',?3),
             process_identity_json=json_object('pid',?2,'process_group_id',?2,
                'native_start_marker',?1,'observed_started_at',created_at) WHERE id=?1",
            params![session, pid, boot],
        );
        fixture.execute(
            "INSERT INTO session_processes(session_id,pid,native_start_marker,process_group_id,last_seen_at)
             SELECT id,?2,id,?2,updated_at FROM sessions WHERE id=?1",
            params![session, pid],
        );
    }
    Ok(())
}

fn code_round(name: &str) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch)> {
    let (fixture, app, parent, review) = reserve_initial_code(name, 1)?;
    seed_reserved_review_input(&fixture, "s-reviewer", &review);
    app.reviews
        .bind_launch_intent(&review.request_id, "s-reviewer", "g-reviewer", 1)?;
    Ok((fixture, app, parent, review))
}

fn reserve_initial_code(
    name: &str,
    code_rounds: i64,
) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch)> {
    let (fixture, repo) = task_access_fixture(name);
    let project = add_project(&fixture, repo.clone(), "local");
    let task = create_task(&fixture, &project, "review-dialog", 1);
    let app = single_agent_application(&fixture);
    seed_supported_capabilities_for_config_with_runtime(
        &fixture,
        &role_override(Provider::Codex),
        &capability_runtime_for_paths(&fixture, &app.paths),
    );
    app.execute_human_command(&HumanCommand::SetCapacity {
        operation_id: "one-place".into(),
        expected_version: 1,
        project_id: Some(project),
        limit: 1,
    })?;
    let parent = app
        .scheduler
        .claim_next()?
        .context("missing source claim")?;
    assert_eq!(parent.task_id, task);
    assert_ne!(parent.workspace_path, repo);
    fixture.assert_scalar(
        &format!("SELECT allow_parallel FROM task_workflow_selections WHERE task_id='{task}'"),
        false,
    );
    fixture.execute(
        "UPDATE review_budgets SET initial_allowance=CASE WHEN review_kind='code' THEN ?2 ELSE 1 END
         WHERE attempt_id=?1",
        params![parent.attempt_id, code_rounds],
    );
    fixture.execute(
        "INSERT INTO trip_review_limits(task_id,delivery_cap) VALUES(?1,3)
         ON CONFLICT(task_id) DO UPDATE SET delivery_cap=3",
        [&task],
    );
    let hash = prepare_code_review(&fixture, &parent);
    stopped_roles(&fixture, &parent)?;
    let review = app.reviews.reserve_request(
        &parent.attempt_id,
        "code",
        "Review the dialog",
        json!({"task_id":task,"attempt_id":parent.attempt_id,"candidate_hash":hash}),
    )?;
    Ok((fixture, app, parent, review))
}

fn advance_target(parent: &DispatchPlan) -> Result<()> {
    std::fs::write(parent.repository_path.join("target.txt"), "new base\n")?;
    commit_workspace_input(&parent.repository_path, "target.txt", "Advance the target");
    Ok(())
}

fn compare_interrupted_review(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    review: &ReviewDispatch,
) -> Result<Value> {
    let before = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(before["latest_review"]["id"], review.request_id);
    assert_eq!(before["latest_review"].get("verdict"), Some(&Value::Null));
    let current = query(fixture, app, parent)?;
    assert!(
        current["report"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "compare" && a["blocked"].is_null()),
        "{}",
        current["report"]["reason"]
    );
    let compared = apply(app, &current, json!({"action":"compare","live":false}))?;
    let point = &compared["report"]["checkpoint"];
    let source = &point["source"];
    assert_eq!(source["attempt_id"], parent.attempt_id);
    assert_eq!(source["candidate_hash"], review.candidate_hash);
    assert_eq!(source["round_id"], before["candidate"]["freeze_id"]);
    assert_eq!(source["snapshot_id"], before["candidate"]["snapshot_id"]);
    assert_eq!(source.get("review"), Some(&Value::Null));
    assert_eq!(
        point["target"]["local"],
        workspace::head(&parent.repository_path)?
    );
    assert_ne!(point["target"]["local"], source["base"]);
    let after = progression_view(&fixture.store, &parent.task_id);
    for key in [
        "spent",
        "reserved",
        "review_history",
        "review_resumes",
        "repair_cycles",
    ] {
        assert_eq!(after[key], before[key], "{key}");
    }
    Ok(compared)
}

fn running_code_review(name: &str) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch)> {
    let (fixture, app, parent, review) = code_round(name)?;
    fixture.execute_batch(
        "UPDATE role_generations SET status='launch_reserved' WHERE id='g-reviewer';
         UPDATE sessions SET status='launch_reserved',launch_state='spawning',exit_json=NULL,
           process_identity_json=NULL,capture_state='capturing',capture_error=NULL
           WHERE id='s-reviewer' AND role_generation_id='g-reviewer';",
    );
    let (epoch, wrapper, group): (String, u32, i32) = fixture.connection().query_row(
        "SELECT s.transcript_epoch,p.pid,p.process_group_id FROM sessions s
         JOIN session_processes p ON p.session_id=s.id AND p.pid=s.recovery_root_pid
           AND p.native_start_marker=json_extract(s.recovery_anchor_json,'$.native_start_marker')
         WHERE s.id='s-reviewer'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let provider = ProcessIdentity {
        pid: 2_000_000_004,
        process_group_id: group,
        native_start_marker: "review-provider".into(),
        observed_started_at: chrono::Utc::now().to_rfc3339(),
    };
    let process = serde_json::to_string(&provider)?;
    app.store.record_session_process(
        "s-reviewer",
        &epoch,
        &process,
        provider.pid,
        &provider.native_start_marker,
        group,
        wrapper,
    )?;
    app.store
        .update_session_running("s-reviewer", &epoch, &process)?;
    Ok((fixture, app, parent, review))
}

#[test]
fn recovered_ordinary_review_allows_human_retirement_and_comparison() -> Result<()> {
    let (fixture, app, parent, review) = running_code_review("target-retire-ordinary")?;
    app.reviews
        .bind_delivery(&review.request_id, "s-reviewer", "g-reviewer", 1)?;
    advance_target(&parent)?;
    restart_during_review(&fixture, &app, &parent)?;
    let before = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(before["unanswered_request"], review.request_id);
    assert_eq!(before["spent"], 1);
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    retire_review(&app, &before)?;
    let closed = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(closed["latest_review"]["delivery_state"], "abandoned");
    assert_eq!(closed["spent"], 1);
    assert_eq!(closed["reserved"], 0);
    compare_interrupted_review(&fixture, &app, &parent, &review)?;
    Ok(())
}

#[test]
fn ambiguous_trip_review_blocks_comparison_and_retains_its_charge_after_recovery() -> Result<()> {
    let (fixture, app, parent, review) = running_code_review("target-trip-ambiguous")?;
    advance_target(&parent)?;
    app.reviews.mark_delivery_failure(
        &review.request_id,
        Some("s-reviewer"),
        true,
        "Unconfirmed review",
    )?;
    app.store
        .mark_session_delivery_ambiguous("s-reviewer", "Unconfirmed review")?;
    let blocked = query(&fixture, &app, &parent)?;
    assert_eq!(blocked["report"]["actions"], json!([]));
    let compare = command(&blocked, json!({"action":"compare","live":false}));
    assert!(app
        .synthetic_local_target_review_for_tests(compare)
        .is_err());
    fixture.assert_scalar("SELECT count(*) FROM target_operations", 0_i64);
    let charge = format!(
        "SELECT spent FROM trip_review_usage WHERE task_id='{}' AND reserved=0",
        parent.task_id
    );
    fixture.assert_scalar(&charge, 1_i64);
    confirm_reviewer_quiescence(&fixture, &app, &parent)?;
    fixture.assert_scalar(
        "SELECT q.id
         FROM recovery_records r JOIN sessions s ON s.id=r.session_id
         JOIN review_requests q ON q.id=json_extract(r.detail_json,'$.review_request_id')
           AND q.session_id=s.id AND q.budget_spent_at=json_extract(r.detail_json,'$.budget_spent_at')
         JOIN session_processes p ON p.session_id=s.id
           AND p.pid=json_extract(s.process_identity_json,'$.pid')
           AND p.native_start_marker=json_extract(s.process_identity_json,'$.native_start_marker')
         WHERE s.id='s-reviewer' AND r.state='resolved_quiescent' AND s.status='exited'
           AND json_extract(r.detail_json,'$.verification.session_id')=s.id
           AND json_extract(r.detail_json,'$.verification.verification.anchor_pid')=s.recovery_root_pid
           AND p.pid!=s.recovery_root_pid AND p.parent_pid=s.recovery_root_pid
           AND p.process_group_id=s.recovery_process_group_id",
        review.request_id.clone(),
    );
    fixture.assert_scalar(&charge, 1_i64);
    fixture.assert_scalar(
        &format!(
            "SELECT delivery_state FROM review_requests WHERE id='{}' AND budget_spent_at IS NOT NULL",
            review.request_id
        ),
        "abandoned".to_owned(),
    );
    fixture.assert_scalar(
        &format!(
            "SELECT count(*) FROM trip_unsettled_reviews WHERE attempt_id='{}'",
            parent.attempt_id
        ),
        0_i64,
    );
    compare_interrupted_review(&fixture, &app, &parent, &review)?;
    Ok(())
}

fn report_review_result(fixture: &Fixture, review: &ReviewDispatch, verdict: &str) {
    fixture.execute(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,
           summary,evidence_json,metadata_json,created_at)
         SELECT 'result-'||id,'report-'||id,session_id,role_generation_id,?2,
           'Dialog review','[]',json_object('review_request_id',id,'review_kind',review_kind,
           'candidate_hash',candidate_hash),?3 FROM review_requests WHERE id=?1 AND delivery_state='delivered'",
        params![review.request_id, verdict, chrono::Utc::now().to_rfc3339()],
    );
}

fn review_verdict(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    review: &ReviewDispatch,
    kind: &str,
    verdict: &str,
) -> Result<()> {
    report_review_result(fixture, review, verdict);
    app.execute_human_command(&HumanCommand::ReviewVerdict {
        operation_id: format!("decide-{}", review.request_id),
        task_id: parent.task_id.clone(),
        attempt_id: parent.attempt_id.clone(),
        expected_version: version(fixture, &parent.task_id),
        review_kind: kind.into(),
        candidate_hash: review.candidate_hash.clone(),
        verdict: verdict.into(),
        feedback: "Dialog review".into(),
    })?;
    Ok(())
}

fn reject_code(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    review: &ReviewDispatch,
) -> Result<()> {
    app.reviews
        .bind_delivery(&review.request_id, "s-reviewer", "g-reviewer", 1)?;
    review_verdict(fixture, app, parent, review, "code", "request_changes")?;
    let head = workspace::head(&parent.workspace_path)?;
    assert_ne!(head, parent.base_revision);
    fixture.assert_scalar(
        &format!(
            "SELECT head FROM target_source_heads WHERE attempt_id='{}' AND cleared
             AND verdict='request_changes' AND request_id='{}'",
            parent.attempt_id, review.request_id
        ),
        head,
    );
    Ok(())
}

#[test]
fn unchanged_target_inspection_allows_a_sealed_code_repair_and_pins_its_parent() -> Result<()> {
    let (fixture, app, parent, review) = code_round("target-trip-repair")?;
    reject_code(&fixture, &app, &parent, &review)?;
    let initial = query(&fixture, &app, &parent)?;
    let compared = apply(&app, &initial, json!({"action":"compare","live":false}))?;
    let held = apply(&app, &compared, json!({"action":"hold"}))?;
    let refreshed = apply(&app, &held, json!({"action":"compare","live":false}))?;
    let stale = command(&held, json!({"action":"release_hold"}));
    assert!(app.synthetic_local_target_review_for_tests(stale).is_err());
    let released = apply(&app, &refreshed, json!({"action":"release_hold"}))?;
    assert!(released["report"]["approval_id"].is_null());
    let next = grant_and_repair_code(&fixture, &app, &parent, &review, 1)?;

    fixture.execute(
        "UPDATE local_review_rounds SET parent=?1 WHERE attempt_id=?2 AND candidate_hash=?3",
        params![parent.base_revision, parent.attempt_id, next.candidate_hash],
    );
    assert_dispatch_held(&fixture, &app, &next);
    Ok(())
}

fn grant_code(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    review: &ReviewDispatch,
    rounds: i64,
    cap: Option<i64>,
) -> Result<Value> {
    let view = || progression_view(&fixture.store, &parent.task_id);
    let exhausted = view();
    assert_eq!(exhausted["budgets"][0]["kind"], "code");
    assert_eq!(exhausted["budgets"][0]["remaining"], 0);
    let grant = progression_command(
        &exhausted,
        "grant",
        "grant",
        "code_review",
        rounds,
        cap,
        false,
    );
    app.execute_human_command(&grant)?;
    let funded = view();
    assert_eq!(funded["phase"], "needs_input");
    assert_eq!(funded["latest_review"]["id"], review.request_id);
    assert_eq!(funded["budgets"][0]["remaining"], rounds);
    assert_eq!(funded["spent"], 1);
    assert_eq!(funded["reserved"], 0);
    Ok(funded)
}

fn grant_and_repair_code(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    review: &ReviewDispatch,
    rounds: i64,
) -> Result<ReviewDispatch> {
    let funded = grant_code(fixture, app, parent, review, rounds, None)?;
    let view = || progression_view(&fixture.store, &parent.task_id);
    let repair = progression_command(&funded, "repair", "repair", "code_review", 0, None, false);
    app.execute_human_command(&repair)?;
    assert_eq!(view()["phase"], "implementation");
    let next = reserve_repair(fixture, app, parent, Some("ordinary"))?;
    assert_ne!(next.request_id, review.request_id);
    assert_ne!(next.candidate_hash, review.candidate_hash);
    let usage = view();
    assert_eq!(usage["spent"], 1);
    assert_eq!(usage["reserved"], 1);
    Ok(next)
}

fn review_saved_code(name: &str) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch)> {
    let (fixture, app, parent, second) = reserve_saved_code(name, 2, None)?;
    seed_reserved_review_input(&fixture, "s-reviewer", &second);
    app.reviews
        .bind_launch_intent(&second.request_id, "s-reviewer", "g-reviewer", 1)?;
    Ok((fixture, app, parent, second))
}

fn reserve_saved_code(
    name: &str,
    rounds: i64,
    cap: Option<i64>,
) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch)> {
    let (fixture, app, parent, first) = code_round(name)?;
    reject_code(&fixture, &app, &parent, &first)?;
    let initial = query(&fixture, &app, &parent)?;
    apply(&app, &initial, json!({"action":"compare","live":false}))?;
    fixture.assert_scalar(
        "SELECT request_id FROM target_proposals WHERE verdict='request_changes'
           AND target_oid=base_revision AND cleared=1",
        first.request_id.clone(),
    );
    let funded = grant_code(&fixture, &app, &parent, &first, rounds, cap)?;
    assert!(funded["candidate"]["freeze_id"].is_string());
    assert!(funded["candidate_hash"].is_null());
    let reserve = || {
        app.reviews.reserve_request(
            &parent.attempt_id,
            "code",
            &first.prompt,
            first.handoff.clone(),
        )
    };
    assert!(reserve().is_err());
    let requested = app.execute_human_command(&progression_command(
        &funded,
        "review-saved-code",
        "review",
        "code_review",
        0,
        None,
        false,
    ))?;
    assert_eq!(requested.detail["latest_review"]["id"], first.request_id);
    assert_eq!(requested.detail["candidate"], funded["candidate"]);
    let ready = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(ready["phase"], "code_review");
    assert_eq!(ready["candidate_hash"], first.candidate_hash);
    assert_eq!(ready["candidate"], funded["candidate"]);
    let second = reserve()?;
    assert_ne!(second.request_id, first.request_id);
    assert_eq!(second.candidate_hash, first.candidate_hash);
    Ok((fixture, app, parent, second))
}

#[test]
fn second_review_of_the_same_freeze_allows_automatic_or_deliberate_code_repair() -> Result<()> {
    for (name, verdict) in [
        ("target-saved-automatic", "request_changes"),
        ("target-saved-deliberate", "needs_rework"),
    ] {
        let (fixture, app, parent, second) = review_saved_code(name)?;
        app.reviews
            .bind_delivery(&second.request_id, "s-reviewer", "g-reviewer", 1)?;
        let view = || progression_view(&fixture.store, &parent.task_id);
        report_review_result(&fixture, &second, verdict);
        let applied = app.coordinator_tick()?;
        assert_eq!(applied["action"], "review_applied", "{applied}");
        assert_eq!(applied["request_id"], second.request_id);
        assert_eq!(applied["verdict"], verdict);
        let reviewed = view();
        assert_eq!(
            reviewed["latest_review"]["result_id"],
            format!("result-{}", second.request_id)
        );
        assert_eq!(reviewed["spent"], 2);
        assert_eq!(reviewed["reserved"], 0);
        assert_eq!(reviewed["budgets"][0]["remaining"], 1);
        assert_eq!(reviewed["review_history"][1]["id"], second.request_id);
        assert!(reviewed["review_history"][1]["spent_at"].is_string());
        if verdict == "needs_rework" {
            assert_eq!(reviewed["phase"], "needs_input");
            app.execute_human_command(&progression_command(
                &reviewed,
                "repair-saved-code",
                "repair",
                "code_review",
                0,
                None,
                false,
            ))?;
        }
        assert_eq!(view()["phase"], "implementation");
        fixture.assert_scalar(
            "SELECT count(*) FROM trip_progression_decisions WHERE action='repair'",
            i64::from(verdict == "needs_rework"),
        );
        let next = reserve_repair(&fixture, &app, &parent, Some("after-repeat"))
            .with_context(|| format!("Reserve after {verdict} on the same freeze"))?;
        assert_ne!(next.request_id, second.request_id);
        assert_ne!(next.candidate_hash, second.candidate_hash);
        let usage = view();
        assert_eq!(usage["spent"], 2);
        assert_eq!(usage["reserved"], 1);
        assert_eq!(usage["delivery_remaining"], 0);
        assert_eq!(usage["latest_review"]["id"], next.request_id);
        assert_eq!(usage["latest_review"].get("verdict"), Some(&Value::Null));
        assert!(usage["accepted_snapshot_id"].is_null());
        fixture.assert_scalar(
            "SELECT count(*) FROM target_operations WHERE action='approve'",
            0_i64,
        );
    }
    Ok(())
}

#[test]
fn ordinary_request_changes_after_explicit_repair_reserves_the_next_seal() -> Result<()> {
    for (name, coordinator) in [("target-code-tick", true), ("target-code-verdict", false)] {
        let (fixture, app, parent, original) = code_round(name)?;
        reject_code(&fixture, &app, &parent, &original)?;
        let initial = query(&fixture, &app, &parent)?;
        apply(&app, &initial, json!({"action":"compare","live":false}))?;
        let repaired = grant_and_repair_code(&fixture, &app, &parent, &original, 2)?;
        seed_reserved_review_input(&fixture, "s-reviewer", &repaired);
        app.reviews
            .bind_launch_intent(&repaired.request_id, "s-reviewer", "g-reviewer", 1)?;
        app.reviews
            .bind_delivery(&repaired.request_id, "s-reviewer", "g-reviewer", 1)?;
        if coordinator {
            report_review_result(&fixture, &repaired, "request_changes");
            let applied = app.coordinator_tick()?;
            assert_eq!(applied["action"], "review_applied", "{applied}");
            assert_eq!(applied["request_id"], repaired.request_id);
        } else {
            review_verdict(
                &fixture,
                &app,
                &parent,
                &repaired,
                "code",
                "request_changes",
            )?;
        }
        let admitted = progression_view(&fixture.store, &parent.task_id);
        assert_eq!(
            admitted["latest_review"]["result_id"],
            format!("result-{}", repaired.request_id)
        );
        assert_eq!(admitted["latest_review"]["verdict"], "request_changes");
        assert_eq!(admitted["review_history"][1]["id"], repaired.request_id);
        assert!(admitted["review_history"][1]["spent_at"].is_string());
        assert_eq!(admitted["phase"], "implementation");
        assert_eq!(admitted["attention"], "none");
        assert_eq!(admitted["spent"], 2);
        assert_eq!(admitted["reserved"], 0);
        assert_eq!(admitted["budgets"][0]["remaining"], 1);
        fixture.assert_scalar(
            "SELECT count(*) FROM trip_progression_decisions WHERE action='repair'",
            1_i64,
        );
        let next = reserve_repair(&fixture, &app, &parent, Some("automatic"))
            .with_context(|| format!("Reserve after {name}"))?;
        assert_ne!(next.request_id, repaired.request_id);
        assert_ne!(next.candidate_hash, repaired.candidate_hash);
        let usage = progression_view(&fixture.store, &parent.task_id);
        assert_eq!(usage["spent"], 2);
        assert_eq!(usage["reserved"], 1);
        assert_eq!(usage["budgets"][0]["remaining"], 0);
        assert_eq!(usage["delivery_remaining"], 0);
    }
    Ok(())
}

fn rejected_launch(fixture: &Fixture, app: &Application, next: &ReviewDispatch) -> anyhow::Error {
    seed_reserved_review_input(fixture, "s-reviewer", next);
    app.reviews
        .bind_launch_intent(&next.request_id, "s-reviewer", "g-reviewer", 1)
        .unwrap_err()
}

fn assert_dispatch_held(fixture: &Fixture, app: &Application, next: &ReviewDispatch) {
    let error = rejected_launch(fixture, app, next);
    assert!(
        format!("{error:#}").contains("Review target changes"),
        "{error:#}"
    );
    fixture.assert_scalar(
        "SELECT count(*) FROM review_requests WHERE delivery_state='reserved' AND budget_spent_at IS NULL",
        1_i64,
    );
}

fn seal_repair(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    change: Option<&str>,
) -> Result<Value> {
    let rejected = workspace::head(&parent.workspace_path)?;
    if let Some(change) = change {
        std::fs::write(parent.workspace_path.join("review.txt"), change)?;
    }
    fixture.execute(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,
           summary,evidence_json,metadata_json,created_at)
         SELECT 'result-'||?2,'operation-'||?2,session_id,role_generation_id,outcome,
           'Fixed the dialog',evidence_json,metadata_json,?1 FROM role_results WHERE id='round-result'",
        params![chrono::Utc::now().to_rfc3339(), change.unwrap_or("unchanged")],
    );
    let sealed = app.reviews.freeze(&parent.attempt_id, "candidate")?;
    let head = workspace::head(&parent.workspace_path)?;
    if change.is_some() {
        assert_ne!(head, rejected);
    } else {
        assert_eq!(head, rejected);
    }
    fixture.execute(
        "UPDATE attempts SET phase='code_review' WHERE id=?1",
        [&parent.attempt_id],
    );
    Ok(sealed)
}

fn reserve_repair(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    change: Option<&str>,
) -> Result<ReviewDispatch> {
    let sealed = seal_repair(fixture, app, parent, change)?;
    let next = app.reviews.reserve_request(
        &parent.attempt_id,
        "code",
        "Review the repaired dialog",
        json!({"task_id":parent.task_id,"attempt_id":parent.attempt_id,
            "candidate_hash":sealed["manifest_hash"]}),
    )?;
    assert_eq!(sealed["manifest_hash"], next.candidate_hash);
    assert_eq!(next.state, "reserved");
    Ok(next)
}

fn approved_code_round(name: &str) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch)> {
    let (fixture, app, parent, code) = code_round(name)?;
    approve_code(&fixture, &app, &parent, &code)?;
    Ok((fixture, app, parent, code))
}

fn approve_code(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    code: &ReviewDispatch,
) -> Result<()> {
    let attempt = &parent.attempt_id;
    seed_review_input(
        fixture,
        "s-reviewer",
        RoleKind::CodeReviewer,
        &code.request_id,
    );
    seed_reserved_review_input(fixture, "s-reviewer", code);
    fixture.execute(
        "UPDATE sessions SET native_session_id='retained-native',native_identity_source='provider',
           native_identity_verified_at=updated_at,
           (capability_key,capability_identity_json,launch_config_json,executable_version)=(
             SELECT s.capability_key,s.capability_identity_json,s.launch_config_json,s.executable_version
             FROM trip_attempt_profiles p JOIN capabilities c ON c.id=p.capability_id
             JOIN sessions s ON s.id=json_extract(c.proof_json,'$.session_id')
             WHERE p.attempt_id=?1 AND p.role='code_reviewer') WHERE id='s-reviewer'",
        [attempt],
    );
    app.reviews
        .bind_delivery(&code.request_id, "s-reviewer", "g-reviewer", 1)?;
    review_verdict(fixture, app, parent, code, "code", "approved")
}

fn reserve_final(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    code: &ReviewDispatch,
) -> Result<ReviewDispatch> {
    let attempt = &parent.attempt_id;
    fixture.execute(
        "UPDATE attempts SET phase='final_review' WHERE id=?1 AND phase='checks'",
        [attempt],
    );
    app.reviews
        .reserve_request(attempt, "final", "Verify the dialog", code.handoff.clone())
}

fn final_delivery(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    code: &ReviewDispatch,
) -> Result<ReviewDispatch> {
    let verifier = reserve_final(fixture, app, parent, code)?;
    deliver_fresh_review(fixture, &app.reviews, &verifier);
    fixture.execute_batch(
        r#"UPDATE sessions SET status='exited',desired_running=0,capture_state='complete',launch_state='finished',
             exit_json='{"process_group_quiescent":true}' WHERE id='new-review-session';
           UPDATE role_generations SET status='exited' WHERE id='new-review-generation';"#,
    );
    fixture.execute(
        "UPDATE role_settings SET effective_generation_id='new-review-generation'
         WHERE task_id=?1 AND role='final_verifier'",
        [&parent.task_id],
    );
    Ok(verifier)
}

fn dedicated_reservation(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    change: Option<&str>,
    spent: i64,
) -> Result<ReviewDispatch> {
    let recheck = reserve_repair(fixture, app, parent, change)?;
    let usage = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(usage["spent"], spent);
    assert_eq!(usage["reserved"], 1);
    fixture.assert_scalar(
        &format!(
            "SELECT initial_allowance||':'||extension_allowance||':'||spent
             FROM review_budgets WHERE attempt_id='{}' AND review_kind='code'",
            parent.attempt_id
        ),
        "1:0:1".to_owned(),
    );
    fixture.assert_scalar(
        "SELECT review_request_id FROM final_repair_rechecks WHERE state='reserved'
           AND reviewer_generation_id='g-reviewer' AND reviewer_session_id='s-reviewer'",
        recheck.request_id.clone(),
    );
    Ok(recheck)
}

fn stopped_recheck(fixture: &Fixture, recheck: &ReviewDispatch) -> Result<()> {
    interrupted_recheck(fixture, recheck, "running")?;
    exit_retained_recheck(fixture);
    Ok(())
}

#[test]
fn approval_on_second_review_of_the_same_freeze_binds_the_final_repair() -> Result<()> {
    let (fixture, app, parent, second) = review_saved_code("target-saved-approval")?;
    approve_code(&fixture, &app, &parent, &second)?;
    let verifier = final_delivery(&fixture, &app, &parent, &second)?;
    review_verdict(&fixture, &app, &parent, &verifier, "final", "needs_rework")?;
    record_stopped_processes(&fixture, &[("new-review-session", 2_000_000_004)])?;

    let view = || progression_view(&fixture.store, &parent.task_id);
    let held = view();
    assert_eq!(held["phase"], "needs_input");
    assert_eq!(held["spent"], 3);
    assert_eq!(held["budgets"][0]["spent"], 2);
    assert_eq!(held["delivery_remaining"], 0);
    assert_eq!(held["repair_cycles"], json!([]));
    app.execute_human_command(&progression_command(
        &held,
        "repair-after-saved-approval",
        "repair",
        "final_repair",
        0,
        Some(5),
        false,
    ))?;
    assert_eq!(view()["phase"], "implementation");
    let next = reserve_repair(&fixture, &app, &parent, Some("after-saved-approval"))?;
    fixture.assert_scalar(
        &format!(
            "SELECT approved_code_request_id FROM final_repair_rechecks WHERE state='reserved'
               AND final_request_id='{}' AND review_request_id='{}'
               AND reviewer_generation_id='g-reviewer' AND reviewer_session_id='s-reviewer'",
            verifier.request_id, next.request_id
        ),
        second.request_id,
    );
    let usage = view();
    assert_eq!(usage["spent"], 3);
    assert_eq!(usage["reserved"], 1);
    assert_eq!(usage["budgets"][0], held["budgets"][0]);
    Ok(())
}

#[test]
fn unchanged_target_inspection_retains_the_dedicated_reviewer_across_repairs() -> Result<()> {
    let (fixture, app, parent, code) = approved_code_round("target-final-repairs")?;
    let verifier = final_delivery(&fixture, &app, &parent, &code)?;
    review_verdict(&fixture, &app, &parent, &verifier, "final", "needs_rework")?;
    let incomplete = query(&fixture, &app, &parent)?;
    assert_eq!(incomplete["report"]["reason"], "resolve_request");
    assert_eq!(incomplete["report"]["actions"], json!([]));
    record_stopped_processes(&fixture, &[("new-review-session", 2_000_000_004)])?;

    let view = || progression_view(&fixture.store, &parent.task_id);
    for (change, extra) in [("first-repair", 0), ("second-repair", 1)] {
        let initial = query(&fixture, &app, &parent)?;
        apply(&app, &initial, json!({"action":"compare","live":false}))
            .with_context(|| format!("Compare before {change}"))?;
        app.execute_human_command(&progression_command(
            &view(),
            change,
            "repair",
            "final_repair",
            extra,
            Some(5),
            false,
        ))
        .with_context(|| format!("Authorize {change}"))?;
        let recheck = dedicated_reservation(&fixture, &app, &parent, Some(change), 2 + extra)
            .with_context(|| format!("Reserve the recheck for {change}"))?;
        if extra == 0 {
            stopped_recheck(&fixture, &recheck)?;
            review_verdict(&fixture, &app, &parent, &recheck, "code", "needs_rework")?;
        } else {
            fixture.execute(
                "UPDATE final_repair_rechecks SET authorized_task_version=authorized_task_version+1
                 WHERE review_request_id=?1",
                [&recheck.request_id],
            );
            assert_dispatch_held(&fixture, &app, &recheck);
        }
    }
    Ok(())
}

fn compare_approved_code(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    code: &ReviewDispatch,
) -> Result<()> {
    let initial = query(fixture, app, parent)?;
    let compared = apply(app, &initial, json!({"action":"compare","live":false}))?;
    assert!(compared["report"]["approval_id"].is_null());
    fixture.assert_scalar(
        "SELECT request_id FROM target_proposals WHERE cleared=0 AND verdict='approved'
           AND target_oid=base_revision",
        code.request_id.clone(),
    );
    Ok(())
}

fn exit_synthetic_reviewer(fixture: &Fixture, session: &str) -> Result<()> {
    fixture.execute(
        "UPDATE sessions SET native_session_id=COALESCE(native_session_id,?2) WHERE id=?1",
        params![session, uuid::Uuid::new_v4().to_string()],
    );
    stop_reviewer(fixture, session)
}

fn stop_reviewer(fixture: &Fixture, session: &str) -> Result<()> {
    let (epoch, process): (String, String) = fixture.connection().query_row(
        "SELECT transcript_epoch,process_identity_json FROM sessions WHERE id=?1",
        [session],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    exit_session(fixture, session, &epoch, &process);
    Ok(())
}

fn authorize_replacement(
    app: &Application,
    before: &Value,
    failed: &ReviewDispatch,
) -> Result<String> {
    let offer = before["actions"]
        .as_array()
        .and_then(|actions| actions.iter().find(|a| a["action"] == "replace_reviewer"))
        .context("Missing replacement for the stopped reviewer")?;
    let replacement = &offer["replacement"];
    assert_eq!(replacement["failed_request_id"], failed.request_id);
    assert_eq!(replacement["candidate_hash"], failed.candidate_hash);
    assert_eq!(replacement["dedicated"], false);
    let command = json!({
        "kind":"replace_reviewer","operation_id":"replace-unanswered",
        "task_id":before["task_id"],"attempt_id":before["attempt_id"],
        "expected_version":before["expected_version"],"revision":before["revision"],
        "failed_request_id":failed.request_id,"reason":replacement["reason"],
        "handoff_hash":replacement["handoff_hash"],"consent_hash":replacement["consent_hash"],
        "note":"Request an independent review of the saved dialog"
    });
    let mut wrong = command.clone();
    wrong["operation_id"] = json!("replace-earlier-review");
    wrong["failed_request_id"] = match &before["review_history"][0]["id"] {
        id if *id == failed.request_id => json!("other-request"),
        id => id.clone(),
    };
    let error = app
        .execute_human_command(&serde_json::from_value(wrong)?)
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("failed request or its handoff"),
        "{error:#}"
    );
    let receipt = app.execute_human_command(&serde_json::from_value(command)?)?;
    assert_eq!(receipt.state, "reviewer_replacement_reserved");
    assert_eq!(receipt.detail["effect"]["replacement"], *replacement);
    Ok(receipt.detail["effect"]["request_id"]
        .as_str()
        .context("Missing replacement request")?
        .to_owned())
}

fn replace_unanswered_review(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    failed: &ReviewDispatch,
) -> Result<String> {
    let view = || progression_view(&fixture.store, &parent.task_id);
    let prior = app.dispatch_reserved_review(failed)?;
    exit_synthetic_reviewer(fixture, &prior.session_id)?;
    let stopped = view();
    assert_eq!(stopped["unanswered_request"], failed.request_id);
    assert_eq!(stopped["latest_review"]["session_id"], prior.session_id);
    assert_eq!(stopped["spent"], 2);
    assert_eq!(stopped["reserved"], 0);
    assert!(stopped["review_history"][1]["spent_at"].is_string());
    finish_replacement(fixture, app, parent, failed, &stopped, "request_changes")
}

fn finish_replacement(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    failed: &ReviewDispatch,
    stopped: &Value,
    verdict: &str,
) -> Result<String> {
    let view = || progression_view(&fixture.store, &parent.task_id);
    let count = stopped["review_history"]
        .as_array()
        .context("Missing reviews")?
        .len();
    assert_eq!(stopped["spent"], count);
    let kind = stopped["latest_review"]["kind"]
        .as_str()
        .context("Missing review kind")?;
    if kind == "final" {
        app.execute_human_command(&progression_command(
            stopped,
            "retire-final",
            "retire",
            "acceptance",
            0,
            None,
            false,
        ))?;
        let retired = view();
        assert_eq!(retired["latest_review"]["delivery_state"], "abandoned");
        app.execute_human_command(&progression_command(
            &retired,
            "grant-final",
            "grant",
            "final_review",
            1,
            Some(5),
            false,
        ))?;
    }
    let before = view();
    assert_eq!(before["spent"], count);
    assert_eq!(before["reserved"], 0);
    let request = authorize_replacement(app, &before, failed)?;
    assert_ne!(request, failed.request_id);
    let reserved = view();
    assert_eq!(reserved["spent"], count);
    assert_eq!(reserved["reserved"], 1);
    assert_eq!(
        reserved["review_history"][count]["replacement_of"],
        failed.request_id
    );
    let dispatched = app.coordinator_tick()?;
    assert_eq!(dispatched["action"], "review_dispatched", "{dispatched}");
    assert_eq!(dispatched["request_id"], request);
    let session = dispatched["session_id"]
        .as_str()
        .context("Missing independent session")?;
    assert_ne!(stopped["latest_review"]["session_id"], session);
    submit_correction(
        fixture,
        app,
        session,
        &request,
        kind,
        &failed.candidate_hash,
        verdict,
    )?;
    let paid = view();
    assert_eq!(paid["spent"], count + 1);
    assert_eq!(paid["reserved"], 0);
    assert_eq!(paid["candidate"], stopped["candidate"]);
    assert!(paid["accepted_snapshot_id"].is_null());
    let prior = &paid["review_history"][count - 1];
    let replacement = &paid["review_history"][count];
    assert_eq!(prior["id"], failed.request_id);
    assert_eq!(prior["delivery_state"], "abandoned");
    assert_eq!(prior.get("verdict"), Some(&Value::Null));
    assert_eq!(
        prior["spent_at"],
        stopped["review_history"][count - 1]["spent_at"]
    );
    assert_eq!(replacement["id"], request);
    assert_eq!(replacement["candidate_hash"], failed.candidate_hash);
    assert_eq!(replacement["verdict"], verdict);
    assert!(replacement["spent_at"].is_string());
    assert_ne!(replacement["generation_id"], prior["generation_id"]);
    assert_eq!(
        workspace::head(&parent.repository_path)?,
        parent.base_revision
    );
    fixture.assert_scalar(
        "SELECT count(*) FROM target_operations WHERE action='approve'",
        0_i64,
    );
    Ok(request)
}

#[test]
fn final_reviewer_replacement_after_comparison_allows_the_dedicated_recheck() -> Result<()> {
    let (fixture, app, parent, code) = approved_code_round("target-replace-final")?;
    compare_approved_code(&fixture, &app, &parent, &code)?;
    let failed = reserve_final(&fixture, &app, &parent, &code)?;
    let replacement = replace_unanswered_review(&fixture, &app, &parent, &failed)?;
    let next = dedicated_reservation(&fixture, &app, &parent, Some("after-final-replacement"), 3)?;
    assert_ne!(next.candidate_hash, code.candidate_hash);
    fixture.assert_scalar(
        &format!(
            "SELECT final_request_id FROM final_repair_rechecks WHERE approved_code_request_id='{}'
               AND review_request_id='{}' AND spent_at IS NULL AND verdict IS NULL",
            code.request_id, next.request_id
        ),
        replacement.clone(),
    );
    let changed = fixture.connection().execute(
        "UPDATE audit_events SET detail_json=json_set(detail_json,'$.binding','invalid')
         WHERE event_code='target.admission' AND actor_kind='service' AND entity_kind='review_replacement'
           AND entity_id=?1 AND operation_id=?1 AND json_type(detail_json,'$.binding')='text'",
        [&replacement],
    )?;
    assert_eq!(changed, 1);
    assert_dispatch_held(&fixture, &app, &next);
    assert_eq!(
        progression_view(&fixture.store, &parent.task_id)["spent"],
        3
    );
    Ok(())
}

fn submit_correction(
    fixture: &Fixture,
    app: &Application,
    session: &str,
    request: &str,
    kind: &str,
    candidate: &str,
    verdict: &str,
) -> Result<()> {
    let reviewer = app.synthetic_role_context_for_tests(session)?;
    app.store.save_role_result(
        &reviewer,
        &RoleResultReport {
            operation_id: format!("report-{request}"),
            outcome: verdict.into(),
            summary: "Correct the dialog".into(),
            evidence: vec![],
            metadata: json!({"review_request_id":request,"review_kind":kind,
                "candidate_hash":candidate}),
        },
    )?;
    exit_synthetic_reviewer(fixture, session)?;
    let applied = app.coordinator_tick()?;
    assert_eq!(applied["action"], "review_applied", "{applied}");
    assert_eq!(applied["request_id"], request);
    assert_eq!(applied["verdict"], verdict);
    let phase = if verdict == "needs_rework" {
        "needs_input"
    } else {
        "implementation"
    };
    assert_eq!(applied["phase"], phase);
    Ok(())
}

#[test]
fn code_reviewer_replacement_on_the_same_freeze_allows_the_next_seal() -> Result<()> {
    let (fixture, app, parent, failed) = reserve_saved_code("target-replace-code", 3, Some(4))?;
    replace_unanswered_review(&fixture, &app, &parent, &failed)?;
    let next = reserve_repair(&fixture, &app, &parent, Some("after-code-replacement"))?;
    assert_ne!(next.candidate_hash, failed.candidate_hash);
    let usage = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(usage["spent"], 3);
    assert_eq!(usage["reserved"], 1);
    assert_eq!(usage["delivery_remaining"], 0);
    assert_eq!(usage["budgets"][0]["spent"], 3);
    assert_eq!(usage["latest_review"]["id"], next.request_id);
    assert_eq!(usage["latest_review"].get("verdict"), Some(&Value::Null));
    assert!(usage["repair_cycles"].as_array().unwrap().is_empty());
    Ok(())
}

fn correct_with_successor(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    prior: &ReviewDispatch,
    spent: i64,
) -> Result<ReviewDispatch> {
    let view = || progression_view(&fixture.store, &parent.task_id);
    let paid = view();
    let current = &paid["latest_review"];
    let request = current["id"].as_str().context("Missing successor")?;
    assert_ne!(request, prior.request_id);
    assert_eq!(current["candidate_hash"], prior.candidate_hash);
    assert_eq!(paid["spent"], spent);
    submit_correction(
        fixture,
        app,
        current["session_id"].as_str().context("Missing reviewer")?,
        request,
        "code",
        &prior.candidate_hash,
        "request_changes",
    )?;
    let next = reserve_repair(fixture, app, parent, Some("after-successor"))?;
    assert_ne!(next.candidate_hash, prior.candidate_hash);
    let usage = view();
    assert_eq!(usage["spent"], spent);
    assert_eq!(usage["budgets"][0]["spent"], spent);
    assert_eq!(usage["reserved"], 1);
    Ok(next)
}

#[test]
fn fresh_reviewer_after_resume_rejection_preserves_the_inspected_repair() -> Result<()> {
    let (fixture, app, parent, prior) = reserve_saved_code("target-fresh-review", 3, Some(4))?;
    let session = app.dispatch_reserved_review(&prior)?.session_id;
    stop_reviewer(&fixture, &session)?;
    let rejected = app.coordinator_tick()?;
    assert_eq!(
        rejected["action"], "review_session_recovery_required",
        "{rejected}"
    );
    let retry = workflow::state(&fixture.store)?
        .continuation_actions
        .into_iter()
        .find(|a| {
            a.enabled
                && a.operation == "fresh_accounted_retry"
                && a.binding["session_id"] == session
        })
        .context("Missing Start a fresh session")?;
    app.execute_human_command(&HumanCommand::Control {
        operation_id: "fresh-review".into(),
        task_id: parent.task_id.clone(),
        expected_version: version(&fixture, &parent.task_id),
        action: "continue".into(),
        payload: json!({"resume_rejection":retry.binding}),
    })?;
    assert_eq!(app.coordinator_tick()?["action"], "continued");
    assert_eq!(app.coordinator_tick()?["action"], "review_dispatched");
    let next = correct_with_successor(&fixture, &app, &parent, &prior, 3)?;
    let changed = fixture.connection().execute(
        "UPDATE audit_events SET detail_json=json_set(detail_json,'$.candidate_hash','other')
         WHERE event_code='session.resume.rejected' AND entity_id=?1",
        [&session],
    )?;
    assert_eq!(changed, 1);
    assert_dispatch_held(&fixture, &app, &next);
    Ok(())
}

#[test]
fn switched_reviewer_preserves_interrupted_and_supplemental_review_charges() -> Result<()> {
    for supplemental in [false, true] {
        let (fixture, app, parent, prior, generation, spent) = if supplemental {
            let (fixture, app, parent, prior) = reserve_initial_code("target-supplemental", 3)?;
            seed_reserved_review_input(&fixture, "s-reviewer", &prior);
            app.reviews
                .bind_launch_intent(&prior.request_id, "s-reviewer", "g-reviewer", 1)?;
            approve_code(&fixture, &app, &parent, &prior)?;
            compare_approved_code(&fixture, &app, &parent, &prior)?;
            (fixture, app, parent, prior, "g-reviewer".to_owned(), 2)
        } else {
            let (fixture, app, parent, prior) = reserve_saved_code("target-switch", 3, Some(4))?;
            let launched = app.dispatch_reserved_review(&prior)?;
            exit_synthetic_reviewer(&fixture, &launched.session_id)?;
            (fixture, app, parent, prior, launched.role_generation_id, 3)
        };
        let snapshot: String = fixture.scalar(
            "SELECT result_snapshot_id FROM freeze_intents WHERE kind='candidate' AND state='complete'",
        );
        let intent = app.request_role_switch(
            "switch-reviewer",
            &parent.attempt_id,
            "code_reviewer",
            &generation,
            1,
            &snapshot,
            json!({"checkpoint":snapshot}),
            version(&fixture, &parent.task_id),
        )?;
        app.roles.finish_switch(&intent)?;
        app.dispatch_switch(&intent, "Review the saved candidate")?;
        let next = correct_with_successor(&fixture, &app, &parent, &prior, spent)?;
        fixture.execute(
            "UPDATE switch_intents SET checkpoint_snapshot_id=NULL WHERE id=?1",
            [&intent],
        );
        assert_dispatch_held(&fixture, &app, &next);
    }
    Ok(())
}

#[test]
fn verified_recovery_of_a_charged_review_preserves_the_inspected_repair() -> Result<()> {
    let (fixture, app, parent, prior) = reserve_saved_code("target-recovery", 3, Some(4))?;
    seed_reserved_review_input(&fixture, "s-reviewer", &prior);
    app.reviews
        .bind_launch_intent(&prior.request_id, "s-reviewer", "g-reviewer", 1)?;
    app.reviews.mark_delivery_failure(
        &prior.request_id,
        Some("s-reviewer"),
        true,
        "Unconfirmed review",
    )?;
    confirm_reviewer_recovery(&fixture, &app, &parent)?;
    assert_eq!(app.coordinator_tick()?["action"], "review_dispatched");
    correct_with_successor(&fixture, &app, &parent, &prior, 3)?;
    Ok(())
}

fn confirm_reviewer_recovery(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
) -> Result<()> {
    app.store
        .mark_session_delivery_ambiguous("s-reviewer", "Unconfirmed review")?;
    confirm_reviewer_quiescence(fixture, app, parent)
}

fn confirm_reviewer_quiescence(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
) -> Result<()> {
    app.execute_human_command(&HumanCommand::ResolveRecovery {
        operation_id: "recover-review".into(),
        task_id: parent.task_id.clone(),
        attempt_id: parent.attempt_id.clone(),
        recovery_id: fixture.scalar(
            "SELECT id FROM recovery_records WHERE session_id='s-reviewer' AND state='attention_required'",
        ),
        session_id: Some("s-reviewer".into()),
        expected_version: version(fixture, &parent.task_id),
        decision: "confirm_quiescent".into(),
        evidence: "Reviewer stopped.".into(),
    })?;
    Ok(())
}

fn interrupted_recheck(fixture: &Fixture, first: &ReviewDispatch, state: &str) -> Result<()> {
    // The synthetic turn uses the receipt timestamp as its launch time.
    fixture.execute(
        "UPDATE final_repair_rechecks SET updated_at=?1 WHERE review_request_id=?2 AND state='reserved'",
        params![chrono::Utc::now().to_rfc3339(), first.request_id],
    );
    record_retained_recheck(fixture, &first.request_id, "s-reviewer", state);
    seed_reserved_review_input(fixture, "s-reviewer", first);
    record_stopped_processes(fixture, &[("s-reviewer", 2_000_000_005)])
}

#[test]
fn verified_recheck_recovery_requires_a_separate_repair_order() -> Result<()> {
    let (fixture, app, parent, first) = automatic_recheck("target-recheck-recovery", true)?;
    interrupted_recheck(&fixture, &first, "delivery_unknown")?;
    confirm_reviewer_recovery(&fixture, &app, &parent)?;
    let closed = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(closed["phase"], "needs_input");
    assert_eq!(
        closed["repair_cycles"][0]["closed_reason"],
        "ambiguous_delivery_resolved"
    );
    assert_eq!(closed["spent"], 3);
    assert_eq!(closed["reserved"], 0);
    let ready = release_interruption(&fixture, &app, &parent, &first, &closed)?;
    app.execute_human_command(&progression_command(
        &ready,
        "repeat-recovered",
        "repair",
        "final_repair",
        1,
        None,
        false,
    ))?;
    dedicated_reservation(&fixture, &app, &parent, Some("recovered-repeat"), 3)?;
    Ok(())
}

fn install_over_paid_reviews(
    fixture: &mut Fixture,
    app: Application,
    paid: i64,
) -> Result<Application> {
    fixture.assert_scalar("SELECT count(*) FROM target_operations", 0_i64);
    fixture.assert_scalar(
        "SELECT count(*) FROM review_requests WHERE budget_spent_at IS NOT NULL",
        paid,
    );
    // Neither target table existed when the original build paid these reviewers.
    fixture.assert_scalar("SELECT count(*) FROM target_inherited_reviews", 0_i64);
    fixture.execute_batch(
        "BEGIN IMMEDIATE;
         DELETE FROM audit_events WHERE event_code='target.admission';
         DROP TABLE target_inherited_reviews;
         DROP TABLE target_operations;
         COMMIT;",
    );
    fixture.assert_scalar(
        "SELECT count(*) FROM audit_events WHERE event_code='target.admission'",
        0_i64,
    );
    let app = reopen(fixture, app)?;
    fixture.assert_scalar("SELECT count(*) FROM target_operations", 0_i64);
    fixture.assert_scalar("SELECT count(*) FROM target_inherited_reviews", paid);
    Ok(app)
}

fn paid_code_replacement(
    name: &str,
    upgrade_after_failure: bool,
) -> Result<(Fixture, Application, DispatchPlan, String)> {
    let (mut fixture, mut app, parent, failed) = reserve_initial_code(name, 2)?;
    let prior = app.dispatch_reserved_review(&failed)?;
    exit_synthetic_reviewer(&fixture, &prior.session_id)?;
    record_stopped_processes(&fixture, &[(&prior.session_id, 2_000_000_006)])?;
    if upgrade_after_failure {
        app = install_over_paid_reviews(&mut fixture, app, 1)?;
    }
    let stopped = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(stopped["unanswered_request"], failed.request_id);
    assert_eq!(stopped["spent"], 1);
    assert!(stopped["review_history"][0]["spent_at"].is_string());
    let request = finish_replacement(&fixture, &app, &parent, &failed, &stopped, "needs_rework")?;
    let paid = progression_view(&fixture.store, &parent.task_id);
    let session = paid["latest_review"]["session_id"]
        .as_str()
        .context("Missing replacement session")?;
    record_stopped_processes(&fixture, &[(session, 2_000_000_007)])?;
    fixture.assert_scalar(
        "SELECT entity_id FROM audit_events WHERE event_code='target.admission'
           AND entity_kind='review_replacement' AND operation_id=entity_id",
        request.clone(),
    );
    Ok((fixture, app, parent, request))
}

fn authorize_compared_repair(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    request: &str,
) -> Result<()> {
    fixture.assert_scalar("SELECT count(*) FROM target_operations", 0_i64);
    let initial = query(fixture, app, parent)?;
    apply(app, &initial, json!({"action":"compare","live":false}))?;
    fixture.assert_scalar(
        "SELECT request_id FROM target_proposals WHERE verdict='needs_rework'
           AND target_oid=base_revision AND cleared=1",
        request.to_owned(),
    );
    let view = || progression_view(&fixture.store, &parent.task_id);
    let exhausted = view();
    assert_eq!(exhausted["spent"], 2);
    assert_eq!(exhausted["budgets"][0]["remaining"], 0);
    app.execute_human_command(&progression_command(
        &exhausted,
        "fund-correction",
        "grant",
        "code_review",
        1,
        None,
        false,
    ))?;
    let funded = view();
    assert_eq!(funded["phase"], "needs_input");
    assert_eq!(funded["reserved"], 0);
    assert_eq!(funded["budgets"][0]["remaining"], 1);
    app.execute_human_command(&progression_command(
        &funded,
        "correct-dialog",
        "repair",
        "code_review",
        0,
        None,
        false,
    ))?;
    assert_eq!(view()["phase"], "implementation");
    Ok(())
}

#[test]
fn code_reviewer_replacement_across_first_target_install_allows_correction() -> Result<()> {
    for (name, mixed) in [
        ("target-parent-paid", false),
        ("target-parent-failed", true),
    ] {
        let (mut fixture, app, parent, request) = paid_code_replacement(name, mixed)?;
        let app = if mixed {
            app
        } else {
            install_over_paid_reviews(&mut fixture, app, 2)?
        };
        let app = reopen(&mut fixture, app)?;
        authorize_compared_repair(&fixture, &app, &parent, &request)?;
        let next = reserve_repair(&fixture, &app, &parent, Some("after-upgrade"))?;
        let usage = progression_view(&fixture.store, &parent.task_id);
        assert_eq!(usage["review_history"][1]["id"], request);
        assert_ne!(
            usage["review_history"][1]["candidate_hash"],
            next.candidate_hash
        );
        assert_eq!(usage["latest_review"]["id"], next.request_id);
        assert_eq!(usage["latest_review"].get("verdict"), Some(&Value::Null));
        assert_eq!(usage["spent"], 2);
        assert_eq!(usage["reserved"], 1);
        assert_eq!(usage["delivery_remaining"], 0);
        fixture.assert_scalar(
            "SELECT r.id FROM review_requests r JOIN audit_events e ON e.entity_id=r.id
             WHERE e.event_code='target.admission' AND e.entity_kind='review_request'
               AND e.operation_id=r.id AND r.delivery_state='reserved' AND r.budget_spent_at IS NULL",
            next.request_id,
        );
    }
    Ok(())
}

#[test]
fn code_reviewer_replacement_missing_admission_stays_held_after_reopen() -> Result<()> {
    let (mut fixture, app, parent, request) =
        paid_code_replacement("target-lost-admission", false)?;
    let removed = fixture.connection().execute(
        "DELETE FROM audit_events WHERE event_code='target.admission' AND actor_kind='service'
         AND entity_kind='review_replacement' AND entity_id=?1 AND operation_id=?1",
        [&request],
    )?;
    assert_eq!(removed, 1);
    let app = reopen(&mut fixture, app)?;
    fixture.assert_scalar("SELECT count(*) FROM target_inherited_reviews", 0_i64);
    fixture.assert_scalar(
        "SELECT count(*) FROM audit_events WHERE event_code='target.admission'
           AND entity_kind='review_replacement'",
        0_i64,
    );
    authorize_compared_repair(&fixture, &app, &parent, &request)?;
    let error = reserve_repair(&fixture, &app, &parent, Some("lost-admission")).unwrap_err();
    assert!(
        format!("{error:#}").contains("Review target changes"),
        "{error:#}"
    );
    let usage = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(usage["phase"], "code_review");
    assert_eq!(usage["spent"], 2);
    assert_eq!(usage["reserved"], 0);
    Ok(())
}

fn automatic_recheck(
    name: &str,
    compare_approved: bool,
) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch)> {
    let (fixture, app, parent, code) = approved_code_round(name)?;
    let view = || progression_view(&fixture.store, &parent.task_id);
    app.execute_human_command(&progression_command(
        &view(),
        "repair-cap",
        "set_cap",
        "acceptance",
        0,
        Some(5),
        false,
    ))?;
    if compare_approved {
        compare_approved_code(&fixture, &app, &parent, &code)?;
    }
    let verifier = final_delivery(&fixture, &app, &parent, &code)?;
    report_review_result(&fixture, &verifier, "request_changes");
    record_stopped_processes(&fixture, &[("new-review-session", 2_000_000_004)])?;
    let applied = app.coordinator_tick()?;
    assert_eq!(applied["action"], "review_applied", "{applied}");
    assert_eq!(applied["request_id"], verifier.request_id);
    assert_eq!(applied["verdict"], "request_changes");
    assert_eq!(view()["phase"], "implementation");
    fixture.assert_scalar(
        "SELECT count(*) FROM trip_progression_decisions WHERE action='repair'",
        0_i64,
    );
    fixture.assert_scalar(
        "SELECT approved_code_request_id FROM final_repair_rechecks WHERE state='authorized'
           AND provenance_kind='normal_final_request_changes' AND operation_id='final-repair:'||final_result_id",
        code.request_id.clone(),
    );
    let first = dedicated_reservation(&fixture, &app, &parent, Some("automatic-repair"), 2)?;
    Ok((fixture, app, parent, first))
}

#[test]
fn approved_code_comparison_allows_automatic_final_repair_and_explicit_repeat() -> Result<()> {
    let (fixture, app, parent, first) = automatic_recheck("target-approved-before-final", true)?;
    stopped_recheck(&fixture, &first)?;
    review_verdict(&fixture, &app, &parent, &first, "code", "needs_rework")?;
    let view = || progression_view(&fixture.store, &parent.task_id);
    let rejected = view();
    app.execute_human_command(&progression_command(
        &rejected,
        "repeat",
        "repair",
        "final_repair",
        1,
        None,
        false,
    ))?;
    let next = dedicated_reservation(&fixture, &app, &parent, None, 3)?;
    assert_ne!(next.request_id, first.request_id);
    assert_eq!(next.candidate_hash, first.candidate_hash);
    let resealed = view();
    assert_eq!(
        resealed["candidate"]["snapshot_id"],
        rejected["candidate"]["snapshot_id"]
    );
    assert_ne!(
        resealed["candidate"]["freeze_id"],
        rejected["candidate"]["freeze_id"]
    );
    fixture.assert_scalar("SELECT count(*) FROM target_proposals", 1_i64);
    let native_only = rejected_launch(&fixture, &app, &next);
    assert!(
        native_only
            .to_string()
            .contains("must resume the retained reviewer"),
        "{native_only:#}"
    );
    advance_target(&parent)?;
    assert_dispatch_held(&fixture, &app, &next);
    Ok(())
}

fn assert_closed_recheck(before: &Value, closed: &Value, request: &str) {
    assert_eq!(before["unanswered_request"], request);
    let paid = &before["repair_cycles"][0];
    assert_eq!(paid["state"], "spent");
    assert_eq!(paid["review_request_id"], request);
    assert!(paid["spent_at"].is_string());
    assert!(closed["unanswered_request"].is_null());
    assert_eq!(closed["spent"], before["spent"]);
    assert_eq!(closed["reserved"], 0);
    assert_eq!(closed["latest_review"]["id"], request);
    assert_eq!(closed["latest_review"]["delivery_state"], "abandoned");
    assert_eq!(closed["latest_review"].get("verdict"), Some(&Value::Null));
    assert_eq!(closed["review_history"][2]["id"], request);
    assert_eq!(closed["review_history"][2]["spent_at"], paid["spent_at"]);
    let cycle = &closed["repair_cycles"][0];
    assert_eq!(cycle["state"], "closed");
    assert_eq!(cycle["closed_reason"], "reviewer_exited_without_result");
    assert_eq!(cycle["spent_at"], paid["spent_at"]);
    assert_eq!(cycle.get("verdict"), Some(&Value::Null));
}

#[test]
fn coordinator_closed_recheck_allows_a_separately_authorized_repeat() -> Result<()> {
    let (fixture, app, parent, first) = automatic_recheck("target-closed-recheck", true)?;
    stopped_recheck(&fixture, &first)?;
    repeat_after_coordinator_closure(&fixture, &app, &parent, &first)?;
    Ok(())
}

#[test]
fn coordinator_closed_recheck_allows_comparison_on_the_moved_target() -> Result<()> {
    let (fixture, app, parent, first) = automatic_recheck("target-moved-recheck", false)?;
    running_recheck(&fixture, &parent, &first)?;
    advance_target(&parent)?;
    stop_reviewer(&fixture, "s-reviewer")?;
    let unanswered = query(&fixture, &app, &parent)?;
    assert_eq!(unanswered["report"]["actions"], json!([]));
    let sessions: i64 = fixture.scalar("SELECT count(*) FROM sessions");
    let closed = close_unanswered_recheck(&fixture, &app, &parent, &first)?;
    assert_eq!(closed["review_resumes"].as_array().unwrap().len(), 1);
    assert_eq!(closed["review_resumes"][0]["state"], "exited");
    compare_interrupted_review(&fixture, &app, &parent, &first)?;
    fixture.assert_scalar("SELECT count(*) FROM sessions", sessions);
    fixture.execute(
        "DELETE FROM audit_events WHERE entity_id=?1 AND event_code='attempt.final_repair_recheck.closed'",
        [&parent.attempt_id],
    );
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    Ok(())
}

#[test]
fn recovered_running_recheck_preserves_the_separate_repeat() -> Result<()> {
    recover_running_recheck("target-running-recheck", false)
}

#[test]
fn recovered_running_recheck_after_service_restart() -> Result<()> {
    recover_running_recheck("target-recheck-restart", true)
}

#[test]
fn recovered_running_recheck_allows_human_retirement_before_coordinator_closure() -> Result<()> {
    let (fixture, app, parent, first) = automatic_recheck("target-retire-recovered", false)?;
    running_recheck(&fixture, &parent, &first)?;
    advance_target(&parent)?;
    restart_during_recheck(&fixture, &app, &parent)?;
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    let closed = retire_recheck(&fixture, &app, &parent.task_id, &first.request_id)?;
    assert_eq!(closed["spent"], 3);
    let incident: String = fixture.scalar(
        "SELECT id FROM recovery_records WHERE session_id='s-reviewer' AND state='resolved_quiescent'",
    );
    let replace = "UPDATE recovery_records SET id=?1 WHERE id=?2";
    fixture.execute(replace, ["other-incident", incident.as_str()]);
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    fixture.execute(replace, [incident.as_str(), "other-incident"]);
    let compared = compare_interrupted_review(&fixture, &app, &parent, &first)?;
    pause_source(&fixture, &app, &parent, &compared)?;
    let paused = query(&fixture, &app, &parent)?;
    apply(&app, &paused, json!({"action":"compare","live":false}))?;
    Ok(())
}

#[test]
fn recovered_recheck_keeps_the_source_parked_through_replacement_acceptance() -> Result<()> {
    let (mut fixture, app, parent, first) = automatic_recheck("target-recheck-park", false)?;
    running_recheck(&fixture, &parent, &first)?;
    advance_target(&parent)?;
    restart_during_recheck(&fixture, &app, &parent)?;
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    close_unanswered_recheck(&fixture, &app, &parent, &first)?;
    fixture.execute(
        "UPDATE sessions SET capture_error='write failed' WHERE id='s-reviewer'",
        [],
    );
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    fixture.execute(
        "UPDATE sessions SET capture_error=NULL WHERE id='s-reviewer'",
        [],
    );
    fixture.execute(
        "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,
           capability_key,capability_identity_json,state,created_at,updated_at)
         VALUES('unrelated','s-manager',1,'unrelated-epoch','{}','fixture','{}','delivery_unknown','t','t')",
        [],
    );
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    fixture.execute("DELETE FROM resume_invocations WHERE id='unrelated'", []);
    let compared = compare_interrupted_review(&fixture, &app, &parent, &first)?;
    pause_source(&fixture, &app, &parent, &compared)?;
    fixture.assert_scalar("SELECT count(*) FROM parkable_claims", 0_i64);

    let current = query(&fixture, &app, &parent)?;
    let compared = apply(&app, &current, json!({"action":"compare","live":false}))?;
    let report = &compared["report"];
    let revisions: Vec<_> = report["comparison"]["original"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| &step["commit"])
        .collect();
    assert_eq!(revisions.len(), 2);
    let linked = apply(
        &app,
        &compared,
        json!({
            "action":"link","replay":"unpublished","changed_scope":report["changed_scope"],
            "revisions":revisions,"quote_version":report["quote"]["version"]
        }),
    )?;
    let child = linked["report"]["replacement"]["successor_task_id"]
        .as_str()
        .context("missing recovered replacement")?;
    assert_eq!(linked["report"]["quote"]["spent"], 3);
    assert_eq!(linked["report"]["quote"]["reserved"], 0);
    assert_parked(&fixture, &parent);
    fund_replacement(&app, &linked, child, 1, 6)?;
    let marker = "UPDATE session_processes SET native_start_marker=?1
                  WHERE session_id='s-reviewer' AND pid=2000000005";
    fixture.execute(marker, ["different-birth"]);
    assert!(app.execute_human_command(&queue(child, 1)).is_err());
    fixture.execute(marker, ["s-reviewer"]);
    let app = reopen(&mut fixture, app)?;
    assert_parked(&fixture, &parent);
    request_start(&app, child, 1)?;
    let plan = app
        .scheduler
        .claim_next()?
        .context("missing replacement claim")?;
    assert_eq!(plan.task_id, child);
    assert_transfer(&fixture, &parent, child, 3)?;
    accept_replayed_candidate(&fixture, &app, &plan)?;
    assert!(app.scheduler.claim_next()?.is_none());
    assert_parked(&fixture, &parent);
    fixture.assert_scalar("SELECT count(*) FROM occupied_claims", 0_i64);
    fixture.assert_scalar(
        "SELECT count(*) FROM resume_invocations WHERE state='delivery_unknown' AND id='recheck-turn'",
        1_i64,
    );
    fixture.assert_scalar(
        &format!("SELECT spent FROM trip_review_usage WHERE task_id='{child}' AND reserved=0"),
        3_i64,
    );
    Ok(())
}

fn accept_replayed_candidate(
    fixture: &Fixture,
    app: &Application,
    plan: &DispatchPlan,
) -> Result<()> {
    authorize_ordinary_implementation(fixture, plan);
    let settings: String = fixture.connection().query_row(
        "SELECT config_json FROM role_settings WHERE task_id=?1 AND role='implementer' AND revision=1",
        [&plan.task_id], |row| row.get(0),
    )?;
    let writer: RoleOverride = serde_json::from_str(&settings)?;
    seed_session_for_provider(
        fixture,
        &plan.attempt_id,
        "implementer",
        "child-writer",
        "child-session",
        "exited",
        writer.provider,
    );
    fixture.execute(
        "UPDATE role_generations SET status='exited' WHERE id='child-writer'",
        [],
    );
    fixture.execute(
        "UPDATE role_settings SET effective_generation_id='child-writer' WHERE task_id=?1 AND role='implementer'",
        [&plan.task_id],
    );
    record_stopped_processes(fixture, &[("child-session", 2_000_000_006)])?;
    fixture.execute(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
           evidence_json,metadata_json,created_at)
         SELECT 'child-result','child-operation','child-session','child-writer','candidate_ready',
           'Reviewed replay','[]',json_object('lane_yield',json_object('plan_hash',plan_hash)),?1
         FROM attempts WHERE id=?2",
        params![chrono::Utc::now().to_rfc3339(), plan.attempt_id],
    );
    let sealed = app.reviews.freeze(&plan.attempt_id, "candidate")?;
    let view = progression_view(&fixture.store, &plan.task_id);
    assert_eq!(view["candidate"]["manifest_hash"], sealed["manifest_hash"]);
    app.execute_human_command(&progression_command(
        &view,
        "accept-replay",
        "accept",
        "acceptance",
        0,
        None,
        false,
    ))?;
    fixture.assert_scalar(
        &format!(
            "SELECT status FROM attempts WHERE id='{}' AND accepted_snapshot_id IS NOT NULL",
            plan.attempt_id
        ),
        "done".to_owned(),
    );
    Ok(())
}

fn running_recheck(
    fixture: &Fixture,
    parent: &DispatchPlan,
    first: &ReviewDispatch,
) -> Result<Value> {
    interrupted_recheck(fixture, first, "running")?;
    fixture.execute(
        "UPDATE sessions SET launch_state='started' WHERE id=?1 AND status='running'
           AND transcript_epoch='recheck-epoch'",
        ["s-reviewer"],
    );
    // A started resume records the same process identity as its session.
    fixture.execute(
        "UPDATE resume_invocations AS i SET process_identity_json=s.process_identity_json
         FROM sessions s WHERE s.id=?1 AND i.session_id=s.id
           AND i.transcript_epoch=s.transcript_epoch AND i.state='running'",
        ["s-reviewer"],
    );
    let running = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(running["review_resumes"][0]["state"], "running");
    assert_eq!(running["spent"], 3);
    Ok(running)
}

fn restart_during_review(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
) -> Result<()> {
    fixture.execute(
        "UPDATE sessions SET capture_state='capturing' WHERE id='s-reviewer' AND status='running'",
        [],
    );
    let startup = recovery::reconcile_prior_boot(&app.store)?;
    assert!(startup.iter().any(|record| {
        record["session_id"] == "s-reviewer"
            && record["attempt_id"] == parent.attempt_id
            && record["state"] == "root_absent_descendants_unknown"
            && record["replacement_allowed"] == false
    }));
    confirm_reviewer_quiescence(fixture, app, parent)
}

fn restart_during_recheck(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
) -> Result<()> {
    restart_during_review(fixture, app, parent)?;
    fixture.assert_scalar(
        "SELECT s.launch_state||':'||s.capture_state||':'||i.state
         FROM sessions s JOIN resume_invocations i ON i.session_id=s.id AND i.transcript_epoch=s.transcript_epoch
         WHERE s.id='s-reviewer' AND s.status='exited' AND s.capture_error IS NULL",
        "started:capturing:delivery_unknown".to_owned(),
    );
    Ok(())
}

fn recover_running_recheck(name: &str, restart: bool) -> Result<()> {
    let (fixture, app, parent, first) = automatic_recheck(name, true)?;
    let running = running_recheck(&fixture, &parent, &first)?;
    if restart {
        restart_during_recheck(&fixture, &app, &parent)?;
    } else {
        confirm_reviewer_recovery(&fixture, &app, &parent)?;
    }
    let recovered = progression_view(&fixture.store, &parent.task_id);
    let turn = &recovered["review_resumes"][0];
    assert_eq!(turn["request_id"], first.request_id);
    assert_eq!(turn["state"], "delivery_unknown");
    assert_eq!(turn["dedicated"], true);
    assert_eq!(turn["charged"], false);
    assert_eq!(recovered["latest_review"]["delivery_state"], "delivered");
    assert_eq!(recovered["repair_cycles"][0], running["repair_cycles"][0]);
    let next = repeat_after_coordinator_closure(&fixture, &app, &parent, &first)?;

    let incident: String = fixture.scalar(
        "SELECT id FROM recovery_records WHERE session_id='s-reviewer' AND state='resolved_quiescent'",
    );
    let replace = "UPDATE recovery_records SET id=?1 WHERE id=?2";
    fixture.execute(replace, ["other-incident", incident.as_str()]);
    assert_dispatch_held(&fixture, &app, &next);
    fixture.execute(replace, [incident.as_str(), "other-incident"]);
    let error = rejected_launch(&fixture, &app, &next);
    assert!(
        error
            .to_string()
            .contains("must resume the retained reviewer"),
        "{error:#}"
    );
    Ok(())
}

fn close_unanswered_recheck(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    first: &ReviewDispatch,
) -> Result<Value> {
    let view = || progression_view(&fixture.store, &parent.task_id);
    let paid = view();
    let outcome = app.coordinator_tick()?;
    assert_eq!(
        outcome["action"], "final_repair_recheck_closed",
        "{outcome}"
    );
    assert_eq!(outcome["request_id"], first.request_id);
    let closed = view();
    assert_closed_recheck(&paid, &closed, &first.request_id);
    assert_eq!(closed["phase"], "needs_input");
    assert_eq!(closed["spent"], 3);
    assert_eq!(closed["repair_remaining"], 0);
    assert_eq!(closed["delivery_remaining"], 2);
    assert!(closed["actions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|action| action["action"] != "retire"));
    fixture.assert_scalar(
        "SELECT count(*) FROM trip_progression_decisions WHERE action='retire'",
        0_i64,
    );
    Ok(closed)
}

fn repeat_after_coordinator_closure(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    first: &ReviewDispatch,
) -> Result<ReviewDispatch> {
    let closed = close_unanswered_recheck(fixture, app, parent, first)?;
    let view = || progression_view(&fixture.store, &parent.task_id);
    app.execute_human_command(&progression_command(
        &closed,
        "repeat-closed",
        "repair",
        "final_repair",
        1,
        None,
        false,
    ))?;
    assert_eq!(view()["phase"], "implementation");
    let next = dedicated_reservation(fixture, app, parent, Some("closed-repeat"), 3)?;
    assert_ne!(next.request_id, first.request_id);
    assert_ne!(next.candidate_hash, first.candidate_hash);
    let repeated = view();
    assert_eq!(repeated["repair_cycles"][0], closed["repair_cycles"][0]);
    assert_eq!(repeated["review_history"][2], closed["review_history"][2]);
    Ok(next)
}

pub(super) fn retire_recheck(
    fixture: &Fixture,
    app: &Application,
    task: &str,
    request: &str,
) -> Result<Value> {
    let before = progression_view(&fixture.store, task);
    retire_review(app, &before)?;
    let closed = progression_view(&fixture.store, task);
    assert_closed_recheck(&before, &closed, request);
    Ok(closed)
}

fn retire_review(app: &Application, before: &Value) -> Result<()> {
    let retired = app.execute_human_command(&progression_command(
        before,
        "retire-recheck",
        "retire",
        "acceptance",
        0,
        None,
        false,
    ))?;
    assert_eq!(retired.state, "review_retired");
    Ok(())
}

#[test]
fn retired_recheck_requires_hold_release_before_a_separate_repair() -> Result<()> {
    let (fixture, app, parent, first) = automatic_recheck("target-retired-recheck", false)?;
    stopped_recheck(&fixture, &first)?;
    let unanswered = query(&fixture, &app, &parent)?;
    assert_eq!(unanswered["report"]["actions"], json!([]));
    let closed = retire_recheck(&fixture, &app, &parent.task_id, &first.request_id)?;
    assert_eq!(closed["spent"], 3);
    let ready = release_interruption(&fixture, &app, &parent, &first, &closed)?;
    order_repeat(&app, &ready)?;
    let next = dedicated_reservation(&fixture, &app, &parent, Some("retired-repeat"), 3)?;
    assert_ne!(next.request_id, first.request_id);
    let repeated = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(repeated["repair_cycles"][0], closed["repair_cycles"][0]);
    assert_eq!(repeated["review_history"][2], closed["review_history"][2]);
    Ok(())
}

fn order_repeat(app: &Application, ready: &Value) -> Result<()> {
    app.execute_human_command(&progression_command(
        ready,
        "repeat-retired",
        "repair",
        "final_repair",
        1,
        None,
        false,
    ))?;
    Ok(())
}

fn reserve_repeat_for_coordinator(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
) -> Result<ReviewDispatch> {
    let sealed = seal_repair(fixture, app, parent, Some("retry-after-restart"))?;
    // Match advance_review_request. The next tick independently renders and checks both inputs.
    let (title, description, criteria, plan): (String, String, String, Option<String>) =
        fixture.connection().query_row(
            "SELECT t.title,t.description,t.acceptance_criteria_json,a.plan_hash
             FROM tasks t JOIN attempts a ON a.task_id=t.id WHERE a.id=?1",
            [&parent.attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
    let prompt = workflow_resources::render(
        RoleKind::CodeReviewer,
        &json!({
            "task_id":parent.task_id,"attempt_id":parent.attempt_id,"phase":"code_review",
            "review_kind":"code","plan_hash":plan,"candidate_hash":sealed["manifest_hash"],
            "title":title,"description":description,
            "acceptance_criteria":serde_json::from_str::<Value>(&criteria)?,
        }),
    )?;
    let handoff = json!({
        "task_id":parent.task_id,"attempt_id":parent.attempt_id,"phase":"code_review",
        "plan_hash":plan,"candidate_hash":sealed["manifest_hash"],
    });
    app.reviews
        .reserve_request(&parent.attempt_id, "code", &prompt, handoff)
}

fn ordered_repeat(
    name: &str,
) -> Result<(Fixture, Application, DispatchPlan, ReviewDispatch, Value)> {
    let (fixture, app, parent, first) = automatic_recheck(name, false)?;
    running_recheck(&fixture, &parent, &first)?;
    stop_reviewer(&fixture, "s-reviewer")?;
    fixture.execute_batch(
        "UPDATE sessions SET exit_json=' '||exit_json||' ',transcript_last_sequence=2
         WHERE id='s-reviewer' AND transcript_epoch='recheck-epoch';",
    );
    let closed = close_unanswered_recheck(&fixture, &app, &parent, &first)?;
    let ready = release_interruption(&fixture, &app, &parent, &first, &closed)?;
    order_repeat(&app, &ready)?;
    Ok((fixture, app, parent, first, closed))
}

fn interrupt_review_spawn(
    fixture: &Fixture,
    app: &Application,
    next: &ReviewDispatch,
) -> Result<String> {
    // Interrupt the spawn transaction after the resume commits. Returning this error
    // through a coordinator tick would create an unrelated coordinator failure hold.
    fixture.execute_batch(
        "CREATE TRIGGER interrupt_review_spawn BEFORE UPDATE OF launch_state ON sessions
         WHEN OLD.id='s-reviewer' AND OLD.launch_state='reserved' AND NEW.launch_state='spawning'
         BEGIN SELECT RAISE(ABORT,'interrupted before reviewer spawn'); END;",
    );
    let dispatch = app.dispatch_reserved_review(next);
    fixture.execute_batch("DROP TRIGGER interrupt_review_spawn");
    let error = dispatch
        .err()
        .context("Expected interruption before spawn")?;
    assert!(
        format!("{error:#}").contains("interrupted before reviewer spawn"),
        "{error:#}"
    );
    fixture.assert_scalar(
        "SELECT m.request_id FROM resume_invocations i JOIN trip_review_resumes m ON m.invocation_id=i.id
         JOIN sessions s ON s.id=i.session_id AND s.transcript_epoch=i.transcript_epoch
         WHERE s.id='s-reviewer' AND s.status='launch_reserved' AND s.launch_state='reserved'
           AND i.prior_transcript_epoch='recheck-epoch' AND i.state='reserved' AND m.dedicated",
        next.request_id.clone(),
    );
    fixture.assert_scalar(
        "SELECT count(*) FROM recovery_records WHERE json_extract(detail_json,'$.kind')='coordinator_failure'",
        0_i64,
    );
    Ok(error.to_string())
}

fn restored_repeat(fixture: &Fixture, parent: &DispatchPlan, next: &ReviewDispatch) -> Value {
    let restored = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(restored["attention"], "none");
    assert_eq!(restored["spent"], 3);
    assert_eq!(restored["reserved"], 0);
    assert_eq!(restored["review_history"][3]["id"], next.request_id);
    assert_eq!(
        restored["review_history"][3]["delivery_state"],
        "nondelivered"
    );
    assert!(restored["review_history"][3]["spent_at"].is_null());
    assert_eq!(restored["review_resumes"][1]["request_id"], next.request_id);
    assert_eq!(restored["review_resumes"][1]["state"], "proven_nondelivery");
    fixture.assert_scalar(
        "SELECT json_extract(invocation_input_json,'$.review_request_id') FROM sessions
         WHERE id='s-reviewer' AND status='exited' AND transcript_epoch='recheck-epoch'
           AND resume_count=2",
        next.request_id.clone(),
    );
    restored
}

#[test]
fn prior_boot_nondelivery_retries_the_identical_inspected_recheck() -> Result<()> {
    let (fixture, app, parent, first, closed) = ordered_repeat("target-repeat-restart")?;
    let next = reserve_repeat_for_coordinator(&fixture, &app, &parent)?;
    assert_eq!(next.state, "reserved");
    assert_ne!(next.request_id, first.request_id);
    assert_ne!(next.candidate_hash, first.candidate_hash);
    interrupt_review_spawn(&fixture, &app, &next)?;
    fixture.assert_scalar(
        "SELECT process_identity_json IS NULL AND prior_exit_json LIKE ' % '
         FROM resume_invocations WHERE session_id='s-reviewer' AND resume_ordinal=2",
        true,
    );
    let startup = recovery::reconcile_prior_boot(&app.store)?;
    assert!(startup.iter().any(|record| {
        record["session_id"] == "s-reviewer"
            && record["attempt_id"] == parent.attempt_id
            && record["state"] == "resume_proven_nondelivery"
            && record["exact_retry_allowed"] == true
    }));
    let view = || progression_view(&fixture.store, &parent.task_id);
    let restored = restored_repeat(&fixture, &parent, &next);

    let alter = "UPDATE resume_invocations SET state=?1,prior_transcript_epoch=?2
                 WHERE session_id='s-reviewer' AND resume_ordinal=2";
    for invalid in [
        ["proven_nondelivery_cleanup_unknown", "recheck-epoch"],
        ["proven_nondelivery", "another-epoch"],
    ] {
        fixture.execute(alter, invalid);
        let held = app.coordinator_tick()?;
        assert_eq!(held["for"], "target_review", "{held}");
        assert_eq!(view()["spent"], 3);
    }
    fixture.execute(alter, ["proven_nondelivery", "recheck-epoch"]);

    let retry = app.coordinator_tick()?;
    assert_eq!(retry["action"], "review_dispatched", "{retry}");
    assert_eq!(retry["request_id"], next.request_id);
    assert_eq!(retry["session_id"], "s-reviewer");
    let delivered = view();
    assert_eq!(delivered["spent"], 4);
    assert_eq!(delivered["reserved"], 0);
    assert_eq!(delivered["repair_cycles"][0], closed["repair_cycles"][0]);
    assert_eq!(delivered["review_history"][2], closed["review_history"][2]);
    assert_eq!(
        delivered["review_resumes"][1],
        restored["review_resumes"][1]
    );
    assert_eq!(
        delivered["review_resumes"][2]["request_id"],
        next.request_id
    );
    assert_eq!(delivered["review_resumes"][2]["state"], "running");
    assert_eq!(
        delivered["review_history"][3]["delivery_state"],
        "delivered"
    );
    assert_eq!(
        delivered["review_history"][3]["generation_id"],
        "g-reviewer"
    );
    let waiting = app.coordinator_tick()?;
    let decision = &waiting["decision"];
    assert_eq!(
        decision["reason_code"], "workflow.review_result_pending",
        "{waiting}"
    );
    assert_eq!(
        decision["ownership"]["binding"]["review_request_id"],
        next.request_id
    );
    assert!(decision["prerequisites"]
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["code"] != "workflow.target_review_pending"));
    assert_eq!(view()["spent"], 4);
    fixture.assert_scalar(
        "SELECT p.candidate_hash FROM target_latest_comparisons c JOIN target_proposals p
           ON p.proposal_id=c.operation_id WHERE c.state='applied' AND p.verdict IS NULL",
        first.candidate_hash,
    );
    Ok(())
}

#[test]
fn attached_recheck_refusals_wait_for_retry_and_spend_once() -> Result<()> {
    let (fixture, app, parent, _, closed) = ordered_repeat("target-repeat-attached")?;
    seal_repair(&fixture, &app, &parent, Some("retry-after-refusal"))?;
    retry_attached_recheck(&fixture, &app, &parent, &closed, None)
}

#[test]
fn attached_recheck_without_a_child_retries_the_same_request() -> Result<()> {
    recorded_recheck_refusal("target-repeat-no-child", None)
}

#[test]
fn attached_recheck_with_a_quiescent_wrapper_retries_the_same_request() -> Result<()> {
    recorded_recheck_refusal("target-repeat-reaped", Some(false))?;
    recorded_recheck_refusal("target-repeat-wrapper", Some(true))
}

fn recorded_recheck_refusal(name: &str, observed: Option<bool>) -> Result<()> {
    let (fixture, app, parent, first, closed) = ordered_repeat(name)?;
    let next = reserve_repeat_for_coordinator(&fixture, &app, &parent)?;
    assert_ne!(next.request_id, first.request_id);
    assert_ne!(next.candidate_hash, first.candidate_hash);
    let refusal = interrupt_review_spawn(&fixture, &app, &next)?;

    let session = "s-reviewer";
    let epoch: String =
        fixture.scalar("SELECT transcript_epoch FROM sessions WHERE id='s-reviewer'");
    let prior: String = fixture.scalar(
        "SELECT prior_exit_json FROM resume_invocations WHERE session_id='s-reviewer' AND resume_ordinal=2",
    );
    let claim = "SELECT json_array(c.id,c.state,c.parked_generation) FROM claims c
                 JOIN role_generations g ON g.attempt_id=c.attempt_id WHERE g.id='g-reviewer'";
    let ownership: String = fixture.scalar(claim);
    let reboot = observed == Some(false);
    let boot = if reboot {
        m4a_prior_boot_identity()
    } else {
        agentpane::supervisor::system_boot_identity()?
    };
    let intent = || app.store.mark_session_spawning(session, &epoch, &boot);
    intent()?;
    let stale = intent().unwrap_err();
    assert!(stale.to_string().contains("reserved resume"), "{stale:#}");
    let snapshot: String = fixture.scalar(
        "SELECT prior_exit_json FROM resume_invocations WHERE session_id='s-reviewer' AND state='spawning'",
    );
    assert_eq!(
        serde_json::from_str::<Value>(&snapshot)?["_prior_capture"]["exit"],
        prior
    );
    for change in [
        "UPDATE sessions SET transcript_last_sequence=1 WHERE id='s-reviewer'",
        "UPDATE sessions SET capture_error='lost' WHERE id='s-reviewer'",
        "UPDATE sessions SET recovery_root_pid=17 WHERE id='s-reviewer'",
        "UPDATE resume_invocations SET prior_exit_json=json_remove(prior_exit_json,'$._prior_capture.process')
         WHERE session_id='s-reviewer' AND state='spawning'",
        "UPDATE resume_invocations SET prior_exit_json=json_set(prior_exit_json,'$.code',12)
         WHERE session_id='s-reviewer' AND state='spawning'",
    ] {
        fixture.execute_batch(change);
        let held = intent().unwrap_err();
        assert!(held.to_string().contains("Review target changes"), "{held:#}");
        fixture.execute_batch(
            "UPDATE sessions SET transcript_last_sequence=2,capture_error=NULL,recovery_root_pid=NULL
             WHERE id='s-reviewer'",
        );
        fixture.execute(
            "UPDATE resume_invocations SET prior_exit_json=?1 WHERE session_id='s-reviewer' AND state='spawning'",
            [&snapshot],
        );
    }
    assert!(intent()
        .unwrap_err()
        .to_string()
        .contains("reserved resume"));
    let pid = if reboot { 2_000_000_005 } else { 2_000_000_006 };
    let anchor = observed.map(|_| ProcessGenerationAnchor {
        pid,
        process_group_id: pid as i32,
        native_start_marker: (if reboot { session } else { "refused-wrapper" }).into(),
        boot_identity: boot.clone(),
    });
    let mut members = Vec::new();
    let reason = if let Some(leader) = &anchor {
        if !reboot {
            let stale = ProcessGenerationAnchor {
                pid: 2_000_000_005,
                process_group_id: 2_000_000_005,
                native_start_marker: format!("  {session} "),
                boot_identity: boot.clone(),
            };
            let refused = app
                .store
                .record_session_anchor(session, &epoch, &stale)
                .unwrap_err();
            assert!(
                refused.to_string().contains("prior invocation"),
                "{refused:#}"
            );
        }
        app.store.record_session_anchor(session, &epoch, leader)?;
        if observed == Some(true) {
            fixture.execute(
                "INSERT INTO session_processes(session_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
                 VALUES(?1,?2,?3,?4,1,?5)",
                params![session, leader.pid, leader.native_start_marker, leader.process_group_id, chrono::Utc::now().to_rfc3339()],
            );
            members.push(ObservedProcessIdentity {
                pid: leader.pid,
                parent_pid: 1,
                process_group_id: leader.process_group_id,
                native_start_marker: leader.native_start_marker.clone(),
            });
        }
        "wrapper refused before provider launch"
    } else {
        refusal.as_str()
    };
    // Same explicit refusal receipt as the private supervisor tests. Unknown
    // delivery has a distinct null value and cannot stand in for this proof.
    let proof = json!({
        "provider_spawned":false, "wrapper_anchor":anchor, "launch_boot_identity":boot,
        "root_pid":anchor.as_ref().map(|a| a.pid),
        "process_group_id":anchor.as_ref().map(|a| a.process_group_id), "observed_members":members
    });
    let alter = "UPDATE resume_invocations SET process_identity_json=?1
                 WHERE session_id='s-reviewer' AND resume_ordinal=2";
    fixture.execute(alter, [proof.to_string()]);
    app.store
        .restore_resume_after_proven_nondelivery(session, reason)?;
    let reopened = Store::open(&fixture.database)?;
    assert_eq!(
        reopened.session_json(session)?["transcript_last_sequence"],
        2
    );
    fixture.assert_scalar(claim, ownership);
    fixture.assert_scalar(
        "SELECT exit_json FROM sessions WHERE id='s-reviewer'",
        prior,
    );
    let restored = restored_repeat(&fixture, &parent, &next);

    let original: String = fixture.scalar(
        "SELECT process_identity_json FROM resume_invocations
         WHERE session_id='s-reviewer' AND resume_ordinal=2 AND state='proven_nondelivery'",
    );
    let mut evidence: Value = serde_json::from_str(&original)?;
    assert_eq!(original, proof.to_string());
    assert_eq!(evidence["provider_spawned"], false);
    let mut unknown = proof.clone();
    unknown["provider_spawned"] = Value::Null;
    fixture.execute(alter, [unknown.to_string()]);
    let held = app.coordinator_tick()?;
    assert_eq!(held["for"], "target_review", "{held}");
    fixture.execute(alter, [&original]);
    if observed == Some(true) {
        fixture.assert_scalar(
            "SELECT count(*) FROM session_processes WHERE session_id='s-reviewer'
             AND native_start_marker='refused-wrapper'",
            1_i64,
        );
        assert_eq!(
            evidence["observed_members"][0]["native_start_marker"],
            "refused-wrapper"
        );
        // An upsert can retain the exact process key but replace its observation.
        let seen: String = fixture.scalar(
            "SELECT last_seen_at FROM session_processes WHERE session_id='s-reviewer'
             AND native_start_marker='refused-wrapper'",
        );
        let update = "UPDATE session_processes SET last_seen_at=?1 WHERE session_id='s-reviewer'
                      AND native_start_marker='refused-wrapper'";
        fixture.execute(update, [chrono::Utc::now().to_rfc3339()]);
        let held = app.coordinator_tick()?;
        assert_eq!(held["for"], "target_review", "{held}");
        fixture.execute(update, [seen]);
        evidence["observed_members"][0]["native_start_marker"] = json!("another-wrapper");
    } else if reboot {
        assert_eq!(evidence["observed_members"], json!([]));
        let same = agentpane::supervisor::system_boot_identity()?;
        evidence["launch_boot_identity"] = json!(same);
        evidence["wrapper_anchor"]["boot_identity"] = json!(same);
    } else {
        assert!(evidence["root_pid"].is_null());
        assert!(evidence["wrapper_anchor"].is_null());
        assert_eq!(evidence["observed_members"], json!([]));
        evidence["provider_spawned"] = json!(true);
    }
    fixture.execute(alter, [evidence.to_string()]);
    let held = app.coordinator_tick()?;
    assert_eq!(held["for"], "target_review", "{held}");
    let blocked = progression_view(&fixture.store, &parent.task_id);
    assert_eq!(blocked["review_resumes"], restored["review_resumes"]);
    assert_eq!(blocked["spent"], 3);
    fixture.execute(alter, [original]);

    // Restoration committed before the outer hold. Refuse the identical retry at
    // dispatch so the application commits the hold and requires the Retry control.
    retry_attached_recheck(&fixture, &app, &parent, &closed, Some(&next.request_id))
}

fn retry_attached_recheck(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    closed: &Value,
    restored_request: Option<&str>,
) -> Result<()> {
    // Withhold the session admission at spawn. The synthetic dispatcher receives
    // the real typed refusal and restores the reservation before placing the hold.
    fixture.execute_batch(
        "CREATE TRIGGER refuse_review_spawn BEFORE INSERT ON audit_events
         WHEN NEW.event_code='target.admission' AND NEW.entity_kind='session' AND NEW.entity_id='s-reviewer'
         BEGIN SELECT RAISE(IGNORE); END;",
    );
    let view = || progression_view(&fixture.store, &parent.task_id);
    let (start, mut request) = match restored_request {
        Some(id) => (2, json!(id)),
        None => (1, Value::Null),
    };
    for ordinal in start..=2_usize {
        let refusal = app.coordinator_tick()?;
        assert_eq!(refusal["action"], "final_repair_recheck_held", "{refusal}");
        if ordinal == 1 {
            request = refusal["request_id"].clone();
            assert_ne!(request, closed["latest_review"]["id"]);
        }
        assert_eq!(refusal["request_id"], request);
        let held = view();
        assert_eq!(held["attention"], "needs_input");
        assert_eq!(held["spent"], 3);
        assert_eq!(held["reserved"], 0);
        assert_eq!(held["review_resumes"][ordinal]["request_id"], request);
        assert_eq!(
            held["review_resumes"][ordinal]["state"],
            "proven_nondelivery"
        );
        let blocked = app.coordinator_tick()?;
        assert_eq!(blocked["action"], "idle", "{blocked}");
        assert_eq!(
            blocked["decision"]["reason_code"], "workflow.task_attention_required",
            "{blocked}"
        );
        let still_held = view();
        assert_eq!(still_held["attention"], "needs_input");
        assert_eq!(still_held["review_resumes"], held["review_resumes"]);
        app.execute_human_command(&HumanCommand::Control {
            operation_id: format!("retry-recheck-{ordinal}"),
            task_id: parent.task_id.clone(),
            expected_version: version(fixture, &parent.task_id),
            action: "retry".into(),
            payload: json!({}),
        })?;
        let enabled = app.coordinator_tick()?;
        assert_eq!(enabled["action"], "retry_enabled", "{enabled}");
    }
    fixture.execute_batch("DROP TRIGGER refuse_review_spawn");
    let retry = app.coordinator_tick()?;
    assert_eq!(retry["action"], "review_dispatched", "{retry}");
    assert_eq!(retry["request_id"], request);
    assert_eq!(retry["session_id"], "s-reviewer");
    let paid = view();
    assert_eq!(paid["spent"], 4);
    assert_eq!(paid["reserved"], 0);
    assert_eq!(paid["review_history"][2], closed["review_history"][2]);
    assert_eq!(paid["review_resumes"][3]["request_id"], request);
    assert_eq!(paid["review_resumes"][3]["state"], "running");
    let waiting = app.coordinator_tick()?;
    assert_eq!(
        waiting["decision"]["reason_code"], "workflow.review_result_pending",
        "{waiting}"
    );
    assert_eq!(view()["spent"], 4);
    Ok(())
}

fn release_interruption(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    first: &ReviewDispatch,
    closed: &Value,
) -> Result<Value> {
    let initial = query(fixture, app, parent)?;
    let compared = apply(app, &initial, json!({"action":"compare","live":false}))?;
    fixture.assert_scalar(
        "SELECT candidate_hash FROM target_proposals WHERE verdict IS NULL AND target_oid=base_revision",
        first.candidate_hash.clone(),
    );
    let held = apply(app, &compared, json!({"action":"hold"}))?;
    assert!(held["report"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["action"] == "release_hold" && a["blocked"].is_null()));
    let view = || progression_view(&fixture.store, &parent.task_id);
    let repeat = |current: &Value, op: &str| {
        progression_command(current, op, "repair", "final_repair", 1, None, false)
    };
    let blocked = app
        .execute_human_command(&repeat(&view(), "while-held"))
        .unwrap_err();
    assert!(
        format!("{blocked:#}").contains("Review target changes"),
        "{blocked:#}"
    );
    let released = apply(app, &held, json!({"action":"release_hold"}))?;
    assert!(released["report"]["approval_id"].is_null());
    let ready = view();
    assert_eq!(ready["phase"], "needs_input");
    assert_eq!(ready["spent"], 3);
    assert_eq!(ready["reserved"], 0);
    assert_eq!(ready["repair_remaining"], 0);
    assert_eq!(ready["latest_review"], closed["latest_review"]);
    assert_eq!(ready["repair_cycles"], closed["repair_cycles"]);
    Ok(ready)
}

fn rejected_source(name: &str) -> Result<(Fixture, Application, DispatchPlan)> {
    let (fixture, app, parent, review) = code_round(name)?;
    advance_target(&parent)?;
    reject_code(&fixture, &app, &parent, &review)?;
    let initial = query(&fixture, &app, &parent)?;
    let compared = apply(&app, &initial, json!({"action":"compare","live":false}))?;
    pause_source(&fixture, &app, &parent, &compared)?;
    Ok((fixture, app, parent))
}

fn pause_source(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    compared: &Value,
) -> Result<()> {
    assert!(compared["report"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["action"] == "link" && a["blocked"] == "pause_now"));
    app.execute_human_command(&HumanCommand::Control {
        operation_id: "pause-source".into(),
        task_id: parent.task_id.clone(),
        expected_version: version(fixture, &parent.task_id),
        action: "pause_now".into(),
        payload: json!({}),
    })?;
    assert_eq!(app.coordinator_tick()?["action"], "pause_now");
    let local = agentpane::trip::execute_human_with_runtime(
        &fixture.store,
        &app.paths,
        &capability_runtime_for_paths(fixture, &app.paths),
        "check-local-final",
        &TripHumanAction::CheckRuntimeLocally {
            project_id: parent.project_id.clone(),
            expected_version: fixture.scalar(&format!(
                "SELECT version FROM projects WHERE id='{}'",
                parent.project_id
            )),
            role: RoleKind::FinalReviewer,
            task_id: None,
            settings_revision: None,
        },
    )?;
    assert_eq!(local.state, "first_use");
    assert_eq!(local.detail["fresh_call_count"], 0);
    Ok(())
}

fn queue(child: &str, expected_version: i64) -> HumanCommand {
    HumanCommand::MakeReady {
        operation_id: uuid::Uuid::new_v4().to_string(),
        task_id: child.into(),
        expected_version,
        checkout_authorization: None,
    }
}

fn assert_parked(fixture: &Fixture, parent: &DispatchPlan) {
    fixture.assert_scalar(
        &format!(
            "SELECT count(*) FROM parked_claims WHERE attempt_id='{}'",
            parent.attempt_id
        ),
        1_i64,
    );
}

fn unavailable_team_blocks_link(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
    compared: &Value,
    link: &Value,
) -> Result<()> {
    let supported: String = fixture.scalar(
        "SELECT json_group_array(id) FROM capabilities WHERE status='supported'
         AND mode='interactive_pty' AND role IN ('final_verifier','explorer')",
    );
    let withdraw = |role: &str| {
        fixture.execute(
            "UPDATE capabilities SET status='unverified'
             WHERE role=?1 AND id IN (SELECT value FROM json_each(?2))",
            params![role, supported],
        );
    };
    // The saved first-use binding covers only the final verifier.
    withdraw("final_verifier");
    let local = query(fixture, app, parent)?;
    assert_eq!(
        local["report"]["proposal_id"],
        compared["report"]["proposal_id"]
    );
    assert_eq!(local["report"]["replay_options"], json!(["unpublished"]));
    let stale = command(&local, link.clone());
    withdraw("explorer");
    let held = query(fixture, app, parent)?;
    let report = &held["report"];
    assert_eq!(report["checkpoint"], compared["report"]["checkpoint"]);
    assert_eq!(report["quote"], local["report"]["quote"]);
    assert_eq!(report["replay_options"], json!([]));
    assert!(report["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["action"] == "link" && item["blocked"] == "review_setup"));
    let operations: i64 = fixture.scalar("SELECT count(*) FROM target_operations");
    assert!(app.synthetic_local_target_review_for_tests(stale).is_err());
    fixture.assert_scalar("SELECT count(*) FROM target_operations", operations);
    fixture.execute(
        "UPDATE capabilities SET status='supported' WHERE id IN (SELECT value FROM json_each(?1))",
        [supported],
    );
    Ok(())
}

fn funded_draft(fixture: &Fixture, app: &Application, parent: &DispatchPlan) -> Result<String> {
    let before: i64 = fixture.scalar("SELECT count(*) FROM sessions");
    let current = query(fixture, app, parent)?;
    let compared = apply(app, &current, json!({"action":"compare","live":false}))?;
    let report = &compared["report"];
    let source = workspace::head(&parent.workspace_path)?;
    assert_eq!(report["checkpoint"]["source"]["head"], source);
    assert_eq!(
        report["checkpoint"]["target"]["local"],
        workspace::head(&parent.repository_path)?
    );
    assert_eq!(report["replay_options"], json!(["unpublished"]));
    assert_eq!(report["changed_scope"], true);
    let link = json!({"action":"link","changed_scope":true,"replay":"unpublished",
        "revisions":[source],"quote_version":report["quote"]["version"]});
    unavailable_team_blocks_link(fixture, app, parent, &compared, &link)?;
    let mut wrong_mode = command(&compared, link.clone());
    wrong_mode["decision"]["replay"] = json!("replacement");
    assert!(app
        .synthetic_local_target_review_for_tests(wrong_mode)
        .is_err());
    let mut wrong = command(&compared, link.clone());
    wrong["decision"]["revisions"] = json!([parent.base_revision]);
    assert!(app.synthetic_local_target_review_for_tests(wrong).is_err());
    let linked = apply(app, &compared, link)?;
    let child = linked["report"]["replacement"]["successor_task_id"]
        .as_str()
        .context("missing linked draft")?;
    let quote = &linked["report"]["quote"];
    assert_eq!(quote["spent"], 1);
    assert_eq!(quote["reserved"], 0);
    assert_eq!(quote["rounds"]["code"]["missing"], 1);
    assert_eq!(quote["rounds"]["final_review"]["initial_left"], 1);
    assert_eq!(quote["rounds"]["plan"]["needed"], 1);
    assert_eq!(quote["missing_total"], 1);
    fund_replacement(app, &linked, child, 0, 4)?;
    assert_eq!(version(fixture, child), 1);
    fixture.assert_scalar("SELECT count(*) FROM sessions", before);
    fixture.assert_scalar("SELECT count(*) FROM occupied_claims", 0_i64);
    assert_parked(fixture, parent);
    assert!(app.scheduler.claim_next()?.is_none());
    fixture.assert_scalar(
        &format!("SELECT count(*) FROM attempts WHERE task_id='{child}'"),
        0_i64,
    );
    Ok(child.into())
}

fn fund_replacement(
    app: &Application,
    linked: &Value,
    child: &str,
    final_rounds: i64,
    cap: i64,
) -> Result<()> {
    let granted = apply(
        app,
        linked,
        json!({"action":"grant","quote_version":linked["report"]["quote"]["version"],
            "rounds":{"plan":0,"code":1,"final_review":final_rounds}}),
    )?;
    assert!(app.execute_human_command(&queue(child, 1)).is_err());
    let funded = apply(
        app,
        &granted,
        json!({"action":"set_limit","delivery_cap":cap,
            "quote_version":granted["report"]["quote"]["version"]}),
    )?;
    assert_eq!(funded["report"]["quote"]["missing_total"], 0);
    Ok(())
}

fn request_start(app: &Application, child: &str, version: i64) -> Result<()> {
    let ready = app.execute_human_command(&queue(child, version))?;
    assert_eq!(ready.version, Some(version + 1));
    let start = app.execute_human_command(&HumanCommand::StartTask {
        operation_id: uuid::Uuid::new_v4().to_string(),
        task_id: child.into(),
        expected_version: version + 1,
    })?;
    assert_eq!(start.version, Some(version + 2));
    Ok(())
}

fn withdraw(fixture: &Fixture, app: &Application, child: &str, from: i64) -> Result<()> {
    request_start(app, child, from)?;
    let withdraw = HumanCommand::WithdrawStart {
        operation_id: uuid::Uuid::new_v4().to_string(),
        task_id: child.into(),
        expected_version: from + 2,
    };
    for _ in 0..2 {
        assert_eq!(
            app.execute_human_command(&withdraw)?.version,
            Some(from + 3)
        );
    }
    assert_eq!(version(fixture, child), from + 3);
    fixture.assert_scalar(
        &format!(
            "SELECT group_concat(action,',' ORDER BY version) FROM target_queue_steps
            WHERE task_id='{child}' AND version>{from}"
        ),
        "queue,start,withdraw".to_owned(),
    );
    Ok(())
}

fn check_parking_history(fixture: &Fixture, child: &str) -> Result<()> {
    let mut db = fixture.connection();
    for invalid in [
        "UPDATE tasks SET version=version+1 WHERE id=?1",
        "UPDATE task_workflow_selections SET allow_parallel=1 WHERE task_id=?1",
        "DELETE FROM operation_receipts WHERE operation_id=(SELECT operation_id
           FROM target_queue_steps WHERE task_id=?1 AND action='queue')",
        "UPDATE audit_events SET detail_json=json_set(detail_json,'$.detail.start_id','other')
           WHERE entity_id=?1 AND event_code='human.command.applied' AND new_version=4",
    ] {
        let tx = db.transaction()?;
        assert_eq!(tx.execute(invalid, [child])?, 1);
        let occupied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM occupied_claims c JOIN target_links l
               ON l.source_task_id=c.task_id WHERE l.successor_task_id=?1)",
            [child],
            |r| r.get(0),
        )?;
        assert!(occupied, "{invalid}");
        tx.rollback()?;
    }
    fixture.assert_scalar("SELECT count(*) FROM occupied_claims", 0_i64);
    Ok(())
}

fn cancel(fixture: &Fixture, app: &Application, parent: &DispatchPlan, child: &str) -> Result<()> {
    let view = query(fixture, app, parent)?;
    let replacement = &view["report"]["replacement"];
    assert_eq!(replacement["successor_task_id"], child);
    apply(
        app,
        &view,
        json!({"action":"cancel_link","link_id":replacement["link_id"]}),
    )?;
    fixture.assert_scalar(
        &format!(
            "SELECT count(*) FROM occupied_claims WHERE attempt_id='{}'",
            parent.attempt_id
        ),
        1_i64,
    );
    fixture.assert_scalar(
        &format!("SELECT count(*) FROM target_grants g JOIN target_links l USING(link_id)
            JOIN tasks t ON t.id=l.successor_task_id WHERE t.id='{child}' AND t.archived_at IS NOT NULL
            AND l.disposition='retired' AND g.disposition='retired' AND g.consumed_attempt_id IS NULL"),
        2_i64,
    );
    Ok(())
}

fn reopen(fixture: &mut Fixture, app: Application) -> Result<Application> {
    drop(app);
    fixture.store = Store::open(&fixture.database)?;
    qualify_synthetic_writer(fixture);
    Ok(single_agent_application(fixture))
}

fn assert_transfer(
    fixture: &Fixture,
    parent: &DispatchPlan,
    child: &str,
    spent: i64,
) -> Result<()> {
    let (attempt, path, result): (String, String, String) = fixture.connection().query_row(
        "SELECT a.id,w.path,m.result_json FROM target_links l
         JOIN attempts a ON a.id=l.consumed_attempt_id AND a.task_id=l.successor_task_id
         JOIN target_materializations m ON m.link_id=l.link_id AND m.attempt_id=a.id
         JOIN workspaces w ON w.attempt_id=a.id AND w.id=m.workspace_id AND w.state='ready'
         JOIN occupied_claims c ON c.attempt_id=a.id AND c.state='running'
         JOIN task_branch_owners o ON o.workspace_id=w.id AND o.head=a.base_revision AND o.state='owned'
         JOIN task_workflow_selections s ON s.task_id=a.task_id AND s.family='trip' AND s.allow_parallel=0
         JOIN trip_review_limits lim ON lim.task_id=a.task_id AND lim.delivery_cap=?3+3
         WHERE l.successor_task_id=?1 AND l.disposition='consumed' AND a.phase='planning'
           AND w.base_revision=?2 AND a.base_revision=w.base_revision AND l.spent=?3 AND l.reserved=0",
        params![child, workspace::head(&parent.repository_path)?, spent],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let workspace = PathBuf::from(path);
    let result: Value = serde_json::from_str(&result)?;
    assert_eq!(result["target"]["local"], workspace::head(&workspace)?);
    assert_eq!(result["changes"][0]["path"], "review.txt");
    assert_eq!(
        std::fs::read_to_string(workspace.join("target.txt"))?,
        "new base\n"
    );
    assert_eq!(
        std::fs::read(workspace.join("review.txt"))?,
        std::fs::read(parent.workspace_path.join("review.txt"))?
    );
    assert_eq!(
        output(&workspace, &["status", "--porcelain", "--", "review.txt"]).trim(),
        "?? review.txt"
    );
    fixture.assert_scalar("SELECT count(*) FROM occupied_claims", 1_i64);
    assert_parked(fixture, parent);
    fixture.assert_scalar(
        &format!(
            "SELECT count(*) FROM task_access_grants WHERE task_id IN ('{}','{child}')",
            parent.task_id
        ),
        0_i64,
    );
    fixture.assert_scalar(
        &format!(
            "SELECT count(*) FROM target_grants WHERE consumed_attempt_id='{attempt}'
            AND disposition='consumed'"
        ),
        2_i64,
    );
    fixture.assert_scalar(
        &format!("SELECT group_concat(review_kind||':'||initial_left||':'||extension_left,','
            ORDER BY review_kind) FROM trip_review_balances WHERE attempt_id='{attempt}' AND committed=0"),
        match spent {
            1 => "code:0:1,final:1:0,plan:1:0",
            3 => "code:0:1,final:0:1,plan:1:0",
            _ => unreachable!(),
        }.to_owned(),
    );
    fixture.assert_scalar(
        &format!("SELECT count(*) FROM role_generations WHERE attempt_id='{attempt}'"),
        0_i64,
    );
    Ok(())
}

#[test]
fn rejected_trip_replacement_requeues_and_claims_only_the_funded_draft() -> Result<()> {
    let (mut fixture, app, parent) = rejected_source("target-trip-queue")?;
    let cancelled = funded_draft(&fixture, &app, &parent)?;
    withdraw(&fixture, &app, &cancelled, 1)?;
    check_parking_history(&fixture, &cancelled)?;

    let held = query(&fixture, &app, &parent)?;
    let raise = json!({"action":"set_limit","delivery_cap":5,
        "quote_version":held["report"]["quote"]["version"]});
    std::fs::write(parent.repository_path.join("second.txt"), "next base\n")?;
    commit_workspace_input(
        &parent.repository_path,
        "second.txt",
        "Advance the target again",
    );
    let advanced = workspace::head(&parent.repository_path)?;
    assert_ne!(held["report"]["checkpoint"]["target"]["local"], advanced);
    let refused = app.synthetic_local_target_review_for_tests(command(&held, raise.clone()))?;
    assert_eq!(refused["receipt"]["state"], "refused");
    assert_eq!(refused["receipt"]["reason"], "refresh_comparison");
    assert!(app.execute_human_command(&queue(&cancelled, 4)).is_err());
    assert_eq!(version(&fixture, &cancelled), 4);
    assert_parked(&fixture, &parent);
    cancel(&fixture, &app, &parent, &cancelled)?;
    assert!(app
        .synthetic_local_target_review_for_tests(command(&held, raise))
        .is_err());
    let retired = query(&fixture, &app, &parent)?;
    assert_eq!(retired["report"]["replay_options"], json!([]));
    assert!(retired["report"]["quote"].is_null());

    let child = funded_draft(&fixture, &app, &parent)?;
    assert_ne!(child, cancelled);
    let refreshed = query(&fixture, &app, &parent)?;
    assert_ne!(
        refreshed["report"]["proposal_id"],
        held["report"]["proposal_id"]
    );
    assert_eq!(
        refreshed["report"]["checkpoint"]["target"]["local"],
        advanced
    );
    let retained = version(&fixture, &parent.task_id);
    withdraw(&fixture, &app, &child, 1)?;
    let app = reopen(&mut fixture, app)?;
    request_start(&app, &child, 4)?;
    assert_eq!(version(&fixture, &child), 6);
    let plan = app
        .scheduler
        .claim_next()?
        .context("Start did not claim the replacement")?;
    assert_eq!(plan.task_id, child);
    assert_eq!(plan.base_revision, advanced);
    assert_eq!(version(&fixture, &child), 7);
    assert_transfer(&fixture, &parent, &child, 1)?;
    assert!(app.scheduler.claim_next()?.is_none());
    assert!(app
        .execute_human_command(&HumanCommand::StartTask {
            operation_id: "restart-parent".into(),
            task_id: parent.task_id.clone(),
            expected_version: retained,
        })
        .is_err());
    assert!(app
        .execute_human_command(&HumanCommand::Control {
            operation_id: "resume-parent".into(),
            task_id: parent.task_id.clone(),
            expected_version: retained,
            action: "continue".into(),
            payload: json!({}),
        })
        .is_err());
    assert!(app
        .reviews
        .reserve_request(&parent.attempt_id, "plan", "Revisit", json!({}))
        .is_err());
    assert_eq!(version(&fixture, &parent.task_id), retained);
    fixture.execute(
        "UPDATE attempts SET phase='plan_review',plan_hash='replacement-plan' WHERE id=?1",
        [&plan.attempt_id],
    );
    let request = app.reviews.reserve_request(
        &plan.attempt_id,
        "plan",
        "Review",
        json!({"task_id":child,"attempt_id":plan.attempt_id,"plan_hash":"replacement-plan"}),
    )?;
    deliver_fresh_review(&fixture, &app.reviews, &request);
    fixture.assert_scalar(
        &format!("SELECT spent FROM trip_review_usage WHERE task_id='{child}' AND reserved=0"),
        2_i64,
    );
    fixture.assert_scalar(
        &format!(
            "SELECT spent FROM trip_review_usage WHERE task_id='{}' AND reserved=0",
            parent.task_id
        ),
        1_i64,
    );
    Ok(())
}

fn cancel_after_revocation(
    fixture: &Fixture,
    app: &Application,
    parent: &DispatchPlan,
) -> Result<()> {
    let draft = funded_draft(fixture, app, parent)?;
    let view = query(fixture, app, parent)?;
    let stale_cancel = command(
        &view,
        json!({"action":"cancel_link","link_id":view["report"]["replacement"]["link_id"]}),
    );
    let grant = task_access_command(fixture, &draft, "access");
    assert_eq!(app.execute_human_command(&grant)?.version, Some(2));
    assert!(app
        .synthetic_local_target_review_for_tests(stale_cancel)
        .is_err());
    assert!(app
        .execute_human_command(&HumanCommand::RevokeTaskAccess {
            operation_id: "wrong-grant".into(),
            task_id: draft.clone(),
            expected_version: 2,
            grant_id: "other".into(),
        })
        .is_err());
    let revoke = HumanCommand::RevokeTaskAccess {
        operation_id: "revoke".into(),
        task_id: draft.clone(),
        expected_version: 2,
        grant_id: "access".into(),
    };
    assert_eq!(app.execute_human_command(&revoke)?.version, Some(3));
    assert_eq!(app.execute_human_command(&grant)?.version, Some(2));
    assert_eq!(version(fixture, &draft), 3);
    assert!(app.scheduler.claim_next()?.is_none());
    withdraw(fixture, app, &draft, 3)?;
    cancel(fixture, app, parent, &draft)
}

#[test]
fn revoked_trip_draft_can_retire_and_interrupted_replay_keeps_its_claim() -> Result<()> {
    let (mut fixture, app, parent) = rejected_source("target-trip-interruption")?;
    cancel_after_revocation(&fixture, &app, &parent)?;
    let child = funded_draft(&fixture, &app, &parent)?;
    withdraw(&fixture, &app, &child, 1)?;
    request_start(&app, &child, 4)?;
    let retained = version(&fixture, &parent.task_id);
    // Interrupt the publication transaction after the real file moves. The
    // persisted intent and the original claim must be sufficient after reopen.
    fixture.execute_batch(
        "CREATE TRIGGER interrupt_replay BEFORE UPDATE OF result_json ON target_materializations
         BEGIN SELECT RAISE(ABORT,'interrupted replay publication'); END;",
    );
    let error = app.scheduler.claim_next().unwrap_err();
    assert!(
        format!("{error:#}").contains("interrupted replay publication"),
        "{error:#}"
    );
    fixture.execute_batch("DROP TRIGGER interrupt_replay");
    assert_eq!(version(&fixture, &child), 7);
    let identity = "SELECT json_array(m.attempt_id,m.workspace_id,c.id,m.link_id,m.intent_hash,
        (SELECT group_concat(operation_id,',' ORDER BY version) FROM target_queue_steps
           WHERE task_id=c.task_id AND version<=6))
        FROM target_materializations m JOIN claims c USING(attempt_id)";
    let reserved: String = fixture.scalar(identity);
    fixture.assert_scalar(
        "SELECT result_json IS NULL FROM target_materializations",
        true,
    );
    let app = reopen(&mut fixture, app)?;
    let recovered = app.scheduler.reconcile_unknown()?;
    assert_eq!(recovered.len(), 1);
    assert_eq!(serde_json::from_str::<Value>(&reserved)?[0], recovered[0]);
    assert_eq!(version(&fixture, &child), 8);
    assert!(app.scheduler.reconcile_unknown()?.is_empty());
    assert_eq!(fixture.scalar::<String>(identity), reserved);
    assert_transfer(&fixture, &parent, &child, 1)?;
    assert_eq!(version(&fixture, &parent.task_id), retained);
    fixture.assert_scalar(
        &format!("SELECT attention FROM tasks WHERE id='{child}'"),
        "paused".to_owned(),
    );
    let end = task_end_record(&fixture, &child);
    app.execute_human_command(&HumanCommand::EndTask {
        operation_id: "end-replacement".into(),
        task_id: child.clone(),
        expected_version: end.version,
        review_key: end.review_key,
        choice: agentpane::domain::EndChoice::Keep,
    })?;
    assert_eq!(app.coordinator_tick()?["action"], "task.ended");
    fixture.assert_scalar("SELECT count(*) FROM occupied_claims", 0_i64);
    fixture.assert_scalar(identity, reserved);
    assert_eq!(version(&fixture, &parent.task_id), retained);
    fixture.execute_batch(
        "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
         VALUES('database-restore-hold','attention_required','{\"operation_id\":\"restore\"}','now','now')",
    );
    let cursor: i64 = fixture.scalar("SELECT revision FROM state_revision");
    assert_eq!(
        query(&fixture, &app, &parent)?["report"]["actions"],
        json!([])
    );
    assert!(app.scheduler.claim_next().is_err());
    fixture.assert_scalar("SELECT revision FROM state_revision", cursor);
    Ok(())
}
