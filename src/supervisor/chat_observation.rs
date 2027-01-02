use super::{capture_inventory, parse_process_rows, Inspection, ProcessInfo, Stage};
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    fs::File,
    io::{ErrorKind, Read, Write},
    mem::size_of,
    os::{fd::AsRawFd, unix::net::UnixStream},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc, Condvar, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

const PERIOD: Duration = Duration::from_millis(350);
const RECONCILE: Duration = Duration::from_secs(1);
pub(crate) const RETRY: Duration = Duration::from_millis(20);
const FRESH: Duration = Duration::from_secs(4);
pub(crate) const GRACE: Duration = Duration::from_secs(5);
const SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const HOST_BYTES: usize = 2 * SNAPSHOT_BYTES;
const MAX_SUBSCRIBERS: usize = 20;
const ID_BYTES: usize = 128;
const UNAVAILABLE: &str = "Chat observation is unavailable.";

// A byte is only a hint. The mailbox, the Close slot and this change count
// decide what an owner does, so a coalesced or failed wake loses nothing.
#[derive(Default)]
pub(crate) struct Wake {
    changes: AtomicU64,
    reconciled: AtomicU64,
    writer: Mutex<Option<UnixStream>>,
}

impl Wake {
    pub(crate) fn listen(self: &Arc<Self>) -> Result<Receiver> {
        let (reader, writer) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        writer.set_nonblocking(true)?;
        let mut slot = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        *slot = Some(writer);
        Ok(Receiver {
            wake: self.clone(),
            reader,
        })
    }

