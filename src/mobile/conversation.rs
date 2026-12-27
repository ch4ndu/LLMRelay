use super::{
    access::Feature,
    companion::{Call, Key},
    receipts::{identity, Job, Outcome, KIND},
    transport::{operation_uuid, Failure},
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
        profile: String,
        #[serde(
            default,
            deserialize_with = "acknowledged_operation",
            skip_serializing_if = "Option::is_none"
        )]
        acknowledge: Option<Uuid>,
    },
}

fn acknowledged_operation<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Uuid>, D::Error> {
    operation_uuid(input).map(Some)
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
        profile,
        acknowledge,
    } = request
    else {
        return Err(Failure::Invalid.into());
    };
    ensure!(
        *consent && mobile::valid_text(message, 2048),
        Failure::Invalid
    );
    ensure!(
        current.epoch == *epoch
            && version(current) == *revision
            && mobile::profile()["id"] == profile.as_str()
            && (acknowledge.is_none() || *mode == Mode::New),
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

enum Reservation {
    Clear,
    Running,
    Mac,
    Recover {
        operation: Uuid,
        id: String,
        hash: String,
    },
}

impl Reservation {
    fn availability(&self, eligible: bool, capacity: bool) -> &'static str {
        match self {
            Self::Mac => "recovery",
            Self::Running => "busy",
            _ if !eligible => "unavailable",
            _ if !capacity => "busy",
            Self::Recover { .. } => "recoverable",
            Self::Clear => "ready",
        }
    }
}

fn reservation(db: &Connection, call: &Call<'_>, current: &Conversation) -> Result<Reservation> {
    let mut key = Key {
        operation: Uuid::nil(),
        project: call.project.into(),
        target: call.target.clone(),
        feature: Feature::Chat,
    };
    let (actor, _) = identity(call.scope, &key)?;
    let mut query = db.prepare(
        "SELECT operation_id,request_hash,result_json FROM operation_receipts
         WHERE actor_key=?1 AND operation_kind=?2
           AND json_extract(result_json,'$.state') IN ('mobile_pending','mobile_uncertain')
           AND json_type(result_json,'$.detail.mobile.marker.acknowledgedBy') IS NULL LIMIT 2",
    )?;
    let mut rows = query.query(params![actor, KIND])?;
    let Some(row) = rows.next()? else {
        return Ok(Reservation::Clear);
    };
    let id: String = row.get(0)?;
    let hash: String = row.get(1)?;
    let saved: Value = serde_json::from_str(&row.get::<_, String>(2)?)?;
    let mobile = &saved["detail"]["mobile"];
    key.operation = serde_json::from_value(mobile["key"]["operation"].clone())?;
    if rows.next()?.is_some()
        || mobile["actor"] != actor
        || mobile["key"] != json!(key)
        || saved["operation_id"] != id
        || identity(call.scope, &key)?.1 != id
    {
        return Ok(Reservation::Mac);
    }
    if call.app.mobile.jobs.contains(&id)? {
        return Ok(Reservation::Running);
    }
    if !mobile::finished(
        call.app,
        &call.scope.grant,
        call.project,
        &id,
        &hash,
        current,
    )? {
        return Ok(Reservation::Mac);
    }
    Ok(Reservation::Recover {
        operation: key.operation,
        id,
        hash,
    })
}

fn reserve(
    db: &Connection,
    call: &Call<'_>,
    current: &Conversation,
    request: &Request,
) -> Result<Value> {
    validate(current, request)?;
    let intent = call.write()?;
    let Request::Send {
        acknowledge,
        profile,
        ..
    } = request
    else {
        return Err(Failure::Invalid.into());
    };
    ensure!(mobile::capacity(db)?, Failure::Busy);
    match (reservation(db, call, current)?, acknowledge) {
        (Reservation::Clear, None) => {}
        (
            Reservation::Recover {
                operation,
                id,
                hash,
            },
            Some(old),
        ) if operation == *old && operation != intent.key.operation => {
            // This and the new pending receipt commit in the same transaction.
            ensure!(
                db.execute(
                    "UPDATE operation_receipts SET result_json=json_set(result_json,
                    '$.state','mobile_uncertain','$.detail.mobile.marker.acknowledgedBy',?5)
                 WHERE operation_id=?1 AND actor_key=?2 AND operation_kind=?3 AND request_hash=?4
                   AND json_extract(result_json,'$.state') IN ('mobile_pending','mobile_uncertain')
                   AND json_type(result_json,'$.detail.mobile.marker.acknowledgedBy') IS NULL",
                    params![
                        id,
                        intent.actor,
                        KIND,
                        hash,
                        intent.key.operation.to_string()
                    ],
                )? == 1,
                Failure::Replaced
            );
        }
        _ => return Err(Failure::Replaced.into()),
    }
    Ok(
        json!({"epoch":current.epoch,"revision":version(current),"profile":profile,"acknowledges":acknowledge}),
    )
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
                let pending = reservation(db, call, &current)?;
                let availability = pending.availability(eligible, eligible && mobile::capacity(db)?);
                let mut data = json!({"availability":availability,"epoch":current.epoch,"revision":version(&current),
                    "profile":mobile::profile(),"turns":current.turns,"interrupted":current.interrupted});
                if let Reservation::Recover { operation, .. } = pending {
                    data["recovery"] = json!(operation);
                }
                Ok(data)
            })
        }
        Request::Send { .. } => {
            let queued = request.clone();
            call.enqueue(
                |db| {
                    let live = mobile::history(call.app, &call.scope.grant, call.project)?;
                    reserve(db, call, &live, &request)
                },
                move |job| {
                    let next = job.handoff(|_| {
                        let current =
                            mobile::history(&job.app, &job.scope.grant, &job.intent.key.project)?;
                        validate(&current, &queued)?;
                        Ok(current)
                    })?;
                    let Request::Send {
                        mode,
                        message,
                        profile,
                        ..
                    } = queued
                    else {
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
                    turn(job, next, message, &profile)
                },
            )
        }
    }
}

fn turn(job: &Job, mut next: Conversation, message: String, profile: &str) -> Result<Outcome> {
    let prompt = serde_json::to_vec(&json!({"previous":next.turns,"message":message}))?;
    let mut started = false;
    let result = mobile::run(
        job,
        next.epoch,
        next.turns.is_empty(),
        profile,
        &prompt,
        || {
            // Once stdin can reach Claude, an interrupted turn must never be continued.
            next.interrupted = true;
            mobile::replace(job, next.clone())?;
            started = true;
            Ok(())
        },
    );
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
