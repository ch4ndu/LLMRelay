use super::*;
use crate::scheduler::Scheduler;
use target::wire::{COMMAND, QUERY};

fn read(app: &Application, scope: &Value, id: &Value) -> Result<Value> {
    request(
        app,
        QUERY,
        json!({"kind":"target_review","target":scope,"lookup_id":id}),
    )
}

fn command(view: &Value, decision: Value) -> Value {
    let report = &view["report"];
    assert!(
        report["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["action"] == decision["action"] && item["blocked"].is_null()),
        "{decision} in {view}"
    );
    json!({"kind":"target_review","operation_id":Uuid::new_v4().to_string(),
        "target":report["target"],"authorization":view["authorization"],
        "proposal_id":report["proposal_id"],"decision":decision})
}

fn decide(app: &Application, view: &Value, decision: Value) -> Result<Value> {
    let command = command(view, decision);
    let result = request(app, COMMAND, command.clone())?;
    assert_eq!(result["receipt"]["request"], command);
    assert_eq!(result["receipt"]["state"], "applied", "{result}");
    Ok(result)
}

fn approve(app: &Application, view: &Value) -> Result<Value> {
    let evidence = &view["report"]["evidence"];
    assert_eq!(evidence["outcome"], "passed", "{view}");
    decide(
        app,
        view,
        json!({"action":"approve","manual":false,"verification_id":evidence["verification_id"]}),
    )
}

pub(super) fn unchanged_publication(
    app: &Application,
    source: &Path,
    target: &Value,
    head: &str,
) -> Result<()> {
    let preview = || {
        request(
            app,
            "/api/delivery/preview",
            json!({"target":target,"title":"Reviewed change",
                "body":"Ready for review","method":null,"live":true}),
        )
    };
    let mobile = || {
        service::preview(
            app,
            serde_json::from_value(target.clone())?,
            service::Capability::Publish,
            &Guard::new(app, true),
        )
    };
    let before = preview()?;
    assert_eq!(before["actions"], json!(["create"]));
    assert_eq!(before["methods"], json!(["merge"]));
    assert_eq!(mobile()?.action(), service::Action::Push);
    let version: i64 =
        app.store
            .lock()?
            .query_row("SELECT version FROM tasks WHERE id='task'", [], |r| {
                r.get(0)
            })?;
    let scope = json!({"project_id":"project","task_id":"task",
        "attempt_id":"attempt","task_version":version});
    let compare = |live: bool| {
        let view = read(app, &scope, &Value::Null)?;
        decide(app, &view, json!({"action":"compare","live":live}))
    };
    let local = compare(false)?;
    assert_eq!(local["report"]["comparison"]["target_changes"], json!([]));
    let ordinary = || -> Result<()> {
        let after = preview()?;
        assert_eq!(after["actions"], before["actions"]);
        assert_eq!(after["methods"], before["methods"]);
        assert_eq!(mobile()?.action(), service::Action::Push);
        Ok(())
    };
    ordinary()?;
    decide(app, &local, json!({"action":"hold"}))?;
    let live = compare(true)?;
    let mut release = command(&live, json!({"action":"release_hold"}));
    release["authorization"] = local["authorization"].clone();
    assert!(request(app, COMMAND, release).is_err());
    assert_eq!(preview()?["state"], "blocked");
    assert!(mobile().is_err());
    let checked = decide(app, &live, json!({"action":"verify"}))?;
    approve(app, &checked)?;
    ordinary()?;

    let base = git(source, &["rev-parse", "refs/heads/main"])?;
    git(source, &["update-ref", "refs/heads/main", head, &base])?;
    git(source, &["update-ref", "refs/heads/main", &base, head])?;
    assert_eq!(preview()?["state"], "blocked");
    compare(false)?;
    ordinary()
}

pub(super) fn approve_combination(
    app: &Application,
    base: &str,
    head: &str,
    live: bool,
) -> Result<Value> {
    let version: i64 =
        app.store
            .lock()?
            .query_row("SELECT version FROM tasks WHERE id='task'", [], |r| {
                r.get(0)
            })?;
    let scope = json!({"project_id":"project","task_id":"task",
        "attempt_id":"attempt","task_version":version});
    let initial = read(app, &scope, &Value::Null)?;
    let compared = decide(app, &initial, json!({"action":"compare","live":live}))?;
    let report = &compared["report"];
    let point = &report["checkpoint"];
    assert_eq!(point["target"]["local"], base);
    assert_eq!(point["target"]["branch"], "main");
    assert_eq!(point["method"], "squash");
    if live {
        assert_eq!(point["target"]["remote"]["head"], "absent");
    } else {
        assert!(point["target"]["remote"].is_null());
    }
    assert_eq!(point["source"]["head"], head);
    assert_eq!(point["source"]["task_version"], version);
    for changes in ["target_changes", "task_changes"] {
        assert_eq!(report["comparison"][changes][0]["path"], "answer.txt");
    }
    assert_eq!(point["checks"][0]["id"], "check");
    assert_eq!(report["commands"][0]["executable"], "/bin/sh");
    assert_eq!(report["commands"][0]["arguments"], json!(["./verify.sh"]));
    let checked = decide(app, &compared, json!({"action":"verify"}))?;
    let approved = approve(app, &checked)?;
    let id = &approved["receipt"]["request"]["operation_id"];
    let saved = read(app, &scope, id)?;
    assert_eq!(saved["receipt"], approved["receipt"]);
    assert_eq!(saved["report"]["checkpoint"], *point);
    assert_eq!(saved["report"]["approval_id"], *id);
    Ok(saved)
}

fn accept_moving_target(
    app: &Application,
    source: &Path,
    head: &str,
    seal: &Value,
) -> Result<String> {
    app.execute_human_command(&HumanCommand::AddTaskComment {
        operation_id: Uuid::new_v4().to_string(),
        task_id: "task".into(),
        body: "Keep both edits".into(),
    })?;
    let sql = "SELECT version FROM tasks WHERE id='task'";
    let version: i64 = app.store.lock()?.query_row(sql, [], |r| r.get(0))?;
    let scope = json!({"project_id":"project","task_id":"task",
        "attempt_id":"attempt","task_version":version});
    let initial = read(app, &scope, &Value::Null)?;
    let compared = decide(app, &initial, json!({"action":"compare","live":false}))?;
    let checked = decide(app, &compared, json!({"action":"verify"}))?;
    let verified = &checked["report"]["evidence"]["verification_id"];
    let approval = json!({"action":"approve","manual":false,"verification_id":verified});
    let answer = fs::read_to_string(source.join("answer.txt"))?.replace("before", "after");
    let first = edit_answer(source, &answer, "Update the independent section")?;
    let refused = request(app, COMMAND, command(&checked, approval))?;
    assert_eq!(refused["receipt"]["state"], "refused", "{refused}");
    assert!(refused["report"]["approval_id"].is_null());
    let approved = approve_combination(app, &first, head, false)?;
    let report = &approved["report"];
    assert_eq!(
        report["checkpoint"]["source"]["accepted_snapshot_id"],
        *seal
    );
    assert_eq!(
        report["checkpoint"]["source"]["prior_hold"],
        "needs_human_review"
    );
    target::successor::tests::check_review_source(
        app,
        serde_json::from_value(report["target"].clone())?,
    )?;
    assert_eq!(report["replay_options"], json!([]));
    let actions = report["actions"].as_array().unwrap();
    assert!(actions
        .iter()
        .any(|item| item["action"] == "link" && item["blocked"] == "review_setup"));
    for action in ["inspect_integration", "record_integration"] {
        assert!(
            !actions.iter().any(|item| item["action"] == action),
            "{report}"
        );
    }
    let accept = || HumanCommand::HumanReview {
        operation_id: Uuid::new_v4().to_string(),
        task_id: "task".into(),
        attempt_id: "attempt".into(),
        expected_version: version,
        decision: "accept".into(),
        feedback: String::new(),
        carry_plan_approval: false,
    };
    let updated = answer.replace("after", "revised");
    let parent = edit_answer(source, &updated, "Edit a separate paragraph")?;
    let error = app.execute_human_command(&accept()).unwrap_err();
    assert!(target::gate::held(&error), "{error:#}");
    let current = approve_combination(app, &parent, head, false)?;
    assert_ne!(
        current["report"]["evidence"]["verification_id"],
        report["evidence"]["verification_id"]
    );
    let stale = command(&current, json!({"action":"hold"}));
    let result = app.execute_human_command(&accept())?;
    assert_eq!(result.state, "accepted");
    assert_eq!(result.version, Some(version + 1));
    assert!(request(app, COMMAND, stale).is_err());
    Ok(updated)
}

pub(super) fn local_squash(app: Application, source: &Path, head: &str) -> Result<()> {
    let (_, accepted) = prepare_review(&app, true)?;
    app.store.lock()?.execute_batch(
        "UPDATE tasks SET lifecycle='awaiting_review',attention='needs_human_review' WHERE id='task';
         INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
           VALUES('dependent','project','Dependent','backlog','now','now');
         INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at)
           VALUES('dependent','task','now');",
    )?;
    prove_exit(&app)?;
    let updated = accept_moving_target(&app, source, head, &accepted["snapshot_id"])?;
    let parent = workspace::head(source)?;
    let approved = approve_combination(&app, &parent, head, false)?;
    let point = &approved["report"]["checkpoint"];
    assert!(point["source"]["prior_hold"].is_null());
    assert_eq!(point["source"]["candidate_hash"], accepted["manifest_hash"]);
    assert_eq!(
        point["source"]["accepted_snapshot_id"],
        accepted["snapshot_id"]
    );
    let stale = command(&approved, json!({"action":"inspect_integration"}));
    let held = decide(&app, &approved, json!({"action":"hold"}))?;
    assert_eq!(held["report"]["stage"], "held");
    assert!(held["report"]["approval_id"].is_null());
    assert!(request(&app, COMMAND, stale).is_err());
    let approved = approve(&app, &held)?;

    git(
        source,
        &[
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--squash",
            "--no-commit",
            head,
        ],
    )?;
    commit(source, "Confirm reviewed changes")?;
    let squash = workspace::head(source)?;
    let expected = updated.replace("original", "task");
    assert_eq!(fs::read_to_string(source.join("answer.txt"))?, expected);
    assert_eq!(git(source, &["log", "-1", "--format=%P"])?, parent);
    assert_eq!(
        point["combined_tree"],
        git(source, &["rev-parse", "HEAD^{tree}"])?
    );
    let inspected = decide(&app, &approved, json!({"action":"inspect_integration"}))?;
    let proof = &inspected["report"]["inspection"];
    assert_eq!(proof["recorded"], false);
    assert_eq!(
        proof["operation_id"],
        inspected["receipt"]["request"]["operation_id"]
    );
    assert_eq!(proof["commit"], squash);
    assert_eq!(proof["first_parent"], parent);
    assert_eq!(proof["tree"], point["combined_tree"]);
    let repo = workspace::inspect_for_registration(source)?;
    assert_eq!(
        point["target"]["registration"],
        json_hash(&(&repo.identity, workspace::checkout_identity(&repo)?))?
    );
    let paths = app.paths.clone();
    drop(app);
    let store = Store::open(&paths.database)?;
    let app = Application::new(paths.clone(), store, std::env::current_exe()?)?;
    let saved = read(&app, &approved["report"]["target"], &proof["operation_id"])?;
    assert_eq!(saved, inspected);
    let recorded = record(&app, &repo, &saved)?;
    drop(app);
    let reopened = Application::new(
        paths.clone(),
        Store::open(&paths.database)?,
        std::env::current_exe()?,
    )?;
    replay(&reopened, &recorded)?;
    check_effects(&reopened, source, &recorded["report"], &expected)
}

