use crate::domain::{HumanCommand, OperationResult, PermissionDecision};
use crate::mobile::access::Scope;
use crate::mobile::transport::{Action, Change, Decision, Failure};
use crate::mobile::{actions, summary};
use crate::operations::Application;
use crate::supervisor::ProcessSnapshot;
use anyhow::{ensure, Context as _, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::json;
use std::sync::RwLockReadGuard;

pub(super) struct Context<'a> {
    app: &'a Application,
    scope: &'a Scope,
    pub(super) action: &'a Action,
    pub(super) actor: String,
    observe: &'a dyn Fn() -> Result<ProcessSnapshot>,
}

pub(super) fn receipt_error(context: Option<&Context<'_>>, error: anyhow::Error) -> anyhow::Error {
    if context.is_some() && !error.is::<rusqlite::Error>() && !error.is::<serde_json::Error>() {
        Failure::Conflict.into()
    } else {
        error
    }
}

impl Context<'_> {
    pub(super) fn actor_id(&self) -> String {
        format!("mobile:{}", self.scope.grant)
    }

    pub(super) fn bind_guidance(&self, applied: &mut OperationResult, guidance: String) {
        applied.detail = json!({"guidance":guidance,"message_revision":1});
        if let Change::Reply { question, .. } = &self.action.change {
            applied.detail["question"] = json!(question);
        }
    }

    // Revocation takes the write side. Keep this guard until SQLite commits
    // or rolls back, including both the decision and its receipt.
    pub(super) fn admit(
        &self,
        tx: &Transaction<'_>,
        command: &HumanCommand,
    ) -> Result<RwLockReadGuard<'_, bool>> {
        let key = &self.action.key;
        crate::store::require_current_schema(tx)?;
        actions::check_key(self.scope, key)?;
        ensure!(
            summary::task_exists(tx, &key.project, &key.task)?,
            Failure::Replaced
        );
        ensure!(!super::start::restore_held(tx)?, Failure::Blocked);
        let live = (self.observe)()?;
        let grant = self.scope.authorize()?;
        ensure!(!self.app.is_draining(), Failure::Blocked);
        match &self.action.change {
            Change::Decide { target, .. } => {
                ensure!(
                    target.request_boot == self.app.service_boot_id(),
                    Failure::Replaced
                );
                let requests = actions::permissions(
                    tx,
                    &key.project,
                    &key.task,
                    self.app.service_boot_id(),
                    &live,
                )?;
                ensure!(
                    requests.iter().any(|p| &p.target == target),
                    Failure::Replaced
                );
            }
            change => {
                let current = actions::manager(tx, &key.project, &key.task, &live)?
                    .context(Failure::Replaced)?;
                let reviewed = match change {
                    Change::Guide { recipient, .. } => {
                        ensure!(current.question.is_none(), Failure::Replaced);
                        recipient
                    }
                    Change::Reply {
                        recipient,
                        question,
                        ..
                    } => {
                        ensure!(
                            current
                                .question
                                .as_ref()
                                .is_some_and(|(id, _)| id == question),
                            Failure::Replaced
                        );
                        recipient
                    }
                    Change::Edit {
                        recipient,
                        guidance,
                        revision,
                        ..
                    }
                    | Change::Cancel {
                        recipient,
                        guidance,
                        revision,
                    } => {
                        let messages = actions::messages(
                            tx,
                            self.scope,
                            &key.project,
                            &key.task,
                            Some(&current),
                        )?;
                        ensure!(
                            messages.iter().any(|m| &m.guidance == guidance
                                && m.revision == *revision
                                && m.editable),
                            Failure::Replaced
                        );
                        recipient
                    }
                    Change::Decide { .. } => return Err(Failure::Invalid.into()),
                };
                ensure!(&current.recipient == reviewed, Failure::Replaced);
                if let HumanCommand::Guidance {
                    role_generation_id, ..
                } = command
                {
                    ensure!(
                        role_generation_id == &current.generation_id,
                        Failure::Replaced
                    );
                }
            }
        }
        Ok(grant)
    }

    fn command(&self) -> Result<HumanCommand> {
        let key = &self.action.key;
        let operation_id = key.operation.to_string();
        let task_id = key.task.clone();
        Ok(match &self.action.change {
            Change::Guide { recipient, text }
            | Change::Reply {
                recipient, text, ..
            } => {
                ensure!(
                    summary::text(text) && !text.trim_start().starts_with('/'),
                    Failure::Invalid
                );
                let role_generation_id = self.app.store.lock()?.query_row(
                    "SELECT g.id FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                     JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
                     WHERE s.id=?1 AND g.attempt_id=?2 AND g.generation=?3 AND g.role='manager'
                       AND t.id=?4 AND t.project_id=?5",
                    params![recipient.session,recipient.attempt,recipient.generation,task_id,key.project],
                    |r| r.get(0)).optional()?.context(Failure::Replaced)?;
                HumanCommand::Guidance {
                    operation_id,
                    task_id,
                    role_generation_id,
                    expected_version: recipient.task_version,
                    body: text.clone(),
                }
            }
            Change::Edit {
                recipient,
                guidance,
                revision,
                text,
            } => {
                ensure!(
                    summary::text(text) && !text.trim_start().starts_with('/'),
                    Failure::Invalid
                );
                HumanCommand::EditGuidance {
                    operation_id,
                    task_id,
                    guidance_id: guidance.clone(),
                    expected_version: recipient.task_version,
                    expected_revision: i64::try_from(*revision)?,
                    body: text.clone(),
                }
            }
            Change::Cancel {
                recipient,
                guidance,
                revision,
            } => HumanCommand::CancelGuidance {
                operation_id,
                task_id,
                guidance_id: guidance.clone(),
                expected_version: recipient.task_version,
                expected_revision: i64::try_from(*revision)?,
            },
            Change::Decide { target, decision } => HumanCommand::DecidePermission {
                operation_id,
                request_id: target.request.clone(),
                expected_revision: i64::try_from(target.revision)?,
                decision: match decision {
                    Decision::AllowOnce => PermissionDecision::ApproveOnce,
                    Decision::Deny => PermissionDecision::Deny,
                },
                lifetime: None,
                reason: String::new(),
            },
        })
    }
}

