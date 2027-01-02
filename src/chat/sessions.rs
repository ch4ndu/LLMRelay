use super::{
    launch,
    protection::Launch,
    protocol::{Conversation, STOPPED},
    recording,
    terminal::{Live, Screen},
};
use crate::{
    domain::{same_process_start, PeerProcessIdentity, ProcessGenerationAnchor},
    operations::Application,
    store::Store,
    supervisor::{
        self,
        chat_observation::{Receiver, Snapshot, Subscription, Wake},
        ProcessInfo,
    },
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    os::fd::AsRawFd,
    panic::{catch_unwind, AssertUnwindSafe},
    process::{Child, ChildStdin},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant},
};

mod observation;
use observation::{Observer, Tick, CLOSE_WAIT};

pub(super) const LOST:&str="Terminal ownership was interrupted. No input was replayed. Restart the computer to verify that all children stopped.";
pub(super) const WAIT:&str="Claude or a child may still be running. Check the process and retry Close. The folder stays reserved.";

struct Wording {
    exited: &'static str,
    failed: &'static str,
    waiting: &'static str,
    changed: &'static str,
    stopping: &'static str,
    not_started: &'static str,
}

static LIMITED: Wording = Wording {
    exited: "Claude exited. The recording contains output only.",
    failed: STOPPED,
    waiting: WAIT,
    changed: "Chat protection changed. Claude was stopped.",
    stopping: "Chat protection changed. Stopping Claude.",
    not_started: "Claude did not start. Check the version, folder and sandbox.",
};

static NATIVE: Wording = Wording {
    exited: "The terminal exited. No tracked work remains. Background work you started can continue.",
    failed: "The terminal could not continue. No input was resent.",
    waiting: "The terminal or its tracked work may still be running. Check it and retry Close. The folder stays reserved.",
    changed: "The folder, program or protections changed. The terminal was stopped.",
    stopping: "The folder, program or protections changed. Stopping the terminal.",
    not_started: "The terminal did not start. Review the program and folder, then open a new one.",
};

impl Launch {
    fn wording(&self) -> &'static Wording {
        if self.native.is_some() {
            &NATIVE
        } else {
            &LIMITED
        }
    }
}

// Checks must start within 100 ms of each other even when the scheduler wakes this thread late.
const CHILD_CHECK: Duration = Duration::from_millis(25);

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

#[derive(Default, PartialEq, Eq)]
enum ChildState {
    #[default]
    Running,
    Exited,
    Unsupervised,
}

// The worker and the child supervisor each consume an accepted Close once.
#[derive(Default)]
struct Pending {
    worker: Option<Close>,
    hangup: Option<Close>,
    child: ChildState,
    stopped: bool,
}

// One worker owns this slot for its entire epoch, including startup. Never
// acquire a second lock while holding the slot.
#[derive(Default)]
pub(super) struct CloseSignal {
    pending: Mutex<Pending>,
    attention: Condvar,
    wake: Arc<Wake>,
}

impl CloseSignal {
    fn lock(&self) -> Result<MutexGuard<'_, Pending>> {
        self.pending.lock().map_err(|_| anyhow::anyhow!(STOPPED))
    }

    fn is_pending(&self) -> Result<bool> {
        Ok(self.lock()?.worker.is_some())
    }

    pub(super) fn committed(&self, version: i64, started: Instant) -> Result<()> {
        let mut pending = self.lock()?;
        let close = Close { version, started };
        pending.worker = Some(close);
        if pending.child == ChildState::Running {
            pending.hangup = Some(close);
        }
        Ok(())
    }

    // Call after a commit, without the Store guard.
    pub(super) fn notify(&self) {
        self.wake.notify_changed();
        self.attention.notify_one();
    }

    fn child_exited(&self) -> Result<bool> {
        let pending = self.lock()?;
        ensure!(pending.child != ChildState::Unsupervised, STOPPED);
        Ok(pending.child == ChildState::Exited)
    }

    fn record_exit(&self) -> Result<()> {
        let mut pending = self.lock()?;
        pending.child = ChildState::Exited;
        pending.hangup = None;
        Ok(())
    }

    fn fresh_hangup(&self) -> Result<Option<Close>> {
        let mut pending = self.lock()?;
        pending.hangup = pending
            .hangup
            .filter(|close| close.started.elapsed() < CLOSE_WAIT);
        Ok(pending.hangup)
    }

    // The identity probe ran without the slot. Spend only the attempt it was
    // for, and only while that attempt still permits a signal.
    fn claim_hangup(&self, probed: Close) -> Result<bool> {
        let mut pending = self.lock()?;
        let current = pending
            .hangup
            .is_some_and(|close| close.version == probed.version);
        if !current || pending.stopped || pending.child != ChildState::Running {
            return Ok(false);
        }
        pending.hangup = None;
        Ok(probed.started.elapsed() < CLOSE_WAIT)
    }

    // Returns false once the worker needs the child back.
    fn await_hangup(&self, until: Instant) -> Result<bool> {
        let pending = self.lock()?;
        let limit = until.saturating_duration_since(Instant::now());
        let (pending, _) = self
            .attention
            .wait_timeout_while(pending, limit, |p| p.hangup.is_none() && !p.stopped)
            .map_err(|_| anyhow::anyhow!(STOPPED))?;
        Ok(!pending.stopped)
    }

    fn is_notified(&self) -> Result<bool> {
        Ok(self.is_pending()? || self.wake.is_stale())
    }
}