fn check_effects(app: &Application, source: &Path, report: &Value, expected: &str) -> Result<()> {
    let db = app.store.admission_connection()?;
    let scope = &report["target"];
    let cleanup = || {
        workspace::cleanup::preview(
            app,
            workspace::cleanup::Query {
                task_id: "task".into(),
                expected_version: scope["task_version"].as_i64().unwrap(),
            },
        )
    };
    let later = expected.replace("revised", "later");
    let advanced = edit_answer(source, &later, "Edit a separate paragraph")?;
    let repo = workspace::inspect_for_registration(source)?;
    assert_eq!(read(app, scope, &Value::Null)?["report"], *report);
    Scheduler::validate_dependencies(&db, "dependent", &repo, &advanced, false)?;
    let available = cleanup()?;
    assert_eq!(available["actions"], json!(["delete"]), "{available}");
    edit_answer(
        source,
        &later.replace("task", "original"),
        "Restore the original lines",
    )?;
    let repo = workspace::inspect_for_registration(source)?;
    assert_eq!(read(app, scope, &Value::Null)?["report"], *report);
    // Even a selected base that still includes the squash needs current effects.
    let squash = report["inspection"]["commit"].as_str().unwrap();
    let error =
        Scheduler::validate_dependencies(&db, "dependent", &repo, squash, false).unwrap_err();
    assert!(error.to_string().contains("reverted"), "{error:#}");
    let held = cleanup()?;
    assert_eq!(held["state"], "cleanup_held", "{held}");
    assert_eq!(held["actions"], json!([]));
    assert!(held["review_key"].is_null());
    assert!(
        held["reason"].as_str().unwrap().contains("reverted"),
        "{held}"
    );
    Ok(())
}

