use super::*;

const GUIDANCE_CONFIG_REVISION: &str = "synthetic-seeded-config";

/// A ready implementation attempt with an idle retained implementer. Its
/// workspace pins README.md and docs/GUIDE.md (guidance the approved plan owns
/// and documents), docs/UNOWNED.md (documented, not owned),
/// docs/UNDOCUMENTED.md (owned, not documented) and a workflow configuration
/// file. Built from baseline helpers only.
fn guidance_fixture(name: &str) -> (Fixture, PathBuf) {
    // The owned-paths plan shape: owned paths plus documentation keyed by path.
    let plan = serde_json::json!({
        "ownership":{"flow":"single writer","owned_paths":[
            "README.md","docs/GUIDE.md","docs/UNDOCUMENTED.md","src/lib.rs"]},
        "documentation":{"README.md":"Describe the change.","docs/GUIDE.md":"Explain it.",
            "docs/UNOWNED.md":"Mentioned but not owned."},
    });
    guidance_fixture_with(
        name,
        &[
            ("README.md", "# Project\n"),
            ("docs/GUIDE.md", "Guide\n"),
            ("docs/UNOWNED.md", "Unowned\n"),
            ("docs/UNDOCUMENTED.md", "Undocumented\n"),
            (".agents/trip-explorer/config.json", "{}\n"),
        ],
        &[
            "README.md",
            "docs/GUIDE.md",
            "docs/UNOWNED.md",
            "docs/UNDOCUMENTED.md",
        ],
        plan,
    )
}

/// The same ready attempt with the given pinned files, configured guidance
/// paths and approved structured plan.
fn guidance_fixture_with(
    name: &str,
    pinned: &[(&str, &str)],
    guidance: &[&str],
    plan: serde_json::Value,
) -> (Fixture, PathBuf) {
    let fixture = Fixture::new(name);
    seed_attempt(&fixture, "implementation");
    seed_session(
        &fixture,
        "a",
        "implementer",
        "g-writer",
        "s-writer",
        "running",
    );
    fixture.execute(
        "UPDATE sessions SET readiness_state='idle_candidate' WHERE id='s-writer'",
        [],
    );
    let workspace = fixture.root.join("guidance-workspace");
    let mut files = serde_json::Map::new();
    for (relative, text) in pinned {
        let path = workspace.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        files.insert((*relative).into(), sha256(text.as_bytes()).into());
    }
    let profiles = [
        "manager",
        "explorer",
        "plan_reviewer",
        "implementer",
        "code_reviewer",
        "final_verifier",
    ]
    .map(|role| {
        serde_json::json!({
            "role":role,"settings_revision":1,"profile":{},"source":"project_default",
            "profile_hash":"h","project_config_revision_id":GUIDANCE_CONFIG_REVISION,
            "project_configuration_hash":"h","adapter":"a","adapter_hash":"h",
            "capability_id":"c","capability_key":"k","capability_proof_hash":"p",
        })
    });
    let policy = serde_json::json!({
        "kind":"activated_project","workflow_id":agentpane::trip::WORKFLOW_ID,
        "upstream_source_hash":agentpane::trip::source_hash(),
        "overlay_hash":agentpane::trip::overlay_hash(),
        "manifest_hash":sha256(b"manifest"),"files":files,"task_profiles":profiles,
        "base_project_configuration_distinct":true,
    });
    fixture.execute(
        "UPDATE trip_config_revisions SET config_json=json_set(config_json,'$.guidance',json(?1))
         WHERE id=?2",
        params![
            serde_json::to_string(guidance).unwrap(),
            GUIDANCE_CONFIG_REVISION
        ],
    );
    fixture.execute(
        "INSERT INTO trip_structured_plans(id,attempt_id,plan_hash,plan_json,workflow_id,profile_revision_id,criteria_hash,verification_hash,ownership_hash,conformance_hash,approved_at,implementation_authorized_at,created_at)
         VALUES('plan','a','plan-hash',?1,?2,?3,'c','v','o','f','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        params![
            plan.to_string(),
            agentpane::trip::WORKFLOW_ID,
            GUIDANCE_CONFIG_REVISION
        ],
    );
    fixture.execute(
        "UPDATE attempts SET structured_plan_id='plan',plan_hash='plan-hash',
           plan_approved_at='2026-01-01T00:00:00Z' WHERE id='a'",
        [],
    );
    fixture.execute(
        "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
         VALUES('w','a','/tmp/identity',?1,'base','base',?2,'ready','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        params![workspace.to_string_lossy(), policy.to_string()],
    );
    (fixture, workspace)
}

fn guidance_policy(fixture: &Fixture) -> String {
    fixture.scalar("SELECT policy_json FROM workspaces WHERE id='w'")
}

fn guidance_pin(fixture: &Fixture, path: &str) -> String {
    serde_json::from_str::<serde_json::Value>(&guidance_policy(fixture)).unwrap()["files"][path]
        .as_str()
        .unwrap()
        .to_owned()
}

fn guidance_ready(fixture: &Fixture) -> Result<(), String> {
    agentpane::trip::require_attempt_ready(&fixture.connection(), "a", None)
        .map_err(|error| format!("{error:#}"))
}

/// Applies the manual command through the ordinary human-command machinery.
fn reauthorize_guidance(
    fixture: &Fixture,
    operation: &str,
    expected_version: i64,
    plan_hash: &str,
    config_revision: &str,
    policy_hash: &str,
    files: &[(&str, &str, &str)],
) -> Result<OperationResult, String> {
    let command: HumanCommand = serde_json::from_value(serde_json::json!({
        "kind":"reauthorize_attempt_guidance","operation_id":operation,
        "task_id":"t","attempt_id":"a","expected_version":expected_version,
        "plan_hash":plan_hash,"config_revision_id":config_revision,"policy_hash":policy_hash,
        "files":files.iter().map(|(path, previous, new)| serde_json::json!({
            "path":path,"previous_sha256":previous,"sha256":new,
        })).collect::<Vec<_>>(),
    }))
    .unwrap();
    workflow::execute(&fixture.store, &command).map_err(|error| format!("{error:#}"))
}

#[test]
fn selected_check_approval_releases_only_its_current_hold_once() {
    let (fixture, _) = guidance_fixture("check-approval-hold");
    fixture.execute_batch("UPDATE sessions SET status='exited' WHERE id='s-writer';
      UPDATE role_generations SET status='exited' WHERE id='g-writer';
      UPDATE attempts SET phase='checks',status='needs_input',candidate_hash='candidate',selected_checks_revision=1 WHERE id='a';
      UPDATE tasks SET attention='needs_input' WHERE id='t';
      INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,command_kind,executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,relevant_inputs_json,invalidation_json,original_text)
      VALUES('check','p','synthetic-seeded-config','focused','focused','argv','/usr/bin/true','[]','.',60,'[]','[]','[]','fixture check');
      INSERT INTO trip_selected_checks(attempt_id,revision,check_id,required,selected_by_generation_id,created_at)
      VALUES('a',1,'check',1,'g-writer','2026-01-01T00:00:00Z');
      INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
      VALUES('approval-hold','hold','service','attempt.attention.changed','attempt','a',
        '{\"attention\":\"needs_input\",\"reason\":\"check_needs_approval\",\"message\":\"Approve the check\"}','2099-01-01T00:00:00Z');");
    let app = Application::new_with_synthetic_dispatch_for_tests(
        instance_paths(&fixture),
        fixture.store.clone(),
        std::env::current_exe().unwrap(),
        test_hooks(&fixture),
    )
    .unwrap();
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    let selection = workflow::state(&fixture.store)
        .unwrap()
        .trip_task_verification
        .into_iter()
        .find(|entry| entry["check_id"] == "check")
        .unwrap();
    let decide = |operation: &str, decision: &str| {
        execute_trip(
            &fixture,
            &instance_paths(&fixture),
            operation,
            &TripHumanAction::AuthorizeCheck {
                attempt_id: "a".into(),
                check_id: "check".into(),
                selected_revision: 1,
                exact_command_hash: selection["exact_command_hash"].as_str().unwrap().into(),
                scope_hash: selection["scope_hash"].as_str().unwrap().into(),
                decision: decision.into(),
                lifetime: "once".into(),
            },
        )
        .unwrap();
    };
    decide("approve-exact-check", "approved");
    fixture.execute_batch(
        "UPDATE trip_check_authorizations SET created_at='2099-01-01' WHERE attempt_id='a';",
    );
    decide("deny-after-clock-change", "denied");
    decide("approve-exact-check", "approved");
    fixture.assert_scalar::<i64>(
        "SELECT count(*) FROM trip_check_authorizations WHERE attempt_id='a'",
        2,
    );
    for _ in 0..2 {
        agentpane::coordinator::tick(&app).unwrap();
        let row = workflow::state(&fixture.store)
            .unwrap()
            .trip_task_verification
            .into_iter()
            .find(|entry| entry["check_id"] == "check")
            .unwrap();
        assert_eq!(row["authorization"]["state"], "denied");
        assert!(!app.checks.selected_authorized("a", "check").unwrap());
        assert!(app.checks.run_selected("a", "check").is_err());
        fixture.assert_scalar("SELECT version FROM tasks WHERE id='t'", version);
        fixture.assert_scalar(
            "SELECT status FROM attempts WHERE id='a'",
            "needs_input".to_owned(),
        );
        fixture.assert_scalar::<i64>("SELECT count(*) FROM check_runs", 0);
        fixture.assert_scalar::<i64>(
            "SELECT count(*) FROM trip_check_authorizations WHERE consumed_at IS NOT NULL",
            0,
        );
    }
    fixture.execute_batch(
        "UPDATE trip_check_authorizations SET created_at='2100-01-01' WHERE decision='denied';",
    );
    decide("approve-after-denial", "approved");
    assert!(app.checks.selected_authorized("a", "check").unwrap());
    // Approval for the previous candidate cannot release this hold.
    fixture.execute(
        "UPDATE attempts SET candidate_hash='new-candidate' WHERE id='a'",
        [],
    );
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    fixture.execute(
        "UPDATE attempts SET candidate_hash='candidate' WHERE id='a'",
        [],
    );
    // An independent recovery is preserved even with exact approval.
    fixture.execute_batch("INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at) VALUES('independent','a','attention_required','{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');");
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    fixture.execute(
        "UPDATE recovery_records SET state='resolved_retry' WHERE id='independent'",
        [],
    );
    // A different attention reason cannot ride on the check's approval.
    fixture.execute("UPDATE audit_events SET detail_json=json_set(detail_json,'$.reason','role_needs_input') WHERE id='approval-hold'",[]);
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    fixture.execute("UPDATE audit_events SET detail_json=json_set(detail_json,'$.reason','check_needs_approval') WHERE id='approval-hold'",[]);
    let released = agentpane::coordinator::tick(&app).unwrap();
    assert_eq!(released["action"], "check_approval_hold_released");
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "running".to_owned(),
    );
    fixture.assert_scalar(
        "SELECT attention FROM tasks WHERE id='t'",
        "none".to_owned(),
    );
    fixture.assert_scalar("SELECT version FROM tasks WHERE id='t'", version + 1);
    fixture.assert_scalar::<i64>("SELECT COUNT(*) FROM check_runs", 0);
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM trip_check_authorizations WHERE consumed_at IS NOT NULL",
        0,
    );
    // A later independent hold is never cleared by the old receipt.
    fixture.execute_batch("UPDATE tasks SET attention='needs_input' WHERE id='t'; UPDATE attempts SET status='needs_input' WHERE id='a';
      INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
      VALUES('later-hold','later','service','attempt.attention.changed','attempt','a','{\"attention\":\"needs_input\",\"reason\":\"role_needs_input\",\"message\":\"Question\"}','2099-01-02T00:00:00Z');");
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    fixture.assert_scalar::<i64>("SELECT COUNT(*) FROM audit_events WHERE json_extract(detail_json,'$.reason')='selected_check_authorized'",1);
    // Old hosts also left an accepted conformance receipt behind a service-owned hold.
    fixture.execute("UPDATE audit_events SET detail_json=json_set(detail_json,'$.reason','manager_confirmation_missing') WHERE id='later-hold'",[]);
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    fixture.execute_batch("INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,exit_code,created_at,check_id,selected_check_revision,freshness_state,launch_state,finished_at)
      VALUES('passed','a','candidate','/usr/bin/true','[]','.','finished',0,'2026-01-01T00:00:00Z','check',1,'current','finished','2026-01-01T00:00:01Z');
      INSERT INTO trip_conformance_receipts(id,attempt_id,revision,candidate_hash,config_hash,acceptance_json,ownership_json,documentation_json,test_policy_json,readability_json,submitted_by_generation_id,created_at)
      VALUES('conformance','a',1,'old-candidate','config','[]','{}','{}','{}','{}','g-writer','2026-01-02T00:00:00Z');
      UPDATE attempts SET manager_conformance_revision=1,updated_at='2026-01-02T00:00:00Z' WHERE id='a';");
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    fixture.execute(
        "UPDATE trip_conformance_receipts SET candidate_hash='candidate' WHERE id='conformance'",
        [],
    );
    // The conformance receipt cannot supply missing check inputs.
    agentpane::coordinator::tick(&app).unwrap();
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "needs_input".to_owned(),
    );
    fixture.execute(
        "UPDATE check_runs SET inputs_hash='reviewed-inputs' WHERE id='passed'",
        [],
    );
    let resumed = agentpane::coordinator::tick(&app).unwrap();
    assert_eq!(resumed["reason"], "manager_conformance_recorded");
    fixture.assert_scalar(
        "SELECT status FROM attempts WHERE id='a'",
        "running".to_owned(),
    );
    fixture.assert_scalar::<i64>("SELECT COUNT(*) FROM audit_events WHERE json_extract(detail_json,'$.reason')='manager_conformance_recorded'",1);
}

