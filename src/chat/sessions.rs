use super::{
    launch,
    protection::Launch,
    protocol::{Conversation, STOPPED},
    recording,
    terminal::Live,
};
use crate::{
    domain::{same_process_start, PeerProcessIdentity, ProcessGenerationAnchor},
    operations::Application,
    store::Store,
    supervisor::{self, ProcessInfo},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, TransactionBehavior};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    process::Child,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) const LOST:&str="Terminal ownership was interrupted. No input was replayed. Restart the computer to verify that all children stopped.";
const WAIT:&str="Claude or a child may still be running. Check the process and retry Close. The folder stays reserved.";

pub(crate) fn recover(store: &Store) -> Result<()> {
    if super::active(&*store.lock()?)? == 0 {
        return Ok(());
    }
    let boot = supervisor::system_boot_identity()?;
    recover_on_boot(store, &boot)
}

pub(super) fn recover_on_boot(store: &Store, boot: &str) -> Result<()> {
    let mut db = store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut query = tx.prepare("SELECT id,boot FROM chats WHERE state!='closed'")?;
    let rows = query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(query);
    for (id, recorded) in rows {
        let (state, reason) = if supervisor::boot_identity_proves_reboot(&recorded, boot) {
            ("closed","Chat was interrupted. A later system boot confirmed closure. The final output may be incomplete.")
        } else {
            ("held", LOST)
        };
        // A held worker can still capture output. Only an already recorded interruption
        // has accounted for the lost tail across service starts.
        tx.execute("UPDATE chats SET state=?2,reason=?3,version=version+1,attachment_revision=attachment_revision+1,
            gaps=gaps+CASE WHEN reason=?4 THEN 0 ELSE 1 END WHERE id=?1",params![id,state,reason,LOST])?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn workers_quiet(app: &Application) -> Result<bool> {
    let mut workers = app
        .chats
        .workers
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat worker inventory unavailable."))?;
    workers.retain(|_, worker| !worker.is_finished());
    Ok(workers.is_empty())
}

pub(crate) fn drain(app: &Application) -> Result<()> {
    app.store.lock()?.execute("UPDATE chats SET state='closing',reason='Stopping for service shutdown.',
        version=version+1,attachment_revision=attachment_revision+1 WHERE state IN ('open','opening')",[])?;
    Ok(())
}

fn mark(store: &Store, id: &str, state: &str, reason: &str) -> Result<()> {
    store.lock()?.execute(
        "UPDATE chats SET state=?2,reason=?3,version=version+1,
        attachment_revision=attachment_revision+1 WHERE id=?1 AND state!='closed'
        AND (state!=?2 OR reason!=?3)",
        params![id, state, reason],
    )?;
    Ok(())
}

pub(super) fn hold_interrupted(store: &Store, id: &str) -> Result<()> {
    store.lock()?.execute(
        "UPDATE chats SET state='held',reason=?2,version=version+1,
         attachment_revision=attachment_revision+1,gaps=gaps+CASE WHEN reason=?2 THEN 0 ELSE 1 END
         WHERE id=?1 AND state!='closed' AND (state!='held' OR reason!=?2)",
        params![id, LOST],
    )?;
    Ok(())
}

pub(super) fn check_close(app: &Application, id: &str) -> Result<()> {
    if super::mobile::stopping(app, id)? {
        return Ok(());
    }
    let running = app
        .chats
        .workers
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
        .get(id)
        .is_some_and(|w| !w.is_finished());
    if !running {
        hold_interrupted(&app.store, id)?;
    }
    Ok(())
}

pub(super) fn start(app: &Application, id: String, epoch: String, plan: Launch) -> Result<()> {
    let mut workers = app
        .chats
        .workers
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?;
    workers.retain(|_, worker| !worker.is_finished());
    let service = app.clone();
    let chat = id.clone();
    let worker = std::thread::Builder::new()
        .name("chat-pty".into())
        .spawn(move || {
            let Ok((mut child, master)) = launch::spawn(&service, &plan, &chat) else {
                let _ = mark(
                    &service.store,
                    &chat,
                    "closed",
                    "Claude did not start. Check the version, folder and sandbox.",
                );
                return;
            };
            let outcome = observe(&service, &chat, epoch, plan, master, &mut child);
            if let Ok(mut sessions) = service.chats.live.lock() {
                sessions.remove(&chat);
            }
            match outcome {
                Ok(reason) => {
                    let _ = mark(&service.store, &chat, "closed", reason);
                }
                Err(_) => {
                    // Dropping the PTY requests hangup. Never guess at a PID or release a lost generation.
                    let _ = hold_interrupted(&service.store, &chat);
                    while matches!(child.try_wait(), Ok(None)) {
                        std::thread::sleep(Duration::from_millis(500));
                        let _ = hold_interrupted(&service.store, &chat);
                    }
                    let _ = hold_interrupted(&service.store, &chat);
                }
            }
        });
    match worker {
        Ok(worker) => {
            workers.insert(id, worker);
        }
        Err(_) => mark(&app.store, &id, "closed", "Cannot start a chat worker.")?,
    }
    Ok(())
}

type Members = Vec<(u32, String, i32)>;

fn extend_members(members: &mut Members, inventory: &[ProcessInfo], group: i32) -> Result<()> {
    let known = members
        .iter()
        .map(|(pid, marker, _)| (*pid, marker))
        .collect::<HashMap<_, _>>();
    let retained = inventory
        .iter()
        .filter(|p| {
            known
                .get(&p.pid)
                .is_some_and(|start| same_process_start(start, &p.start))
        })
        .cloned()
        .collect::<Vec<_>>();
    let previous = retained.iter().map(|p| p.pid).collect::<HashSet<_>>();
    for p in supervisor::discover_processes(None, Some(group), inventory, &retained) {
        ensure!(
            !p.start.is_empty() && p.pid > 1,
            "Missing chat process identity."
        );
        if !previous.contains(&p.pid) {
            ensure!(members.len() < 8192, "Chat process inventory is full.");
            members.push((p.pid, p.start.clone(), p.pgid));
        }
    }
    Ok(())
}

fn remember(store: &Store, id: &str, members: &[(u32, String, i32)], root: u32) -> Result<()> {
    if members.is_empty() {
        return Ok(());
    }
    let mut db = store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (pid, marker, group) in members {
        tx.execute("INSERT OR IGNORE INTO chat_members(chat_id,pid,marker,pgid,leader) VALUES(?1,?2,?3,?4,?5)",
            params![id,pid,marker,group,*pid==root])?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn owns_peer(
    store: &Store,
    peer: &PeerProcessIdentity,
    inventory: &[ProcessInfo],
) -> Result<bool> {
    let mut managed = HashMap::new();
    let by_pid = inventory
        .iter()
        .map(|p| (p.pid, p))
        .collect::<HashMap<_, _>>();
    let mut groups = HashSet::new();
    {
        let db = store.lock()?;
        let mut query = db.prepare(
            "SELECT m.pid,m.marker,m.pgid,m.leader FROM chat_members m
            JOIN chats c ON c.id=m.chat_id WHERE c.state!='closed'",
        )?;
        let mut rows = query.query([])?;
        while let Some(r) = rows.next()? {
            let pid: u32 = r.get(0)?;
            let marker: String = r.get(1)?;
            let group: i32 = r.get(2)?;
            if let Some(p) = by_pid
                .get(&pid)
                .filter(|p| same_process_start(&marker, &p.start))
            {
                managed.insert(pid, p.start.clone());
            }
            if r.get::<_, bool>(3)?
                && by_pid
                    .get(&pid)
                    .is_none_or(|p| same_process_start(&marker, &p.start))
            {
                groups.insert(group);
            }
        }
    }
    for p in inventory.iter().filter(|p| groups.contains(&p.pgid)) {
        managed.insert(p.pid, p.start.clone());
    }
    if managed.is_empty() {
        return Ok(false);
    }
    supervisor::peer_matches_managed_identity_or_descendant(peer, inventory, &managed)
}

fn initialize(app: &Application, id: &str, live: &Live, child: &mut Child) -> Result<()> {
    let pipe = child.stdin.take().context(STOPPED)?;
    live.plan.revalidate(app)?;
    live.current_process()?;
    ensure!(live.foreground(), STOPPED);
    live.plan.check_lease(&*app.store.lock()?, id)?;
    launch::nonblocking(&pipe)?;
    let (conversation, request) =
        Conversation::new(live.plan.session_id, live.plan.profile.clone());
    launch::write_once(&pipe, request.as_bytes())?;
    let mut screen = live.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
    screen.conversation = conversation;
    screen.input = Some(Arc::new(pipe));
    screen.observe();
    Ok(())
}

fn publish(app: &Application, id: &str, live: &Live, offset: i64, text: &str) -> Result<()> {
    let mut db = app.store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if offset == 0 {
        live.plan.check_lease(&tx, id)?;
        ensure!(
            app.dispatch_enabled()
                && !app.is_draining()
                && !crate::workflow::start::restore_held(&tx)?
                && tx.execute(
                    "UPDATE chats SET state='open',reason='Recording output.',version=version+1
                 WHERE id=?1 AND epoch=?2 AND state='opening' AND keyboard_requested=1",
                    params![id, live.epoch],
                )? == 1,
            STOPPED
        );
        if recording::full(&tx)? {
            recording::pause_full(&tx)?;
        }
    }
    recording::append_text(&tx, id, offset, text)?;
    tx.commit()?;
    Ok(())
}

fn observe(
    app: &Application,
    id: &str,
    epoch: String,
    plan: Launch,
    master: std::fs::File,
    child: &mut Child,
) -> Result<&'static str> {
    let pid = child.id();
    let birth = supervisor::paired_generation_start(pid)?;
    let marker = supervisor::native_start_marker(pid)?;
    let group = unsafe { libc::getpgid(pid as i32) };
    ensure!(
        pid > 1 && group == pid as i32,
        "Chat does not own its terminal group."
    );
    let mut members = vec![(pid, marker.clone(), group)];
    remember(&app.store, id, &members, pid)?;
    let anchor = ProcessGenerationAnchor {
        pid,
        process_group_id: group,
        native_start_marker: marker,
        boot_identity: plan.boot.clone(),
    };
    let live = Arc::new(Live {
        plan,
        epoch,
        anchor,
        birth,
        master,
        terminal: Default::default(),
    });
    let launched = Instant::now();
    while live.current_process().is_err()
        && launched.elapsed() < Duration::from_secs(5)
        && child.try_wait()?.is_none()
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut outcome = "Claude exited. The recording contains output only.";
    if initialize(app, id, &live, child).is_err() {
        outcome = STOPPED;
        mark(&app.store, id, "closing", outcome)?;
    }
    let mut foreground = live.foreground();
    app.chats
        .live
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
        .insert(id.into(), live.clone());
    let mut bytes = vec![0; recording::FRAME];
    let mut offset = 0;
    let mut reaped = false;
    let mut eof = false;
    let mut closing: Option<Instant> = None;
    let mut sample = Instant::now();
    let mut verified = Instant::now();
    loop {
        let state: String = app.store.lock()?.query_row(
            "SELECT state FROM chats WHERE id=?1 AND epoch=?2",
            params![id, live.epoch],
            |r| r.get(0),
        )?;
        if state == "closing" && closing.is_none() {
            closing = Some(Instant::now());
            live.terminal
                .lock()
                .map_err(|_| anyhow::anyhow!(STOPPED))?
                .retire();
            if !reaped && child.try_wait()?.is_none() && live.current_process().is_ok() {
                // This worker alone owns and reaps the child. Its PID cannot be reused before wait.
                unsafe {
                    libc::kill(pid as i32, libc::SIGHUP);
                }
            }
        }
        if state == "held" {
            closing = None;
        }
        if !reaped && child.try_wait()?.is_some() {
            reaped = true;
        }
        let active = matches!(state.as_str(), "opening" | "open");
        let mut failed = state == "opening" && launched.elapsed() > Duration::from_secs(30);
        let mut display = None;
        if !eof {
            let mut reader = &live.master;
            let mut screen = live.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
            failed |= screen.conversation.stopped();
            match reader.read(&mut bytes) {
                Ok(0) => eof = true,
                Ok(n) if active && !failed => match screen.receive(&bytes[..n]) {
                    Ok(text) => display = text,
                    Err(_) => failed = true,
                },
                Ok(_) => {}
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.raw_os_error() == Some(libc::EIO) => eof = true,
                Err(_) => failed = true,
            }
            if active && (failed || reaped || eof) {
                failed |= !screen.conversation.ready();
                screen.retire();
            }
        }
        if let Some(text) = display {
            let invalid_open = offset == 0
                && (reaped
                    || eof
                    || !live.foreground()
                    || live.current_process().is_err()
                    || live.plan.revalidate(app).is_err());
            if invalid_open || publish(app, id, &live, offset, &text).is_err() {
                failed = true;
            } else {
                offset += text.len() as i64;
            }
        }
        if active && (failed || reaped || eof) {
            if failed {
                outcome = STOPPED;
            }
            mark(
                &app.store,
                id,
                "closing",
                if failed {
                    STOPPED
                } else {
                    "Checking remaining processes and output."
                },
            )?;
        }
        if sample <= Instant::now() {
            sample = Instant::now() + Duration::from_millis(350);
            let current = live.foreground();
            {
                let mut screen = live
                    .terminal
                    .lock()
                    .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?;
                let lost = screen.observe();
                if foreground && !current {
                    screen.invalidate();
                }
                if lost || (foreground && !current) {
                    // Publish the invalidation before another attachment can take ownership.
                    app.store.lock()?.execute(
                        "UPDATE chats SET attachment_revision=attachment_revision+1 WHERE id=?1",
                        [id],
                    )?;
                }
            }
            foreground = current;
            if !reaped && state == "open" && verified.elapsed() > Duration::from_secs(5) {
                verified = Instant::now();
                if live.current_process().is_err() || live.plan.revalidate(app).is_err() {
                    outcome = "Chat protection changed. Claude was stopped.";
                    mark(
                        &app.store,
                        id,
                        "closing",
                        "Chat protection changed. Stopping Claude.",
                    )?;
                }
            }
            let inventory = supervisor::process_inventory()?;
            let old = members.len();
            extend_members(&mut members, &inventory, group)?;
            remember(&app.store, id, &members[old..], pid)?;
            if reaped && eof && state != "held" {
                let observed = inventory
                    .iter()
                    .map(|p| (p.pid, p.pgid, p.start.clone()))
                    .collect::<Vec<_>>();
                if crate::recovery::verify_generation_absent_evidence(
                    "chat",
                    id,
                    &members,
                    Some(group),
                    Some(&live.anchor),
                    Some(&live.plan.boot),
                    &live.plan.boot,
                    &observed,
                )
                .is_ok()
                {
                    return Ok(outcome);
                }
            }
            if closing.is_some_and(|at| at.elapsed() > Duration::from_secs(5)) {
                mark(&app.store, id, "held", WAIT)?;
                closing = None;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