// The supervisor's last act on every path, including unwinding.
struct EndSupervision<'a>(&'a CloseSignal);

impl Drop for EndSupervision<'_> {
    fn drop(&mut self) {
        let mut pending = self.0.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.child == ChildState::Running {
            pending.child = ChildState::Unsupervised;
        }
        drop(pending);
        self.0.notify();
    }
}

// Lets the scope join when the worker returns or unwinds.
struct StopSupervision<'a>(&'a CloseSignal);

impl Drop for StopSupervision<'_> {
    fn drop(&mut self) {
        let mut pending = self.0.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.stopped = true;
        drop(pending);
        self.0.attention.notify_one();
    }
}

// The host pass recovers any notice that cannot be sent here.
pub(super) fn notify_workers(app: &Application, chat: Option<&str>) {
    let signals = match app.chats.workers.lock() {
        Ok(workers) => workers
            .iter()
            .filter(|(id, _)| chat.is_none_or(|chat| chat == id.as_str()))
            .map(|(_, worker)| worker.close.clone())
            .collect::<Vec<_>>(),
        Err(_) => return,
    };
    for signal in signals {
        signal.notify();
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
    Ok(workers.is_empty()
        && app
            .chats
            .sampler
            .get()
            .is_none_or(|sampler| sampler.quiet()))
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
    let mut recorded = Ok(());
    let mut signals = Vec::new();
    for (key, version) in changed {
        if let Some(signal) = owners.get(&key) {
            // One failed slot must not hide the shutdown from the other chats.
            recorded = recorded.and(signal.committed(version, started));
            signals.push(signal);
        }
    }
    drop(db);
    for signal in signals {
        signal.notify();
    }
    recorded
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
    waiting: &str,
) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE chats SET state='held',reason=?3,version=version+1,
         attachment_revision=attachment_revision+1
         WHERE id=?1 AND epoch=?2 AND state='closing' AND version=?4",
        params![id, epoch, waiting, version],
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
            let launched = worker_close.wake.listen().and_then(|wakes| {
                let (child, master) = launch::spawn(&service, &plan, &chat)?;
                Ok((wakes, child, master))
            });
            let Ok((wakes, mut child, master)) = launched else {
                while failed_start(
                    &service.store,
                    &chat,
                    &worker_epoch,
                    plan.wording().not_started,
                )
                .is_err()
                {
                    std::thread::sleep(Duration::from_millis(500));
                }
                return;
            };
            let mut members = Members::default();
            // A panic must reach the same hold as any other lost owner.
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                observe(
                    &service,
                    &chat,
                    worker_epoch.clone(),
                    (worker_close, wakes),
                    plan,
                    master,
                    &mut child,
                    &mut members,
                )
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!(STOPPED)));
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
                    let reaped = matches!(child.try_wait(), Ok(Some(_)));
                    let recorded =
                        members.hold_interrupted(&service.store, &chat, &worker_epoch, child.id());
                    if reaped && recorded.is_ok() {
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

// An occupied group keeps its ID from becoming a new PID. A different leader
// therefore proves that the original group emptied and this one is not ours.
// Any other replacement is uncertain, so the original claim stays.
fn group_replaced(anchor: &ProcessGenerationAnchor, current: Option<&ProcessInfo>) -> bool {
    current.is_some_and(|row| {
        row.pgid == anchor.process_group_id
            && !row.start.trim().is_empty()
            && !same_process_start(&row.start, &anchor.native_start_marker)
    })
}

type Member = (u32, String, i32);

#[derive(Default)]
struct Members {
    committed: Vec<Member>,
    pending: Vec<Member>,
}

impl Members {
    fn known(&self) -> HashMap<u32, &String> {
        self.committed
            .iter()
            .map(|(pid, marker, _)| (*pid, marker))
            .collect()
    }

    fn contains(&self, row: &ProcessInfo) -> bool {
        self.committed
            .iter()
            .chain(&self.pending)
            .any(|(pid, marker, _)| *pid == row.pid && same_process_start(marker, &row.start))
    }

    fn extend_snapshot(
        &mut self,
        snapshot: &Snapshot,
        anchor: &ProcessGenerationAnchor,
    ) -> Result<()> {
        ensure!(self.pending.is_empty(), STOPPED);
        let previous = self
            .known()
            .into_iter()
            .filter_map(|(pid, marker)| {
                let row = snapshot.process(pid)?;
                same_process_start(marker, &row.start).then_some(pid)
            })
            .collect::<HashSet<_>>();
        let mut found = previous.clone();
        if !group_replaced(anchor, snapshot.process(anchor.pid)) {
            found.extend(snapshot.group(anchor.process_group_id).map(|p| p.pid));
        }
        let mut parents = found.iter().copied().collect::<Vec<_>>();
        while let Some(pid) = parents.pop() {
            for child in snapshot.children(pid) {
                if found.insert(child.pid) {
                    parents.push(child.pid);
                }
            }
        }
        // Discovery order is immaterial. Persistence follows the original ps order.
        let discovered = snapshot.rows().iter().filter(|p| found.contains(&p.pid));
        self.extend_members(
            discovered.map(|p| (p.pid, p.start.clone(), p.pgid)),
            &previous,
        )
    }

    fn extend_members(
        &mut self,
        discovered: impl Iterator<Item = Member>,
        previous: &HashSet<u32>,
    ) -> Result<()> {
        for (pid, start, group) in discovered {
            ensure!(
                !start.is_empty() && pid > 1,
                "Missing chat process identity."
            );
            if !previous.contains(&pid) {
                ensure!(
                    self.committed.len() + self.pending.len() < 8192,
                    "Chat process inventory is full."
                );
                self.pending.push((pid, start, group));
            }
        }
        Ok(())
    }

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

fn extend_members(
    members: &mut Members,
    inventory: &[ProcessInfo],
    anchor: &ProcessGenerationAnchor,
) -> Result<()> {
    let known = members.known();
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
    let leader = inventory.iter().find(|p| p.pid == anchor.pid);
    let group = (!group_replaced(anchor, leader)).then_some(anchor.process_group_id);
    let discovered = supervisor::discover_processes(None, group, inventory, &retained);
    members.extend_members(
        discovered.into_iter().map(|p| (p.pid, p.start, p.pgid)),
        &previous,
    )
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

// A Close can commit, and so signal, only under this Store guard. Keep it
// from the last checks through the write.
fn send_initialize(
    id: &str,
    live: &Live,
    pipe: &impl AsRawFd,
    request: &str,
    observer: &mut Observer<'_>,
    subscription: Option<&mut Subscription<'_>>,
) -> Result<()> {
    let db = observer.worker_db(subscription)?;
    ensure!(observer.read_state(&db)?.0 == Tick::Opening, STOPPED);
    live.plan.check_lease(&db, id)?;
    live.current_process()?;
    ensure!(
        live.foreground()
            && !observer.child_exited()?
            && !observer.should_yield(Tick::Opening, Instant::now()),
        STOPPED
    );
    launch::write_once(pipe, request.as_bytes())
}

fn initialize(
    app: &Application,
    id: &str,
    live: &Live,
    stdin: Option<ChildStdin>,
    observer: &mut Observer<'_>,
    subscription: &mut Subscription<'_>,
) -> Result<()> {
    let pipe = stdin.context(STOPPED)?;
    ensure!(
        !observer.should_yield(Tick::Opening, Instant::now()),
        STOPPED
    );
    live.plan.revalidate(app)?;
    launch::nonblocking(&pipe)?;
    let (conversation, request) =
        Conversation::new(live.plan.session_id, live.plan.profile.clone());
    send_initialize(id, live, &pipe, &request, observer, Some(subscription))?;
    let mut screen = live.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
    screen.conversation = conversation;
    screen.input = Some(Arc::new(pipe));
    Ok(())
}

// Native output never reaches the recording, so opening has its own transition.
fn open_native(
    app: &Application,
    id: &str,
    live: &Live,
    observer: &mut Observer<'_>,
    subscription: &mut Subscription<'_>,
) -> Result<()> {
    live.plan.revalidate(app)?;
    let mut db = observer.worker_db(Some(subscription))?;
    ensure!(
        live.foreground() && live.current_process().is_ok() && !observer.child_exited()?,
        STOPPED
    );
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    live.plan.check_lease(&tx, id)?;
    ensure!(
        app.dispatch_enabled()
            && !app.is_draining()
            && !crate::workflow::start::restore_held(&tx)?
            && tx.execute(
                "UPDATE chats SET state='open',reason='This terminal is running. Its output is not recorded.',
                 version=version+1 WHERE id=?1 AND epoch=?2 AND state='opening' AND keyboard_requested=1",
                params![id, live.epoch],
            )? == 1,
        STOPPED
    );
    tx.commit()?;
    drop(db);
    live.close.notify();
    Ok(())
}

// Returns whether the commit changed rows that other owners may be caching.
fn publish(
    app: &Application,
    db: &mut Connection,
    id: &str,
    live: &Live,
    offset: i64,
    text: &str,
) -> Result<bool> {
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
    // Close can commit while this output waits. The epoch still owns its tail.
    ensure!(
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chats
             WHERE id=?1 AND epoch=?2 AND state IN ('open','closing'))",
            params![id, live.epoch],
            |row| row.get::<_, bool>(0),
        )?,
        STOPPED
    );
    let recording_chats = || {
        tx.query_row(
            "SELECT count(*) FROM chats WHERE state='open' AND paused=0",
            [],
            |row| row.get::<_, i64>(0),
        )
    };
    let before = recording_chats()?;
    recording::append_text(&tx, id, offset, text)?;
    let quota_paused = recording_chats()? != before;
    tx.commit()?;
    Ok(offset == 0 || quota_paused)
}

// Never wait here for the Store, the screen, a policy check or the worker.
fn supervise_child(live: &Live, child: &mut Child) -> Result<()> {
    let _end = EndSupervision(&live.close);
    ensure!(child.id() == live.anchor.pid, STOPPED);
    loop {
        let next_check = Instant::now() + CHILD_CHECK;
        if child.try_wait()?.is_some() {
            return live.close.record_exit();
        }
        if let Some(close) = live.close.fresh_hangup()? {
            // A mismatch spends the attempt, as an error or expiry does.
            let current = live.current_process().is_ok();
            if live.close.claim_hangup(close)? && current {
                // This thread alone reaps the child. Its PID cannot be reused before wait.
                unsafe {
                    libc::kill(live.anchor.pid as i32, libc::SIGHUP);
                }
            }
        }
        if !live.close.await_hangup(next_check)? {
            return Ok(());
        }
    }
}

fn observe(
    app: &Application,
    id: &str,
    epoch: String,
    (close, wakes): (Arc<CloseSignal>, Receiver),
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
    let screen = Screen::new(plan.native.is_some());
    let live = Arc::new(Live {
        plan,
        epoch,
        close,
        wakes,
        anchor,
        birth,
        master,
        terminal: screen.into(),
    });
    let mut observer = Observer::new(&app.store, id, &live, members)?;
    let reader = observer.subscribe(&app.chats)?;
    let stdin = child.stdin.take();
    let supervised = &live;
    std::thread::scope(|scope| {
        let stop = StopSupervision(&live.close);
        let supervisor = std::thread::Builder::new()
            .name("chat-child".into())
            .spawn_scoped(scope, move || supervise_child(supervised, child))?;
        let outcome = own_terminal(app, id, &live, stdin, &mut observer, reader);
        drop(stop);
        // An unjoined panic would leave the scope as a panic, not an error.
        let supervision = supervisor
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!(STOPPED)));
        outcome.and(supervision)
    })
}