#[test]
fn guidance_preview_preserves_authority_and_approval_rechecks_the_displayed_content() {
    let (fixture, workspace) = guidance_fixture("guidance-preview");
    let policy = guidance_policy(&fixture);
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let changed = "# Project\n\nApproved architecture link.\n";
    std::fs::write(workspace.join("README.md"), changed).unwrap();
    let preview = agentpane::trip::guidance_reauthorization_preview(&fixture.store, "t").unwrap();
    assert_eq!(preview["expected_version"], version);
    assert_eq!(preview["policy_hash"], sha256(policy.as_bytes()));
    assert_eq!(preview["files"].as_array().unwrap().len(), 1);
    assert_eq!(preview["files"][0]["path"], "README.md");
    assert_eq!(preview["files"][0]["content"], changed);
    assert_eq!(preview["files"][0]["sha256"], sha256(changed.as_bytes()));
    assert_eq!(guidance_policy(&fixture), policy);
    fixture.assert_scalar("SELECT version FROM tasks WHERE id='t'", version);
    let worktree = workspace.canonicalize().unwrap();
    assert_eq!(
        preview["workspace"],
        serde_json::json!({"path":worktree,"base_revision":"base"})
    );
    // Without a base commit nothing earlier is offered as the reviewed bytes.
    assert_eq!(preview["files"][0]["baseline"]["source"], "unavailable");
    assert!(preview["files"][0]["baseline"]["reason"]
        .as_str()
        .unwrap()
        .contains("complete current content is shown"));
    assert!(preview["files"][0]["diff"].is_null());

    // With the reviewed bytes committed at the workspace's base, the diff
    // compares exactly those pinned bytes with the content shown.
    std::fs::write(workspace.join("README.md"), "# Project\n").unwrap();
    init_fixture_repository(&workspace);
    commit_all(&workspace, "Pinned guidance");
    let base = output(&workspace, &["rev-parse", "HEAD"]).trim().to_owned();
    fixture.execute(
        "UPDATE workspaces SET base_revision=?1,worktree_head=?1 WHERE id='w'",
        params![base],
    );
    std::fs::write(workspace.join("README.md"), changed).unwrap();
    let compared = agentpane::trip::guidance_reauthorization_preview(&fixture.store, "t").unwrap();
    let file = &compared["files"][0];
    assert_eq!(compared["workspace"]["base_revision"], base);
    assert_eq!(file["content"], changed);
    assert_eq!(file["sha256"], sha256(changed.as_bytes()));
    assert_eq!(
        file["baseline"],
        serde_json::json!({"source":"pinned","revision":base,
            "sha256":file["previous_sha256"],"reason":null})
    );
    assert_eq!(
        file["diff"],
        serde_json::json!([
            {"kind":"context","text":"# Project\n"},
            {"kind":"added","text":"\n"},
            {"kind":"added","text":"Approved architecture link.\n"},
        ])
    );
    assert_eq!(guidance_policy(&fixture), policy);
    // A changed file after preview cannot inherit approval of the displayed text.
    std::fs::write(workspace.join("README.md"), "Different content\n").unwrap();
    let file = &preview["files"][0];
    let error = reauthorize_guidance(
        &fixture,
        "preview-race",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        preview["policy_hash"].as_str().unwrap(),
        &[(
            "README.md",
            file["previous_sha256"].as_str().unwrap(),
            file["sha256"].as_str().unwrap(),
        )],
    )
    .unwrap_err();
    assert!(
        error.contains("does not have the approved new content"),
        "{error}"
    );
    assert_eq!(guidance_policy(&fixture), policy);
    std::fs::write(workspace.join("README.md"), changed).unwrap();
    // Unowned drift cannot be hidden by offering approval for README.
    std::fs::write(workspace.join("docs/UNOWNED.md"), "Unauthorized\n").unwrap();
    assert!(
        agentpane::trip::guidance_reauthorization_preview(&fixture.store, "t")
            .unwrap_err()
            .to_string()
            .contains("docs/UNOWNED.md")
    );
    assert_eq!(guidance_policy(&fixture), policy);
    std::fs::write(workspace.join("docs/UNOWNED.md"), "Unowned\n").unwrap();

    // Once an approved edit moves the pin away from the base commit, the base
    // version is labelled only as that, and its bytes cannot be approved.
    let approved_pin = sha256(changed.as_bytes());
    reauthorize_guidance(
        &fixture,
        "approve-readme",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        compared["policy_hash"].as_str().unwrap(),
        &[(
            "README.md",
            compared["files"][0]["previous_sha256"].as_str().unwrap(),
            &approved_pin,
        )],
    )
    .unwrap();
    assert_eq!(guidance_pin(&fixture, "README.md"), approved_pin);
    let edited = "# Project\n\nApproved architecture link.\nFurther note.\n";
    std::fs::write(workspace.join("README.md"), edited).unwrap();
    let rebased = agentpane::trip::guidance_reauthorization_preview(&fixture.store, "t").unwrap();
    let file = &rebased["files"][0];
    let base_bytes = sha256(b"# Project\n");
    assert_eq!(file["previous_sha256"], approved_pin);
    assert_eq!(file["content"], edited);
    assert_eq!(file["sha256"], sha256(edited.as_bytes()));
    assert_eq!(
        file["baseline"],
        serde_json::json!({"source":"base_commit","revision":base,"sha256":base_bytes,"reason":null})
    );
    assert_eq!(
        file["diff"],
        serde_json::json!([
            {"kind":"context","text":"# Project\n"},
            {"kind":"added","text":"\n"},
            {"kind":"added","text":"Approved architecture link.\n"},
            {"kind":"added","text":"Further note.\n"},
        ])
    );
    let approved_policy = guidance_policy(&fixture);
    assert!(reauthorize_guidance(
        &fixture,
        "approve-base-bytes",
        rebased["expected_version"].as_i64().unwrap(),
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        rebased["policy_hash"].as_str().unwrap(),
        &[("README.md", &base_bytes, &sha256(edited.as_bytes()))],
    )
    .is_err());
    assert_eq!(guidance_policy(&fixture), approved_policy);

    // A base version beyond the read bound is never buffered whole; the
    // preview keeps the exact current bytes and offers no comparison.
    std::fs::write(workspace.join("README.md"), "x".repeat(257 * 1024)).unwrap();
    commit_all(&workspace, "Oversized base guidance");
    let oversized = output(&workspace, &["rev-parse", "HEAD"]).trim().to_owned();
    fixture.execute(
        "UPDATE workspaces SET base_revision=?1,worktree_head=?1 WHERE id='w'",
        params![oversized],
    );
    std::fs::write(workspace.join("README.md"), edited).unwrap();
    let bounded = agentpane::trip::guidance_reauthorization_preview(&fixture.store, "t").unwrap();
    let file = &bounded["files"][0];
    assert_eq!(file["previous_sha256"], approved_pin);
    assert_eq!(file["content"], edited);
    assert_eq!(file["sha256"], sha256(edited.as_bytes()));
    assert_eq!(file["baseline"]["source"], "unavailable");
    assert!(
        file["baseline"]["reason"]
            .as_str()
            .unwrap()
            .contains("256 KiB comparison limit"),
        "{}",
        file["baseline"]
    );
    assert!(file["diff"].is_null());
    assert_eq!(guidance_policy(&fixture), approved_policy);
}

