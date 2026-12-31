use crate::delivery::target::gate::Step;
use crate::operations::Application;
use crate::workflow::target_admission::Proof;
use crate::workflow::task_access::{LocalResult, Refusal};
use crate::workspace::{admission::Inspected, branch};
use anyhow::{ensure, Context, Result};
use chrono::Utc;
use rusqlite::TransactionBehavior;

pub(super) fn decide_one(app: &Application) -> Result<Option<serde_json::Value>> {
    let Some(result) = LocalResult::next(&*app.store.lock()?)? else {
        return Ok(None);
    };
    let refusal = match accept(app, &result) {
        Ok(operation) => {
            return Ok(Some(serde_json::json!({
                "action":"local_result_accepted",
                "task_id":result.task,
                "attempt_id":result.attempt,
                "operation_id":operation,
            })))
        }
        Err(error) => Refusal::from_error(error)?,
    };
    let mut db = app.store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let declined = result.decline(&tx, refusal, &Utc::now().to_rfc3339())?;
    tx.commit()?;
    Ok(declined.then(|| {
        serde_json::json!({
            "action":"local_result_declined",
            "task_id":result.task,
            "attempt_id":result.attempt,
            "reason":refusal,
            "message":refusal.to_string(),
        })
    }))
}

fn accept(app: &Application, result: &LocalResult) -> Result<String> {
    let attempt = result.attempt.as_str();
    let mut connection = app.store.admission_connection()?;
    let read = connection.transaction()?;
    result.inspect(&read, &app.store)?;
    crate::trip::require_attempt_ready_state(&read, attempt, None).context(Refusal::Setup)?;
    crate::trip::verify_policy_files(&read, attempt).context(Refusal::Setup)?;
    crate::delivery::round::live(&app.store, attempt).context(Refusal::Files)?;
    ensure!(
        app.reviews
            .verify(&result.snapshot)
            .context(Refusal::Files)?,
        Refusal::Files
    );
    let target = Proof::read(&app.store, attempt, Step::Accept).context(Refusal::Target)?;
    let workspace = Inspected::read(&read, attempt).context(Refusal::Workspace)?;
    let owner = branch::prepare_acceptance(&read, attempt)
        .context(Refusal::Workspace)?
        .ok_or(Refusal::Workspace)?;
    read.commit()?;

    let tx = workspace
        .write(&mut connection)
        .context(Refusal::Workspace)?;
    result.recheck(&tx, &app.store)?;
    crate::trip::require_attempt_ready_state(&tx, attempt, None).context(Refusal::Setup)?;
    target
        .recheck(&tx, attempt, Step::Accept)
        .context(Refusal::Target)?;
    let operation = result.accept(&tx, owner, &Utc::now().to_rfc3339())?;
    tx.commit()?;
    Ok(operation)
}
