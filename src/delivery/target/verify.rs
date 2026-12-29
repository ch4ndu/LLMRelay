use super::model::{CheckOutcome, Checkpoint, SelectedCheck, Source, Verification};
use super::{history, wire, OperationState};
use crate::{
    checks::{combined::Files, CheckSpec, SelectedCommand},
    delivery::runners,
    scheduler::run_controls::checks_held,
    store::json_hash,
    workspace::setup,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use serde::Serialize;
use std::{cell::Cell, path::Path, process::Command, time::Duration};

#[cfg(test)]
mod tests;

#[derive(Serialize)]
struct Definition {
    id: String,
    kind: String,
    executable: Option<String>,
    arguments: Option<String>,
    shell: Option<String>,
    cwd: String,
    timeout: i64,
    inputs: String,
    policy: String,
    selection: Option<String>,
}

struct Suite {
    hash: String,
    revision: i64,
    definitions: Vec<Definition>,
}

fn suite(db: &Connection, source: &Source) -> Result<Suite> {
    let attempt = &source.attempt_id;
    ensure!(
        !setup::has_private_files(db, attempt)?,
        "Private setup cannot be verified here. Review setup for a linked revision."
    );
    let (family, config, revision, binding, selected): (String, String, i64, String, usize) =
        db.query_row(
            "SELECT coalesce(b.family,'trip'),c.id,a.selected_checks_revision,
                json_array(a.configuration_revision,a.configuration_hash,a.workflow_hash,
                  b.definition_hash,b.selection_hash,c.configuration_hash,p.manifest_hash,q.review_json),
                (SELECT count(*) FROM trip_selected_checks s WHERE s.attempt_id=a.id
                  AND s.revision=a.selected_checks_revision)
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN task_workspace_plans q ON q.task_id=t.id AND q.reserved_base=a.base_revision
             LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id
             JOIN trip_project_state p ON p.project_id=t.project_id AND p.readiness='ready'
             JOIN trip_config_revisions c ON c.id=p.active_config_revision_id AND c.project_id=t.project_id
             WHERE a.id=?1 AND coalesce(b.family,'trip')='trip' AND c.state='activated'
               AND (b.attempt_id IS NULL OR b.definition_state='available')
               AND NOT EXISTS(SELECT 1 FROM trip_attempt_profiles x WHERE x.attempt_id=a.id
                 AND (x.project_config_revision_id!=c.id OR x.project_configuration_hash!=c.configuration_hash))
             UNION ALL
             SELECT b.family,c.id,r.selected_check_revision,
                json_array(a.configuration_revision,a.configuration_hash,a.workflow_hash,
                  b.definition_hash,b.selection_hash,c.content_hash,q.review_json,r.id),
                (SELECT count(*) FROM workflow_check_selections s WHERE s.attempt_id=a.id
                  AND s.revision=r.selected_check_revision)
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN task_workspace_plans q ON q.task_id=t.id AND q.reserved_base=a.base_revision
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
               AND b.definition_state='available'
             JOIN execution_config_revisions c ON c.id=b.execution_config_revision_id
               AND c.project_id=t.project_id AND c.content_hash=b.execution_config_hash
             JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.snapshot_id=?2
               AND r.candidate_hash=?3 AND r.state!='superseded'
             WHERE a.id=?1 AND a.configuration_hash=b.execution_config_hash",
            params![attempt, source.snapshot_id, source.candidate_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        ).context("Review the current verification configuration.")?;
    if family == "trip" {
        crate::trip::require_attempt_ready_state(db, attempt, None)?;
    }
    // Run the entire enabled matrix. A missing selected row must not turn
    // into a smaller suite, even if no commands remain.
    let mut statement = db.prepare(
        "SELECT c.id,c.command_kind,c.executable,c.arguments_json,c.shell_command,c.cwd,
            c.timeout_seconds,c.relevant_inputs_json,json_array(c.check_key,c.acceptance_rows_json,c.invalidation_json),
            CASE WHEN s.check_id IS NOT NULL THEN json_array(s.rowid,s.required,s.selected_by_generation_id) END
         FROM trip_verification_checks c LEFT JOIN trip_selected_checks s
           ON s.check_id=c.id AND s.attempt_id=?1 AND s.revision=?2
         WHERE ?3='trip' AND c.config_revision_id=?4 AND c.enabled=1
           AND c.project_id=(SELECT project_id FROM tasks WHERE id=?5)
         UNION ALL
         SELECT c.id,c.command_kind,c.executable,c.arguments_json,c.shell_command,c.cwd,
            c.timeout_seconds,c.relevant_inputs_json,json_array(c.check_key,c.acceptance_rows_json,c.invalidation_json),
            CASE WHEN s.check_id IS NOT NULL THEN json_array(s.rowid,s.selected_by) END
         FROM execution_verification_checks c LEFT JOIN workflow_check_selections s
           ON s.check_id=c.id AND s.attempt_id=?1 AND s.revision=?2
         WHERE ?3='single_agent' AND c.execution_config_revision_id=?4 ORDER BY 1 LIMIT 65",
    )?;
    let definitions = statement
        .query_map(
            params![attempt, revision, family, config, source.task_id],
            |r| {
                Ok(Definition {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    executable: r.get(2)?,
                    arguments: r.get(3)?,
                    shell: r.get(4)?,
                    cwd: r.get(5)?,
                    timeout: r.get(6)?,
                    inputs: r.get(7)?,
                    policy: r.get(8)?,
                    selection: r.get(9)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        definitions.len() <= 64
            && definitions.iter().filter(|d| d.selection.is_some()).count() == selected,
        "Some checks cannot run. Review the selected checks."
    );
    Ok(Suite {
        hash: json_hash(&(attempt, family, config, revision, binding, &definitions))?,
        revision,
        definitions,
    })
}

pub(crate) struct Plan {
    pub configuration_hash: String,
    pub checks: Vec<SelectedCheck>,
    pub commands: Vec<CheckSpec>,
    suite_hash: String,
    files: Files,
}

pub(crate) fn inspect(db: &Connection, source: &Source, root: &Path) -> Result<Plan> {
    let operation = history::active_id(db, &source.task_id)?;
    inspect_while(db, source, root, &|| {
        operation
            .as_deref()
            .is_none_or(|id| matches!(stopped(db, id), Ok(false)))
    })
}

fn inspect_while(
    db: &Connection,
    source: &Source,
    root: &Path,
    allowed: &impl Fn() -> bool,
) -> Result<Plan> {
    let suite = suite(db, source)?;
    let mut files = Files::capture(root, allowed)?;
    let workspace = root.to_str().context("Invalid private folder.")?;
    let mut checks = Vec::new();
    let mut commands = Vec::new();
    for d in suite.definitions {
        ensure!(allowed(), "Combined inspection stopped.");
        let (spec, input_hash) = files
            .prepare(SelectedCommand {
                workspace,
                kind: &d.kind,
                executable: d.executable,
                arguments: d.arguments.as_deref(),
                shell: d.shell,
                cwd: &d.cwd,
                timeout_seconds: d.timeout,
                revision: suite.revision,
                relevant_inputs: &d.inputs,
            })
            .context("A combined check cannot run. Review its program and inputs.")?;
        checks.push(SelectedCheck {
            id: d.id,
            input_hash,
        });
        commands.push(spec);
    }
    files.verify()?;
    Ok(Plan {
        configuration_hash: json_hash(&("combined-v1", &suite.hash, &files.content))?,
        checks,
        commands,
        suite_hash: suite.hash,
        files,
    })
}

pub(crate) struct Request<'a> {
    pub command: &'a wire::Command,
    pub checkpoint: &'a Checkpoint,
}

fn stopped(db: &Connection, id: &str) -> Result<bool> {
    Ok(history::stop_id(db, id)?.is_some())
}

fn claim(db: &Connection, command: &wire::Command, hash: &str, system_boot: &str) -> Result<()> {
    let raw: String = db.query_row(
        "SELECT result_json FROM target_operations WHERE operation_id=?1
           AND request_hash=?2 AND action='verify' AND state='pending'",
        params![command.operation_id, hash],
        |r| r.get(0),
    )?;
    let saved = history::marker(raw.clone(), OperationState::Pending)?;
    ensure!(
        saved.progress == Some(history::Progress::Reserved)
            && saved.receipt.request == *command
            && matches!(command.decision, wire::Decision::Verify {}),
        "Review the original verification request."
    );
    ensure!(
        db.execute(
            "UPDATE target_operations SET result_json=json_set(result_json,
                 '$.launching',json('true'),'$.system_boot',?4)
             WHERE operation_id=?1 AND request_hash=?2 AND action='verify'
               AND state='pending' AND result_json=?3",
            params![command.operation_id, hash, raw, system_boot],
        )? == 1,
        "Check the existing verification request before trying again."
    );
    Ok(())
}

// A peer commit only invalidates the optimistic read. Repeat the scoped
// database predicate under the writer, never the physical inspection.
fn checked_writer<'a>(
    db: &'a Connection,
    validate: impl Fn(&Connection) -> bool,
) -> Result<(Transaction<'a>, bool)> {
    let version =
        |conn: &Connection| conn.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0));
    let before = version(db)?;
    let mut valid = validate(db);
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if before != version(&tx)? {
        valid = validate(&tx);
    }
    Ok((tx, valid))
}