#[test]
fn task_recovery_bindings_are_read_only_and_exclude_unrelated_history() {
    let (fixture, workspace) = guidance_fixture("task-recovery-bindings");
    fixture.execute_batch(
        "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
         VALUES('open-recovery','a','attention_required',
         '{\"kind\":\"coordinator_failure\",\"operation\":\"guidance_delivery\",\"private_launch_environment\":\"do-not-expose\"}',
         '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
    );
    let before: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let value = workflow::task_recovery_bindings(&fixture.store, "t").unwrap();
    assert_eq!(value["expected_version"], before);
    assert_eq!(value["attempt_id"], "a");
    assert_eq!(value["plan_hash"], "plan-hash");
    assert_eq!(value["config_revision_id"], GUIDANCE_CONFIG_REVISION);
    assert_eq!(
        value["workspace"]["path"],
        workspace.to_string_lossy().as_ref()
    );
    assert_eq!(
        value["workspace"]["policy_hash"],
        sha256(guidance_policy(&fixture).as_bytes())
    );
    assert_eq!(
        value["workspace"]["pinned_files"]["README.md"],
        guidance_pin(&fixture, "README.md")
    );
    assert_eq!(value["recoveries"][0]["id"], "open-recovery");
    assert!(!value.to_string().contains("do-not-expose"));
    assert!(workflow::task_recovery_bindings(&fixture.store, "unknown")
        .unwrap_err()
        .to_string()
        .contains("task not found"));
    fixture.assert_scalar("SELECT version FROM tasks WHERE id='t'", before);
    fixture.assert_scalar::<String>(
        "SELECT state FROM recovery_records WHERE id='open-recovery'",
        "attention_required".into(),
    );
}

#[test]
fn a_settled_guidance_subject_does_not_release_an_unchanged_readiness_failure() {
    let (fixture, workspace) = guidance_fixture("guidance-stable-hold");
    fixture.execute_batch(
        "UPDATE sessions SET status='exited',exit_json='{\"process_group_quiescent\":true}' WHERE id='s-writer';
         UPDATE role_generations SET status='exited' WHERE id='g-writer';
         INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
           VALUES('readiness-hold','a','attention_required',
             '{\"kind\":\"coordinator_failure\",\"operation\":\"guidance_delivery\",\"causal_identity\":{\"session_id\":\"s-writer\",\"report_reminder\":true}}',
             '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
    );
    let original = std::fs::read(workspace.join("README.md")).unwrap();
    std::fs::write(workspace.join("README.md"), "Changed guidance\n").unwrap();
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    // The projection and the handler use the same known prerequisite, so
    // Retry is neither offered nor accepted while the cause is unchanged.
    let retry_offer = || {
        let state = workflow::state(&fixture.store).unwrap();
        let prerequisite = state
            .recovery
            .iter()
            .find(|record| record["id"] == "readiness-hold")
            .and_then(|record| record["retry_prerequisite"].as_str().map(str::to_owned));
        let action = state
            .continuation_actions
            .into_iter()
            .find(|action| action.binding["recovery_id"] == "readiness-hold")
            .expect("the failed step has a recovery action");
        (
            prerequisite,
            action.binding["retry_enabled"].as_bool().unwrap(),
            action.reason,
        )
    };
    let (prerequisite, retry_enabled, reason) = retry_offer();
    assert!(
        prerequisite
            .as_deref()
            .is_some_and(|cause| cause.contains("README.md")),
        "{prerequisite:?}"
    );
    assert!(!retry_enabled);
    assert!(reason.contains("Retry step stays unavailable"), "{reason}");
    let refused = resolve_failed_step(
        &fixture,
        "retry-unchanged",
        "t",
        "a",
        "readiness-hold",
        "retry_failed_step",
        version,
    )
    .unwrap_err()
    .to_string();
    assert!(
        refused.contains("reviewed instruction files are not ready"),
        "{refused}"
    );
    fixture.assert_scalar::<String>(
        "SELECT state||':'||(json_extract(detail_json,'$.resolution') IS NULL) FROM recovery_records WHERE id='readiness-hold'",
        "attention_required:1".into(),
    );
    let app = synthetic_coordinator(&fixture);
    for _ in 0..3 {
        app.coordinator_tick().unwrap();
        fixture.assert_scalar::<String>(
            "SELECT state FROM recovery_records WHERE id='readiness-hold'",
            "attention_required".into(),
        );
        fixture.assert_scalar("SELECT version FROM tasks WHERE id='t'", version);
    }
    assert_eq!(retry_offer(), (prerequisite, false, reason));

    std::fs::write(workspace.join("README.md"), original).unwrap();
    let (prerequisite, retry_enabled, _) = retry_offer();
    assert_eq!(prerequisite, None);
    assert!(retry_enabled);
    let settled = app.coordinator_tick().unwrap();
    assert_eq!(
        settled["action"], "coordinator_failure_released",
        "{settled}"
    );
    fixture.assert_scalar::<String>(
        "SELECT state FROM recovery_records WHERE id='readiness-hold'",
        "resolved_retry".into(),
    );
    fixture.assert_scalar("SELECT version FROM tasks WHERE id='t'", version + 1);

    // A terminal session alone cannot settle an exact, uncertain delivery.
    let first_digest = agentpane::store::json_hash(&"first").unwrap();
    fixture.execute(
        "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at,
            delivery_session_id,delivery_transcript_epoch,submitted_text,submitted_digest)
         VALUES('first','a','g-writer','first','delivery_unknown','1','s-writer','epoch','first',?1),
               ('second','a','g-writer','second','queued','2',NULL,NULL,NULL,NULL)",
        [&first_digest],
    );
    fixture.execute_batch(
        "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
         VALUES('delivery-hold','a','attention_required',
            json_object('kind','coordinator_failure','operation','guidance_delivery',
              'causal_identity',json_object('session_id','s-writer','role_generation_id','g-writer',
                'guidance_id','first','message_revision',1,'transcript_epoch','epoch',
                'submitted_digest','other-digest')), 'now','now');",
    );
    for state in ["delivery_unknown", "abandoned"] {
        fixture.execute(
            "UPDATE guidance_messages SET state=?1 WHERE id='first'",
            [state],
        );
        app.coordinator_tick().unwrap();
        fixture.assert_scalar::<String>(
            "SELECT state FROM recovery_records WHERE id='delivery-hold'",
            "attention_required".into(),
        );
    }
    fixture.execute(
        "UPDATE recovery_records SET detail_json=json_set(detail_json,
           '$.causal_identity.submitted_digest',?1) WHERE id='delivery-hold'",
        [&first_digest],
    );
    let released = app.coordinator_tick().unwrap();
    assert_eq!(released["recovery_id"], "delivery-hold");
    fixture.assert_scalar::<String>(
        "SELECT state FROM guidance_messages WHERE id='second'",
        "queued".into(),
    );
}

