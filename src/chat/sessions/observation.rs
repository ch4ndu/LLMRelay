use super::{close_active, extend_members, hold_for_exit, Close, Live, Members, LOST, STOPPED};
use crate::{
    chat::native_terminal::Foreground,
    store::Store,
    supervisor::{
        chat_observation::{
            Durable, Fence, Sampler, Subscription, Time as CaptureTime, GRACE, RETRY,
        },
        ProcessInfo,
    },
};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, MutexGuard, TryLockError,
    },
    time::{Duration, Instant, SystemTime},
};

pub(super) const CLOSE_WAIT: Duration = Duration::from_secs(5);
// Bounds a lost Close or child exit wake without reading the Store.
const REAP_WAIT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tick {
    Busy,
    Opening,
    Open,
    HangUp,
    Closing,
    Held,
}

enum Publication {
    Busy,
    Deferred,
    Current,
}

// Valid for one Close attempt, and only while the direct scan stays fresh.
#[derive(Clone, Copy)]
pub(super) struct ExitProof<'a> {
    reason: &'a str,
    started: CaptureTime,
}

pub(super) struct Observer<'a> {
    store: &'a Store,
    id: &'a str,
    live: &'a Live,
    monitored: Arc<AtomicBool>,
    members: &'a mut Members,
    lost_since: Option<Instant>,
    revision_pending: bool,
    closing: Option<Close>,
    // Valid only until a notice, a local transition or a deadline.
    state: Option<Tick>,
    next_check: Instant,
    foreground: Option<Foreground>,
}

fn try_db(store: &Store) -> Result<Option<MutexGuard<'_, Connection>>> {
    match store.connection.try_lock() {
        Ok(db) => Ok(Some(db)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Poisoned(_)) => anyhow::bail!("Chat storage is unavailable."),
    }
}