impl Request<'_> {
    fn runnable(&self, db: &Connection, hash: &str) -> Result<bool> {
        let source = &self.checkpoint.source;
        Ok(self.pending(db, hash)?
            && !crate::workflow::start::restore_held(db)?
            && !checks_held(db, &source.attempt_id)?
            && db.query_row(
                "SELECT version=?2 AND archived_at IS NULL
                   AND attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')
                 FROM tasks WHERE id=?1",
                params![source.task_id, self.command.target.task_version],
                |row| row.get::<_, bool>(0),
            )?)
    }

    fn pending(&self, db: &Connection, hash: &str) -> Result<bool> {
        let source = &self.checkpoint.source;
        let command = self.command;
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_operations op JOIN tasks t ON t.id=op.task_id
               WHERE op.operation_id=?1 AND op.request_hash=?2 AND op.proposal_id=?3
               AND op.task_id=?4 AND op.attempt_id=?5 AND op.task_version=?6
               AND t.project_id=?7
               AND op.action='verify' AND op.state='pending')",
            params![
                command.operation_id,
                hash,
                command.proposal_id,
                source.task_id,
                source.attempt_id,
                command.target.task_version,
                command.target.project_id
            ],
            |r| r.get(0),
        )?)
    }

    fn current(&self, db: &Connection, plan: &Plan, hash: &str) -> Result<()> {
        let point = self.checkpoint;
        let source = &point.source;
        ensure!(
            point.combined_tree.is_some()
                && plan.configuration_hash == point.configuration_hash
                && plan.checks == point.checks
                && super::current(db, point)? == self.command.proposal_id
                && suite(db, source)?.hash == plan.suite_hash
                && self.runnable(db, hash)?,
            "The verification inputs changed. Compare the target again."
        );
        Ok(())
    }
}