#[test]
fn guidance_reauthorization_accepts_documentation_owned_paths_without_expanding_authority() {
    let plan = serde_json::json!({
        "ownership": {
            "owned_paths": ["README.md", "docs/PROTECTED.md", "docs/UNDOCUMENTED.md"],
            "protected_paths": ["docs/PROTECTED.md"],
        },
        "documentation": {
            "owned_paths": ["README.md", "docs/UNOWNED.md", "docs/PROTECTED.md"],
            "implementation": "README planning link.",
        },
    });
    let (fixture, workspace) = guidance_fixture_with(
        "guidance-documentation-owned-paths",
        &[
            ("README.md", "# Project\n"),
            ("docs/UNOWNED.md", "Unowned\n"),
            ("docs/PROTECTED.md", "Protected\n"),
            ("docs/UNDOCUMENTED.md", "Undocumented\n"),
        ],
        &[
            "README.md",
            "docs/UNOWNED.md",
            "docs/PROTECTED.md",
            "docs/UNDOCUMENTED.md",
        ],
        plan,
    );
    let version = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let policy = guidance_policy(&fixture);
    let policy_hash = sha256(policy.as_bytes());
    for path in [
        "docs/UNOWNED.md",
        "docs/PROTECTED.md",
        "docs/UNDOCUMENTED.md",
    ] {
        let original = std::fs::read(workspace.join(path)).unwrap();
        let previous = guidance_pin(&fixture, path);
        let changed = "Unauthorized change.\n";
        std::fs::write(workspace.join(path), changed).unwrap();
        let error = reauthorize_guidance(
            &fixture,
            path,
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &policy_hash,
            &[(path, &previous, &sha256(changed.as_bytes()))],
        )
        .unwrap_err();
        assert!(error.contains("does not explicitly own"), "{path}: {error}");
        assert_eq!(guidance_policy(&fixture), policy);
        std::fs::write(workspace.join(path), original).unwrap();
    }
    let previous = guidance_pin(&fixture, "README.md");
    let repaired = "# Project\n\n[Architecture plan](docs/PLAN.md).\n";
    std::fs::write(workspace.join("README.md"), repaired).unwrap();
    assert!(guidance_ready(&fixture).unwrap_err().contains("README.md"));
    let result = reauthorize_guidance(
        &fixture,
        "approved-readme",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &policy_hash,
        &[("README.md", &previous, &sha256(repaired.as_bytes()))],
    )
    .unwrap();
    assert_eq!(result.state, "guidance_reauthorized");
    guidance_ready(&fixture).unwrap();
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM audit_events WHERE event_code='attempt.guidance.reauthorized'",
        1,
    );
}

#[test]
fn guidance_reauthorization_refuses_stale_bindings_unapproved_paths_and_symlinks() {
    let (fixture, workspace) = guidance_fixture("guidance-refusals");
    let write = |relative: &str, text: &str| {
        let path = workspace.join(relative);
        let _ = std::fs::remove_file(&path);
        std::fs::write(path, text).unwrap();
        sha256(text.as_bytes())
    };
    guidance_ready(&fixture).unwrap();
    let readme_v1 = guidance_pin(&fixture, "README.md");
    let readme_v2 = write("README.md", "# Project\n\nApproved change.\n");
    // The approved edit reproduces the readiness blocker.
    assert!(guidance_ready(&fixture)
        .unwrap_err()
        .contains("policy file changed after verified materialization: README.md"));
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let policy = guidance_policy(&fixture);
    let hash = sha256(policy.as_bytes());
    let readme = ("README.md", readme_v1.as_str(), readme_v2.as_str());
    let refuse = |name: &str, outcome: Result<OperationResult, String>, expected: &str| {
        let error = outcome
            .err()
            .unwrap_or_else(|| panic!("{name} was accepted"));
        assert!(error.contains(expected), "{name}: {error}");
    };
    let other = sha256(b"other");
    refuse(
        "stale version",
        reauthorize_guidance(
            &fixture,
            "r1",
            version - 1,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[readme],
        ),
        "task version is stale",
    );
    refuse(
        "wrong plan",
        reauthorize_guidance(
            &fixture,
            "r2",
            version,
            "other-plan",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[readme],
        ),
        "approved plan does not match",
    );
    refuse(
        "wrong configuration",
        reauthorize_guidance(
            &fixture,
            "r3",
            version,
            "plan-hash",
            "other-config",
            &hash,
            &[readme],
        ),
        "not the project's active one",
    );
    refuse(
        "wrong policy",
        reauthorize_guidance(
            &fixture,
            "r4",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &other,
            &[readme],
        ),
        "workspace policy changed",
    );
    refuse(
        "wrong previous hash",
        reauthorize_guidance(
            &fixture,
            "r5",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[("README.md", &other, &readme_v2)],
        ),
        "not pinned at the given previous hash",
    );
    refuse(
        "content differs",
        reauthorize_guidance(
            &fixture,
            "r6",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[("README.md", &readme_v1, &other)],
        ),
        "does not have the approved new content",
    );
    refuse(
        "empty",
        reauthorize_guidance(
            &fixture,
            "r7",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[],
        ),
        "between 1 and 32 files",
    );
    refuse(
        "duplicate",
        reauthorize_guidance(
            &fixture,
            "r8",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[readme, readme],
        ),
        "listed more than once",
    );
    refuse(
        "no-op",
        reauthorize_guidance(
            &fixture,
            "r9",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[("README.md", &readme_v1, &readme_v1)],
        ),
        "is unchanged",
    );
    refuse(
        "escaping path",
        reauthorize_guidance(
            &fixture,
            "r10",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[("../README.md", &readme_v1, &readme_v2)],
        ),
        "normalized contained relative path",
    );
    // Workflow configuration is never guidance.
    let config_v1 = guidance_pin(&fixture, ".agents/trip-explorer/config.json");
    let config_v2 = write(".agents/trip-explorer/config.json", "{\"changed\":true}\n");
    refuse(
        "configuration file",
        reauthorize_guidance(
            &fixture,
            "r11",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[(".agents/trip-explorer/config.json", &config_v1, &config_v2)],
        ),
        "protected workflow artifact",
    );
    // Another drifted pinned file keeps the attempt held.
    refuse(
        "drifted configuration",
        reauthorize_guidance(
            &fixture,
            "r12",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[readme],
        ),
        ".agents/trip-explorer/config.json",
    );
    write(".agents/trip-explorer/config.json", "{}\n");
    // Guidance the plan documents but does not own, or owns but does not document.
    for path in ["docs/UNOWNED.md", "docs/UNDOCUMENTED.md"] {
        let pinned = guidance_pin(&fixture, path);
        let changed = write(path, "Changed\n");
        refuse(
            path,
            reauthorize_guidance(
                &fixture,
                "r13",
                version,
                "plan-hash",
                GUIDANCE_CONFIG_REVISION,
                &hash,
                &[(path, &pinned, &changed)],
            ),
            "does not explicitly own",
        );
        write(
            path,
            if path.ends_with("UNOWNED.md") {
                "Unowned\n"
            } else {
                "Undocumented\n"
            },
        );
    }
    // An incomplete list: another approved guidance file changed too.
    let guide_v1 = guidance_pin(&fixture, "docs/GUIDE.md");
    write("docs/GUIDE.md", "Guide changed\n");
    refuse(
        "incomplete list",
        reauthorize_guidance(
            &fixture,
            "r14",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[readme],
        ),
        "docs/GUIDE.md",
    );
    write("docs/GUIDE.md", "Guide\n");
    // A symlinked file, even to identical approved bytes, is refused.
    let outside = fixture.root.join("outside-readme.md");
    std::fs::write(&outside, "# Project\n\nApproved change.\n").unwrap();
    std::fs::remove_file(workspace.join("README.md")).unwrap();
    std::os::unix::fs::symlink(&outside, workspace.join("README.md")).unwrap();
    let error = reauthorize_guidance(
        &fixture,
        "r15",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &[readme],
    )
    .unwrap_err();
    assert!(
        error.contains("symlink") || error.contains("not a regular file"),
        "symlinked file: {error}"
    );
    write("README.md", "# Project\n\nApproved change.\n");
    // A symlinked directory component is refused.
    std::fs::rename(workspace.join("docs"), workspace.join("docs-real")).unwrap();
    std::os::unix::fs::symlink(workspace.join("docs-real"), workspace.join("docs")).unwrap();
    let guide_v2 = sha256(b"Guide linked\n");
    std::fs::write(workspace.join("docs-real/GUIDE.md"), "Guide linked\n").unwrap();
    refuse(
        "symlinked directory",
        reauthorize_guidance(
            &fixture,
            "r16",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[readme, ("docs/GUIDE.md", &guide_v1, &guide_v2)],
        ),
        "symlink",
    );
    // Nothing changed through any refusal.
    assert_eq!(guidance_policy(&fixture), policy);
    fixture.assert_scalar::<i64>("SELECT version FROM tasks WHERE id='t'", version);
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM audit_events WHERE event_code='attempt.guidance.reauthorized'",
        0,
    );
}