fn own_terminal(
    app: &Application,
    id: &str,
    live: &Arc<Live>,
    stdin: Option<ChildStdin>,
    observer: &mut Observer<'_>,
    mut reader: Subscription<'_>,
) -> Result<()> {
    {
        let mut db = observer.worker_db(Some(&mut reader))?;
        observer.publish(&mut db)?;
    }
    let launched = Instant::now();
    let ready_by = launched + Duration::from_secs(5);
    loop {
        live.wakes.drain()?;
        if live.current_process().is_ok()
            || Instant::now() >= ready_by
            || observer.child_exited()?
            || observer.should_yield(Tick::Opening, Instant::now())
        {
            break;
        }
        let now = Instant::now();
        let limit = observer.wait_limit(Tick::Busy, now);
        live.wakes
            .wait(None, limit.min(ready_by.saturating_duration_since(now)))?;
    }
    let native = live.plan.native.is_some();
    let wording = live.plan.wording();
    let mut outcome = wording.exited;
    if !native && initialize(app, id, live, stdin, observer, &mut reader).is_err() {
        outcome = STOPPED;
        observer.close_active(Some(&mut reader), outcome)?;
    }
    let mut foreground = live.foreground();
    app.chats
        .live
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
        .insert(id.into(), live.clone());
    if native && open_native(app, id, live, observer, &mut reader).is_err() {
        outcome = wording.failed;
        observer.close_active(Some(&mut reader), outcome)?;
    }
    let mut bytes = vec![0; recording::FRAME];
    let mut offset = 0;
    let mut reaped = false;
    let mut eof = false;
    let mut subscription = Some(reader);
    let mut sample = Instant::now();
    let mut verified = Instant::now();
    loop {
        live.wakes.drain()?;
        if observer.child_exited()? && !reaped {
            reaped = true;
            if eof {
                subscription.as_ref().context(STOPPED)?.fence()?;
            }
        }
        let state = observer.tick(Instant::now())?;
        if state == Tick::HangUp {
            continue;
        }
        if state == Tick::Held {
            // A WAIT hold retains observation even if the previous Close
            // reached its deadline during the fence or a direct check.
            match subscription.as_ref() {
                Some(reader) => reader.resume()?,
                None => subscription = Some(observer.subscribe(&app.chats)?),
            }
        }
        if state == Tick::Busy {
            if let Some(reader) = subscription.as_mut() {
                observer.consume(reader, state)?;
            }
            // Unread output would end this wait at once, so leave it out.
            let limit = observer.wait_limit(state, Instant::now());
            live.wakes.wait(None, limit)?;
            continue;
        }
        let active = matches!(state, Tick::Opening | Tick::Open);
        let mut failed = state == Tick::Opening && launched.elapsed() > Duration::from_secs(30);
        let mut display = None;
        let mut unreadable = false;
        if !eof {
            let mut reader = &live.master;
            let mut screen = live.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
            failed |= screen.stopped();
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
                Err(_) => {
                    failed = true;
                    unreadable = true;
                }
            }
            if active && (failed || reaped || eof) {
                failed |= !screen.can_end();
                screen.retire();
            }
            if reaped && eof && state != Tick::Held {
                subscription.as_ref().context(STOPPED)?.fence()?;
            }
        }
        if let Some(text) = display {
            let invalid_open = offset == 0
                && (reaped
                    || eof
                    || !live.foreground()
                    || live.current_process().is_err()
                    || live.plan.revalidate(app).is_err());
            let published = if invalid_open {
                None
            } else {
                let mut db = observer.worker_db(subscription.as_mut())?;
                // The checks and the Store wait above can outlast the child.
                if offset == 0 && observer.child_exited()? {
                    None
                } else {
                    publish(app, &mut db, id, live, offset, &text).ok()
                }
            };
            if let Some(shared_change) = published {
                offset += text.len() as i64;
                if shared_change {
                    // Our own transition stays current even if the broadcast fails.
                    live.close.notify();
                    notify_workers(app, None);
                }
            } else {
                failed = true;
            }
        }
        if active && (failed || reaped || eof) {
            if failed {
                outcome = wording.failed;
            }
            let reason = if failed {
                wording.failed
            } else {
                "Checking remaining processes and output."
            };
            observer.close_active(subscription.as_mut(), reason)?;
            continue;
        }
        let now = Instant::now();
        let mut due = sample <= now;
        if due {
            let current = live.foreground();
            observer.check_binding(foreground && !current)?;
            foreground = current;
            if native && active {
                live.terminal
                    .lock()
                    .map_err(|_| anyhow::anyhow!(STOPPED))?
                    .check_job(live);
            }
            if !reaped && state == Tick::Open && verified.elapsed() > Duration::from_secs(5) {
                verified = Instant::now();
                if live.current_process().is_err() || live.plan.revalidate(app).is_err() {
                    if observer.child_exited()? {
                        // An ordinary exit also fails the identity check.
                        continue;
                    }
                    outcome = wording.changed;
                    observer.close_active(subscription.as_mut(), wording.stopping)?;
                    continue;
                }
            }
        }
        let mut settled = false;
        if let Some(reader) = subscription.as_mut() {
            settled = observer.consume(reader, state)?;
            if state == Tick::Closing && reaped && eof && observer.settle_exit(reader)? {
                subscription = None;
                due = true;
            }
        }
        if due {
            sample = now + Duration::from_millis(350);
            if subscription.is_none() && state == Tick::Closing && observer.check_exit(outcome)? {
                return Ok(());
            }
            continue;
        }
        // Another capture can already be waiting behind the settled one.
        if settled || live.close.is_notified()? {
            continue;
        }
        let now = Instant::now();
        let limit = observer.wait_limit(state, now);
        live.wakes.wait(
            (!eof && !unreadable).then_some(&live.master),
            limit.min(sample.saturating_duration_since(now)),
        )?;
    }
}