pub(crate) fn execute(
    app: &Application,
    scope: &Scope,
    action: &Action,
    observe: &dyn Fn() -> Result<ProcessSnapshot>,
) -> Result<OperationResult> {
    actions::check_key(scope, &action.key)?;
    let context = Context {
        app,
        scope,
        action,
        observe,
        actor: actions::actor(scope, &action.key.project, action.key.kind)?,
    };
    let command = context.command()?;
    super::execute_transaction(&app.store, &command, None, None, Some(&context)).map_err(|error| {
        // SQLite errors can include an ambiguous commit outcome.
        if error.is::<rusqlite::Error>() {
            Failure::Unknown.into()
        } else {
            error
        }
    })
}

pub(crate) fn input_clear(db: &Connection, session: &str) -> Result<bool> {
    Ok(super::unaccepted_inputs(db, session)?.is_empty())
}

pub(crate) fn watch_wait(db: &Connection, session: &str) -> Result<bool> {
    Ok(
        super::native_prompt_presentation(db, session, None)?.is_some_and(|p| !p.dismissed)
            || !input_clear(db, session)?,
    )
}

pub(crate) fn progress(
    db: &Connection,
    attempt: &str,
    task: &str,
) -> Result<Option<(String, String)>> {
    let mut latest: Option<(String, String)> = db
        .query_row(
            super::MEANINGFUL_EVIDENCE_SQL,
            params![attempt, task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    for (at, outcome) in crate::coordinator::current_progress_reports(db, attempt)? {
        if let Some((previous, _)) = &latest {
            if summary::millis(previous)? >= summary::millis(&at)? {
                continue;
            }
        }
        latest = Some((at, format!("report_{outcome}")));
    }
    Ok(latest)
}
