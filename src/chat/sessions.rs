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
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    process::Child,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod observation;
use observation::{Observer, Tick};

pub(super) const LOST:&str="Terminal ownership was interrupted. No input was replayed. Restart the computer to verify that all children stopped.";
const WAIT:&str="Claude or a child may still be running. Check the process and retry Close. The folder stays reserved.";

pub(super) struct Worker {
    pub epoch: String,
    pub close: Arc<CloseSignal>,
    pub thread: std::thread::JoinHandle<()>,
}

#[derive(Clone, Copy)]
struct Close {
    version: i64,
    started: Instant,
}

// One worker owns this slot for its entire epoch, including startup. Never
// acquire a second lock while holding the slot.
#[derive(Default)]
pub(super) struct CloseSignal {
    pending: Mutex<Option<Close>>,
}

impl CloseSignal {
    fn is_pending(&self) -> Result<bool> {
        let pending = self.pending.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
        Ok(pending.is_some())
    }

    pub(super) fn committed(&self, version: i64, started: Instant) -> Result<()> {
        let mut pending = self.pending.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
        *pending = Some(Close { version, started });
        Ok(())
    }
}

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
    workers.retain(|_, worker| !worker.thread.is_finished());
    Ok(workers.is_empty())
}

pub(crate) fn drain(app: &Application) -> Result<()> {
    let owners = app
        .chats
        .workers
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
        .iter()
        .map(|(id, worker)| ((id.clone(), worker.epoch.clone()), worker.close.clone()))
        .collect();
    drain_active(&app.store, &owners)
}

fn drain_active(store: &Store, owners: &HashMap<(String, String), Arc<CloseSignal>>) -> Result<()> {
    let mut db = store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut query = tx.prepare(
        "UPDATE chats SET state='closing',reason='Stopping for service shutdown.',
         version=version+1,attachment_revision=attachment_revision+1
         WHERE state IN ('open','opening') RETURNING id,epoch,version",
    )?;
    let changed = query
        .query_map([], |row| Ok(((row.get(0)?, row.get(1)?), row.get(2)?)))?
        .collect::<rusqlite::Result<Vec<((String, String), i64)>>>()?;
    drop(query);
    tx.commit()?;
    let started = Instant::now();
    for (key, version) in changed {
        if let Some(signal) = owners.get(&key) {
            signal.committed(version, started)?;
        }
    }
    Ok(())
}

fn failed_start(store: &Store, id: &str, epoch: &str, reason: &str) -> Result<()> {
    store.lock()?.execute(
        "UPDATE chats SET state='closed',reason=?3,version=version+1,
         attachment_revision=attachment_revision+1
         WHERE id=?1 AND epoch=?2 AND state IN ('opening','closing')",
        params![id, epoch, reason],
    )?;
    Ok(())
}

fn close_active(db: &mut Connection, id: &str, live: &Live, reason: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx
        .query_row(
            "UPDATE chats SET state='closing',reason=?3,version=version+1,
         attachment_revision=attachment_revision+1
         WHERE id=?1 AND epoch=?2 AND state IN ('opening','open') RETURNING version",
            params![id, live.epoch, reason],
            |row| row.get(0),
        )
        .optional()?;
    tx.commit()?;
    if let Some(version) = changed {
        live.close.committed(version, Instant::now())?;
    }
    Ok(())
}

pub(super) fn hold_for_exit(
    db: &Connection,
    id: &str,
    epoch: &str,
    version: i64,
) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE chats SET state='held',reason=?3,version=version+1,
         attachment_revision=attachment_revision+1
         WHERE id=?1 AND epoch=?2 AND state='closing' AND version=?4",
        params![id, epoch, WAIT, version],
    )
}

pub(super) fn hold_interrupted(store: &Store, id: &str) -> Result<()> {
    record_interruption(&*store.lock()?, id, None)?;
    Ok(())
}

pub(super) fn interrupt_synthetic_close(
    store: &Store,
    id: &str,
    epoch: &str,
    version: i64,
) -> Result<()> {
    let mut db = store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // With no surviving observer, accept_close rechecks the exact Close
    // and records the interruption under the same write lock.
    accept_close(&tx, id, epoch, version, None)?;
    tx.commit()?;
    Ok(())
}

fn record_interruption(db: &Connection, id: &str, epoch: Option<&str>) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE chats SET state='held',reason=?2,version=version+1,
         attachment_revision=attachment_revision+1,gaps=gaps+CASE WHEN reason=?2 THEN 0 ELSE 1 END
         WHERE id=?1 AND (?3 IS NULL OR epoch=?3) AND state!='closed' AND (state!='held' OR reason!=?2)",
        params![id, LOST, epoch],
    )
}