#[test]
fn guidance_reauthorization_waits_for_a_settled_attempt() {
    let (fixture, workspace) = guidance_fixture("guidance-boundary");
    // A running manager is not a writer; its own transitions still block.
    seed_session(
        &fixture,
        "a",
        "manager",
        "g-manager",
        "s-manager",
        "running",
    );
    let readme_v1 = guidance_pin(&fixture, "README.md");
    std::fs::write(
        workspace.join("README.md"),
        "# Project\n\nApproved change.\n",
    )
    .unwrap();
    let readme_v2 = sha256(b"# Project\n\nApproved change.\n");
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let hash = sha256(guidance_policy(&fixture).as_bytes());
    let readme = ("README.md", readme_v1.as_str(), readme_v2.as_str());
    fixture.execute(
        "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
         VALUES('snap','a','checkpoint','base','m','{}',1,'2026-01-01T00:00:00Z')",
        [],
    );
    let fences: &[(&str, &str, &str)] = &[
        ("an implementer is still working",
         "UPDATE sessions SET readiness_state='busy' WHERE id='s-writer'",
         "UPDATE sessions SET readiness_state='idle_candidate' WHERE id='s-writer'"),
        ("an implementer is still working",
         "UPDATE role_generations SET status='stopping' WHERE id='g-writer'",
         "UPDATE role_generations SET status='running' WHERE id='g-writer'"),
        ("starting, stopping or needs recovery",
         "UPDATE sessions SET status='interrupt_requested' WHERE id='s-manager'",
         "UPDATE sessions SET status='running' WHERE id='s-manager'"),
        ("starting, stopping or needs recovery",
         "UPDATE sessions SET status='recovery_required' WHERE id='s-manager'",
         "UPDATE sessions SET status='running' WHERE id='s-manager'"),
        ("keyboard control",
         "INSERT INTO input_leases(session_id,lease_id_hash,owner_kind,owner_id,role_generation_id,process_identity_json,expires_at,created_at,updated_at) VALUES('s-writer','fence','human','viewer','g-writer','{}','9999-01-01T00:00:00Z','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM input_leases WHERE lease_id_hash='fence'"),
        ("permission request is pending",
         "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,created_at,deadline_at,state,updated_at) VALUES('fence','h','c','codex','p','t','a','s-writer','g-writer','implementer','boot','native','.','policy','shell','digest','{}','2026-01-01T00:00:00Z','9999-01-01T00:00:00Z','pending','2026-01-01T00:00:00Z')",
         "DELETE FROM permission_requests WHERE id='fence'"),
        ("control or proposed transition",
         "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at) VALUES('fence','a','pause_now','requested',1,'{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM controls WHERE id='fence'"),
        // A proposal that still matches the attempt's exact binding.
        ("control or proposed transition",
         "INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at) VALUES('fence','t','manager',1,'{}','g-manager','2026-01-01T00:00:00Z');
          INSERT INTO controls(id,attempt_id,role_generation_id,kind,state,expected_version,payload_json,created_at,updated_at)
            SELECT 'fence','a','g-manager','transition_proposal','proposed',version,
              json_object('phase','code_review','evidence',json_array('e'),'source_phase','implementation',
                'plan_hash','plan-hash','candidate_hash',NULL,'role_generation_id','g-manager','expected_task_version',version),
              '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z' FROM tasks WHERE id='t'",
         "DELETE FROM controls WHERE id='fence'; DELETE FROM role_settings WHERE id='fence'"),
        ("agent switch",
         "INSERT INTO switch_intents(id,attempt_id,role,old_generation_id,requested_settings_revision,handoff_json,state,created_at,updated_at) VALUES('fence','a','implementer','g-writer',2,'{}','stopping_old','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM switch_intents WHERE id='fence'"),
        ("rework",
         "INSERT INTO rework_intents(id,operation_id,parent_attempt_id,new_attempt_id,snapshot_id,feedback,carry_plan_approval,scope_hash,configuration_hash,state,created_at,updated_at) VALUES('fence','fence','a','a','snap','f',0,'s','c','reserved','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM rework_intents WHERE id='fence'"),
        ("review is in flight",
         "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,delivery_state,created_at,updated_at) VALUES('fence','a','code','candidate','p','h','reserved','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM review_requests WHERE id='fence'"),
        ("capture is in progress",
         "INSERT INTO freeze_intents(id,attempt_id,kind,state,created_at,updated_at) VALUES('fence','a','candidate','capturing','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM freeze_intents WHERE id='fence'"),
        ("candidate is already frozen",
         "UPDATE attempts SET candidate_hash='frozen' WHERE id='a'",
         "UPDATE attempts SET candidate_hash=NULL WHERE id='a'"),
        ("check is running",
         "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,evidence_json,created_at) VALUES('fence','a','candidate','/usr/bin/true','[]','/tmp','launch_ambiguous','{}','2026-01-01T00:00:00Z')",
         "DELETE FROM check_runs WHERE id='fence'"),
        ("guidance delivery is unconfirmed",
         "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at) VALUES('fence','a','g-writer','body','delivery_unknown','2026-01-01T00:00:00Z')",
         "DELETE FROM guidance_messages WHERE id='fence'"),
        ("recovery is open",
         "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at) VALUES('fence','a','attention_required','{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM recovery_records WHERE id='fence'"),
        ("restart hold",
         "INSERT INTO restart_candidates(session_id,attempt_id,task_id,source,state,reason,result_json,created_at,updated_at) VALUES('s-writer','a','t','planned_shutdown','queued_capacity','fixture','{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM restart_candidates WHERE session_id='s-writer'"),
        ("repository claim is uncertain",
         "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at) VALUES('fence','t','a','/tmp/identity','unknown','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
         "DELETE FROM claims WHERE id='fence'"),
        ("current unfinished attempt",
         "UPDATE attempts SET status='needs_recovery' WHERE id='a'",
         "UPDATE attempts SET status='running' WHERE id='a'"),
    ];
    for (index, (reason, apply, revert)) in fences.iter().enumerate() {
        fixture.execute_batch(apply);
        let error = reauthorize_guidance(
            &fixture,
            &format!("fence-{index}"),
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[readme],
        )
        .err()
        .unwrap_or_else(|| panic!("{reason} did not block"));
        assert!(error.contains(reason), "{reason}: {error}");
        fixture.execute_batch(revert);
    }
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM audit_events WHERE event_code='attempt.guidance.reauthorized'",
        0,
    );
    // A completed switch remains recorded as dispatched. Historical switches
    // must not hold an otherwise settled attempt indefinitely.
    fixture.execute_batch(
        "INSERT INTO switch_intents(id,attempt_id,role,old_generation_id,requested_settings_revision,handoff_json,state,created_at,updated_at)
         VALUES('completed-switch','a','implementer','g-writer',2,'{}','dispatched','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
    );
    // An idle retained implementer at a recorded idle boundary is not a writer
    // at work: the settled attempt accepts the approval.
    fixture.assert_scalar::<String>(
        "SELECT status || ':' || readiness_state FROM sessions WHERE id='s-writer'",
        "running:idle_candidate".into(),
    );
    reauthorize_guidance(
        &fixture,
        "settled",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &[readme],
    )
    .unwrap();
    guidance_ready(&fixture).unwrap();
}

