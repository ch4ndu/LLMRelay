use super::{
    access::Feature,
    companion::Call,
    receipts::{Job, Outcome, KIND},
    transport::Failure,
};
use crate::chat::mobile::{self, Conversation, Exchange};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[cfg(test)]
#[path = "conversation_tests.rs"]
mod tests;

const MAX_TURNS: usize = 6;

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Request {
    Read {},
    Send {
        epoch: Uuid,
        revision: usize,
        mode: Mode,
        message: String,
        consent: bool,
    },
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    New,
    Continue,
}

fn version(current: &Conversation) -> usize {
    2 * current.turns.len() + usize::from(current.interrupted)
}

fn validate(current: &Conversation, request: &Request) -> Result<()> {
    let Request::Send {
        epoch,
        revision,
        mode,
        message,
        consent,
    } = request
    else {
        return Err(Failure::Invalid.into());
    };
    ensure!(
        *consent && mobile::valid_text(message, 2048),
        Failure::Invalid
    );
    ensure!(
        current.epoch == *epoch && version(current) == *revision,
        Failure::Replaced
    );
    if *mode == Mode::Continue {
        ensure!(
            !current.interrupted && (1..MAX_TURNS).contains(&current.turns.len()),
            Failure::Replaced
        );
    }
    Ok(())
}

fn reserve(
    db: &Connection,
    actor: &str,
    current: &Conversation,
    request: &Request,
) -> Result<Value> {
    validate(current, request)?;
    let pending: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=?1
         AND operation_kind=?2 AND json_extract(result_json,'$.state')='mobile_pending')",
        params![actor, KIND],
        |row| row.get(0),
    )?;
    ensure!(!pending, Failure::Replaced);
    Ok(json!({"epoch":current.epoch,"revision":version(current)}))
}

pub(super) fn handle(call: &Call<'_>, request: Request) -> Result<Value> {
    ensure!(
        call.feature == Feature::Chat && call.target.task().is_none(),
        Failure::Invalid
    );
    match request {
        Request::Read {} => {
            ensure!(call.intent.is_none(), Failure::Invalid);
            let eligible = mobile::eligible(call.app);
            call.read(|db, _, _| {
                let current = mobile::history(call.app, &call.scope.grant, call.project)?;
                let availability = if !eligible {
                    "unavailable"
                } else if !mobile::capacity(db)? {
                    "busy"
                } else {
                    "ready"
                };
                Ok(json!({"availability":availability,"epoch":current.epoch,"revision":version(&current),
                    "turns":current.turns,"interrupted":current.interrupted}))
            })
        }
        Request::Send { .. } => {
            let intent = call.write()?;
            let queued = request.clone();
            call.enqueue(
                |db| {
                    let live = mobile::history(call.app, &call.scope.grant, call.project)?;
                    reserve(db, &intent.actor, &live, &request)
                },
                move |job| {
                    let next = job.handoff(|_| {
                        let current =
                            mobile::history(&job.app, &job.scope.grant, &job.intent.key.project)?;
                        validate(&current, &queued)?;
                        Ok(current)
                    })?;
                    let Request::Send { mode, message, .. } = queued else {
                        return Err(Failure::Invalid.into());
                    };
                    let next = if mode == Mode::New {
                        Conversation {
                            epoch: Uuid::new_v4(),
                            ..Default::default()
                        }
                    } else {
                        next
                    };
                    turn(job, next, message)
                },
            )
        }
    }
}

fn turn(job: &Job, mut next: Conversation, message: String) -> Result<Outcome> {
    let prompt = serde_json::to_vec(&json!({"previous":next.turns,"message":message}))?;
    let mut started = false;
    let result = mobile::run(job, next.epoch, next.turns.is_empty(), &prompt, || {
        // Once stdin can reach Claude, an interrupted turn must never be continued.
        next.interrupted = true;
        mobile::replace(job, next.clone())?;
        started = true;
        Ok(())
    });
    match result {
        Ok(reply) => {
            next.turns.push(Exchange { message, reply });
            next.interrupted = false;
            job.handoff(|_| mobile::replace(job, next))?;
            Ok(Outcome::Applied)
        }
        Err(_) if started => Ok(Outcome::Uncertain),
        Err(_) => Ok(Outcome::Refused),
    }
}