pub(super) fn accept_close(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    epoch: &str,
    version: i64,
    worker: Option<Arc<CloseSignal>>,
) -> Result<Option<Arc<CloseSignal>>> {
    // LOST survives the Close update. The interrupted worker can still be
    // reaping after its last hold, whereas a WAIT observer keeps sampling.
    let interrupted: bool = tx.query_row(
        "SELECT reason=?4 FROM chats WHERE id=?1 AND epoch=?2 AND version=?3 AND state='closing'",
        params![id, epoch, version, LOST],
        |row| row.get(0),
    )?;
    if let Some(signal) = worker {
        if !interrupted && !signal.pending.is_poisoned() {
            return Ok(Some(signal));
        }
    }
    ensure!(record_interruption(tx, id, Some(epoch))? == 1, STOPPED);
    Ok(None)
}

pub(super) fn start(app: &Application, id: String, epoch: String, plan: Launch) -> Result<()> {
    let mut workers = app
        .chats
        .workers
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?;
    workers.retain(|_, worker| !worker.thread.is_finished());
    let service = app.clone();
    let chat = id.clone();
    let close = Arc::new(CloseSignal::default());
    let worker_close = close.clone();
    let worker_epoch = epoch.clone();
    let worker = std::thread::Builder::new()
        .name("chat-pty".into())
        .spawn(move || {
            let Ok((mut child, master)) = launch::spawn(&service, &plan, &chat) else {
                while failed_start(
                    &service.store,
                    &chat,
                    &worker_epoch,
                    "Claude did not start. Check the version, folder and sandbox.",
                )
                .is_err()
                {
                    std::thread::sleep(Duration::from_millis(500));
                }
                return;
            };
            let mut members = Members::default();
            let outcome = observe(
                &service,
                &chat,
                worker_epoch.clone(),
                worker_close,
                plan,
                master,
                &mut child,
                &mut members,
            );
            let removed = service.chats.live.lock().ok().and_then(|mut sessions| {
                if sessions.get(&chat)?.epoch != worker_epoch {
                    return None;
                }
                sessions.remove(&chat)
            });
            if let Some(live) = removed {
                if let Ok(mut screen) = live.terminal.lock() {
                    screen.retire();
                };
            }
            if outcome.is_err() {
                // Dropping the PTY requests hangup. Never guess at a PID or release a lost generation.
                loop {
                    let running = matches!(child.try_wait(), Ok(None));
                    let recorded =
                        members.hold_interrupted(&service.store, &chat, &worker_epoch, child.id());
                    if !running && recorded.is_ok() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        });
    match worker {
        Ok(thread) => {
            workers.insert(
                id,
                Worker {
                    epoch,
                    close,
                    thread,
                },
            );
        }
        Err(_) => {
            drop(workers);
            failed_start(&app.store, &id, &epoch, "Cannot start a chat worker.")?;
        }
    }
    Ok(())
}

type Member = (u32, String, i32);

#[derive(Default)]
struct Members {
    committed: Vec<Member>,
    pending: Vec<Member>,
}

impl Members {
    fn hold_interrupted(&mut self, store: &Store, id: &str, epoch: &str, root: u32) -> Result<()> {
        let mut db = store.lock()?;
        ensure!(db.is_autocommit(), STOPPED);
        record_interruption(&db, id, Some(epoch))?;
        let held = db
            .query_row(
                "SELECT state='held' AND reason=?3 FROM chats
                 WHERE id=?1 AND epoch=?2 AND state!='closed'",
                params![id, epoch, LOST],
                |row| row.get::<_, bool>(0),
            )
            .optional()?;
        let Some(held) = held else {
            return Ok(());
        };
        ensure!(held, STOPPED);
        self.commit(&mut db, id, root)
    }

    fn commit(&mut self, db: &mut rusqlite::Connection, id: &str, root: u32) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (pid, marker, group) in &self.pending {
            let inserted = tx.execute(
                "INSERT INTO chat_members(chat_id,pid,marker,pgid,leader) VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(chat_id,pid,marker) DO NOTHING",
                params![id, pid, marker, group, *pid == root],
            )?;
            if inserted == 0 {
                // An earlier commit may have succeeded without returning confirmation.
                tx.query_row(
                    "SELECT 1 FROM chat_members WHERE chat_id=?1 AND pid=?2 AND marker=?3
                     AND pgid=?4 AND leader=?5",
                    params![id, pid, marker, group, *pid == root],
                    |_| Ok(()),
                )?;
            }
        }
        tx.commit()?;
        self.committed.append(&mut self.pending);
        Ok(())
    }
}

fn extend_members(members: &mut Members, inventory: &[ProcessInfo], group: i32) -> Result<()> {
    let known = members
        .committed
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
            ensure!(
                members.committed.len() + members.pending.len() < 8192,
                "Chat process inventory is full."
            );
            members.pending.push((p.pid, p.start, p.pgid));
        }
    }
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