/// A manager proposal from an earlier task version and candidate can never be
/// applied again, so it must not hold an exact guidance approval forever. A
/// proposal that still matches, and every other control, keeps blocking, and a
/// later refusal restores whatever was retired.
#[test]
fn guidance_reauthorization_retires_only_unmatchable_transition_proposals() {
    let plan = serde_json::json!({
        "ownership":{"flow":"single writer","owned_paths":["README.md","docs/BUILDING.md"]},
        "documentation":{"README.md":"Describe it.","docs/BUILDING.md":"Explain the smoke run."},
    });
    let (fixture, workspace) = guidance_fixture_with(
        "guidance-stale-proposal",
        &[
            ("README.md", "# Project\n"),
            ("docs/BUILDING.md", "Close with Back.\n"),
            (".agents/trip-explorer/config.json", "{}\n"),
        ],
        &["README.md", "docs/BUILDING.md"],
        plan,
    );
    seed_session(
        &fixture,
        "a",
        "manager",
        "g-old-manager",
        "s-old-manager",
        "exited",
    );
    seed_session(
        &fixture,
        "a",
        "manager",
        "g-manager",
        "s-manager",
        "running",
    );
    fixture.execute_batch(
        "UPDATE tasks SET version=86 WHERE id='t';
         INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
           VALUES('manager-setting','t','manager',1,'{}','g-manager','2026-01-01T00:00:00Z');
         INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,spent)
           VALUES('code-budget','a','code',2,2);
         INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
           VALUES('report','report','s-writer','g-writer','candidate_ready','Candidate','[]','{}','2026-01-02T00:00:00Z');",
    );
    let proposal = |version: i64, candidate: Option<&str>, generation: &str| {
        serde_json::json!({
            "phase":"code_review","evidence":["candidate frozen"],"source_phase":"implementation",
            "plan_hash":"plan-hash","candidate_hash":candidate,"role_generation_id":generation,
            "expected_task_version":version,
        })
        .to_string()
    };
    let insert = |id: &str, version: i64, generation: &str, payload: &str| {
        fixture.execute(
            "INSERT INTO controls(id,attempt_id,role_generation_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES(?1,'a',?2,'transition_proposal','proposed',?3,?4,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            params![id, generation, version, payload],
        );
    };
    // The observed blocker: version 73, bound to a candidate since cleared.
    let historical = proposal(73, Some("old-candidate-203de"), "g-manager");
    insert("historical", 73, "g-manager", &historical);
    // Current in every respect except that its manager was replaced.
    let replaced = proposal(86, None, "g-old-manager");
    insert("replaced-manager", 86, "g-old-manager", &replaced);
    let building_v1 = guidance_pin(&fixture, "docs/BUILDING.md");
    let building_text = "Close with the icon-only button.\n";
    std::fs::write(workspace.join("docs/BUILDING.md"), building_text).unwrap();
    let building_v2 = sha256(building_text.as_bytes());
    let building = (
        "docs/BUILDING.md",
        building_v1.as_str(),
        building_v2.as_str(),
    );
    let policy = guidance_policy(&fixture);
    let hash = sha256(policy.as_bytes());
    let untouched = || {
        fixture.scalar::<String>(
            "SELECT json_array(
               (SELECT json_array(plan_hash,plan_json,approved_at,implementation_authorized_at)
                  FROM trip_structured_plans WHERE id='plan'),
               (SELECT json_array(plan_hash,plan_approved_at,candidate_hash,phase,status,updated_at)
                  FROM attempts WHERE id='a'),
               (SELECT json_group_array(json_array(review_kind,initial_allowance,extension_allowance,spent))
                  FROM review_budgets WHERE attempt_id='a'),
               (SELECT json_group_array(json_array(id,outcome,consumed_at)) FROM role_results))",
        )
    };
    let before = untouched();
    let control = |id: &str| {
        fixture.scalar::<String>(&format!(
            "SELECT state||':'||payload_json FROM controls WHERE id='{id}'"
        ))
    };
    let retired = |id: &str, field: &str| {
        fixture.scalar::<String>(&format!(
            "SELECT COALESCE(CAST(json_extract(detail_json,'{field}') AS TEXT),'null') FROM audit_events
             WHERE event_code='control.transition_proposal.retired' AND entity_id='{id}'"
        ))
    };
    let retired_count = || {
        fixture.scalar::<i64>(
            "SELECT COUNT(*) FROM audit_events WHERE event_code='control.transition_proposal.retired'",
        )
    };
    let refused = |operation: &str, files: &[(&str, &str, &str)], expected: &str| {
        let error = reauthorize_guidance(
            &fixture,
            operation,
            86,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            files,
        )
        .unwrap_err();
        assert!(error.contains(expected), "{operation}: {error}");
        assert_eq!(control("historical"), format!("proposed:{historical}"));
        assert_eq!(control("replaced-manager"), format!("proposed:{replaced}"));
        assert_eq!(retired_count(), 0, "{operation} kept a retirement");
        assert_eq!(guidance_policy(&fixture), policy);
        fixture.assert_scalar::<i64>("SELECT version FROM tasks WHERE id='t'", 86);
    };
    // An unrelated pending control still blocks, and nothing is retired.
    fixture.execute(
        "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
         VALUES('pause','a','pause_now','requested',86,'{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        [],
    );
    refused(
        "with-pause",
        &[building],
        "a control or proposed transition is pending",
    );
    assert_eq!(control("pause"), "requested:{}");
    fixture.execute("UPDATE controls SET state='finished' WHERE id='pause'", []);
    // A proposal that still matches the exact binding keeps blocking.
    let current = proposal(86, None, "g-manager");
    insert("current", 86, "g-manager", &current);
    refused(
        "with-current",
        &[building],
        "a control or proposed transition is pending",
    );
    assert_eq!(control("current"), format!("proposed:{current}"));
    fixture.execute("DELETE FROM controls WHERE id='current'", []);
    // A refusal after the fences rolls the retirement back.
    let other = sha256(b"other");
    refused(
        "bad-hash",
        &[("docs/BUILDING.md", &building_v1, &other)],
        "does not have the approved new content",
    );
    // The exact documentation-only approval now applies.
    let applied = reauthorize_guidance(
        &fixture,
        "apply",
        86,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &[building],
    )
    .unwrap();
    assert_eq!(applied.state, "guidance_reauthorized");
    fixture.assert_scalar::<i64>("SELECT version FROM tasks WHERE id='t'", 87);
    guidance_ready(&fixture).unwrap();
    // Retired with the original payload kept and the binding audited.
    assert_eq!(control("historical"), format!("superseded:{historical}"));
    assert_eq!(
        control("replaced-manager"),
        format!("superseded:{replaced}")
    );
    assert_eq!(control("pause"), "finished:{}");
    assert_eq!(retired_count(), 2);
    assert_eq!(
        retired("historical", "$.mismatched"),
        r#"["task_version","candidate_hash"]"#
    );
    assert_eq!(retired("historical", "$.proposal.expected_version"), "73");
    assert_eq!(retired("historical", "$.proposal.payload_json"), historical);
    assert_eq!(retired("historical", "$.current.task_version"), "86");
    assert_eq!(retired("historical", "$.current.candidate_hash"), "null");
    assert_eq!(
        retired("historical", "$.retired_for"),
        "guidance_reauthorization"
    );
    assert_eq!(
        retired("replaced-manager", "$.mismatched"),
        r#"["manager_generation"]"#
    );
    // Only the approved pin moved; plan, attempt, budgets and reports did not.
    assert_eq!(untouched(), before);
    let mut expected: serde_json::Value = serde_json::from_str(&policy).unwrap();
    expected["files"]["docs/BUILDING.md"] = building_v2.clone().into();
    let mut after: serde_json::Value = serde_json::from_str(&guidance_policy(&fixture)).unwrap();
    after
        .as_object_mut()
        .unwrap()
        .remove("guidance_reauthorizations")
        .unwrap();
    assert_eq!(after, expected);
}