    fn mark_changed(&self) {
        self.changes.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn notify_changed(&self) {
        self.mark_changed();
        self.ring();
    }

    // Read this before the durable state, then acknowledge the same count.
    pub(crate) fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    pub(crate) fn acknowledge(&self, changes: u64) {
        self.reconciled.store(changes, Ordering::Release);
    }

    pub(crate) fn is_stale(&self) -> bool {
        self.reconciled.load(Ordering::Acquire) != self.changes()
    }

    fn ring(&self) {
        let Ok(mut writer) = self.writer.lock() else {
            return;
        };
        let Some(stream) = writer.as_mut() else {
            return;
        };
        let delivered = loop {
            match stream.write(&[1]) {
                Ok(count) => break count == 1,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                // A full socket already holds an unread wake.
                Err(error) => break error.kind() == ErrorKind::WouldBlock,
            }
        };
        if !delivered {
            *writer = None;
        }
    }
}

pub(crate) struct Receiver {
    wake: Arc<Wake>,
    reader: UnixStream,
}

impl Receiver {
    // Call before checking for work. Anything newer leaves a byte for wait.
    pub(crate) fn drain(&self) -> Result<()> {
        let mut bytes = [0; 64];
        loop {
            match (&self.reader).read(&mut bytes) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub(crate) fn wait(&self, output: Option<&File>, limit: Duration) -> Result<()> {
        let watch = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut events = [
            watch(self.reader.as_raw_fd()),
            watch(output.map_or(-1, |file| file.as_raw_fd())),
        ];
        let count = 1 + libc::nfds_t::from(output.is_some());
        let timeout = limit.as_micros().div_ceil(1000).min(1000) as i32;
        // Both borrowed descriptors stay open for this call.
        let ready = unsafe { libc::poll(events.as_mut_ptr(), count, timeout) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            // The caller recomputes its absolute deadlines.
            ensure!(error.kind() == ErrorKind::Interrupted, error);
            return Ok(());
        }
        let [control, output] = events.map(|event| event.revents);
        ensure!((control | output) & libc::POLLNVAL == 0, UNAVAILABLE);
        if control & (libc::POLLHUP | libc::POLLERR) != 0 && output == 0 {
            // A lost writer stays ready forever. Pace the owner by its deadlines.
            thread::sleep(limit.min(RETRY));
        }
        Ok(())
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        if let Ok(mut writer) = self.wake.writer.lock() {
            *writer = None;
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Durable {
    pub(crate) epoch: String,
    pub(crate) state: String,
    pub(crate) version: i64,
    pub(crate) attachment_revision: i64,
}

// Rows by chat ID, or None while the Store is busy. Must not wait for the Store.
type ReadRows = dyn Fn(&[String]) -> Result<Option<HashMap<String, Durable>>> + Send + Sync;

#[derive(Clone, Copy)]
pub(crate) struct Time {
    instant: Instant,
    wall: SystemTime,
}

impl Time {
    pub(crate) fn now() -> Self {
        Self {
            instant: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn fresh_at(self, now: Self) -> bool {
        let Some(elapsed) = now.instant.checked_duration_since(self.instant) else {
            return false;
        };
        now.wall.duration_since(self.wall).is_ok_and(|age| {
            age < FRESH && elapsed < FRESH && age.abs_diff(elapsed) < Duration::from_millis(20)
        })
    }

    pub(crate) fn fresh(self) -> bool {
        self.fresh_at(Self::now())
    }

    #[cfg(test)]
    pub(crate) fn earlier(self, by: Duration) -> Self {
        Self {
            instant: self.instant - by,
            wall: self.wall - by,
        }
    }
}

// Reserve the worst case before targeting an owner. The last reader, including
// one blocked on a member commit, returns the actual charge.
struct Reservation {
    used: Arc<AtomicUsize>,
    bytes: usize,
}

impl Reservation {
    fn take(used: &Arc<AtomicUsize>) -> Option<Self> {
        used.fetch_update(Ordering::AcqRel, Ordering::Acquire, |bytes| {
            (bytes <= HOST_BYTES - SNAPSHOT_BYTES).then_some(bytes + SNAPSHOT_BYTES)
        })
        .ok()?;
        Some(Self {
            used: used.clone(),
            bytes: SNAPSHOT_BYTES,
        })
    }

    fn shrink(&mut self, bytes: usize) {
        self.used.fetch_sub(self.bytes - bytes, Ordering::AcqRel);
        self.bytes = bytes;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Chat inventory exceeds the observation budget.")]
struct OverBudget;

pub(crate) struct Snapshot {
    sequence: u64,
    started: Time,
    finished: Time,
    rows: Vec<ProcessInfo>,
    by_pid: Vec<u32>,
    by_parent: Vec<u32>,
    by_group: Vec<u32>,
    reservation: Reservation,
}

struct Batch {
    sequence: u64,
    reservation: Reservation,
}

impl Batch {
    fn decode(mut self, started: Time, bytes: &[u8]) -> Result<Arc<Snapshot>> {
        let input = String::from_utf8_lossy(bytes);
        let count = input.lines().filter(|line| !line.trim().is_empty()).count();
        let header = size_of::<Snapshot>() + 2 * size_of::<usize>();
        // The two joined fields together cannot exceed the decoded input.
        let storage = count * (size_of::<ProcessInfo>() + 3 * size_of::<u32>());
        ensure!(header + storage + input.len() <= SNAPSHOT_BYTES, OverBudget);
        let rows = parse_process_rows(&input, Vec::with_capacity(count))?;
        let index = |key: fn(&ProcessInfo) -> i64| {
            let mut order = (0..count as u32).collect::<Vec<_>>();
            order.sort_unstable_by_key(|&i| key(&rows[i as usize]));
            order
        };
        let by_pid = index(|row| row.pid.into());
        ensure!(
            by_pid
                .windows(2)
                .all(|pair| rows[pair[0] as usize].pid != rows[pair[1] as usize].pid),
            "Process inventory contains duplicate identities."
        );
        let by_parent = index(|row| row.ppid.into());
        let by_group = index(|row| row.pgid.into());
        let strings = rows
            .iter()
            .map(|row| row.start.capacity() + row.command.capacity())
            .sum::<usize>();
        let retained = header
            + rows.capacity() * size_of::<ProcessInfo>()
            + strings
            + (by_pid.capacity() + by_parent.capacity() + by_group.capacity()) * size_of::<u32>();
        ensure!(retained <= SNAPSHOT_BYTES, OverBudget);
        self.reservation.shrink(retained);
        Ok(Arc::new(Snapshot {
            sequence: self.sequence,
            started,
            finished: Time::now(),
            rows,
            by_pid,
            by_parent,
            by_group,
            reservation: self.reservation,
        }))
    }
}

impl Snapshot {
    pub(crate) fn rows(&self) -> &[ProcessInfo] {
        &self.rows
    }

    pub(crate) fn captured_at(&self) -> SystemTime {
        self.started.wall
    }

    pub(crate) fn process(&self, pid: u32) -> Option<&ProcessInfo> {
        let index = self
            .by_pid
            .binary_search_by_key(&pid, |&i| self.rows[i as usize].pid)
            .ok()?;
        Some(&self.rows[self.by_pid[index] as usize])
    }

    pub(crate) fn children(&self, pid: u32) -> impl Iterator<Item = &ProcessInfo> {
        let first = self
            .by_parent
            .partition_point(|&i| self.rows[i as usize].ppid < pid);
        self.by_parent[first..]
            .iter()
            .map(|&i| &self.rows[i as usize])
            .take_while(move |row| row.ppid == pid)
    }

    pub(crate) fn group(&self, pgid: i32) -> impl Iterator<Item = &ProcessInfo> {
        let first = self
            .by_group
            .partition_point(|&i| self.rows[i as usize].pgid < pgid);
        self.by_group[first..]
            .iter()
            .map(|&i| &self.rows[i as usize])
            .take_while(move |row| row.pgid == pgid)
    }
}

struct Delivery {
    snapshot: Arc<Snapshot>,
    previous: u64,
}

struct Loss {
    since: Instant,
    through: u64,
    local: bool,
}

struct Owner {
    registration: u64,
    id: String,
    epoch: String,
    monitored: Arc<AtomicBool>,
    wake: Arc<Wake>,
    updated: bool,
    durable: Option<Durable>,
    waiting: [Option<Delivery>; 2],
    targeted: Option<u64>,
    delivered: u64,
    consumed: u64,
    last: Time,
    loss: Option<Loss>,
    closing: bool,
    fenced: bool,
    failed: bool,
}

impl Owner {
    fn lose(&mut self, now: Instant, local: bool) {
        self.monitored.store(false, Ordering::Release);
        self.updated |= self.loss.is_none();
        let loss = self.loss.get_or_insert(Loss {
            since: now,
            through: 0,
            local: false,
        });
        loss.through = loss.through.max(self.targeted.unwrap_or(self.delivered));
        loss.local |= local;
    }

    fn check_time(&mut self, now: Time) {
        if self.loss.is_none() && !self.fenced && !self.last.fresh_at(now) {
            self.lose(now.instant, true);
        }
    }

    fn fail(&mut self) {
        self.lose(Instant::now(), false);
        self.updated |= !self.failed;
        self.failed = true;
    }

    fn deliver(&mut self, result: &Capture, now: Time) {
        // Even a cancelled capture can settle a waiting exit fence.
        self.updated = true;
        self.check_time(now);
        match result {
            Capture::Observed(snapshot) => {
                let Some(slot) = self.waiting.iter_mut().find(|slot| slot.is_none()) else {
                    self.fail();
                    self.targeted = None;
                    return;
                };
                *slot = Some(Delivery {
                    snapshot: snapshot.clone(),
                    previous: self.delivered,
                });
                self.delivered = snapshot.sequence;
                if !snapshot.started.fresh_at(snapshot.finished) || !snapshot.started.fresh_at(now)
                {
                    self.lose(now.instant, false);
                }
            }
            Capture::Unavailable => self.lose(now.instant, false),
            Capture::Unaccounted => self.fail(),
            Capture::Cancelled => {}
        }
        self.targeted = None;
    }

    fn take_next(&mut self) -> Result<Option<Delivery>> {
        ensure!(!self.failed, UNAVAILABLE);
        if self.delivered == self.consumed {
            return Ok(None);
        }
        let expected = self.consumed;
        let next = self.waiting.iter().position(|slot| {
            slot.as_ref().is_some_and(|delivery| {
                delivery.previous == expected && delivery.snapshot.sequence > expected
            })
        });
        let Some(index) = next else {
            self.fail();
            anyhow::bail!(UNAVAILABLE);
        };
        if index != 0 {
            self.lose(Instant::now(), true);
        }
        let delivery = self.waiting[index].take();
        if index == 0 {
            self.waiting.swap(0, 1);
        }
        Ok(delivery)
    }
}

enum Capture {
    Observed(Arc<Snapshot>),
    Unavailable,
    Unaccounted,
    Cancelled,
}

struct Registry {
    owners: Vec<Owner>,
    used: Arc<AtomicUsize>,
    registration: u64,
    sequence: u64,
    next: Instant,
    reconcile_at: Instant,
    last_recovery: u64,
    uncollected: Option<std::process::Child>,
    // Changes only under this lock, so an owner never joins an ending scheduler.
    scheduled: bool,
    // A scheduler that gave up its role but may not have returned yet. Its
    // successor cannot give up the role before joining it, so there is only one.
    previous: Option<JoinHandle<()>>,
    broken: bool,
}

impl Registry {
    fn new() -> Self {
        let owners = Vec::with_capacity(MAX_SUBSCRIBERS);
        // Both waiting slots live inline. Reserve the reader slot as well.
        let queues =
            owners.capacity() * (size_of::<Owner>() + 2 * ID_BYTES + size_of::<Option<Delivery>>());
        Self {
            owners,
            used: Arc::new(AtomicUsize::new(queues)),
            registration: 0,
            sequence: 0,
            next: Instant::now(),
            reconcile_at: Instant::now(),
            last_recovery: 0,
            uncollected: None,
            scheduled: false,
            previous: None,
            broken: false,
        }
    }

    fn register(
        &mut self,
        id: &str,
        epoch: &str,
        monitored: Arc<AtomicBool>,
        wake: Arc<Wake>,
    ) -> Result<u64> {
        ensure!(
            !self.broken
                && self.uncollected.is_none()
                && (1..=ID_BYTES).contains(&id.len())
                && (1..=ID_BYTES).contains(&epoch.len())
                && self.owners.len() < MAX_SUBSCRIBERS
                && !self
                    .owners
                    .iter()
                    .any(|o| o.id == id || Arc::ptr_eq(&o.monitored, &monitored)),
            UNAVAILABLE
        );
        self.registration = self.registration.checked_add(1).context(UNAVAILABLE)?;
        monitored.store(false, Ordering::Release);
        self.owners.push(Owner {
            registration: self.registration,
            id: id.into(),
            epoch: epoch.into(),
            monitored,
            wake,
            updated: false,
            durable: None,
            waiting: [None, None],
            targeted: None,
            delivered: 0,
            consumed: 0,
            last: Time::now(),
            loss: None,
            closing: false,
            fenced: false,
            failed: false,
        });
        Ok(self.registration)
    }

    fn reserve(&mut self, now: Time) -> Result<Option<Batch>> {
        ensure!(
            !self.broken && self.owners.iter().all(|owner| owner.targeted.is_none()),
            UNAVAILABLE
        );
        let reservation = Reservation::take(&self.used);
        let sequence = self.sequence.checked_add(1).context(UNAVAILABLE)?;
        let mut recovery = None;
        let mut targeted = false;
        for owner in &mut self.owners {
            if owner.fenced || owner.failed {
                continue;
            }
            owner.check_time(now);
            if reservation.is_none() || owner.waiting[1].is_some() {
                owner.lose(now.instant, true);
                continue;
            }
            if let Some(loss) = owner.loss.as_ref().filter(|_| !owner.closing) {
                if now.instant.duration_since(loss.since) >= GRACE
                    || owner.consumed != owner.delivered
                {
                    continue;
                }
                if loss.local {
                    let key = (owner.registration <= self.last_recovery, owner.registration);
                    recovery = Some(recovery.map_or(key, |old| key.min(old)));
                    continue;
                }
            }
            owner.targeted = Some(sequence);
            targeted = true;
        }
        // A local retry uses this same ps launch. Unaffected owners keep their turn.
        if let Some((_, registration)) = recovery {
            self.last_recovery = registration;
            self.owner(registration)?.targeted = Some(sequence);
            targeted = true;
        }
        if !targeted {
            return Ok(None);
        }
        self.sequence = sequence;
        Ok(Some(Batch {
            sequence,
            reservation: reservation.context(UNAVAILABLE)?,
        }))
    }

    fn owner(&mut self, registration: u64) -> Result<&mut Owner> {
        self.owners
            .iter_mut()
            .find(|owner| owner.registration == registration)
            .context(UNAVAILABLE)
    }

    fn complete(&mut self, sequence: u64, result: Capture, now: Time) {
        if let Capture::Observed(snapshot) = &result {
            if !Arc::ptr_eq(&snapshot.reservation.used, &self.used) || snapshot.sequence != sequence
            {
                return;
            }
        }
        for owner in &mut self.owners {
            if owner.targeted == Some(sequence) {
                owner.deliver(&result, now);
            }
        }
    }

    fn fail(&mut self) {
        self.broken = true;
        for owner in &mut self.owners {
            owner.fail();
        }
    }

    fn strand_scanner(&mut self, scanner: std::process::Child) {
        self.uncollected = Some(scanner);
        for owner in &mut self.owners {
            owner.fail();
            owner.targeted = None;
        }
    }

    fn collected(&mut self) -> bool {
        if let Some(child) = &mut self.uncollected {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                return false;
            }
            self.uncollected = None;
        }
        true
    }

    fn quiet(&mut self) -> bool {
        self.collected() && self.previous.is_none() && !self.broken && self.owners.is_empty()
    }
}

struct Shared {
    registry: Mutex<Registry>,
    changed: Condvar,
    read_rows: Box<ReadRows>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|poisoned| {
            let mut registry = poisoned.into_inner();
            registry.fail();
            registry
        })
    }

    // The scheduler keeps a stranded scanner until its exit is confirmed, even
    // with no owners left. Nothing can launch or register meanwhile.
    fn lock_collected(&self) -> MutexGuard<'_, Registry> {
        let mut registry = self.lock();
        while !registry.collected() {
            registry = self
                .changed
                .wait_timeout(registry, PERIOD)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
        registry
    }

    fn ring_updated(&self) {
        let updated = self
            .lock()
            .owners
            .iter_mut()
            .filter_map(|owner| std::mem::take(&mut owner.updated).then(|| owner.wake.clone()))
            .collect::<Vec<_>>();
        for wake in updated {
            wake.ring();
        }
    }

    // One Store read for all owners. Missed ticks collapse into a single
    // overdue pass. MAX_SUBSCRIBERS bounds the page.
    fn reconcile(&self) {
        let started = Instant::now();
        let (registrations, ids): (Vec<_>, Vec<_>) = {
            let mut registry = self.lock();
            if started < registry.reconcile_at {
                return;
            }
            if registry.owners.is_empty() {
                // A cancelled capture can still be finishing on this clock.
                registry.reconcile_at = started + RETRY;
                return;
            }
            let owners = registry.owners.iter();
            owners.map(|o| (o.registration, o.id.clone())).unzip()
        };
        let rows = (self.read_rows)(&ids);
        let mut registry = self.lock();
        let mut rows = match rows {
            Ok(None) => {
                registry.reconcile_at = Instant::now() + RETRY;
                return;
            }
            Ok(Some(rows)) => rows,
            // Unknown state is not unchanged. Each owner must check for itself.
            Err(_) => HashMap::new(),
        };
        registry.reconcile_at = started + RECONCILE;
        for owner in &mut registry.owners {
            if !registrations.contains(&owner.registration) {
                continue;
            }
            let durable = rows.remove(&owner.id).filter(|r| r.epoch == owner.epoch);
            if durable.is_none() || durable != owner.durable {
                owner.durable = durable;
                owner.wake.mark_changed();
            }
            owner.updated |= owner.wake.is_stale();
        }
        drop(registry);
        self.ring_updated();
    }

    fn schedule(self: &Arc<Self>) -> Result<()> {
        loop {
            self.ring_updated();
            self.reconcile();
            let mut registry = self.lock_collected();
            if let Some(ended) = registry.previous.take_if(|thread| thread.is_finished()) {
                drop(registry);
                ended.join().map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
                continue;
            }
            if registry.owners.is_empty() && registry.previous.is_none() {
                registry.scheduled = false;
                return Ok(());
            }
            let now = Time::now();
            if now.instant < registry.next {
                let wait = registry
                    .next
                    .min(registry.reconcile_at)
                    .saturating_duration_since(now.instant);
                drop(
                    self.changed
                        .wait_timeout(registry, wait)
                        .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?,
                );
                continue;
            }
            registry.next = now.instant + PERIOD;
            let Some(batch) = registry.reserve(now)? else {
                continue;
            };
            let sequence = batch.sequence;
            drop(registry);

            let (send, receive) = mpsc::sync_channel(1);
            let shared = self.clone();
            let worker = thread::Builder::new()
                .name("chat-inventory".into())
                .spawn(move || {
                    let _ = send.send(shared.capture(batch));
                });
            let Ok(worker) = worker else {
                self.lock()
                    .complete(sequence, Capture::Unavailable, Time::now());
                continue;
            };
            // Keep the scheduler available for deadlines while the only scan runs.
            let outcome = loop {
                let reconcile_at = self.lock().reconcile_at;
                let wait = reconcile_at.saturating_duration_since(Instant::now());
                match receive.recv_timeout(wait.min(PERIOD)) {
                    Ok(outcome) => break Some(outcome),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break None,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let now = Time::now();
                        for owner in &mut self.lock().owners {
                            owner.check_time(now);
                        }
                        self.ring_updated();
                        self.reconcile();
                    }
                }
            };
            worker.join().map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
            let (inspection, result) = outcome.context(UNAVAILABLE)?;
            let mut registry = self.lock();
            registry.next = inspection.launched.unwrap_or_else(Instant::now) + PERIOD;
            if let Some(scanner) = inspection.uncollected {
                registry.strand_scanner(scanner);
                continue;
            }
            registry.complete(sequence, result, Time::now());
        }
    }

    fn capture(&self, batch: Batch) -> (Inspection, Capture) {
        let sequence = batch.sequence;
        let started = Time::now();
        let mut inspection = Inspection::default();
        let result = capture_inventory(
            Stage::ChatInventory,
            || {
                !self
                    .lock()
                    .owners
                    .iter()
                    .any(|owner| owner.targeted == Some(sequence))
            },
            Some(&mut inspection),
            |bytes| batch.decode(started, bytes),
        );
        let capture = match result {
            Ok(Some(snapshot)) => Capture::Observed(snapshot),
            Ok(None) => Capture::Cancelled,
            Err(error) if error.is::<OverBudget>() => Capture::Unaccounted,
            Err(_) => Capture::Unavailable,
        };
        (inspection, capture)
    }
}

pub(crate) struct Sampler {
    boot: String,
    shared: Arc<Shared>,
    scheduler: Mutex<Option<JoinHandle<()>>>,
}

impl Sampler {
    pub(crate) fn new(
        boot: String,
        read_rows: impl Fn(&[String]) -> Result<Option<HashMap<String, Durable>>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            boot,
            shared: Arc::new(Shared {
                registry: Mutex::new(Registry::new()),
                changed: Condvar::new(),
                read_rows: Box::new(read_rows),
            }),
            scheduler: Mutex::new(None),
        }
    }

    pub(crate) fn subscribe(
        &self,
        boot: &str,
        id: &str,
        epoch: &str,
        monitored: Arc<AtomicBool>,
        wake: Arc<Wake>,
    ) -> Result<Subscription<'_>> {
        ensure!(!boot.is_empty() && self.boot == boot, UNAVAILABLE);
        let mut scheduler = self
            .scheduler
            .lock()
            .map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
        let mut registry = self.shared.lock();
        let registration = registry.register(id, epoch, monitored, wake)?;
        if !registry.scheduled {
            let shared = self.shared.clone();
            let thread = thread::Builder::new()
                .name("chat-sampler".into())
                .spawn(move || {
                    let ended = catch_unwind(AssertUnwindSafe(|| shared.schedule()));
                    if !matches!(ended, Ok(Ok(()))) {
                        shared.lock().fail();
                        shared.ring_updated();
                        shared.lock_collected().scheduled = false;
                    }
                });
            match thread {
                Ok(handle) => {
                    registry.previous = scheduler.replace(handle);
                    registry.scheduled = true;
                }
                Err(error) => {
                    registry.owners.pop();
                    return Err(error.into());
                }
            }
        }
        Ok(Subscription {
            sampler: self,
            registration,
            current: None,
        })
    }

    pub(crate) fn quiet(&self) -> bool {
        let Ok(mut scheduler) = self.scheduler.try_lock() else {
            return false;
        };
        if let Some(handle) = scheduler.take_if(|handle| handle.is_finished()) {
            if handle.join().is_err() {
                self.shared.lock().fail();
            }
        }
        scheduler.is_none() && self.shared.lock().quiet()
    }

    // Call before the first subscription, so that no real scan can start.
    #[cfg(test)]
    pub(crate) fn postpone_scans_for_tests(&self) {
        self.shared.lock().next = Instant::now() + Duration::from_secs(60);
    }

    #[cfg(test)]
    pub(crate) fn strand_scanner_for_tests(&self) -> Result<StrandedScanner<'_>> {
        let scanner = std::process::Command::new("/bin/sleep").arg("10").spawn()?;
        let mut registry = self.shared.lock();
        registry.strand_scanner(scanner);
        registry.next = Instant::now();
        self.shared.changed.notify_one();
        Ok(StrandedScanner(self))
    }

    #[cfg(test)]
    pub(crate) fn scanner_pending_for_tests(&self) -> bool {
        self.shared.lock().uncollected.is_some()
    }
}

// Ends the inert scanner early. Only the scheduler may collect it, unless the
// test already failed.
#[cfg(test)]
pub(crate) struct StrandedScanner<'a>(&'a Sampler);

#[cfg(test)]
impl Drop for StrandedScanner<'_> {
    fn drop(&mut self) {
        if let Some(scanner) = &mut self.0.shared.lock().uncollected {
            let _ = scanner.kill();
            if thread::panicking() {
                let _ = scanner.wait();
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fence {
    Pending,
    NeedsRecovery,
    Settled,
}

// Registration numbers never repeat within a service. Dropping the last one
// never waits for the scheduler, which can still be collecting a scanner.
pub(crate) struct Subscription<'a> {
    sampler: &'a Sampler,
    registration: u64,
    current: Option<Delivery>,
}

impl Subscription<'_> {
    pub(crate) fn check(
        &self,
        boot: &str,
        id: &str,
        epoch: &str,
        monitored: &Arc<AtomicBool>,
        closing: bool,
    ) -> Result<Option<Instant>> {
        let mut registry = self.sampler.shared.lock();
        let owner = registry.owner(self.registration)?;
        ensure!(
            self.sampler.boot == boot
                && owner.id == id
                && owner.epoch == epoch
                && Arc::ptr_eq(&owner.monitored, monitored)
                && !owner.failed,
            UNAVAILABLE
        );
        owner.closing |= closing;
        owner.check_time(Time::now());
        Ok(owner.loss.as_ref().map(|loss| loss.since))
    }

    pub(crate) fn suspend(&self) -> Result<()> {
        self.sampler
            .shared
            .lock()
            .owner(self.registration)?
            .lose(Instant::now(), true);
        Ok(())
    }

    pub(crate) fn fence(&self) -> Result<Fence> {
        let mut registry = self.sampler.shared.lock();
        let owner = registry.owner(self.registration)?;
        ensure!(!owner.failed, UNAVAILABLE);
        owner.check_time(Time::now());
        owner.fenced = true;
        owner.monitored.store(false, Ordering::Release);
        Ok(
            if owner.targeted.is_some() || owner.delivered != owner.consumed {
                Fence::Pending
            } else if owner.loss.is_some() {
                Fence::NeedsRecovery
            } else {
                Fence::Settled
            },
        )
    }

    pub(crate) fn resume(&self) -> Result<()> {
        self.sampler.shared.lock().owner(self.registration)?.fenced = false;
        Ok(())
    }

    pub(crate) fn next(&mut self) -> Result<Option<&Snapshot>> {
        ensure!(self.current.is_none(), UNAVAILABLE);
        let mut registry = self.sampler.shared.lock();
        self.current = registry.owner(self.registration)?.take_next()?;
        Ok(self.current.as_ref().map(|entry| entry.snapshot.as_ref()))
    }

    pub(crate) fn in_progress(&self) -> bool {
        self.current.is_some()
    }

    // The caller has already persisted membership and holds any screen guard.
    // Never acquire a screen or Store guard from this callback.
    pub(crate) fn settle(
        &mut self,
        acknowledged: Option<Instant>,
        renew: impl FnOnce(Time) -> bool,
    ) -> Result<bool> {
        let delivery = self.current.take().context(UNAVAILABLE)?;
        let mut registry = self.sampler.shared.lock();
        let owner = registry.owner(self.registration)?;
        ensure!(!owner.failed, UNAVAILABLE);
        let snapshot = &delivery.snapshot;
        owner.consumed = snapshot.sequence;
        let now = Time::now();
        owner.check_time(now);
        if !snapshot.started.fresh_at(now) {
            owner.lose(now.instant, false);
            return Ok(false);
        }
        if owner.fenced || owner.closing {
            owner.last = snapshot.started;
            return Ok(false);
        }
        if owner.loss.as_ref().map(|loss| loss.since) != acknowledged
            || owner
                .loss
                .as_ref()
                .is_some_and(|loss| snapshot.sequence <= loss.through)
            || !renew(snapshot.started)
        {
            return Ok(false);
        }
        owner.last = snapshot.started;
        owner.loss = None;
        Ok(true)
    }
}

impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        let shared = &self.sampler.shared;
        let mut registry = shared.lock();
        if let Ok(owner) = registry.owner(self.registration) {
            owner.monitored.store(false, Ordering::Release);
        }
        registry
            .owners
            .retain(|owner| owner.registration != self.registration);
        if registry.owners.is_empty() {
            drop(registry);
            shared.changed.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_sampler_pressure_keeps_order_and_requires_a_new_capture() -> Result<()> {
        let sampler = Sampler::new("boot".into(), |_| Ok(None));
        let monitored = Arc::new(AtomicBool::new(false));
        let wake = Default::default();
        let registration = sampler
            .shared
            .lock()
            .register("a", "e", monitored.clone(), wake)?;
        let mut reader = Subscription {
            sampler: &sampler,
            registration,
            current: None,
        };
        let deliver = || -> Result<()> {
            let mut registry = sampler.shared.lock();
            let batch = registry.reserve(Time::now())?.context("missing capture")?;
            let sequence = batch.sequence;
            let snapshot =
                batch.decode(Time::now(), b"42 1 42 Mon Jan 5 09:08:07 2026 leader\n")?;
            registry.complete(sequence, Capture::Observed(snapshot), Time::now());
            Ok(())
        };
        monitored.store(true, Ordering::Release);
        deliver()?;
        assert_eq!(reader.next()?.unwrap().sequence, 1);
        deliver()?;
        deliver()?;
        assert!(sampler.shared.lock().reserve(Time::now())?.is_none());
        assert!(!monitored.load(Ordering::Acquire));
        let loss = reader.check("boot", "a", "e", &monitored, false)?;
        assert!(loss.is_some());
        assert!(!reader.settle(None, |_| true)?);
        for expected in [2, 3] {
            assert_eq!(reader.next()?.unwrap().sequence, expected);
            assert!(!reader.settle(loss, |_| true)?);
        }
        deliver()?;
        assert_eq!(reader.next()?.unwrap().sequence, 4);
        assert!(reader.settle(loss, |_| true)?);
        assert_eq!(reader.fence()?, Fence::Settled);

        reader.resume()?;
        let batch = sampler
            .shared
            .lock()
            .reserve(Time::now())?
            .context("missing resumed capture")?;
        assert_eq!(reader.fence()?, Fence::Pending);
        sampler
            .shared
            .lock()
            .complete(batch.sequence, Capture::Unavailable, Time::now());
        assert_eq!(reader.fence()?, Fence::NeedsRecovery);
        Ok(())
    }

    #[test]
    fn chat_sampler_pass_wakes_changed_missing_and_unacknowledged_owners() -> Result<()> {
        let row = Durable {
            epoch: "e".into(),
            state: "open".into(),
            version: 1,
            attachment_revision: 0,
        };
        let stored = Arc::new(Mutex::new(Some(HashMap::from([("a".to_owned(), row)]))));
        let source = stored.clone();
        let sampler = Sampler::new("boot".into(), move |_| Ok(source.lock().unwrap().clone()));
        let shared = &sampler.shared;
        let wake = Arc::new(Wake::default());
        let receiver = wake.listen()?;
        shared
            .lock()
            .register("a", "e", Default::default(), wake.clone())?;
        let woken = || -> Result<bool> {
            shared.lock().reconcile_at = Instant::now();
            shared.reconcile();
            let rang = (&receiver.reader).read(&mut [0]).is_ok();
            receiver.drain()?;
            Ok(rang)
        };
        assert!(woken()?);
        assert!(
            woken()?,
            "an unacknowledged change must wake the owner again"
        );
        wake.acknowledge(wake.changes());
        assert!(!woken()?);

        let rows = stored.lock().unwrap().take();
        assert!(!woken()?);
        assert!(shared.lock().reconcile_at <= Instant::now() + RETRY);
        *stored.lock().unwrap() = rows;
        assert!(!woken()?, "a delayed pass over unchanged rows stays quiet");

        if let Some(row) = stored.lock().unwrap().as_mut().unwrap().get_mut("a") {
            row.version = 2;
        }
        assert!(woken()?);
        wake.acknowledge(wake.changes());
        stored.lock().unwrap().as_mut().unwrap().clear();
        assert!(woken()?);
        Ok(())
    }

    #[test]
    fn chat_sampler_collects_a_stranded_scanner_before_serving_new_owners() -> Result<()> {
        let until = |ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "the scheduler did not respond");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let sampler = Sampler::new("boot".into(), |_| Ok(None));
        let subscribe =
            |id: &str| sampler.subscribe("boot", id, "e", Default::default(), Default::default());
        sampler.postpone_scans_for_tests();
        let monitored = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Wake::default());
        let receiver = wake.listen()?;
        let owner = sampler.subscribe("boot", "a", "e", monitored.clone(), wake)?;

        let scanner = sampler.strand_scanner_for_tests()?;
        // Injected from outside, this can land after the scheduler's own notification step.
        sampler.shared.ring_updated();
        until(&|| (&receiver.reader).read(&mut [0]).is_ok_and(|n| n == 1));
        assert!(owner.check("boot", "a", "e", &monitored, false).is_err());
        assert!(subscribe("b").is_err());

        drop(owner);
        assert!(!sampler.quiet());
        {
            let registry = sampler.shared.lock();
            assert!(registry.uncollected.is_some() && registry.scheduled);
            assert!(registry.owners.is_empty());
            assert_eq!(registry.sequence, 0, "an overdue scan must not overlap");
        }
        drop(scanner);
        until(&|| !sampler.scanner_pending_for_tests());
        until(&|| !sampler.shared.lock().scheduled);
        until(&|| sampler.quiet());

        // Stands in for a scheduler that gave up its role but has not returned.
        let (release, returning) = mpsc::channel::<()>();
        let unfinished = thread::spawn(move || {
            let _ = returning.recv_timeout(Duration::from_secs(5));
        });
        *sampler.scheduler.lock().unwrap() = Some(unfinished);
        let before = sampler.shared.lock().sequence;
        let served = subscribe("a")?;
        until(&|| sampler.shared.lock().sequence > before);
        drop(served);
        thread::sleep(Duration::from_millis(50));
        {
            let registry = sampler.shared.lock();
            assert!(registry.scheduled && registry.previous.is_some());
        }
        assert!(!sampler.quiet());
        drop(release);
        until(&|| sampler.quiet());
        assert!(sampler.shared.lock().previous.is_none());
        Ok(())
    }
}