// Use a dedicated admission connection on the service's blocking worker. The
// caller owns the checkout and admission permit through settlement, even if
// the requesting client disconnects.
pub(crate) fn run(
    db: &Connection,
    request: &Request<'_>,
    root: &Path,
    allowed: impl Fn() -> bool,
    physical: impl Fn() -> Result<()>,
    authorize: impl Fn(&Connection) -> Result<()>,
    record: impl FnOnce(&Transaction<'_>, &Verification) -> Result<()>,
) -> Result<Verification> {
    let command = request.command;
    let id = &command.operation_id;
    let hash = command.request_hash()?;
    let source = &request.checkpoint.source;
    let proposal_id = command.proposal_id.as_ref().context("Missing proposal.")?;
    let checkpoint_hash = request.checkpoint.identity()?;
    let system_boot = crate::supervisor::system_boot_identity()?;
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    ensure!(
        allowed()
            && command.target.task_id == source.task_id
            && command.target.attempt_id.as_ref() == Some(&source.attempt_id)
            && request.runnable(&tx, &hash)?,
        "Check the pending verification request."
    );
    claim(&tx, command, &hash, &system_boot)?;
    tx.commit()?;

    let active = || allowed() && matches!(request.runnable(db, &hash), Ok(true));
    let plan = inspect_while(db, &request.checkpoint.source, root, &active);
    let mut outcome = CheckOutcome::Unsupported;
    let mut reason = "A check or its inputs are unavailable. Review the check configuration.";
    if let Ok(plan) = &plan {
        outcome = CheckOutcome::NoChecks;
        reason =
            "No checks are configured. Review the combined files and complete human verification.";
        for (index, spec) in plan.commands.iter().enumerate() {
            let Ok(command) = plan.files.command(spec) else {
                outcome = CheckOutcome::Unsupported;
                reason = "The private Mac sandbox is unavailable. No further checks ran.";
                break;
            };
            if !active() || stopped(db, id)? {
                outcome = CheckOutcome::Stopped;
                break;
            }
            if physical().and_then(|()| plan.files.verify()).is_err() {
                outcome = CheckOutcome::Interrupted;
                reason = "The combined files changed. Compare the target again.";
                break;
            }
            outcome = launch(
                db,
                request.command,
                index,
                command,
                Duration::from_secs(spec.timeout_seconds),
                active,
                || {
                    let (tx, current) =
                        checked_writer(db, |read| request.current(read, plan, &hash).is_ok())?;
                    let authorized = current && authorize(&tx).is_ok();
                    Ok((tx, authorized))
                },
            )?;
            if outcome == CheckOutcome::Interrupted {
                reason = "Verification changed or lost permission. Compare the target again.";
                break;
            }
            if outcome != CheckOutcome::Passed {
                reason = "A combined check failed or timed out. Remaining checks did not run.";
                break;
            }
            reason = "All configured checks passed on the combined files.";
        }
    } else if setup::has_private_files(db, &request.checkpoint.source.attempt_id)? {
        reason = "Private setup cannot be verified here. Review setup for a linked revision.";
    }

    let files_current = plan.as_ref().is_ok_and(|plan| {
        outcome != CheckOutcome::Stopped
            && active()
            && physical().and_then(|()| plan.files.verify()).is_ok()
    });
    let (tx, current) = checked_writer(db, |read| {
        files_current
            && plan
                .as_ref()
                .is_ok_and(|plan| request.current(read, plan, &hash).is_ok())
    })?;
    ensure!(
        request.pending(&tx, &hash)?,
        "Check the saved verification result."
    );
    if stopped(&tx, id)? {
        outcome = CheckOutcome::Stopped;
        reason = "Verification stopped. Review the target before starting a new check.";
    } else if !allowed() || outcome == CheckOutcome::Stopped || !request.runnable(&tx, &hash)? {
        outcome = CheckOutcome::Interrupted;
        reason = "Verification was interrupted. Review the target before starting a new check.";
    } else if plan.is_ok() && (!current || authorize(&tx).is_err()) {
        if outcome == CheckOutcome::Failed {
            reason = "A check failed or timed out. The files or permission also changed. Compare the target again.";
        } else {
            outcome = CheckOutcome::Interrupted;
            reason = "Verification changed or lost permission. Compare the target again.";
        }
    }
    let result = Verification {
        operation_id: id.to_owned(),
        proposal_id: proposal_id.to_owned(),
        checkpoint_hash,
        outcome,
        reason: reason.into(),
    };
    record(&tx, &result)?;
    ensure!(
        super::operation_state(&tx, id, &hash)?
            == Some(match outcome {
                CheckOutcome::Stopped => OperationState::Stopped,
                CheckOutcome::Interrupted => OperationState::Interrupted,
                _ => OperationState::Applied,
            }),
        "Verification still needs a receipt."
    );
    tx.commit()?;
    Ok(result)
}

fn launch<'a>(
    db: &'a Connection,
    request: &wire::Command,
    index: usize,
    command: Command,
    timeout: Duration,
    allowed: impl Fn() -> bool,
    admit: impl FnOnce() -> Result<(Transaction<'a>, bool)>,
) -> Result<CheckOutcome> {
    let id = &request.operation_id;
    let admission = Cell::new(Some(admit));
    let failure = Cell::new(None);
    let cancelled = Cell::new(false);
    let interrupted = Cell::new(false);
    let passed = runners::run_while(
        command,
        timeout,
        || {
            if let Some(admit) = admission.take() {
                // Commit and release the writer before the runner can spawn.
                let reserve = || -> Result<()> {
                    let (tx, authorized) = admit()?;
                    if !allowed() || stopped(&tx, id)? {
                        cancelled.set(true);
                        return Ok(());
                    }
                    if !authorized {
                        interrupted.set(true);
                        return Ok(());
                    }
                    marker(&tx, request, index, None)?;
                    tx.commit()?;
                    Ok(())
                };
                if let Err(error) = reserve() {
                    failure.set(Some(error));
                    return false;
                }
                if interrupted.get() {
                    return false;
                }
            }
            if cancelled.get() || !allowed() || !matches!(stopped(db, id), Ok(false)) {
                cancelled.set(true);
                return false;
            }
            true
        },
        |session| marker(db, request, index, Some(session)),
    )?;
    if let Some(error) = failure.take() {
        return Err(error);
    }
    Ok(if interrupted.get() {
        CheckOutcome::Interrupted
    } else if cancelled.get() {
        CheckOutcome::Stopped
    } else if passed {
        CheckOutcome::Passed
    } else {
        CheckOutcome::Failed
    })
}

fn marker(
    db: &Connection,
    request: &wire::Command,
    index: usize,
    session: Option<i32>,
) -> Result<()> {
    ensure!(
        db.execute(
            "UPDATE target_operations SET result_json=json_set(result_json,'$.check_index',?2,'$.session',?3)
             WHERE operation_id=?1 AND action='verify' AND state='pending' AND request_hash=?4
               AND json_type(result_json,'$.request')='object'
               AND json_type(result_json,'$.launching')='true'
               AND CASE WHEN ?3 IS NULL THEN
                   (?2=0 AND json_type(result_json,'$.check_index') IS NULL)
                   OR (json_extract(result_json,'$.check_index')=?2-1 AND json_extract(result_json,'$.session')>0)
                 ELSE ?3>0 AND json_extract(result_json,'$.check_index')=?2
                   AND json_type(result_json,'$.session')='null' END",
            params![request.operation_id, index, session, request.request_hash()?],
        )? == 1,
        "Cannot confirm the verification process. Check its status."
    );
    Ok(())
}