// Only conditional updates and the host pass can be deferred. A failed member
// transaction must instead hand its pending identities to interrupted shutdown.
fn unless_busy<T>(result: rusqlite::Result<T>) -> Result<Option<T>> {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.sqlite_error_code(),
                Some(DatabaseBusy | DatabaseLocked)
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn read_rows(store: &Store, ids: &[String]) -> Result<Option<HashMap<String, Durable>>> {
    let Some(db) = try_db(store)? else {
        return Ok(None);
    };
    let ids = serde_json::to_string(ids)?;
    let rows = (|| {
        let mut query = db.prepare_cached(
            "SELECT id,epoch,state,version,attachment_revision FROM chats
             WHERE id IN (SELECT value FROM json_each(?1))",
        )?;
        let rows = query.query_map([ids], |row| {
            let durable = Durable {
                epoch: row.get(1)?,
                state: row.get(2)?,
                version: row.get(3)?,
                attachment_revision: row.get(4)?,
            };
            Ok((row.get(0)?, durable))
        })?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()
    })();
    unless_busy(rows)
}

impl<'a> Observer<'a> {
    pub(super) fn new(
        store: &'a Store,
        id: &'a str,
        live: &'a Live,
        members: &'a mut Members,
    ) -> Result<Self> {
        let monitored = live
            .terminal
            .lock()
            .map_err(|_| anyhow::anyhow!(STOPPED))?
            .monitored
            .clone();
        Ok(Self {
            store,
            id,
            live,
            monitored,
            members,
            lost_since: None,
            revision_pending: false,
            closing: None,
            state: None,
            next_check: Instant::now(),
            foreground: None,
        })
    }

    pub(super) fn read_state(&self, db: &Connection) -> Result<(Tick, i64)> {
        let (state, version): (String, i64) = db.query_row(
            "SELECT state,version FROM chats WHERE id=?1 AND epoch=?2",
            params![self.id, self.live.epoch],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let state = match state.as_str() {
            "opening" => Tick::Opening,
            "open" => Tick::Open,
            "closing" => Tick::Closing,
            "held" => Tick::Held,
            _ => anyhow::bail!("Chat ownership changed."),
        };
        Ok((state, version))
    }

    fn expired(&self, state: Tick, now: Instant) -> bool {
        match state {
            Tick::Opening | Tick::Open => self
                .lost_since
                .is_some_and(|at| now.duration_since(at) >= GRACE),
            Tick::Closing => self
                .closing
                .is_none_or(|close| now.duration_since(close.started) >= CLOSE_WAIT),
            Tick::Held | Tick::Busy | Tick::HangUp => false,
        }
    }

    pub(super) fn should_yield(&self, state: Tick, now: Instant) -> bool {
        self.expired(state, now)
            || (self.closing.is_some() && state != Tick::Closing)
            || self.live.close.is_pending().unwrap_or(true)
    }

    fn begin_close(&mut self) -> Result<bool> {
        let pending = self.live.close.lock()?.worker.take();
        let Some(close) = pending else {
            return Ok(false);
        };
        self.closing = Some(close);
        self.state = None;
        self.monitored.store(false, Ordering::Release);
        self.live
            .terminal
            .lock()
            .map_err(|_| anyhow::anyhow!(STOPPED))?
            .retire();
        Ok(true)
    }

    // Startup and output capture can also be waiting for the store when
    // Close commits. Keep the pending write, but retire the screen first.
    pub(super) fn worker_db(
        &mut self,
        mut subscription: Option<&mut Subscription<'_>>,
    ) -> Result<MutexGuard<'a, Connection>> {
        loop {
            self.live.wakes.drain()?;
            self.begin_close()?;
            if let Some(db) = try_db(self.store)? {
                if self.live.close.is_pending()? {
                    continue;
                }
                if self.closing.is_some() || !self.expired(Tick::Open, Instant::now()) {
                    return Ok(db);
                }
                if self.interrupt_if_active(&db)? != Tick::Busy {
                    return Ok(db);
                }
            }
            // The caller retains at most one decoded frame. A lost child
            // supervisor must end this wait too.
            self.child_exited()?;
            if let Some(reader) = subscription.as_deref_mut() {
                self.consume(reader, Tick::Busy)?;
            }
            let limit = self.wait_limit(Tick::Busy, Instant::now());
            self.live.wakes.wait(None, limit)?;
        }
    }

    // Call before every wait. The deadline starts at the check itself, so
    // work done before the wait cannot extend it.
    pub(super) fn child_exited(&mut self) -> Result<bool> {
        self.next_check = Instant::now() + REAP_WAIT;
        self.live.close.child_exited()
    }

    pub(super) fn close_active(
        &mut self,
        subscription: Option<&mut Subscription<'_>>,
        reason: &str,
    ) -> Result<()> {
        // Another transition can win, so read back whichever one committed.
        self.state = None;
        let mut db = self.worker_db(subscription)?;
        close_active(&mut db, self.id, self.live, reason)?;
        drop(db);
        self.live.close.notify();
        Ok(())
    }

    fn writes_pending(&self) -> bool {
        self.revision_pending || !self.members.pending.is_empty()
    }

    pub(super) fn wait_limit(&self, state: Tick, now: Instant) -> Duration {
        let mut limit = self.next_check.saturating_duration_since(now);
        if state == Tick::Busy || self.writes_pending() {
            limit = limit.min(RETRY);
        }
        let grace = self.lost_since.map(|at| at + GRACE);
        let close = self.closing.map(|close| close.started + CLOSE_WAIT);
        let deadline = match state {
            Tick::Opening | Tick::Open => grace,
            Tick::Closing => close,
            // An expired deadline still needs the Store. Retry without spinning.
            Tick::Busy => close.or(grace).filter(|at| *at > now),
            Tick::Held | Tick::HangUp => None,
        };
        deadline.map_or(limit, |at| limit.min(at.saturating_duration_since(now)))
    }

    pub(super) fn publish(&mut self, db: &mut Connection) -> Result<()> {
        self.members.commit(db, self.id, self.live.anchor.pid)?;
        if self.revision_pending {
            if let Some(changed) = unless_busy(db.execute(
                "UPDATE chats SET attachment_revision=attachment_revision+1
                 WHERE id=?1 AND epoch=?2 AND state!='closed'",
                params![self.id, self.live.epoch],
            ))? {
                ensure!(changed == 1, STOPPED);
                self.revision_pending = false;
            }
        }
        Ok(())
    }

    pub(super) fn tick(&mut self, now: Instant) -> Result<Tick> {
        if self.begin_close()? {
            return Ok(Tick::HangUp);
        }
        let live = self.live;
        let wake = &live.close.wake;
        if let Some(state) = self.state {
            if !wake.is_stale() && !self.writes_pending() && !self.expired(state, now) {
                return Ok(state);
            }
        }
        let changes = wake.changes();
        let Some(mut db) = try_db(self.store)? else {
            return Ok(Tick::Busy);
        };
        // Close may have committed between the slot check and try_db.
        if self.live.close.is_pending()? {
            return Ok(Tick::Busy);
        }
        let (mut state, version) = self.read_state(&db)?;
        if self.expired(state, now) {
            if state == Tick::Closing {
                let waiting = self.live.plan.wording().waiting;
                let held = hold_for_exit(&db, self.id, &self.live.epoch, version, waiting);
                if unless_busy(held)? != Some(1) {
                    return Ok(Tick::Busy);
                }
                state = Tick::Held;
            } else {
                state = self.interrupt_if_active(&db)?;
                if state == Tick::Busy {
                    return Ok(state);
                }
            }
        }
        if state == Tick::Held {
            self.closing = None;
        }
        self.publish(&mut db)?;
        self.state = Some(state);
        wake.acknowledge(changes);
        if self.expired(state, Instant::now()) {
            return Ok(Tick::Busy);
        }
        Ok(state)
    }

    fn interrupt_if_active(&self, db: &Connection) -> Result<Tick> {
        // A Close committed at the grace boundary owns a separate deadline.
        let Some(changed) = unless_busy(db.execute(
            "UPDATE chats SET state='held',reason=?3,version=version+1,
             attachment_revision=attachment_revision+1,gaps=gaps+1
             WHERE id=?1 AND epoch=?2 AND state IN ('opening','open')",
            params![self.id, self.live.epoch, LOST],
        ))?
        else {
            return Ok(Tick::Busy);
        };
        ensure!(changed == 0, LOST);
        Ok(self.read_state(db)?.0)
    }

    pub(super) fn check_binding(&mut self, lost_foreground: bool) -> Result<()> {
        let mut screen = self
            .live
            .terminal
            .lock()
            .map_err(|_| anyhow::anyhow!(STOPPED))?;
        if self.lost_since.is_none() && (lost_foreground || screen.observation_expired()) {
            screen.lose_observation();
            self.revision_pending = true;
        }
        Ok(())
    }

    fn lose(&mut self, now: Instant) {
        // Delivery may already hold the screen. Revoke its final delimiter
        // check immediately and discard the old owner before reauthorization.
        self.monitored.store(false, Ordering::Release);
        if self.lost_since.is_none() {
            self.lost_since = Some(now);
            self.revision_pending = true;
        }
    }

    pub(super) fn subscribe<'r>(
        &self,
        runtime: &'r crate::chat::Runtime,
    ) -> Result<Subscription<'r>> {
        let boot = &self.live.plan.boot;
        ensure!(self.live.anchor.boot_identity == *boot, STOPPED);
        let sampler = match runtime.sampler.get() {
            Some(sampler) => sampler,
            None => {
                let current = crate::supervisor::system_boot_identity()?;
                let store = self.store.clone();
                runtime.sampler.get_or_init(|| {
                    Box::new(Sampler::new(current, move |ids| read_rows(&store, ids)))
                })
            }
        };
        sampler.subscribe(
            boot,
            self.id,
            &self.live.epoch,
            self.monitored.clone(),
            self.live.close.wake.clone(),
        )
    }

    // Returns whether this call settled a capture.
    pub(super) fn consume(
        &mut self,
        subscription: &mut Subscription<'_>,
        state: Tick,
    ) -> Result<bool> {
        let live = self.live;
        let closing =
            self.closing.is_some() || matches!(state, Tick::HangUp | Tick::Closing | Tick::Held);
        let loss = subscription.check(
            &live.plan.boot,
            self.id,
            &live.epoch,
            &self.monitored,
            closing,
        )?;
        if let Some(since) = loss {
            self.lose(since);
        }
        if !self.members.pending.is_empty() {
            return Ok(false);
        }
        if !subscription.in_progress() {
            let Some(snapshot) = subscription.next()? else {
                return Ok(false);
            };
            self.members
                .extend_snapshot(snapshot, &live.anchor)
                .inspect_err(|_| self.lose(Instant::now()))?;
            if live.plan.native.is_some() {
                let group = live.foreground_group();
                let observed = snapshot
                    .group(group)
                    .filter(|row| self.members.contains(row));
                self.foreground = Some(Foreground::new(group, snapshot.captured_at(), observed));
            }
        }
        // Keep this delivery in use across Store contention. tick retries
        // pending writes before we can derive the next generation.
        if state == Tick::Busy {
            if loss.is_none() && !self.members.pending.is_empty() {
                subscription.suspend()?;
            }
            return Ok(false);
        }
        if !self.members.pending.is_empty() || self.revision_pending {
            match self.publish_sample(state)? {
                Publication::Busy => {
                    subscription.suspend()?;
                    return Ok(false);
                }
                Publication::Deferred => return Ok(false),
                Publication::Current => {}
            }
        }
        if closing || self.should_yield(state, Instant::now()) {
            subscription.settle(loss, |_| false)?;
            return Ok(true);
        }
        let mut screen = live.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
        if self.should_yield(state, Instant::now()) || screen.stopped() {
            subscription.settle(loss, |_| false)?;
            return Ok(true);
        }
        if loss.is_some() && (!live.foreground() || live.current_process().is_err()) {
            subscription.suspend()?;
            subscription.settle(loss, |_| false)?;
            return Ok(true);
        }
        if subscription.settle(loss, |at| {
            if self.expired(state, Instant::now()) {
                return false;
            }
            screen.observe_shared(at);
            if let Some(foreground) = &self.foreground {
                screen.observe_job(live, foreground);
            }
            true
        })? {
            self.lost_since = None;
        }
        Ok(true)
    }

    pub(super) fn settle_exit(&mut self, subscription: &Subscription<'_>) -> Result<bool> {
        match subscription.fence()? {
            Fence::Pending => return Ok(false),
            Fence::NeedsRecovery => self.lose(Instant::now()),
            Fence::Settled => {}
        }
        Ok(self.members.pending.is_empty() && !self.revision_pending)
    }

    pub(super) fn check_exit(&mut self, reason: &str) -> Result<bool> {
        if self.revision_pending
            || !self.members.pending.is_empty()
            || self.should_yield(Tick::Closing, Instant::now())
        {
            return Ok(false);
        }
        // A successful post-loss inventory restores continuity. Only a
        // subsequent direct scan may prove absence for this Close.
        let continuous = self.lost_since.is_none();
        let mut next_check = Instant::now();
        let started = CaptureTime::now();
        let inventory = crate::supervisor::process_inventory_until(|| {
            let now = Instant::now();
            if now < next_check {
                return false;
            }
            next_check = now + Duration::from_millis(20);
            self.should_yield(Tick::Closing, now)
        });
        if matches!(inventory, Ok(Some(_))) && !started.fresh() {
            // Even a stale capture can contain new positive evidence.
            self.sample(Tick::Closing, None, inventory)?;
            self.lose(Instant::now());
            return Ok(false);
        }
        let proof = continuous.then_some(ExitProof { reason, started });
        self.sample(Tick::Closing, proof, inventory)
    }

    // Only a durable release lets the PTY owner finish. An absence proof is
    // local to this call, including when the final write needs another try.
    pub(super) fn sample(
        &mut self,
        state: Tick,
        exit_before_scan: Option<ExitProof<'_>>,
        result: Result<Option<Vec<ProcessInfo>>>,
    ) -> Result<bool> {
        let inventory = match result {
            Ok(Some(inventory)) => inventory,
            Ok(None) => return Ok(false),
            Err(_) => {
                self.lose(Instant::now());
                return Ok(false);
            }
        };
        self.apply_inventory(state, exit_before_scan, &inventory)
            .inspect_err(|_| self.lose(Instant::now()))
    }

    fn publish_sample(&mut self, state: Tick) -> Result<Publication> {
        if self.live.close.is_pending()? {
            return Ok(Publication::Deferred);
        }
        let db = try_db(self.store)?;
        // The holder can be the Close itself. That is not a lost observation.
        if self.live.close.is_pending()? {
            return Ok(Publication::Deferred);
        }
        let Some(mut db) = db else {
            return Ok(Publication::Busy);
        };
        if let Err(error) = self.publish(&mut db) {
            self.lose(Instant::now());
            drop(db);
            self.live
                .terminal
                .lock()
                .map_err(|_| anyhow::anyhow!(STOPPED))?
                .retire();
            return Err(error);
        }
        if self.revision_pending {
            return Ok(Publication::Deferred);
        }
        if self.read_state(&db)?.0 != state {
            self.state = None;
            return Ok(Publication::Deferred);
        }
        Ok(Publication::Current)
    }

    fn apply_inventory(
        &mut self,
        state: Tick,
        exit_before_scan: Option<ExitProof<'_>>,
        inventory: &[ProcessInfo],
    ) -> Result<bool> {
        let live = self.live;
        let observed_at = SystemTime::now();
        let anchor = &live.anchor;
        extend_members(self.members, inventory, anchor)?;
        let discovered = !self.members.pending.is_empty();
        if self.revision_pending || discovered || exit_before_scan.is_some() {
            match self.publish_sample(state)? {
                Publication::Busy => {
                    self.lose(Instant::now());
                    return Ok(false);
                }
                Publication::Deferred => return Ok(false),
                Publication::Current => {}
            }
        }
        if self.expired(state, Instant::now()) {
            return Ok(false);
        }
        if matches!(state, Tick::Opening | Tick::Open) {
            let mut screen = live.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
            if self.lost_since.is_none() && screen.observation_expired() {
                screen.lose_observation();
                self.revision_pending = true;
                return Ok(false);
            }
            if self.should_yield(state, Instant::now()) {
                return Ok(false);
            }
            screen.observe(observed_at);
        }
        self.lost_since = None;
        if let (Tick::Closing, Some(proof)) = (state, exit_before_scan) {
            if discovered {
                return Ok(false);
            }
            let observed = inventory
                .iter()
                .map(|p| (p.pid, p.pgid, p.start.clone()))
                .collect::<Vec<_>>();
            let absent = crate::recovery::verify_generation_absent_evidence(
                "chat",
                self.id,
                &self.members.committed,
                Some(anchor.process_group_id),
                Some(anchor),
                Some(&self.live.plan.boot),
                &self.live.plan.boot,
                &observed,
            );
            if absent.is_ok() && !self.expired(state, Instant::now()) {
                let released = self.finish_close(proof)?;
                if !released && !proof.started.fresh() {
                    self.lose(Instant::now());
                }
                return Ok(released);
            }
        }
        Ok(false)
    }

    fn finish_close(&self, proof: ExitProof<'_>) -> Result<bool> {
        let Some(close) = self.closing else {
            return Ok(false);
        };
        let Some(mut db) = try_db(self.store)? else {
            return Ok(false);
        };
        // Writer admission can outlast the scan or the Close interval. Never
        // carry the proof past either one or into a different Close.
        let valid = || proof.started.fresh() && !self.expired(Tick::Closing, Instant::now());
        let write = (|| -> rusqlite::Result<bool> {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if !valid() {
                return Ok(false);
            }
            let changed = tx.execute(
                "UPDATE chats SET state='closed',reason=?4,version=version+1,
                 attachment_revision=attachment_revision+1
                 WHERE id=?1 AND epoch=?2 AND state='closing' AND version=?3",
                params![self.id, self.live.epoch, close.version, proof.reason],
            )?;
            if changed != 1 || !valid() {
                return Ok(false);
            }
            tx.commit()?;
            Ok(true)
        })();
        match write {
            Ok(true) => Ok(true),
            Ok(false) | Err(_) => Ok(db.is_autocommit()
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chats
                     WHERE id=?1 AND epoch=?2 AND state='closed' AND version=?3+1)",
                    params![self.id, self.live.epoch, close.version],
                    |r| r.get::<_, bool>(0),
                )?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chat::{
            apply_observation_status,
            native::{Binding, Native},
            protection::{Launch, SessionMode},
            protocol::{Command, Read, Target, Terminal},
            sessions::{
                accept_close, drain_active, supervise_child, ChildState, CloseSignal,
                StopSupervision, Worker,
            },
            store::{close_receipt, command, projection, update},
            terminal::Screen,
            tests::{assert_incomplete_message, insert_chat, ready_screen, test_pipe, BOOT},
            Runtime,
        },
        domain::{PeerProcessIdentity, ProcessGenerationAnchor},
        supervisor::{bounded_ps_output, parse_supervisor_process_inventory},
    };
    use serde_json::json;
    use std::path::Path;
    use uuid::Uuid;

    fn fixture(store: &Store) -> Result<(Arc<Live>, Members)> {
        let mut db = store.lock()?;
        insert_chat(&db, "c", "/fixture")?;
        db.execute("UPDATE chats SET keyboard_requested=1 WHERE id='c'", [])?;
        let anchor = ProcessGenerationAnchor {
            pid: 42,
            process_group_id: 42,
            native_start_marker: "Mon Jan 5 09:08:07 2026".into(),
            boot_identity: BOOT.into(),
        };
        let mut members = Members::default();
        members
            .pending
            .push((42, anchor.native_start_marker.clone(), 42));
        members.commit(&mut db, "c", 42)?;
        let close = Arc::<CloseSignal>::default();
        let live = Live {
            plan: Launch {
                mode: SessionMode::Terminal,
                profile: Default::default(),
                project: None,
                session_id: Uuid::new_v4(),
                image: serde_json::from_value(json!({"canonical_path":"/fixture",
                    "device":1,"inode":1,"bytes":0,"modified_seconds":0,"modified_nanos":0}))?,
                home: "/fixture".into(),
                folder: "/fixture".into(),
                key: "c".into(),
                repository: None,
                policy: String::new(),
                boot: BOOT.into(),
                native: None,
            },
            epoch: "c".into(),
            wakes: close.wake.listen()?,
            close,
            anchor,
            birth: "fixture".into(),
            master: test_pipe()?.0,
            terminal: ready_screen()?.into(),
        };
        Ok((Arc::new(live), members))
    }

    fn shell_fixture(store: &Store) -> Result<(Arc<Live>, Members)> {
        let (mut live, members) = fixture(store)?;
        let owned = Arc::get_mut(&mut live).expect("the fixture is not shared yet");
        let binding = json!({"version":1,"mode":"shell","profile":null,"session_id":null,
            "executable":"/bin/bash","executable_sha256":"","predecessor":null,
            "location":{"kind":"folder","path":"/fixture","folder_key":"c",
                "project":null,"repository":null}});
        owned.plan.native = Some(Native {
            binding: Binding::parse(&binding.to_string())?,
            environment: Vec::new(),
            prior: None,
        });
        owned.terminal = Screen::new(true).into();
        Ok((live, members))
    }

    fn healthy() -> Result<Option<Vec<ProcessInfo>>> {
        parse_supervisor_process_inventory(b"42 1 42 Mon Jan 5 09:08:07 2026 leader\n").map(Some)
    }

    fn absent() -> Result<Option<Vec<ProcessInfo>>> {
        parse_supervisor_process_inventory(b"80 1 80 Mon Jan 5 09:08:07 2026 other\n").map(Some)
    }

    fn malformed() -> Result<Option<Vec<ProcessInfo>>> {
        parse_supervisor_process_inventory(b"80 1 80 Mon Jan 5 09:08:07 2026 other\n42 1\n")
            .map(Some)
    }

    fn exited() -> Option<ExitProof<'static>> {
        Some(ExitProof {
            reason: "exited",
            started: CaptureTime::now(),
        })
    }

    struct InertChild(std::process::Child);

    impl Drop for InertChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[cfg(target_os = "macos")]
    fn inert_command() -> std::process::Command {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("30");
        command
    }

    // Gives the fixture a real foreground process on its own terminal.
    #[cfg(target_os = "macos")]
    fn foreground_child(live: &mut Live, mut command: std::process::Command) -> Result<InertChild> {
        use std::os::{
            fd::{AsRawFd, FromRawFd},
            unix::process::CommandExt,
        };
        let (mut primary, mut secondary) = (-1, -1);
        let opened = unsafe {
            libc::openpty(
                &mut primary,
                &mut secondary,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        ensure!(opened == 0, "Cannot reserve a test terminal.");
        // A successful openpty transfers two fresh descriptors.
        let master = unsafe { std::fs::File::from_raw_fd(primary) };
        let slave = unsafe { std::fs::File::from_raw_fd(secondary) };
        for file in [&master, &slave] {
            let set = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
            ensure!(set == 0, "Cannot isolate the test terminal.");
        }
        // Bash needs its interactive streams on the controlling terminal to manage jobs.
        command
            .stdin(slave.try_clone()?)
            .stderr(slave.try_clone()?)
            .stdout(slave);
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0
                    || libc::ioctl(1, libc::TIOCSCTTY as _, 0) < 0
                    || libc::tcsetpgrp(1, libc::getpgrp()) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = InertChild(command.spawn()?);
        let pid = child.0.id();
        live.anchor.pid = pid;
        live.anchor.process_group_id = pid as i32;
        live.birth = crate::supervisor::paired_generation_start(pid)?;
        live.plan.image.canonical_path = command.get_program().into();
        live.master = master;
        Ok(child)
    }

    fn close(store: &Store, live: &Live, version: i64, started: Instant) -> Result<()> {
        let command = Command::Close(Target {
            operation_id: Uuid::new_v4().to_string(),
            chat_id: "c".into(),
            epoch: "c".into(),
            expected_version: version,
        });
        let Command::Close(target) = &command else {
            unreachable!()
        };
        let mut db = store.lock()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        assert_eq!(update(&tx, &command, target)?, "closing");
        let signal = accept_close(&tx, "c", "c", version + 1, Some(live.close.clone()))?
            .expect("the observer must accept Close");
        tx.commit()?;
        signal.committed(version + 1, started)
    }

    fn interrupt_message(
        store: &Store,
        live: &Live,
        members: &mut Members,
        scan: impl FnOnce(&mut Observer<'_>) -> Result<()> + Send,
    ) -> Result<()> {
        let mut owner = Observer::new(store, "c", live, members)?;
        owner.sample(Tick::Open, None, healthy())?;
        std::thread::scope(|scope| {
            let mut screen = live.terminal.lock().unwrap();
            assert_incomplete_message(&mut screen, || {
                // The failed scan must revoke input even while both locks are unavailable.
                let _busy = store.lock()?;
                let (done, result) = std::sync::mpsc::channel();
                scope.spawn(move || {
                    let _ = done.send(scan(&mut owner));
                });
                result.recv_timeout(Duration::from_secs(2))?
            })
        })
    }

    #[test]
    fn chat_inventory_failure_during_message_withholds_delimiter_and_retires_pipe() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        interrupt_message(&store, &live, &mut members, |owner| {
            assert!(!owner.sample(Tick::Open, None, malformed())?);
            Ok(())
        })
    }

    #[test]
    fn chat_inventory_failure_member_limit_revokes_partial_message() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        // Leave one slot for the first child. The second exceeds the 8192-member bound.
        members
            .committed
            .extend((0..8190).map(|i| (100 + i, "past".into(), 42)));
        let inventory = parse_supervisor_process_inventory(
            b"43 42 42 Mon Jan 5 09:08:08 2026 child\n44 43 44 Mon Jan 5 09:08:09 2026 other\n",
        )?;
        interrupt_message(&store, &live, &mut members, |owner| {
            assert!(owner.sample(Tick::Open, None, Ok(Some(inventory))).is_err());
            Ok(())
        })?;
        assert_eq!(
            members.pending,
            [(43, "Mon Jan 5 09:08:08 2026".into(), 42)]
        );
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_timeout_requires_new_binding_between_snapshots() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        let peer = PeerProcessIdentity::new(77, "peer".into()).unwrap();
        let read: Read = serde_json::from_value(json!({
            "chat_id":"c","epoch":"c","cursor":0,"mode":"live"
        }))?;
        let end = live.terminal.lock().unwrap().present(&peer, &read)?["next"].clone();
        let attach = |revision| {
            Terminal::parse(json!({"kind":"attach","chat_id":"c",
                "epoch":"c","binding":Uuid::new_v4(),"sequence":0,
                "expected_attachment_revision":revision,"expected_output":end}))
        };
        let original = attach(0)?;
        assert!(live
            .terminal
            .lock()
            .unwrap()
            .attach(&peer, &original, 0)
            .is_err());
        assert!(!owner.sample(Tick::Open, None, healthy())?);
        live.terminal.lock().unwrap().attach(&peer, &original, 0)?;
        store
            .lock()?
            .execute("UPDATE chats SET attachment_revision=1 WHERE id='c'", [])?;
        let timeout = bounded_ps_output(
            std::process::Command::new("/bin/sleep").arg("5"),
            Duration::from_millis(50),
            32,
        )
        .unwrap_err();
        assert!(timeout.to_string().contains("deadline"));
        assert!(!owner.sample(Tick::Open, None, Err(timeout))?);
        let busy = store.lock()?;
        assert!(!owner.sample(Tick::Open, None, healthy())?);
        assert_eq!(
            live.terminal.lock().unwrap().present(&peer, &read)?["next"],
            end
        );
        assert!(live
            .terminal
            .lock()
            .unwrap()
            .attach(&peer, &attach(1)?, 1)
            .is_err());
        drop(busy);
        assert_eq!(owner.tick(Instant::now())?, Tick::Open);
        assert!(!owner.sample(Tick::Open, None, healthy())?);
        let chat = projection(&*store.lock()?, Some(Ok(())))?;
        assert_eq!(chat["rows"][0]["version"], 1);
        assert_eq!(chat["rows"][0]["attachment_revision"], 2);
        let mut screen = live.terminal.lock().unwrap();
        let resize = Terminal::parse(json!({"kind":"resize","chat_id":"c","epoch":"c",
            "binding":original.binding,"sequence":1,"columns":90,"rows":24}))?;
        assert!(screen.advance(&peer, &resize, 1).is_err());
        assert!(screen.attach(&peer, &attach(1)?, 2).is_err());
        let fresh = attach(2)?;
        screen.attach(&peer, &fresh, 2)?;
        let fresh_resize = Terminal::parse(json!({"kind":"resize","chat_id":"c","epoch":"c",
            "binding":fresh.binding,"sequence":1,"columns":90,"rows":24}))?;
        screen.advance(&peer, &fresh_resize, 3)?;
        assert!(screen.conversation.ready());
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_malformed_row_warns_and_busy_store_defers_grace() -> Result<()> {
        let root = std::env::temp_dir().join(format!("chat-{}", Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let store = Store::open(&root.join("state.sqlite"))?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        let runtime = Runtime::default();
        runtime
            .live
            .lock()
            .unwrap()
            .insert("c".into(), live.clone());
        owner.sample(Tick::Open, None, healthy())?;
        let error = malformed().unwrap_err();
        assert!(error.to_string().contains("malformed row"));
        assert!(!owner.sample(Tick::Open, None, Err(error))?);
        let mut chat = projection(&*store.lock()?, Some(Ok(())))?;
        apply_observation_status(&runtime, &mut chat)?;
        let row = &chat["rows"][0];
        assert_eq!(row["keyboard_available"], false);
        assert!(row["reason"].as_str().unwrap().contains("monitoring"));
        assert!(row["keyboard_reason"]
            .as_str()
            .unwrap()
            .contains("Input is paused"));
        assert!(!owner.sample(Tick::Open, None, healthy())?);
        let mut recovered = projection(&*store.lock()?, Some(Ok(())))?;
        apply_observation_status(&runtime, &mut recovered)?;
        assert_eq!(recovered["rows"][0]["keyboard_available"], true);
        assert_eq!(recovered["rows"][0]["version"], 1);
        owner.sample(Tick::Open, None, malformed())?;
        let lost = Instant::now() - GRACE;
        owner.lost_since = Some(lost);
        let db = store.lock()?;
        assert!(!owner.sample(Tick::Open, None, healthy())?);
        assert_eq!(owner.tick(lost + GRACE)?, Tick::Busy);
        assert!(owner.revision_pending);
        drop(db);
        assert!(!owner.sample(Tick::Open, None, healthy())?);
        assert_eq!(owner.lost_since, Some(lost));
        assert!(owner.tick(lost + GRACE).is_err());
        let held = projection(&*store.lock()?, Some(Ok(())))?;
        assert_eq!(held["rows"][0]["state"], "held");
        assert_eq!(held["rows"][0]["reason"], LOST);
        assert_eq!(held["rows"][0]["gaps"], 1);
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_close_wins_grace_and_requires_fresh_exit_before_deadline(
    ) -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        owner.sample(Tick::Open, None, malformed())?;
        let lost = owner.lost_since.unwrap();
        let stop = lost + Duration::from_secs(1);
        assert_eq!(owner.tick(stop)?, Tick::Open);
        close(&store, &live, 1, stop)?;
        let mut busy = store.lock()?;
        let yielded =
            crate::supervisor::process_inventory_until(|| owner.should_yield(Tick::Open, stop))?;
        assert!(yielded.is_none());
        assert!(!owner.sample(Tick::Open, None, Ok(yielded))?);
        assert_eq!(owner.lost_since, Some(lost));
        assert_eq!(owner.interrupt_if_active(&busy)?, Tick::Closing);
        assert_eq!(owner.tick(stop)?, Tick::HangUp);
        assert!(live.terminal.lock().unwrap().conversation.stopped());
        close_active(&mut busy, "c", &live, "EOF")?;
        drop(busy);
        assert_eq!(
            owner.tick(stop + Duration::from_millis(4500))?,
            Tick::Closing
        );
        assert!(!owner.should_yield(Tick::Closing, stop + Duration::from_millis(4500)));
        assert!(!owner.sample(Tick::Closing, None, absent())?);
        assert!(!owner.sample(Tick::Closing, exited(), healthy())?);
        assert!(!owner.sample(Tick::Closing, exited(), malformed())?);
        assert!(owner.sample(Tick::Closing, exited(), absent())?);
        Ok(())
    }

    #[test]
    fn chat_native_exit_waits_for_known_work_and_discloses_unobserved_work() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = shell_fixture(&store)?;
        members
            .committed
            .push((43, "Mon Jan 5 09:08:08 2026".into(), 43));
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        close(&store, &live, 1, Instant::now())?;
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        assert!(live.terminal.lock().unwrap().stopped());
        let proof = || {
            Some(ExitProof {
                reason: live.plan.wording().exited,
                started: CaptureTime::now(),
            })
        };
        let known = parse_supervisor_process_inventory(b"43 1 43 Mon Jan 5 09:08:08 2026 job\n")?;
        assert!(!owner.sample(Tick::Closing, proof(), Ok(Some(known)))?);
        assert!(!owner.sample(Tick::Closing, proof(), malformed())?);
        // Process 80 was never observed as part of this terminal.
        assert!(owner.sample(Tick::Closing, proof(), absent())?);
        let closed = projection(&*store.lock()?, Some(Ok(())))?;
        assert_eq!(closed["rows"][0]["state"], "closed");
        assert!(closed["rows"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("Background work you started can continue."));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn chat_native_input_needs_the_reviewed_foreground_job() -> Result<()> {
        use std::io::Write;

        // Close the PTY before reaping the shell, including on a failed assertion.
        // The fixture has no output reader to drain a closing macOS terminal.
        let _child;
        let store = Store::open(Path::new(":memory:"))?;
        let (mut live, _) = shell_fixture(&store)?;
        let mut shell = std::process::Command::new("/bin/bash");
        shell
            .args(["--norc", "--noprofile", "-i", "-c"])
            .arg("/usr/bin/head -n 1; /usr/bin/head -n 1; :")
            .env("HISTFILE", "/dev/null");
        let owned = Arc::get_mut(&mut live).expect("the fixture is not shared yet");
        _child = foreground_child(owned, shell)?;
        let leader = live.anchor.process_group_id;
        let job_after = |previous: i32| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let group = live.foreground_group();
                if group > 0 && group != leader && group != previous {
                    return group;
                }
                assert!(Instant::now() < deadline, "the shell did not start a job");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let capture = |group: i32, at: SystemTime| -> Result<Foreground> {
            let row = format!("{group} {leader} {group} Mon Jan 5 09:08:07 2026 head\n");
            let rows = parse_supervisor_process_inventory(row.as_bytes())?;
            Ok(Foreground::new(group, at, rows.iter()))
        };
        let peer = PeerProcessIdentity::new(77, "peer".into()).unwrap();
        let read: Read = serde_json::from_value(json!({
            "chat_id":"c","epoch":"c","cursor":0,"mode":"live"
        }))?;
        let attach = |revision: i64, page: &serde_json::Value| {
            Terminal::parse(json!({"kind":"attach","chat_id":"c","epoch":"c",
                "binding":Uuid::new_v4(),"sequence":0,"expected_attachment_revision":revision,
                "expected_output":page["next"],"expected_job":page["job"]}))
        };

        let first = job_after(leader);
        // An inventory older than the process cannot identify its generation.
        assert!(capture(first, SystemTime::UNIX_EPOCH)?.job(&live).is_none());
        let mut screen = live.terminal.lock().unwrap();
        screen.observe(SystemTime::now());
        screen.observe_job(&live, &capture(first, SystemTime::now())?);
        let reviewed = screen.present(&peer, &read)?;
        assert_eq!(reviewed["input_ready"], true);
        let original = attach(0, &reviewed)?;
        screen.attach(&peer, &original, 0)?;
        assert!(screen.owns(&peer, &original, 1));

        // Complete only the first read so the same shell starts the second job.
        (&live.master).write_all(b"first\n")?;
        let second = job_after(first);
        screen.check_job(&live);
        assert!(!screen.owns(&peer, &original, 1));
        screen.observe_job(&live, &capture(second, SystemTime::now())?);
        let changed = screen.present(&peer, &read)?;
        assert_eq!(changed["input_ready"], true);
        assert!(screen.attach(&peer, &attach(1, &reviewed)?, 1).is_err());
        screen.attach(&peer, &attach(1, &changed)?, 1)?;
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_late_scan_cannot_bypass_hold_or_retry_close() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        owner.sample(Tick::Open, None, malformed())?;
        let now = Instant::now();
        let started = now - CLOSE_WAIT - Duration::from_millis(500);
        owner.lost_since = Some(started - Duration::from_secs(1));
        close(&store, &live, 1, started)?;
        let busy = store.lock()?;
        assert_eq!(owner.tick(now)?, Tick::HangUp);
        assert!(owner.should_yield(Tick::Closing, now));
        assert_eq!(owner.tick(now)?, Tick::Busy);
        drop(busy);
        assert!(!owner.sample(Tick::Closing, exited(), absent())?);
        assert_eq!(owner.tick(now)?, Tick::Held);
        owner.sample(Tick::Held, exited(), malformed())?;
        assert_eq!(owner.tick(now + GRACE + CLOSE_WAIT)?, Tick::Held);
        assert!(!owner.sample(Tick::Held, exited(), absent())?);
        close(&store, &live, 3, Instant::now())?;
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        assert!(owner.sample(Tick::Closing, exited(), absent())?);
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_retry_after_last_interrupted_hold_commits_once() -> Result<()> {
        let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
        let (live, mut members) = fixture(&app.store)?;
        let store = app.store.clone();
        let (held, ready) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _ = held.send(members.hold_interrupted(&store, "c", "c", 42));
            let _ = wait.recv_timeout(Duration::from_secs(5));
        });
        app.chats.workers.lock().unwrap().insert(
            "c".into(),
            Worker {
                epoch: live.epoch.clone(),
                close: live.close.clone(),
                thread,
            },
        );
        ready.recv_timeout(Duration::from_secs(5))??;
        let retry = json!({"kind":"close","operation_id":Uuid::new_v4(),
            "chat_id":"c","epoch":"c","expected_version":2});
        let receipt = command(&app, retry.clone())?;
        let worker = app.chats.workers.lock().unwrap().remove("c").unwrap();
        assert!(!worker.thread.is_finished());
        release.send(())?;
        worker.thread.join().unwrap();
        assert!(!live.close.is_pending()?);
        assert_eq!(receipt.state, "closing");
        assert_eq!(receipt.version, Some(3));
        let original = serde_json::to_value(receipt)?;
        assert_eq!(close_receipt(&app, &retry)?["result"], original);
        assert_eq!(serde_json::to_value(command(&app, retry)?)?, original);
        let chat = projection(&*app.store.lock()?, Some(Ok(())))?;
        let row = &chat["rows"][0];
        assert_eq!(row["state"], "held");
        assert_eq!(row["reason"], LOST);
        assert_eq!(row["version"], 4);
        assert_eq!(row["attachment_revision"], 3);
        assert_eq!(row["gaps"], 1);

        insert_chat(&*app.store.lock()?, "orphan", "/orphan")?;
        app.store.lock()?.execute_batch(
            "CREATE TRIGGER refuse_hold BEFORE UPDATE OF state ON chats WHEN NEW.state='held'
             BEGIN SELECT RAISE(ABORT,'hold write failed'); END;",
        )?;
        let close = json!({"kind":"close","operation_id":Uuid::new_v4(),
            "chat_id":"orphan","epoch":"orphan","expected_version":1});
        assert!(command(&app, close.clone()).is_err());
        assert_eq!(close_receipt(&app, &close)?, json!({"result":null}));
        assert!(app.store.lock()?.query_row(
            "SELECT state='open' AND version=1 AND gaps=0 FROM chats WHERE id='orphan'",
            [],
            |row| row.get::<_, bool>(0),
        )?);
        std::fs::remove_dir(&app.paths.socket_dir)?;
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_quiet_owner_reads_the_store_only_after_a_notice() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        assert_eq!(owner.tick(Instant::now())?, Tick::Open);
        let db = store.lock()?;
        assert_eq!(owner.tick(Instant::now())?, Tick::Open);

        db.execute("UPDATE chats SET state='held',version=2 WHERE id='c'", [])?;
        for _ in 0..10_000 {
            live.close.notify();
        }
        assert!(live.close.is_notified()?);
        assert_eq!(owner.tick(Instant::now())?, Tick::Busy);
        assert!(live.close.is_notified()?, "a busy read keeps the notice");
        drop(db);
        live.wakes.drain()?;
        assert_eq!(owner.tick(Instant::now())?, Tick::Held);
        assert!(!live.close.is_notified()?);

        // Work after the last child check spends the wait. It never renews it.
        let checked = Instant::now();
        owner.next_check = checked + REAP_WAIT;
        let after = |ms| checked + Duration::from_millis(ms);
        assert_eq!(
            owner.wait_limit(Tick::Held, after(60)),
            Duration::from_millis(40)
        );
        assert_eq!(owner.wait_limit(Tick::Held, after(150)), Duration::ZERO);
        assert_eq!(owner.wait_limit(Tick::Busy, after(10)), RETRY);
        assert_eq!(
            owner.wait_limit(Tick::Busy, after(90)),
            Duration::from_millis(10)
        );

        // The slot alone must deliver a Close whose wake was lost.
        let started = Instant::now();
        close(&store, &live, 2, started)?;
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        let expired = started + CLOSE_WAIT;
        owner.next_check = expired + REAP_WAIT;
        assert_eq!(owner.wait_limit(Tick::Closing, expired), Duration::ZERO);
        assert_eq!(owner.wait_limit(Tick::Busy, expired), RETRY);

        let rows = read_rows(&store, &["c".into(), "missing".into()])?.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows["c"].state.as_str(), rows["c"].version),
            ("closing", 3)
        );
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_absence_cannot_release_a_newer_version() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        let started = Instant::now();
        close(&store, &live, 1, started)?;
        assert_eq!(owner.tick(started)?, Tick::HangUp);
        assert_eq!(owner.tick(started)?, Tick::Closing);
        store
            .lock()?
            .execute("UPDATE chats SET version=version+1 WHERE id='c'", [])?;
        assert!(!owner.sample(Tick::Closing, exited(), absent())?);
        assert_eq!(owner.tick(started + CLOSE_WAIT)?, Tick::Held);
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_drain_retains_close_after_failed_final_write() -> Result<()> {
        let root = std::env::temp_dir().join(format!("chat-{}", Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let store = Store::open(&root.join("state.sqlite"))?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        let workers =
            std::collections::HashMap::from([(("c".into(), "c".into()), live.close.clone())]);
        drain_active(&store, &workers)?;
        let busy = store.lock()?;
        let inventory = parse_supervisor_process_inventory(
            b"42 1 42 Mon Jan 5 09:08:07 2026 leader\n43 42 42 Mon Jan 5 09:08:08 2026 child\n",
        )?;
        // Close preempts this write. It is neither a loss nor a dropped member.
        assert!(!owner.sample(Tick::Open, None, Ok(Some(inventory)))?);
        assert!(owner.lost_since.is_none());
        assert_eq!(owner.members.pending.len(), 1);
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        drop(busy);
        drain_active(&store, &workers)?;
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        assert_eq!(owner.members.committed.len(), 2);
        store.lock()?.execute_batch(
            "CREATE TRIGGER refuse_close BEFORE UPDATE OF state ON chats WHEN NEW.state='closed'
             BEGIN SELECT RAISE(ABORT,'close write failed'); END;",
        )?;
        assert!(!owner.sample(Tick::Closing, exited(), absent())?);
        assert!(crate::chat::require_closed(&*store.lock()?).is_err());
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        store.lock()?.execute_batch("DROP TRIGGER refuse_close")?;
        assert!(!owner.sample(Tick::Closing, exited(), healthy())?);
        assert!(owner.sample(Tick::Closing, exited(), absent())?);
        drop(store);
        let reopened = Store::open(&root.join("state.sqlite"))?;
        crate::chat::require_closed(&*reopened.lock()?)?;
        drop(reopened);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_replaced_leader_keeps_members_but_not_its_group() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        members
            .committed
            .push((43, "Mon Jan 5 09:08:08 2026".into(), 43));
        let replaced = parse_supervisor_process_inventory(
            b"42 1 42 Mon Jan 5 10:00:00 2026 other\n45 42 42 Mon Jan 5 10:00:01 2026 other\n43 1 43 Mon Jan 5 09:08:08 2026 child\n46 43 46 Mon Jan 5 10:00:02 2026 child\n",
        )?;
        extend_members(&mut members, &replaced, &live.anchor)?;
        assert_eq!(
            members.pending,
            [(46, "Mon Jan 5 10:00:02 2026".into(), 46)]
        );

        // Without a new group leader, the original claim still stands.
        members.pending.clear();
        let uncertain = parse_supervisor_process_inventory(
            b"42 1 90 Mon Jan 5 10:00:00 2026 other\n47 1 42 Mon Jan 5 10:00:01 2026 child\n",
        )?;
        extend_members(&mut members, &uncertain, &live.anchor)?;
        assert_eq!(
            members.pending,
            [(47, "Mon Jan 5 10:00:01 2026".into(), 42)]
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn chat_inventory_failure_stalled_worker_cannot_delay_or_repeat_hangup() -> Result<()> {
        use std::os::unix::process::{CommandExt, ExitStatusExt};

        let store = Store::open(Path::new(":memory:"))?;
        let run = |supervise: &dyn Fn(&Live, &mut std::process::Child) -> Result<()>| {
            let mut child = std::process::Command::new("/bin/sleep")
                .arg("30")
                .process_group(0)
                .spawn()?;
            let result = (|| {
                store.lock()?.execute("DELETE FROM chats", [])?;
                let (mut live, _) = fixture(&store)?;
                let owned = Arc::get_mut(&mut live).expect("the fixture is not shared yet");
                owned.anchor.pid = child.id();
                owned.anchor.process_group_id = child.id() as i32;
                owned.birth = crate::supervisor::paired_generation_start(child.id())?;
                owned.plan.image.canonical_path = "/bin/sleep".into();
                supervise(&live, &mut child)
            })();
            let _ = child.kill();
            let status = child.wait()?;
            result.map(|()| status)
        };
        let until = |ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "the supervisor did not respond");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let status = run(&|live, child| {
            std::thread::scope(|scope| {
                let _stop = StopSupervision(&live.close);
                let _store = store.lock()?;
                let _screen = live.terminal.lock().unwrap();
                live.close.committed(2, Instant::now() - CLOSE_WAIT)?;
                let supervisor = scope.spawn(move || supervise_child(live, child));
                until(&|| live.close.lock().unwrap().hangup.is_none());
                assert!(!live.close.child_exited()?);
                assert!(live.close.is_pending()?, "the worker still owes this Close");

                live.close.committed(4, Instant::now())?;
                live.close.notify();
                until(&|| live.close.child_exited().unwrap());
                supervisor.join().unwrap()?;
                live.close.committed(6, Instant::now())?;
                assert!(live.close.lock()?.hangup.is_none());
                Ok(())
            })
        })?;
        assert_eq!(status.signal(), Some(libc::SIGHUP));

        // An older probe cannot spend a retry. A stopped supervisor cannot signal.
        let status = run(&|live, child| {
            live.close.committed(2, Instant::now())?;
            let older = live.close.fresh_hangup()?.unwrap();
            live.close.committed(4, Instant::now())?;
            assert!(!live.close.claim_hangup(older)?);
            let retry = live.close.fresh_hangup()?.unwrap();
            assert_eq!(retry.version, 4);
            drop(StopSupervision(&live.close));
            assert!(!live.close.claim_hangup(retry)?);
            supervise_child(live, child)?;
            assert!(live.close.lock()?.child == ChildState::Unsupervised);
            assert!(live.close.child_exited().is_err());
            assert!(child.try_wait()?.is_none(), "the child must be handed back");

            // A poisoned slot must return the child instead of blocking.
            std::thread::scope(|scope| {
                let poison = scope.spawn(|| {
                    let _slot = live.close.lock().unwrap();
                    panic!("poison the slot");
                });
                assert!(poison.join().is_err());
            });
            assert!(supervise_child(live, child).is_err());
            Ok(())
        })?;
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_member_write_never_publishes_uncommitted_evidence() -> Result<()> {
        let store = Store::open(Path::new(":memory:"))?;
        let (live, mut members) = fixture(&store)?;
        store.lock()?.execute_batch(
            "CREATE TRIGGER refuse_member BEFORE INSERT ON chat_members WHEN NEW.pid=44
             BEGIN SELECT RAISE(ABORT,'member write failed'); END;",
        )?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        let inventory = parse_supervisor_process_inventory(
            b"43 42 42 Mon Jan 5 09:08:08 2026 child\n44 43 44 Mon Jan 5 09:08:09 2026 other\n",
        )?;
        let error = owner
            .sample(Tick::Open, None, Ok(Some(inventory)))
            .unwrap_err();
        assert!(error.is::<rusqlite::Error>());
        assert!(live.terminal.lock().unwrap().conversation.stopped());
        assert_eq!(members.committed.len(), 1);
        assert_eq!(members.pending.len(), 2);
        let count = || {
            store
                .lock()
                .unwrap()
                .query_row("SELECT count(*) FROM chat_members", [], |r| {
                    r.get::<_, i64>(0)
                })
        };
        assert_eq!(count()?, 1);
        assert!(members.hold_interrupted(&store, "c", "c", 42).is_err());
        let held = projection(&*store.lock()?, Some(Ok(())))?;
        assert_eq!(held["rows"][0]["reason"], LOST);
        assert_eq!(held["rows"][0]["state"], "held");
        store.lock()?.execute_batch("DROP TRIGGER refuse_member")?;
        members.hold_interrupted(&store, "c", "c", 42)?;
        assert_eq!(count()?, 3);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn chat_startup_sends_nothing_after_close_commits_or_the_child_is_reaped() -> Result<()> {
        use crate::chat::{launch, protocol::Conversation, sessions::send_initialize};
        use std::io::Read as _;

        let store = Store::open(Path::new(":memory:"))?;
        let (_, request) = Conversation::new(Uuid::new_v4(), Default::default());
        let deliver = |withdraw: &dyn Fn(&mut Connection, &Live) -> Result<()>| {
            store.lock()?.execute("DELETE FROM chats", [])?;
            let (mut live, mut members) = fixture(&store)?;
            let owned = Arc::get_mut(&mut live).expect("the fixture is not shared yet");
            let _child = foreground_child(owned, inert_command())?;
            store
                .lock()?
                .execute("UPDATE chats SET state='opening' WHERE id='c'", [])?;
            let mut owner = Observer::new(&store, "c", &live, &mut members)?;
            let (mut reader, writer) = test_pipe()?;
            launch::nonblocking(&writer)?;
            let sent = std::thread::scope(|scope| -> Result<bool> {
                // Startup reaches its final checks only once this guard is released.
                let mut db = store.lock()?;
                let startup = scope.spawn(|| {
                    send_initialize("c", &live, &writer, &request, &mut owner, None).is_ok()
                });
                withdraw(&mut db, &live)?;
                drop(db);
                Ok(startup.join().unwrap())
            })?;
            drop(writer);
            let mut written = String::new();
            reader.read_to_string(&mut written)?;
            anyhow::Ok((sent, written))
        };

        let refused = (false, String::new());
        let closed = deliver(&|db, live| close_active(db, "c", live, "Stopping."))?;
        assert_eq!(closed, refused);
        // The process is still alive, so only the recorded exit can refuse here.
        assert_eq!(deliver(&|_, live| live.close.record_exit())?, refused);
        assert_eq!(deliver(&|_, _| Ok(()))?, (true, request.clone()));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn chat_resize_finishes_before_an_automatic_close_or_is_refused() -> Result<()> {
        use std::os::fd::AsRawFd;

        let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
        let (mut live, mut members) = fixture(&app.store)?;
        let owned = Arc::get_mut(&mut live).expect("the fixture is not shared yet");
        let child = foreground_child(owned, inert_command())?;
        let mut owner = Observer::new(&app.store, "c", &live, &mut members)?;
        let size = || -> Result<(u16, u16)> {
            let mut size = std::mem::MaybeUninit::<libc::winsize>::zeroed();
            let read = unsafe {
                libc::ioctl(
                    live.master.as_raw_fd(),
                    libc::TIOCGWINSZ as _,
                    size.as_mut_ptr(),
                )
            };
            ensure!(read == 0, "Cannot read the test terminal size.");
            let size = unsafe { size.assume_init() };
            Ok((size.ws_row, size.ws_col))
        };
        let peer = PeerProcessIdentity::new(77, "peer".into()).unwrap();
        let read: Read = serde_json::from_value(json!({
            "chat_id":"c","epoch":"c","cursor":0,"mode":"live"
        }))?;
        let binding = Uuid::new_v4();
        {
            let mut screen = live.terminal.lock().unwrap();
            screen.observe(SystemTime::now());
            let end = screen.present(&peer, &read)?["next"].clone();
            let attach = Terminal::parse(json!({"kind":"attach","chat_id":"c","epoch":"c",
                "binding":binding,"sequence":0,"expected_attachment_revision":0,
                "expected_output":end}))?;
            screen.attach(&peer, &attach, 0)?;
        }
        app.store
            .lock()?
            .execute("UPDATE chats SET attachment_revision=1 WHERE id='c'", [])?;
        let resize = |sequence, rows| {
            Terminal::parse(json!({"kind":"resize","chat_id":"c","epoch":"c",
                "binding":binding,"sequence":sequence,"columns":90,"rows":rows}))
        };

        let first = resize(1, 24)?;
        assert_ne!(size()?, (24, 90));
        std::thread::scope(|scope| -> Result<()> {
            let (screen, db) = live.input_guards(&app.store)?;
            let closing = scope.spawn(|| -> Result<(u16, u16)> {
                owner.close_active(None, "Chat protection changed.")?;
                size()
            });
            let revision = live.open_revision(&app, &db, &first)?;
            assert!(!closing.is_finished());
            assert!(live.close.lock()?.hangup.is_none());
            live.resize(&app, screen, db, &peer, &first, revision)?;
            assert_eq!(closing.join().unwrap()?, (24, 90));
            Ok(())
        })?;
        assert!(live.close.lock()?.hangup.is_some());

        let late = resize(2, 40)?;
        let (screen, db) = live.input_guards(&app.store)?;
        assert!(live.open_revision(&app, &db, &late).is_err());
        drop((screen, db));
        // Retirement refuses even a revision that was read before the Close.
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        let (screen, db) = live.input_guards(&app.store)?;
        assert!(live.resize(&app, screen, db, &peer, &late, 1).is_err());
        assert_eq!(size()?, (24, 90));
        drop(child);
        std::fs::remove_dir(&app.paths.socket_dir)?;
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_absence_expiring_during_admission_cannot_release() -> Result<()> {
        let root = std::env::temp_dir().join(format!("chat-{}", Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let path = root.join("state.sqlite");
        let store = Store::open(&path)?;
        let (live, mut members) = fixture(&store)?;
        let mut owner = Observer::new(&store, "c", &live, &mut members)?;
        close(&store, &live, 1, Instant::now())?;
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);

        let writer = Connection::open(&path)?;
        writer.execute_batch("BEGIN IMMEDIATE")?;
        let proof = ExitProof {
            reason: "exited",
            started: CaptureTime::now().earlier(Duration::from_millis(3500)),
        };
        assert!(proof.started.fresh());
        std::thread::scope(|scope| -> Result<()> {
            let delayed = scope.spawn(move || {
                while proof.started.fresh() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                writer.execute_batch("ROLLBACK")
            });
            assert!(!owner.sample(Tick::Closing, Some(proof), absent())?);
            delayed.join().unwrap()?;
            Ok(())
        })?;
        assert!(
            !owner.expired(Tick::Closing, Instant::now()),
            "only the scan may have expired"
        );
        assert!(owner.lost_since.is_some());
        assert!(store.lock()?.query_row(
            "SELECT state='closing' AND version=2 FROM chats WHERE id='c'",
            [],
            |row| row.get::<_, bool>(0),
        )?);

        // The recovery scan restores continuity. Only the next one can release.
        assert!(!owner.sample(Tick::Closing, None, absent())?);
        assert!(owner.lost_since.is_none());
        assert!(crate::chat::require_closed(&*store.lock()?).is_err());
        assert!(owner.sample(Tick::Closing, exited(), absent())?);
        crate::chat::require_closed(&*store.lock()?)?;
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn chat_inventory_failure_stranded_scanner_cannot_delay_the_lost_hold() -> Result<()> {
        let until = |ready: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "the scanner was not collected");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let store = Store::open(Path::new(":memory:"))?;
        let (mut live, mut members) = fixture(&store)?;
        let mut child = InertChild(std::process::Command::new("/bin/sleep").arg("30").spawn()?);
        let pid = child.0.id();
        Arc::get_mut(&mut live)
            .expect("the fixture is not shared yet")
            .anchor
            .pid = pid;
        let runtime = Runtime::default();
        let sampler = runtime
            .sampler
            .get_or_init(|| Box::new(Sampler::new(BOOT.into(), |_| Ok(None))));
        sampler.postpone_scans_for_tests();

        let scanner = std::thread::scope(|scope| -> Result<_> {
            let mut owner = Observer::new(&store, "c", &live, &mut members)?;
            let mut reader = owner.subscribe(&runtime)?;
            let stop = StopSupervision(&live.close);
            let supervisor = scope.spawn(|| supervise_child(&live, &mut child.0));
            let scanner = sampler.strand_scanner_for_tests()?;
            assert!(owner.consume(&mut reader, Tick::Open).is_err());
            drop(reader);
            drop(stop);
            supervisor.join().unwrap()?;
            Ok(scanner)
        })?;
        assert!(
            child.0.try_wait()?.is_none(),
            "the child must be handed back"
        );
        members.hold_interrupted(&store, "c", "c", pid)?;
        let held = projection(&*store.lock()?, Some(Ok(())))?;
        assert_eq!(held["rows"][0]["state"], "held");
        assert_eq!(held["rows"][0]["reason"], LOST);
        assert!(
            sampler.scanner_pending_for_tests(),
            "neither the drop nor the hold may wait for the scanner"
        );

        drop(scanner);
        until(&|| !sampler.scanner_pending_for_tests());
        assert_eq!(projection(&*store.lock()?, Some(Ok(())))?, held);
        assert!(crate::chat::require_closed(&*store.lock()?).is_err());
        until(&|| sampler.quiet());
        Ok(())
    }
}
