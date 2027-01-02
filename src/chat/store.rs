use super::protocol::{Command, Limits, Profile, Target};
use super::{native, protection, recording, sessions, Refused};
use crate::{domain::OperationResult, operations::Application, workspace::cleanup};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde_json::{json, Value};
use uuid::Uuid;

pub(crate) fn active(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM chats WHERE state!='closed'",
        [],
        |r| r.get(0),
    )?)
}

pub(crate) fn require_closed(db: &Connection) -> Result<()> {
    ensure!(
        active(db)? == 0,
        "Close and verify all chats before backup, restore or changing data folders."
    );
    Ok(())
}

pub(crate) fn projection(db: &Connection, access: Option<Result<()>>) -> Result<Value> {
    let settings = recording::settings(db)?;
    let mut rows = Vec::new();
    let mut used = 0_i64;
    let mut full = false;
    let mut available = false;
    let mut reason = "Chat history is available only in the paired desktop app.".to_owned();
    if let Some(access) = access {
        full = recording::full(db)?;
        // The immutable open receipt owns the selection. Pre-selection
        // recordings have no profile and used the original fixed default.
        let mut query = db.prepare(
            "WITH opened AS MATERIALIZED (
                SELECT json_extract(result_json,'$.entity_id') AS chat_id,
                       json_extract(result_json,'$.detail.profile') AS profile,
                       json_extract(result_json,'$.detail.native') AS native
                FROM operation_receipts WHERE actor_key='desktop_chat' AND operation_kind='chat_command'
                AND json_extract(result_json,'$.state')='opening'
                AND json_extract(result_json,'$.entity_kind')='chat'
            )
            SELECT id,title,project_id,folder,version,epoch,state,reason,paused,
            used_bytes,dropped_bytes,gaps,attachment_revision,keyboard_requested,opened.profile,opened.native
            FROM chats LEFT JOIN opened ON opened.chat_id=chats.id ORDER BY chats.rowid DESC",
        )?;
        let mut cursor = query.query([])?;
        while let Some(r) = cursor.next()? {
            if let Some(raw) = r.get::<_, Option<String>>(15)? {
                rows.push(native_row(db, r, &raw)?);
                continue;
            }
            let profile = r
                .get::<_, Option<String>>(14)?
                .map(|raw| serde_json::from_str::<Profile>(&raw))
                .transpose()?
                .unwrap_or_default();
            ensure!(
                Profile::choices().contains(&profile),
                "Unknown recorded chat settings"
            );
            let bytes: i64 = r.get(9)?;
            let dropped: i64 = r.get(10)?;
            let mut status: String = r.get(7)?;
            if dropped > 0 {
                status.push_str(" Some earlier output is missing from this recording.");
            }
            let state: String = r.get(6)?;
            let keyboard_available = state == "open" && r.get::<_, bool>(13)?;
            let keyboard_reason = if keyboard_available {
                "Review the latest reply before sending another message."
            } else if state == "opening" {
                "Waiting for Claude Code to confirm this conversation."
            } else {
                "Sending is unavailable for this chat."
            };
            used += bytes;
            rows.push(
                json!({"id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,
                "project_id":r.get::<_,Option<String>>(2)?,"folder":r.get::<_,String>(3)?,
                "version":r.get::<_,i64>(4)?,"epoch":r.get::<_,String>(5)?,
                "state":state,"reason":status,
                "profile":profile,"paused":r.get::<_,bool>(8)?,"used_bytes":bytes,"dropped_bytes":dropped,
                "gaps":r.get::<_,i64>(11)?,"attachment_revision":r.get::<_,i64>(12)?,"limited":true,
                "keyboard_available":keyboard_available,"keyboard_reason":keyboard_reason}),
            );
        }
        reason = match access {
            Err(error) => error.to_string(),
            Ok(()) => {
                available = true;
                protection::WARNING.to_owned()
            }
        };
    }
    Ok(
        json!({"available":available,"reason":reason,"provider":"claude",
        "model":protection::MODEL,"effort":protection::EFFORT,"profiles":Profile::choices(),"open_limit":settings.open_limit,
        "per_chat_bytes":settings.per_chat_bytes,"total_bytes":settings.total_bytes,
        "used_bytes":used,"version":settings.expected_version,"full":full,"rows":rows}),
    )
}