/// An ordinary code-review rejection clears the candidate, so a manager
/// proposal bound to it is retired just as a manual verdict retires it.
#[test]
fn code_review_rejection_retires_proposals_bound_to_the_cleared_candidate() {
    let fixture = Fixture::new("code-review-retires-proposal");
    seed_attempt(&fixture, "code_review");
    fixture.execute(
        "UPDATE trip_config_revisions SET config_json=json_set(config_json,'$.documentation',
         json('{\"no_change_text\":\"No documentation change\"}')) WHERE project_id='p'",
        [],
    );
    fixture.execute(
        "UPDATE attempts SET plan_hash='plan-hash',candidate_hash='old-candidate' WHERE id='a'",
        [],
    );
    seed_session(
        &fixture,
        "a",
        "manager",
        "manager-generation",
        "manager-session",
        "exited",
    );
    seed_session(
        &fixture,
        "a",
        "code_reviewer",
        "reviewer-generation",
        "reviewer-session",
        "exited",
    );
    fixture.execute_batch(
        "UPDATE role_generations SET status='exited';
         INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
           VALUES('manager-setting','t','manager',1,'{}','manager-generation','2026-01-01T00:00:00Z');
         INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
           VALUES('reviewer-setting','t','code_reviewer',1,'{}','reviewer-generation','2026-01-01T00:00:00Z');
         INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,spent)
           VALUES('code-budget','a','code',2,1);
         INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,prompt_hash,handoff_hash,delivery_state,session_id,budget_spent_at,created_at,updated_at)
           VALUES('code-request','a','code','old-candidate','reviewer-generation','prompt','handoff','delivered','reviewer-session','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
           VALUES('code-result','code-report','reviewer-session','reviewer-generation','request_changes','fix the dialog','[]','{\"review_request_id\":\"code-request\",\"review_kind\":\"code\",\"candidate_hash\":\"old-candidate\"}','2026-01-01T00:00:00Z');",
    );
    let assert_one_review_left = || {
        fixture.assert_scalar::<String>(
            "SELECT committed||':'||initial_left FROM trip_review_balances
             WHERE attempt_id='a' AND review_kind='code'",
            "1:1".into(),
        )
    };
    assert_one_review_left();
    let findings = serde_json::json!([
        {"id":"repair-1","priority":1,"body":"Require both tool IDs to close.","code_location":{"path":"src/store.rs","start_line":100}},
        {"id":"repair-2","priority":1,"body":"Preserve the unrelated hard-link alias."},
        {"id":"repair-3","priority":2,"body":"Resume the exact inherited snapshot."},
        {"id":"repair-4","priority":2,"body":"Refuse competing validation reservations."}
    ]);
    fixture.execute(
        "UPDATE role_results SET metadata_json=json_set(metadata_json,'$.findings',json(?1)),
         evidence_json='[\"Source counterexamples; tests pending\"]' WHERE id='code-result'",
        params![findings.to_string()],
    );
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let payload = serde_json::json!({
        "phase":"code_review","evidence":["candidate frozen"],"source_phase":"implementation",
        "plan_hash":"plan-hash","candidate_hash":"old-candidate",
        "role_generation_id":"manager-generation","expected_task_version":version,
    })
    .to_string();
    fixture.execute(
        "INSERT INTO controls(id,attempt_id,role_generation_id,kind,state,expected_version,payload_json,created_at,updated_at)
         VALUES('proposal','a','manager-generation','transition_proposal','proposed',?1,?2,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
        params![version, payload],
    );
    let paths = instance_paths(&fixture);
    fixture.execute_batch(
        "INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
           VALUES('stale-candidate-notice','a','manager-generation',
             'Implementation candidate is frozen. Inspect the evidence and propose phase code_review.',
             'queued','2026-01-01T00:00:00Z');
         INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
           VALUES('human-guidance','a','manager-generation','Keep the smaller scope.',
             'queued','2026-01-01T00:00:00Z');",
    );
    let app = Application::new(
        paths.clone(),
        fixture.store.clone(),
        std::env::current_exe().unwrap(),
    )
    .unwrap();
    let applied = app.coordinator_tick().unwrap();
    assert_eq!(applied["action"], "review_applied", "{applied}");
    assert_eq!(applied["verdict"], "request_changes");
    fixture.assert_scalar::<String>(
        "SELECT state FROM guidance_messages WHERE id='stale-candidate-notice'",
        "cancelled".into(),
    );
    fixture.assert_scalar::<String>(
        "SELECT state FROM guidance_messages WHERE id='human-guidance'",
        "queued".into(),
    );
    fixture.assert_scalar::<String>(
        "SELECT phase||':'||COALESCE(candidate_hash,'cleared') FROM attempts WHERE id='a'",
        "implementation:cleared".into(),
    );
    fixture.assert_scalar::<String>(
        "SELECT state||':'||payload_json FROM controls WHERE id='proposal'",
        format!("superseded:{payload}"),
    );
    fixture.assert_scalar::<i64>("SELECT spent FROM review_budgets WHERE id='code-budget'", 1);
    assert_one_review_left();
    seed_session(
        &fixture,
        "a",
        "implementer",
        "writer-generation",
        "writer-session",
        "exited",
    );
    for (role, generation, session) in [
        (RoleKind::Manager, "manager-generation", "manager-session"),
        (RoleKind::Implementer, "writer-generation", "writer-session"),
    ] {
        let context = RoleContext {
            project_id: "p".into(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            role_generation_id: generation.into(),
            session_id: session.into(),
            credential_id: "synthetic-context".into(),
            transcript_epoch: "epoch".into(),
            role,
            provider: Provider::Codex,
            configuration_revision: 1,
            lane_id: "default".into(),
            permissions: vec!["report_result".into()],
        };
        let result =
            app.role_context_payload(&context).unwrap()["review_feedback"][0]["result"].clone();
        assert_eq!(result["result_id"], "code-result");
        assert_eq!(result["metadata"]["findings"], findings);
        assert_eq!(
            result["evidence"],
            serde_json::json!(["Source counterexamples; tests pending"])
        );
        let accepted_metadata: String =
            fixture.scalar("SELECT metadata_json FROM role_results WHERE id='code-result'");
        let consumed_at: String =
            fixture.scalar("SELECT consumed_at FROM role_results WHERE id='code-result'");
        // Unconsumed or differently bound reports cannot become repair guidance.
        for mutation in [
            "UPDATE role_results SET consumed_at=NULL WHERE id='code-result'",
            "UPDATE role_results SET metadata_json=json_set(metadata_json,'$.candidate_hash','another-candidate') WHERE id='code-result'",
            "UPDATE role_results SET metadata_json=json_set(metadata_json,'$.review_request_id','another-request') WHERE id='code-result'",
            "UPDATE role_results SET metadata_json=json_set(metadata_json,'$.review_kind','final') WHERE id='code-result'",
            "UPDATE role_results SET session_id='manager-session' WHERE id='code-result'",
            "UPDATE role_results SET role_generation_id='manager-generation' WHERE id='code-result'",
            "UPDATE role_results SET outcome='approved' WHERE id='code-result'",
        ] {
            fixture.execute_batch(mutation);
            let feedback = app.role_context_payload(&context).unwrap()["review_feedback"][0].clone();
            assert!(feedback["result"].is_null(), "{mutation}: {feedback}");
            assert_eq!(feedback["feedback"], "fix the dialog");
            fixture.execute("UPDATE role_results SET metadata_json=?1,consumed_at=?2,session_id='reviewer-session',role_generation_id='reviewer-generation',outcome='request_changes' WHERE id='code-result'",params![accepted_metadata,consumed_at]);
        }
    }
    fixture.assert_scalar::<i64>("SELECT spent FROM review_budgets WHERE id='code-budget'", 1);
    drop(app);
    let _ = std::fs::remove_dir_all(paths.socket_dir);
}

#[test]
fn guidance_reauthorization_restores_readiness_once_and_rejects_altered_replay() {
    let (fixture, workspace) = guidance_fixture("guidance-success");
    // A candidate the implementer already reported must survive untouched.
    fixture.execute(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
         VALUES('candidate','candidate','s-writer','g-writer','candidate_ready','Candidate','[]','{}','2026-01-02T00:00:00Z')",
        [],
    );
    let decision = || {
        workflow::state(&fixture.store)
            .unwrap()
            .decisions
            .into_iter()
            .find(|decision| decision.subject.attempt_id.as_deref() == Some("a"))
            .map(|decision| decision.reason_code)
    };
    let preserved = || {
        fixture.scalar::<String>(
            "SELECT (SELECT updated_at||':'||status FROM attempts WHERE id='a')||'|'||
                    (SELECT COALESCE(consumed_at,'unconsumed') FROM role_results WHERE id='candidate')||'|'||
                    COALESCE((SELECT group_concat(review_kind||spent) FROM review_budgets WHERE attempt_id='a'),'')",
        )
    };
    guidance_ready(&fixture).unwrap();
    let settled_decision = decision();
    let settled = preserved();
    let readme_v1 = guidance_pin(&fixture, "README.md");
    let guide_v1 = guidance_pin(&fixture, "docs/GUIDE.md");
    std::fs::write(
        workspace.join("README.md"),
        "# Project\n\nApproved change.\n",
    )
    .unwrap();
    std::fs::write(workspace.join("docs/GUIDE.md"), "Guide, approved change\n").unwrap();
    let readme_v2 = sha256(b"# Project\n\nApproved change.\n");
    let guide_v2 = sha256(b"Guide, approved change\n");
    assert!(guidance_ready(&fixture).is_err());
    assert_eq!(
        decision().as_deref(),
        Some("workflow.attempt_readiness_stale")
    );
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let before = guidance_policy(&fixture);
    let hash = sha256(before.as_bytes());
    let files = [
        ("README.md", readme_v1.as_str(), readme_v2.as_str()),
        ("docs/GUIDE.md", guide_v1.as_str(), guide_v2.as_str()),
    ];
    let applied = reauthorize_guidance(
        &fixture,
        "apply",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &files,
    )
    .unwrap();
    assert_eq!(applied.state, "guidance_reauthorized");
    assert_eq!(applied.version, Some(version + 1));
    fixture.assert_scalar::<i64>("SELECT version FROM tasks WHERE id='t'", version + 1);
    guidance_ready(&fixture).unwrap();
    // Only the two approved pins moved; every other identity is unchanged.
    let mut expected: serde_json::Value = serde_json::from_str(&before).unwrap();
    expected["files"]["README.md"] = readme_v2.clone().into();
    expected["files"]["docs/GUIDE.md"] = guide_v2.clone().into();
    let mut after: serde_json::Value = serde_json::from_str(&guidance_policy(&fixture)).unwrap();
    let history = after
        .as_object_mut()
        .unwrap()
        .remove("guidance_reauthorizations")
        .unwrap();
    assert_eq!(after, expected);
    assert_eq!(history[0]["previous_policy_hash"], hash.as_str());
    assert_eq!(history[0]["files"].as_array().unwrap().len(), 2);
    // The reported candidate, attempt anchor and review accounting are intact,
    // and the attempt is back to the decision it had before the edit.
    assert_eq!(preserved(), settled);
    assert_eq!(decision(), settled_decision);
    fixture.assert_scalar::<i64>(
        &format!(
            "SELECT COUNT(*) FROM audit_events WHERE event_code='attempt.guidance.reauthorized'
               AND actor_kind='human' AND entity_id='a'
               AND json_extract(detail_json,'$.previous_policy_hash')='{hash}'
               AND json_extract(detail_json,'$.plan_hash')='plan-hash'"
        ),
        1,
    );
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM operation_receipts WHERE operation_id='apply'",
        1,
    );
    // Identical replay returns the receipt without applying twice.
    let replay = reauthorize_guidance(
        &fixture,
        "apply",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &files,
    )
    .unwrap();
    assert_eq!(replay.state, "guidance_reauthorized");
    assert_eq!(replay.version, Some(version + 1));
    fixture.assert_scalar::<i64>("SELECT version FROM tasks WHERE id='t'", version + 1);
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM audit_events WHERE event_code='attempt.guidance.reauthorized'",
        1,
    );
    // The same operation ID with an altered payload is rejected.
    let altered = reauthorize_guidance(
        &fixture,
        "apply",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &files[..1],
    )
    .unwrap_err();
    assert!(altered.contains("already used"), "{altered}");
    // The old approval cannot be reused under a new operation.
    assert!(reauthorize_guidance(
        &fixture,
        "reuse",
        version + 1,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &files,
    )
    .is_err());
    // Ordinary readiness stays fail-closed for any later unapproved edit.
    std::fs::write(workspace.join("README.md"), "# Unapproved later edit\n").unwrap();
    assert!(guidance_ready(&fixture).unwrap_err().contains("README.md"));
}

