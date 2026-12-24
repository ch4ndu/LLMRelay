use super::access::{failure, Feature, Scope};
use super::companion::{Call, Input, Key, Target};
use super::receipts::{self, Intent, Outcome};
use super::transport::{Failure, Request};
use crate::domain::{HumanCommand, OperationResult};
use crate::operations::Application;
use crate::server::web_operation_tests::server_test_application;
use crate::workflow::{self, mobile::Marker};
use anyhow::Result;
use rusqlite::params;
use serde_json::{json, Value};
use uuid::Uuid;

pub(super) fn intent(scope: &Scope, feature: Feature, target: Target) -> Result<Intent> {
    let key = Key {
        operation: Uuid::new_v4(),
        project: "project".into(),
        target,
        feature,
    };
    Intent::new(scope, &key, 1, 1, crate::store::json_hash(&key)?)
}

pub(super) fn call<'a>(app: &'a Application, scope: &'a Scope, intent: &'a Intent) -> Call<'a> {
    Call {
        app,
        scope,
        project: &intent.key.project,
        target: &intent.key.target,
        feature: intent.key.feature,
        intent: Some(intent),
        check_peer: &|| Ok(()),
    }
}

#[test]
fn companion_status_requires_exact_key_and_separate_grant() -> Result<()> {
    let examples: Value =
        serde_json::from_str(include_str!("../../contracts/mobile/v1/examples.json"))?;
    let mut sample = examples["companionStatus"].clone();
    let request: Request<Input> = serde_json::from_value(sample.clone())?;
    assert_eq!(serde_json::to_value(&request.input)?, sample["input"]);
    sample["input"]["key"]["command"] = json!("unexpected");
    assert!(serde_json::from_value::<Request<Input>>(sample).is_err());
    let (root, app, ..) = server_test_application();
    let scope = super::tests::scope();
    assert_eq!(
        failure(super::companion::dispatch(&app, &scope, &|| Ok(()), request.input).unwrap_err()),
        Failure::Unauthorized
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn project_write_is_atomic_versioned_and_grant_bound() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = super::tests::scope();
    scope.config.features.push(Feature::Control);
    let write = intent(&scope, Feature::Control, Target::Project {})?;
    let apply = |intent: &Intent| {
        call(&app, &scope, intent).command(
            HumanCommand::SetQueuePaused {
                operation_id: intent.id.clone(),
                project_id: "project".into(),
                expected_version: 1,
                paused: false,
            },
            |_| Ok(Marker::Checked),
        )
    };
    assert_eq!(apply(&write)?["state"], "APPLIED");
    assert_eq!(write.existing(&app, &scope)?.unwrap()["entity"], "project");
    let mut changed = write.clone();
    changed.hash = "changed".into();
    assert_eq!(
        failure(changed.existing(&app, &scope).unwrap_err()),
        Failure::Conflict
    );
    assert_eq!(
        failure(apply(&intent(&scope, Feature::Control, Target::Project {})?).unwrap_err()),
        Failure::Replaced
    );
    let mut other = super::tests::scope();
    other.config.features.push(Feature::Control);
    assert_eq!(
        receipts::status(&app, &other, &write.key, None)?["state"],
        "UNCERTAIN"
    );
    *scope.active.write().unwrap() = false;
    assert_eq!(
        failure(write.existing(&app, &scope).unwrap_err()),
        Failure::Revoked
    );
    assert_eq!(
        app.store.lock()?.query_row(
            "SELECT version FROM projects WHERE id='project'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn pending_worker_blocks_quiescence_and_revocation_prevents_handoff() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = super::tests::scope();
    scope.config.features.push(Feature::Chat);
    let write = intent(&scope, Feature::Chat, Target::Project {})?;
    let (send, receive) = std::sync::mpsc::channel();
    let (ready, started) = std::sync::mpsc::channel();
    let queued = call(&app, &scope, &write).enqueue(
        |_| Ok(json!({})),
        move |job| {
            ready.send(())?;
            receive.recv()?;
            match job.handoff(|_| Ok(())) {
                Err(error) if error.downcast_ref::<Failure>() == Some(&Failure::Revoked) => {
                    Ok(Outcome::Refused)
                }
                _ => Ok(Outcome::Applied),
            }
        },
    )?;
    assert_eq!(queued["state"], "PENDING");
    started.recv()?;
    assert_eq!(app.mobile.jobs.count()?, 1);
    assert_eq!(write.existing(&app, &scope)?.unwrap()["state"], "PENDING");
    *scope.active.write().unwrap() = false;
    send.send(())?;
    app.mobile.jobs.wait()?;
    assert_eq!(app.mobile.jobs.count()?, 0);
    let state: String = app.store.lock()?.query_row(
        "SELECT json_extract(result_json,'$.state')
        FROM operation_receipts WHERE operation_id=?1",
        [&write.id],
        |r| r.get(0),
    )?;
    assert_eq!(state, "mobile_refused");
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn failed_mobile_start_spends_the_request_without_automatic_retry() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = super::tests::scope();
    scope.config.features.push(Feature::Start);
    let write = intent(
        &scope,
        Feature::Start,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let mut result = OperationResult {
        operation_id: write.id.clone(),
        entity_kind: "task".into(),
        entity_id: "task".into(),
        version: Some(2),
        state: "start_requested".into(),
        detail: json!({"start_id":write.id}),
    };
    write.bind(
        &mut result,
        serde_json::to_value(Marker::Start {
            scope_hash: "reviewed".into(),
        })?,
    )?;
    {
        let db = app.store.lock()?;
        workflow::record_workspace_dispatch_intent(
            &db,
            "attempt",
            workflow::WorkspaceDispatchIntent::Automatic,
            &write.id,
            "2026-01-01T00:00:00Z",
        )?;
        db.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
            VALUES(?1,?2,?3,?4,?5,'2026-01-01T00:00:00Z')",
            params![write.id,write.actor,receipts::KIND,write.hash,serde_json::to_string(&result)?])?;
    }
    let plan = crate::scheduler::DispatchPlan {
        task_id: "task".into(),
        attempt_id: "attempt".into(),
        project_id: "project".into(),
        repository_identity: "fixture".into(),
        repository_path: root.clone(),
        base_revision: "base".into(),
        workspace_id: "workspace".into(),
        workspace_path: root.clone(),
        state: "reserved".into(),
        single_step: false,
    };
    assert_eq!(
        app.scheduler
            .release_claim(&plan, "workspace failed")
            .unwrap_err()
            .to_string(),
        "workspace failed"
    );
    let spent: bool = app.store.lock()?.query_row("SELECT lifecycle='backlog' AND attention='blocked'
        AND ready_at IS NULL AND NOT EXISTS(SELECT 1 FROM task_start_requests WHERE task_id=tasks.id)
        FROM tasks WHERE id='task'", [], |r| r.get(0))?;
    assert!(spent);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn feedback_marker_and_comment_share_the_commit_fence() -> Result<()> {
    use crate::workflow::mobile::Side;
    let (root, app, ..) = server_test_application();
    let mut scope = super::tests::scope();
    scope
        .config
        .features
        .extend([Feature::Review, Feature::Feedback]);
    let write = intent(
        &scope,
        Feature::Feedback,
        Target::Task {
            task: "task".into(),
        },
    )?;
    let command = || HumanCommand::AddTaskComment {
        task_id: "task".into(),
        operation_id: write.id.clone(),
        body: "Review line 3".into(),
    };
    let marker = || Marker::Feedback {
        attempt: "attempt".into(),
        publication: "publication".into(),
        snapshot: "snapshot".into(),
        revision: "revision".into(),
        file: "file".into(),
        hunk: "hunk".into(),
        side: Side::New,
        first: 3,
        last: 3,
    };
    let expired = std::cell::Cell::new(false);
    let check_peer = || {
        anyhow::ensure!(!expired.get(), Failure::Blocked);
        Ok(())
    };
    let mut request = call(&app, &scope, &write);
    request.check_peer = &check_peer;
    assert_eq!(
        failure(
            request
                .command(command(), |_| {
                    expired.set(true);
                    Ok(marker())
                })
                .unwrap_err()
        ),
        Failure::Blocked
    );
    assert!(write.existing(&app, &scope)?.is_none());
    expired.set(false);
    assert_eq!(
        request.command(command(), |_| Ok(marker()))?["state"],
        "APPLIED"
    );
    let linked: i64 = app.store.lock()?.query_row(
        "SELECT count(*) FROM task_comments c JOIN audit_events e ON e.entity_id=c.id
         JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.result_json=e.detail_json
         WHERE r.operation_id=?1 AND json_extract(e.detail_json,'$.detail.mobile.marker.publication')='publication'
         AND (SELECT count(*) FROM task_comments WHERE task_id='task')=1",
        [&write.id], |r| r.get(0))?;
    assert_eq!(linked, 1);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn failed_worker_creation_refuses_the_original_operation() -> Result<()> {
    let (root, app, ..) = server_test_application();
    let mut scope = super::tests::scope();
    scope.config.features.push(Feature::Chat);
    let write = intent(&scope, Feature::Chat, Target::Project {})?;
    let result = call(&app, &scope, &write).enqueue_with(
        |_| Ok(json!({})),
        |_| panic!("worker must not run"),
        |_| Err(std::io::Error::other("thread unavailable")),
    )?;
    assert_eq!(result["state"], "REFUSED");
    assert_eq!(write.existing(&app, &scope)?, Some(result));
    assert_eq!(app.mobile.jobs.count()?, 0);
    app.store.lock()?.execute_batch(
        "CREATE TEMP TRIGGER reject_finish BEFORE UPDATE ON operation_receipts
         BEGIN SELECT RAISE(ABORT,'receipt unavailable'); END;",
    )?;
    let next = intent(&scope, Feature::Chat, Target::Project {})?;
    let error = call(&app, &scope, &next)
        .enqueue_with(
            |_| Ok(json!({})),
            |_| panic!("worker must not run"),
            |_| Err(std::io::Error::other("thread unavailable")),
        )
        .unwrap_err();
    assert_eq!(failure(error), Failure::Unknown);
    assert_eq!(next.existing(&app, &scope)?.unwrap()["state"], "UNCERTAIN");
    std::fs::remove_dir_all(root)?;
    Ok(())
}