fn native_row(db: &Connection, row: &Row<'_>, raw: &str) -> Result<Value> {
    let id: String = row.get(0)?;
    let folder: String = row.get(3)?;
    let state: String = row.get(6)?;
    let (profile, native) = native::describe(db, &id, &folder, state == "closed", raw)?;
    let keyboard_available =
        state == "open" && row.get::<_, bool>(13)? && native["verified"] == true;
    let keyboard_reason = match state.as_str() {
        _ if keyboard_available => "Take the keyboard to type in this terminal.",
        "opening" => "Waiting for the terminal to start.",
        _ => "Typing is unavailable in this terminal.",
    };
    Ok(
        json!({"id":id,"title":row.get::<_,String>(1)?,"project_id":row.get::<_,Option<String>>(2)?,
        "folder":folder,"version":row.get::<_,i64>(4)?,"epoch":row.get::<_,String>(5)?,
        "state":state,"reason":row.get::<_,String>(7)?,"profile":profile,"paused":true,
        "used_bytes":0,"dropped_bytes":0,"gaps":row.get::<_,i64>(11)?,
        "attachment_revision":row.get::<_,i64>(12)?,"limited":false,
        "keyboard_available":keyboard_available,"keyboard_reason":keyboard_reason,"native":native}),
    )
}

pub(super) fn update(db: &Connection, cmd: &Command, t: &Target) -> Result<&'static str> {
    let (state, paused): (String, bool) = db
        .query_row(
            "SELECT state,paused FROM chats WHERE id=?1 AND epoch=?2 AND version=?3",
            params![t.chat_id, t.epoch, t.expected_version],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context(Refused("The chat changed. Refresh before continuing."))?;
    let recorded = native::records_output(db, &t.chat_id);
    ensure!(
        recorded || !matches!(cmd, Command::Pause(_) | Command::Resume(_)),
        Refused("AgentPane does not record this terminal.")
    );
    let closing = if recorded {
        "Waiting for Claude and its children to exit."
    } else {
        "Waiting for the terminal and its tracked work to exit."
    };
    let (result,sql)=match cmd {
        Command::Close(_) if matches!(state.as_str(),"opening"|"open"|"held")=>{
            // Keep the interruption notice so retrying Close counts the same lost tail once.
            let changed = db.execute(
                "UPDATE chats SET state='closing',version=version+1,attachment_revision=attachment_revision+1,
                 reason=CASE WHEN reason=?2 THEN reason ELSE ?3 END
                 WHERE id=?1",
                params![t.chat_id, sessions::LOST, closing],
            )?;
            ensure!(changed == 1, Refused("The chat changed."));
            return Ok("closing");
        }
        Command::Pause(_) if state=="open" && !paused=>("paused",
            "UPDATE chats SET paused=1,version=version+1,reason='Recording paused. Claude is still running.' WHERE id=?1"),
        Command::Resume(_) if state=="open" && paused=>{
            ensure!(!recording::full(db)?,Refused("Increase the storage limit or free space first."));
            ("recording","UPDATE chats SET paused=0,version=version+1,reason='Recording output.' WHERE id=?1")
        }
        Command::DeleteRecording(_) if state=="closed"=>("deleted","DELETE FROM chats WHERE id=?1"),
        _=>anyhow::bail!(Refused("This action is unavailable in the current chat state.")),
    };
    ensure!(
        db.execute(sql, [&t.chat_id])? == 1,
        Refused("The chat changed.")
    );
    Ok(result)
}

pub(super) fn close_receipt(app: &Application, body: &Value) -> Result<Value> {
    let target = super::close_target(body).context("Invalid Close request.")?;
    let result = app.store.operation_receipt(
        &target.operation_id,
        "desktop_chat",
        "chat_command",
        &crate::store::json_hash(body)?,
    )?;
    if let Some(receipt) = &result {
        ensure!(
            receipt.as_object().is_some_and(|fields| fields.len() == 6)
                && receipt["operation_id"] == target.operation_id
                && receipt["entity_kind"] == "chat"
                && receipt["entity_id"] == target.chat_id
                && receipt["version"] == target.expected_version + 1
                && receipt["state"] == "closing"
                && receipt["detail"] == json!({}),
            "Close could not be confirmed. Check the request status again."
        );
    }
    Ok(json!({"result":result}))
}

pub(super) fn command(app: &Application, body: Value) -> Result<OperationResult> {
    let op = body["operation_id"].as_str().unwrap_or_default().to_owned();
    let key = Uuid::parse_str(&op)
        .ok()
        .filter(|id| !id.is_nil())
        .context(Refused("A unique operation ID is required."))?;
    // Another delivery can still commit while Open is inspecting the folder outside SQLite.
    let owner = app
        .chats
        .pending_commands
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat command inventory unavailable."))?
        .insert(key);
    let result = execute(app, &op, body, owner);
    if owner {
        if let Ok(mut pending) = app.chats.pending_commands.lock() {
            pending.remove(&key);
        }
    }
    result
}