#[test]
fn guidance_reauthorization_accepts_explicit_documentation_ownership_of_the_approved_plan() {
    // The approved plan's actual shape: ownership lists exact paths by
    // category, documentation is keyed by labels, protected entries are
    // narrative. docs/TESTED.md is listed only in another category and
    // docs/PROTECTED.md is also protected; neither is approved guidance.
    let docs = [
        "README.md",
        "docs/WORKFLOWS.md",
        "docs/OPERATIONS.md",
        "docs/PROJECT_SETUP.md",
        "docs/BUILDING.md",
    ];
    let plan = serde_json::json!({
        "ownership":{
            "exact_paths":{
                "dependencies":["frontend/package.json","frontend/deno.lock"],
                "documentation":["README.md","docs/WORKFLOWS.md","docs/OPERATIONS.md",
                    "docs/PROJECT_SETUP.md","docs/BUILDING.md","THIRD_PARTY_NOTICES.md",
                    "docs/PROTECTED.md"],
                "host_coordination":["src/workflow.rs","src/domain.rs"],
                "tests":["tests/contracts.rs","docs/TESTED.md"],
            },
            "flow":"default_single_lane",
            "manager":{"owns":["README and documentation content decisions"]},
            "protected":["Application SQLite and fabricated evidence","Running control host",
                "docs/PROTECTED.md"],
        },
        "documentation":{
            "README_md":"Task focus and action labels.",
            "WORKFLOWS_md":"Exact completion evidence.",
            "OPERATIONS_md":"Waiting versus progress.",
            "PROJECT_SETUP_md":"Setup receipts versus runtime proof.",
            "BUILDING_md":"Evidence separation.",
            "evidence_policy":"Screenshots remain ignored under .local.",
        },
    });
    let mut pinned = docs
        .iter()
        .map(|path| (*path, "Original\n"))
        .collect::<Vec<_>>();
    pinned.extend([
        ("docs/TESTED.md", "Original\n"),
        ("docs/PROTECTED.md", "Original\n"),
        (".agents/trip-explorer/config.json", "{}\n"),
    ]);
    let mut guidance = docs.to_vec();
    guidance.extend(["docs/TESTED.md", "docs/PROTECTED.md"]);
    let (fixture, workspace) =
        guidance_fixture_with("guidance-exact-paths", &pinned, &guidance, plan);
    let original = sha256(b"Original\n");
    let changed = sha256(b"Approved change\n");
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let hash = sha256(guidance_policy(&fixture).as_bytes());
    for path in ["docs/TESTED.md", "docs/PROTECTED.md"] {
        std::fs::write(workspace.join(path), "Approved change\n").unwrap();
        let error = reauthorize_guidance(
            &fixture,
            "refused",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[(path, &original, &changed)],
        )
        .unwrap_err();
        assert!(error.contains("does not explicitly own"), "{path}: {error}");
        std::fs::write(workspace.join(path), "Original\n").unwrap();
    }
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM operation_receipts WHERE operation_id='refused'",
        0,
    );
    // The five approved documentation files are re-pinned together.
    for path in docs {
        std::fs::write(workspace.join(path), "Approved change\n").unwrap();
    }
    assert!(guidance_ready(&fixture).is_err());
    let files = docs
        .iter()
        .map(|path| (*path, original.as_str(), changed.as_str()))
        .collect::<Vec<_>>();
    let applied = reauthorize_guidance(
        &fixture,
        "apply-docs",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &files,
    )
    .unwrap();
    assert_eq!(applied.state, "guidance_reauthorized");
    guidance_ready(&fixture).unwrap();
    for path in docs {
        assert_eq!(guidance_pin(&fixture, path), changed);
    }
    for path in ["docs/TESTED.md", "docs/PROTECTED.md"] {
        assert_eq!(guidance_pin(&fixture, path), original);
    }
}

#[test]
fn guidance_reauthorization_resolves_file_name_documentation_keys_to_unique_exact_owned_paths() {
    // The continuation plan's shape: `exact_owned_paths`, documentation keyed
    // `OPERATIONS_md`, and narrative `protected_paths_and_state`.
    let approved = ["README.md", "docs/OPERATIONS.md", "docs/WORKFLOWS.md"];
    let refused = [
        "docs/UNDOCUMENTED.md",
        "docs/NOT_OWNED.md",
        "docs/PROTECTED.md",
        "docs/BUILDING.md",
        "guides/BUILDING.md",
    ];
    let plan = serde_json::json!({
        "ownership":{
            "exact_owned_paths":["README.md","docs/OPERATIONS.md","docs/WORKFLOWS.md",
                "docs/UNDOCUMENTED.md","docs/PROTECTED.md","docs/BUILDING.md",
                "guides/BUILDING.md","src/trip.rs"],
            "host_semantic_integration_paths":["docs/OPERATIONS.md","docs/NOT_OWNED.md"],
            "protected_paths_and_state":[
                ".agents/trip-explorer and installed workflow/configuration files",
                "docs/PROTECTED.md","Application SQLite and the running control host"],
            "flow":"single writer",
        },
        "documentation":{
            "README_md":"Task focus.","OPERATIONS_md":"Replan recovery.",
            "WORKFLOWS_md":"Final repair.","NOT_OWNED_md":"Mentioned, not owned.",
            "PROTECTED_md":"Owned but protected.","BUILDING_md":"Two owned files share it.",
            "no_other_docs":"No other documentation.","owner":"Manager",
        },
    });
    let all = approved.iter().chain(&refused).copied().collect::<Vec<_>>();
    let pinned = all
        .iter()
        .map(|path| (*path, "Original\n"))
        .collect::<Vec<_>>();
    let (fixture, workspace) =
        guidance_fixture_with("guidance-exact-owned-paths", &pinned, &all, plan);
    let original = sha256(b"Original\n");
    let changed = sha256(b"Approved change\n");
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let policy = guidance_policy(&fixture);
    let hash = sha256(policy.as_bytes());
    for path in refused {
        std::fs::write(workspace.join(path), "Approved change\n").unwrap();
        let error = reauthorize_guidance(
            &fixture,
            "refused",
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[(path, &original, &changed)],
        )
        .unwrap_err();
        assert!(error.contains("does not explicitly own"), "{path}: {error}");
        std::fs::write(workspace.join(path), "Original\n").unwrap();
    }
    assert_eq!(guidance_policy(&fixture), policy);
    fixture.assert_scalar::<i64>(
        "SELECT COUNT(*) FROM operation_receipts WHERE operation_id='refused'",
        0,
    );
    for path in approved {
        std::fs::write(workspace.join(path), "Approved change\n").unwrap();
    }
    assert!(guidance_ready(&fixture).is_err());
    let files = approved
        .iter()
        .map(|path| (*path, original.as_str(), changed.as_str()))
        .collect::<Vec<_>>();
    let applied = reauthorize_guidance(
        &fixture,
        "apply-docs",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &files,
    )
    .unwrap();
    assert_eq!(applied.state, "guidance_reauthorized");
    guidance_ready(&fixture).unwrap();
    for path in approved {
        assert_eq!(guidance_pin(&fixture, path), changed, "{path}");
    }
    for path in refused {
        assert_eq!(guidance_pin(&fixture, path), original, "{path}");
    }
}

#[test]
fn guidance_reauthorization_never_repins_protected_workflow_artifacts() {
    // Each artifact is pinned, configured as guidance, explicitly owned as plan
    // documentation, changed on disk and requested with the exact hashes the
    // server computes. The host still refuses every one.
    let protected = [
        ".agents/trip-explorer/config.json",
        ".agents/trip-explorer/adapters.json",
        ".agents/trip-explorer/manifest.json",
        ".agents/trip-explorer/base/0.9.0/workflow.md",
        ".agents/trip-explorer/agentpane-overlay.md",
        ".agents/skills/trip-explorer-workflow/SKILL.md",
        ".claude/skills/trip-explorer-workflow/SKILL.md",
        ".codex/config.toml",
        "AGENTS.md",
        ".AGENTS/trip-explorer/preflight.json",
    ];
    let docs = ["README.md", "docs/WORKFLOWS.md"];
    let mut owned = docs.to_vec();
    owned.extend(protected);
    let plan = serde_json::json!({
        "ownership":{"exact_paths":{"documentation":owned},"flow":"default_single_lane",
            "protected":["Running control host"]},
        "documentation":{"README_md":"Task focus.","WORKFLOWS_md":"Workflow wording."},
    });
    let pinned = owned
        .iter()
        .map(|path| (*path, "Original\n"))
        .collect::<Vec<_>>();
    let (fixture, workspace) =
        guidance_fixture_with("guidance-protected-artifacts", &pinned, &owned, plan);
    let original = sha256(b"Original\n");
    let changed = sha256(b"Approved change\n");
    let version: i64 = fixture.scalar("SELECT version FROM tasks WHERE id='t'");
    let policy = guidance_policy(&fixture);
    let hash = sha256(policy.as_bytes());
    let receipts = || {
        fixture.scalar::<i64>(
            "SELECT COUNT(*) FROM operation_receipts WHERE operation_id LIKE 'protected-%'",
        )
    };
    let audits = || {
        fixture.scalar::<i64>(
            "SELECT COUNT(*) FROM audit_events WHERE event_code IN
               ('attempt.guidance.reauthorized','human.command.applied')",
        )
    };
    let audits_before = audits();
    for (index, path) in protected.iter().enumerate() {
        std::fs::write(workspace.join(path), "Approved change\n").unwrap();
        // The request carries exactly the hashes the server recomputes.
        assert_eq!(
            sha256(&std::fs::read(workspace.join(path)).unwrap()),
            changed
        );
        let error = reauthorize_guidance(
            &fixture,
            &format!("protected-{index}"),
            version,
            "plan-hash",
            GUIDANCE_CONFIG_REVISION,
            &hash,
            &[(path, &original, &changed)],
        )
        .unwrap_err();
        assert!(
            error.contains("protected workflow artifact"),
            "{path}: {error}"
        );
        std::fs::write(workspace.join(path), "Original\n").unwrap();
    }
    // A mixed request is refused as a whole.
    for path in docs {
        std::fs::write(workspace.join(path), "Approved change\n").unwrap();
    }
    std::fs::write(workspace.join("AGENTS.md"), "Approved change\n").unwrap();
    let error = reauthorize_guidance(
        &fixture,
        "protected-mixed",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &[
            ("README.md", &original, &changed),
            ("AGENTS.md", &original, &changed),
        ],
    )
    .unwrap_err();
    assert!(error.contains("protected workflow artifact"), "{error}");
    std::fs::write(workspace.join("AGENTS.md"), "Original\n").unwrap();
    assert_eq!(guidance_policy(&fixture), policy);
    fixture.assert_scalar::<i64>("SELECT version FROM tasks WHERE id='t'", version);
    assert_eq!(receipts(), 0);
    assert_eq!(audits(), audits_before);
    // Ordinary approved Markdown documentation stays eligible.
    reauthorize_guidance(
        &fixture,
        "docs",
        version,
        "plan-hash",
        GUIDANCE_CONFIG_REVISION,
        &hash,
        &[
            ("README.md", &original, &changed),
            ("docs/WORKFLOWS.md", &original, &changed),
        ],
    )
    .unwrap();
    guidance_ready(&fixture).unwrap();
    for path in protected {
        assert_eq!(guidance_pin(&fixture, path), original, "{path}");
    }
}
