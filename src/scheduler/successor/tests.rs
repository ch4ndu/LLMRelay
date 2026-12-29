use super::*;
use crate::scheduler::{
    record_workspace_reservation_recovery, reserve_workspace_recovery_operation,
    retain_workspace_recovery,
};

#[test]
fn only_the_current_workspace_retry_can_recheck_github() -> Result<()> {
    let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
    let store = &app.store;
    store.lock()?.execute_batch(
        "INSERT INTO workspaces VALUES('w','attempt','server-boundary-project','/w','base','base',
             '{}','reserved','now','now');
         INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
             VALUES('c','task','attempt','server-boundary-project','reserved','now','now')",
    )?;
    record_workspace_reservation_recovery(
        store,
        "attempt",
        "w",
        &RemoteRequired.to_string(),
        serde_json::json!({"stage":"replacement_remote"}),
    )?;
    let reader = store.independent_reader()?;
    let db = reader.lock()?;
    let version = db.query_row("SELECT version FROM tasks WHERE id='task'", [], |r| {
        r.get(0)
    })?;
    let reserve = |id: &str, action: &str| {
        reserve_workspace_recovery_operation(
            store, id, action, "request", "task", "attempt", "w", version,
        )
    };
    let retry = "retry_workspace_reservation";
    let tuple = reserve("first", retry)?.unwrap();
    current_retry(&db, &tuple, "first")?;
    assert!(reserve("first", retry)?.is_none());
    assert_eq!(reserve("second", retry)?.as_ref(), Some(&tuple));
    assert!(current_retry(&db, &tuple, "first").is_err());
    let stale = retain_workspace_recovery(
        store,
        "first",
        "request",
        &tuple,
        "Read stopped",
        serde_json::json!({}),
    )?;
    assert_eq!(stale.state, "workspace_recovery_stale");
    current_retry(&db, &tuple, "second")?;
    assert!(reserve("cancel", "cancel_workspace_reservation")?.is_some());
    assert!(current_retry(&db, &tuple, "second").is_err());
    assert!(current_retry(&db, &tuple, "cancel").is_err());
    drop(db);
    drop(reader);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