fn initialize(
    app: &Application,
    id: &str,
    live: &Live,
    child: &mut Child,
    observer: &mut Observer<'_>,
) -> Result<()> {
    let pipe = child.stdin.take().context(STOPPED)?;
    live.plan.revalidate(app)?;
    live.current_process()?;
    ensure!(live.foreground(), STOPPED);
    live.plan.check_lease(&*observer.worker_db(child)?, id)?;
    launch::nonblocking(&pipe)?;
    let (conversation, request) =
        Conversation::new(live.plan.session_id, live.plan.profile.clone());
    launch::write_once(&pipe, request.as_bytes())?;
    let mut screen = live.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
    screen.conversation = conversation;
    screen.input = Some(Arc::new(pipe));
    Ok(())
}

fn publish(
    app: &Application,
    db: &mut Connection,
    id: &str,
    live: &Live,
    offset: i64,
    text: &str,
) -> Result<()> {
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

fn hang_up(live: &Live, child: &mut Child) -> Result<()> {
    if child.id() == live.anchor.pid
        && child.try_wait()?.is_none()
        && live.current_process().is_ok()
    {
        // This worker alone owns and reaps the child. Its PID cannot be reused before wait.
        unsafe {
            libc::kill(live.anchor.pid as i32, libc::SIGHUP);
        }
    }
    Ok(())
}

fn observe(
    app: &Application,
    id: &str,
    epoch: String,
    close: Arc<CloseSignal>,
    plan: Launch,
    master: std::fs::File,
    child: &mut Child,
    members: &mut Members,
) -> Result<()> {
    let pid = child.id();
    let birth = supervisor::paired_generation_start(pid)?;
    let marker = supervisor::native_start_marker(pid)?;
    let group = unsafe { libc::getpgid(pid as i32) };
    ensure!(
        pid > 1 && group == pid as i32,
        "Chat does not own its terminal group."
    );
    members.pending.push((pid, marker.clone(), group));
    let anchor = ProcessGenerationAnchor {
        pid,
        process_group_id: group,
        native_start_marker: marker,
        boot_identity: plan.boot.clone(),
    };
    let live = Arc::new(Live {
        plan,
        epoch,
        close,
        anchor,
        birth,
        master,
        terminal: Default::default(),
    });
    let mut observer = Observer::new(&app.store, id, &live, members)?;
    {
        let mut db = observer.worker_db(child)?;
        observer.publish(&mut db)?;
    }
    let launched = Instant::now();
    while live.current_process().is_err()
        && launched.elapsed() < Duration::from_secs(5)
        && child.try_wait()?.is_none()
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut outcome = "Claude exited. The recording contains output only.";
    if initialize(app, id, &live, child, &mut observer).is_err() {
        outcome = STOPPED;
        close_active(&mut *observer.worker_db(child)?, id, &live, outcome)?;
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
    let mut sample = Instant::now();
    let mut verified = Instant::now();
    loop {
        if !reaped && child.try_wait()?.is_some() {
            reaped = true;
        }
        let state = observer.tick(Instant::now())?;
        if state == Tick::Busy {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        if state == Tick::HangUp {
            if !reaped {
                hang_up(&live, child)?;
            }
            continue;
        }
        let active = matches!(state, Tick::Opening | Tick::Open);
        let mut failed = state == Tick::Opening && launched.elapsed() > Duration::from_secs(30);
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
            if invalid_open
                || publish(
                    app,
                    &mut *observer.worker_db(child)?,
                    id,
                    &live,
                    offset,
                    &text,
                )
                .is_err()
            {
                failed = true;
            } else {
                offset += text.len() as i64;
            }
        }
        if active && (failed || reaped || eof) {
            if failed {
                outcome = STOPPED;
            }
            close_active(
                &mut *observer.worker_db(child)?,
                id,
                &live,
                if failed {
                    STOPPED
                } else {
                    "Checking remaining processes and output."
                },
            )?;
            continue;
        }
        if sample <= Instant::now() {
            sample = Instant::now() + Duration::from_millis(350);
            let current = live.foreground();
            observer.check_binding(foreground && !current)?;
            foreground = current;
            if !reaped && state == Tick::Open && verified.elapsed() > Duration::from_secs(5) {
                verified = Instant::now();
                if live.current_process().is_err() || live.plan.revalidate(app).is_err() {
                    outcome = "Chat protection changed. Claude was stopped.";
                    close_active(
                        &mut *observer.worker_db(child)?,
                        id,
                        &live,
                        "Chat protection changed. Stopping Claude.",
                    )?;
                    continue;
                }
            }
            let exit_before_scan = (reaped && eof).then_some(outcome);
            let mut next_check = Instant::now();
            let inventory = supervisor::process_inventory_until(|| {
                let now = Instant::now();
                if now < next_check {
                    return false;
                }
                next_check = now + Duration::from_millis(20);
                observer.should_yield(state, now)
            });
            if observer.sample(state, exit_before_scan, inventory)? {
                return Ok(());
            }
            continue;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