fn record(app: &Application, repo: &RepositoryInfo, inspected: &Value) -> Result<Value> {
    let db = app.store.admission_connection()?;
    let proof = &inspected["report"]["inspection"];
    assert_eq!(claim_state(&db)?, "running");
    let sql = "SELECT json_group_array(json_array(task_id,body)) FROM task_comments";
    let comments: String = db.query_row(sql, [], |r| r.get(0))?;
    assert_eq!(comments, r#"[["task","Keep both edits"]]"#);
    let error =
        Scheduler::validate_dependencies(&db, "dependent", repo, &repo.head, false).unwrap_err();
    assert!(
        error.to_string().contains("Record local integration"),
        "{error:#}"
    );
    let recorded = decide(
        app,
        inspected,
        json!({"action":"record_integration","inspection_id":proof["operation_id"]}),
    )?;
    assert_eq!(claim_state(&db)?, "complete");
    let report = &recorded["report"];
    let snapshot = report["checkpoint"]["source"]["accepted_snapshot_id"]
        .as_str()
        .unwrap();
    assert!(dependencies::recorded(&db, snapshot)?);
    assert!(!dependencies::remote_recorded(&db, snapshot)?);
    assert!(journal::entries(&app.paths)?.is_empty());
    let runs: i64 = db.query_row("SELECT count(*) FROM check_runs", [], |r| r.get(0))?;
    assert_eq!(runs, 1);
    let summary = &summaries(&db)?[0];
    assert_eq!(summary["state"], "local");
    assert!(summary["reason"].as_str().unwrap().contains(&repo.head));
    assert!(summary["operation_id"].is_null());
    assert_eq!(report["stage"], "success");
    assert_eq!(report["actions"], json!([]));
    let mut saved = proof.clone();
    saved["recorded"] = json!(true);
    assert_eq!(report["inspection"], saved);
    for key in [
        "target",
        "checkpoint",
        "proposal_id",
        "approval_id",
        "comparison",
        "evidence",
    ] {
        assert_eq!(report[key], inspected["report"][key]);
    }
    Scheduler::validate_dependencies(&db, "dependent", repo, &repo.head, false)?;
    Ok(recorded)
}

fn replay(app: &Application, recorded: &Value) -> Result<()> {
    let original = &recorded["receipt"]["request"];
    let id = &original["operation_id"];
    let scope = &original["target"];
    let revision = app.store.state_revision()?;
    assert_eq!(request(app, COMMAND, original.clone())?, *recorded);
    assert_eq!(read(app, scope, id)?, *recorded);
    let mut duplicate = original.clone();
    duplicate["operation_id"] = json!(Uuid::new_v4().to_string());
    assert!(request(app, COMMAND, duplicate).is_err());
    assert_eq!(app.store.state_revision()?, revision);
    assert_eq!(claim_state(&*app.store.lock()?)?, "complete");
    let mut wrong = scope.clone();
    wrong["attempt_id"] = json!("other");
    assert!(read(app, &wrong, id).is_err());
    Ok(())
}