fn execute(app: &Application, op: &str, body: Value, owner: bool) -> Result<OperationResult> {
    let hash = crate::store::json_hash(&body)?;
    if let Some(value) = app
        .store
        .operation_receipt(op, "desktop_chat", "chat_command", &hash)?
    {
        return Ok(serde_json::from_value(value)?);
    }
    ensure!(
        owner,
        "Another delivery of this operation is still pending."
    );
    ensure!(
        serde_json::to_vec(&body)?.len() <= 32 * 1024,
        Refused("Chat request is too large.")
    );
    let cmd: Command = serde_json::from_value(body)
        .map_err(|_| Refused("Invalid chat request. Refresh and check the selection."))?;
    ensure!(
        cmd.valid_scope(),
        Refused(if cmd.native() {
            "Review the location, program and account access before opening this terminal."
        } else {
            "Review the project, folder and text-only Chat warning before opening Claude."
        })
    );
    let opening = cmd.opening();
    let _reservation = if opening.is_some() || matches!(cmd, Command::Limits { .. }) {
        Some(
            app.chats
                .admission
                .try_lock()
                .map_err(|_| Refused("A backup or another Chat change is in progress."))?,
        )
    } else {
        None
    };
    let id = Uuid::new_v4().to_string();
    let epoch = Uuid::new_v4().to_string();
    let launch = if let Some((expected_version, title)) = opening {
        protection::validate_title(title)?;
        ensure!(
            app.dispatch_enabled() && !app.is_draining(),
            Refused("Finish service recovery before opening Chat.")
        );
        {
            let db = app.store.lock()?;
            if let Command::Open {
                project_id: Some(id),
                project_review: Some(review),
                ..
            } = &cmd
            {
                review.require_current(&db, id)?;
            }
            ensure!(
                !crate::workflow::start::restore_held(&db)?,
                Refused("Finish service recovery before opening Chat.")
            );
            let limits = recording::settings(&db)?;
            ensure!(
                limits.expected_version == expected_version && active(&db)? < limits.open_limit,
                Refused("Refresh Chat and check the open chat limit.")
            );
        }
        ensure!(
            app.scheduler.folders.holds(&app.store)?.is_empty(),
            Refused("Open Inbox to recheck or close the chat with an unavailable folder.")
        );
        Some(if cmd.native() {
            native::prepare(app, &cmd, &id).map_err(|error| {
                if error.is::<Refused>() {
                    error
                } else {
                    error.context(Refused(
                        "Check the selected folder and the verified program before opening this terminal.",
                    ))
                }
            })?
        } else {
            protection::prepare(app, &cmd, &id).context(Refused(
                "Check the selected folder and the verified Claude installation before opening Chat.",
            ))?
        })
    } else {
        None
    };
    // Held through the commit so cleanup cannot start before this terminal is recorded.
    let _registrations = if launch.as_ref().is_some_and(|plan| plan.native.is_some()) {
        cleanup::protect_registrations(app).map_err(|error| {
            let reason = error.downcast_ref::<cleanup::HeldRegistration>().map_or(
                "Could not check the task copies. Try again before opening this terminal.",
                |held| held.reason,
            );
            error.context(Refused(reason))
        })?
    } else {
        Vec::new()
    };
    let _intake = app
        .intake_lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat admission is unavailable."))?;
    let desktop_close = match &cmd {
        Command::Close(target) if !super::mobile::stopping(app, &target.chat_id)? => {
            let worker = app
                .chats
                .workers
                .lock()
                .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
                .get(&target.chat_id)
                .filter(|worker| worker.epoch == target.epoch && !worker.thread.is_finished())
                .map(|worker| worker.close.clone());
            Some((target, worker))
        }
        _ => None,
    };
    let mut db = app.store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some((prior, receipt)) = tx
        .query_row(
            "SELECT request_hash,result_json FROM operation_receipts
        WHERE operation_id=?1 AND actor_key='desktop_chat' AND operation_kind='chat_command'",
            [op],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        ensure!(
            prior == hash,
            "Operation ID was already used with different input."
        );
        return Ok(serde_json::from_str(&receipt)?);
    }
    if !matches!(cmd, Command::Close(_)) {
        ensure!(
            app.dispatch_enabled()
                && !app.is_draining()
                && !crate::workflow::start::restore_held(&tx)?,
            Refused("Chat changes are paused while the service is stopping or recovering.")
        );
    }
    let (entity, subject, state, version) = match &cmd {
        Command::Open { .. }
        | Command::OpenNativeClaude { .. }
        | Command::OpenNativeShell { .. }
        | Command::ContinueNativeClaude { .. } => {
            let (expected_version, title) = opening.context("Missing opening request.")?;
            let limits = recording::settings(&tx)?;
            ensure!(
                limits.expected_version == expected_version,
                Refused("Chat settings changed. Refresh before opening.")
            );
            ensure!(
                active(&tx)? < limits.open_limit,
                Refused("Close a chat or increase the open chat limit.")
            );
            let plan = launch
                .as_ref()
                .context("Missing protected chat reservation.")?;
            tx.execute("INSERT INTO chats(id,epoch,title,project_id,folder,folder_key,repository_identity,
                boot,keyboard_requested,paused,state,reason) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1,?9,'opening','Checking the protected terminal.')",
                params![id,epoch,title,plan.project_id(),plan.folder.to_string_lossy(),plan.key,plan.repository,plan.boot,plan.native.is_some()])?;
            plan.check_lease(&tx, &id)?;
            if let Some(native) = &plan.native {
                // Admission also waits for captures that an open terminal may outlast.
                protection::check_lease(&tx, &id)?;
                native.require_available(&tx)?;
            }
            tx.execute(
                "UPDATE chat_settings SET version=version+1 WHERE singleton=1",
                [],
            )?;
            ("chat", id.clone(), "opening", 1)
        }
        Command::Limits {
            expected_version,
            open_limit,
            per_chat_bytes,
            total_bytes,
            trim_key,
            ..
        } => {
            let proposed = Limits {
                expected_version: *expected_version,
                open_limit: *open_limit,
                per_chat_bytes: *per_chat_bytes,
                total_bytes: *total_bytes,
            };
            recording::limits(&tx, &proposed, Some(trim_key.as_deref()))?;
            (
                "chat_settings",
                "chat".into(),
                "saved",
                expected_version
                    .checked_add(1)
                    .context("Version exhausted")?,
            )
        }
        Command::Close(t)
        | Command::Pause(t)
        | Command::Resume(t)
        | Command::DeleteRecording(t) => {
            let state = update(&tx, &cmd, t)?;
            (
                "chat",
                t.chat_id.clone(),
                state,
                t.expected_version
                    .checked_add(1)
                    .context("Version exhausted")?,
            )
        }
    };
    // The receipt names the original Close transition even when its
    // interrupted hold has to commit in the same transaction.
    let close = if let Some((target, worker)) = desktop_close {
        sessions::accept_close(&tx, &target.chat_id, &target.epoch, version, worker)?
    } else {
        None
    };
    let result = OperationResult {
        operation_id: op.into(),
        entity_kind: entity.into(),
        entity_id: subject,
        version: Some(version),
        state: state.into(),
        detail: match &launch {
            Some(plan) => match &plan.native {
                Some(native) => json!({"native":native.binding}),
                None => json!({"profile":plan.profile}),
            },
            None => json!({}),
        },
    };
    tx.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
        VALUES(?1,'desktop_chat','chat_command',?2,?3,?4)",
        params![op,hash,serde_json::to_string(&result)?,chrono::Utc::now().to_rfc3339()])?;
    tx.commit()?;
    // Publish before releasing the store so the next holder cannot hide
    // the start of the Close interval from the worker.
    let notified = close.map(|signal| signal.committed(version, std::time::Instant::now()));
    drop(db);
    match &cmd {
        Command::Limits { .. } => sessions::notify_workers(app, None),
        Command::Close(target) | Command::Pause(target) | Command::Resume(target) => {
            sessions::notify_workers(app, Some(&target.chat_id));
        }
        Command::Open { .. }
        | Command::OpenNativeClaude { .. }
        | Command::OpenNativeShell { .. }
        | Command::ContinueNativeClaude { .. }
        | Command::DeleteRecording(_) => {}
    }
    // The committed receipt owns the reply. A supervision failure changes live state only.
    let follow_up = if let Some(plan) = launch {
        sessions::start(app, id, epoch, plan)
    } else if let Some(Err(error)) = notified {
        Err(error)
    } else {
        Ok(())
    };
    if follow_up.is_err() {
        let _ = sessions::hold_interrupted(&app.store, &result.entity_id);
        sessions::notify_workers(app, Some(&result.entity_id));
    }
    Ok(result)
}
