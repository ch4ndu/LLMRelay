use super::{extend_members, Close, Live, Members, LOST, STOPPED, WAIT};
use crate::{store::Store, supervisor::ProcessInfo};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, MutexGuard, TryLockError,
    },
    time::{Duration, Instant, SystemTime},
};

const GRACE: Duration = Duration::from_secs(5);
const CLOSE_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tick {
    Busy,
    Opening,
    Open,
    HangUp,
    Closing,
    Held,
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
}

fn try_db(store: &Store) -> Result<Option<MutexGuard<'_, Connection>>> {
    match store.connection.try_lock() {
        Ok(db) => Ok(Some(db)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Poisoned(_)) => anyhow::bail!("Chat storage is unavailable."),
    }
}

// Only these conditional updates can be deferred. A failed member transaction
// must instead hand its pending identities to interrupted shutdown.
fn conditional_update(result: rusqlite::Result<usize>) -> Result<Option<usize>> {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    match result {
        Ok(count) => Ok(Some(count)),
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
        })
    }

    fn state(&self, db: &Connection) -> Result<(Tick, i64)> {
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
        let pending = self
            .live
            .close
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!(STOPPED))?
            .take();
        let Some(close) = pending else {
            return Ok(false);
        };
        self.closing = Some(close);
        self.monitored.store(false, Ordering::Release);
        self.live
            .terminal
            .lock()
            .map_err(|_| anyhow::anyhow!(STOPPED))?
            .retire();
        Ok(true)
    }

    // Startup and output capture can also be waiting for the store when
    // Close commits. Keep the pending write, but handle hangup first.
    pub(super) fn worker_db(
        &mut self,
        child: &mut std::process::Child,
    ) -> Result<MutexGuard<'a, Connection>> {
        loop {
            if self.begin_close()? {
                super::hang_up(self.live, child)?;
            }
            if let Some(db) = try_db(self.store)? {
                return Ok(db);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(super) fn publish(&mut self, db: &mut Connection) -> Result<()> {
        self.members.commit(db, self.id, self.live.anchor.pid)?;
        if self.revision_pending {
            if let Some(changed) = conditional_update(db.execute(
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
        let Some(mut db) = try_db(self.store)? else {
            return Ok(Tick::Busy);
        };
        // Close may have committed between the slot check and try_db.
        if self.live.close.is_pending()? {
            return Ok(Tick::Busy);
        }
        let (mut state, version) = self.state(&db)?;
        if self.expired(state, now) {
            if state == Tick::Closing {
                let Some(changed) = conditional_update(db.execute(
                    "UPDATE chats SET state='held',reason=?3,version=version+1,
                     attachment_revision=attachment_revision+1
                     WHERE id=?1 AND epoch=?2 AND state='closing' AND version=?4",
                    params![self.id, self.live.epoch, WAIT, version],
                ))?
                else {
                    return Ok(Tick::Busy);
                };
                if changed == 0 {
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
        if self.expired(state, Instant::now()) {
            return Ok(Tick::Busy);
        }
        Ok(state)
    }

    fn interrupt_if_active(&self, db: &Connection) -> Result<Tick> {
        // A Close committed at the grace boundary owns a separate deadline.
        let Some(changed) = conditional_update(db.execute(
            "UPDATE chats SET state='held',reason=?3,version=version+1,
             attachment_revision=attachment_revision+1,gaps=gaps+1
             WHERE id=?1 AND epoch=?2 AND state IN ('opening','open')",
            params![self.id, self.live.epoch, LOST],
        ))?
        else {
            return Ok(Tick::Busy);
        };
        ensure!(changed == 0, LOST);
        Ok(self.state(db)?.0)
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

    // Only a durable release lets the PTY owner finish. An absence proof is
    // local to this call, including when the final write needs another try.
    pub(super) fn sample(
        &mut self,
        state: Tick,
        exit_before_scan: Option<&str>,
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

    fn apply_inventory(
        &mut self,
        state: Tick,
        exit_before_scan: Option<&str>,
        inventory: &[ProcessInfo],
    ) -> Result<bool> {
        let live = self.live;
        let observed_at = SystemTime::now();
        let anchor = &live.anchor;
        extend_members(self.members, inventory, anchor.process_group_id)?;
        if self.revision_pending || !self.members.pending.is_empty() || exit_before_scan.is_some() {
            let Some(mut db) = try_db(self.store)? else {
                self.lose(Instant::now());
                return Ok(false);
            };
            if let Err(error) = self.publish(&mut db) {
                self.lose(Instant::now());
                drop(db);
                live.terminal
                    .lock()
                    .map_err(|_| anyhow::anyhow!(STOPPED))?
                    .retire();
                return Err(error);
            }
            if self.revision_pending || self.state(&db)?.0 != state {
                return Ok(false);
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
        if let (Tick::Closing, Some(reason)) = (state, exit_before_scan) {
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
                return self.finish_close(reason);
            }
        }
        Ok(false)
    }

    fn finish_close(&self, reason: &str) -> Result<bool> {
        let Some(close) = self.closing else {
            return Ok(false);
        };
        let Some(mut db) = try_db(self.store)? else {
            return Ok(false);
        };
        // Writer admission can consume the remaining Close interval. Never
        // carry the proof past this attempt or into a different Close.
        let write = (|| -> rusqlite::Result<bool> {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if self.expired(Tick::Closing, Instant::now()) {
                return Ok(false);
            }
            let changed = tx.execute(
                "UPDATE chats SET state='closed',reason=?4,version=version+1,
                 attachment_revision=attachment_revision+1
                 WHERE id=?1 AND epoch=?2 AND state='closing' AND version=?3",
                params![self.id, self.live.epoch, close.version, reason],
            )?;
            if changed != 1 || self.expired(Tick::Closing, Instant::now()) {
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
            protection::{Launch, SessionMode},
            protocol::{Command, Read, Target, Terminal},
            sessions::{accept_close, close_active, drain_active, Worker},
            store::{close_receipt, command, projection, update},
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
            },
            epoch: "c".into(),
            close: Default::default(),
            anchor,
            birth: "fixture".into(),
            master: test_pipe()?.0,
            terminal: ready_screen()?.into(),
        };
        Ok((Arc::new(live), members))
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
        assert!(!owner.sample(Tick::Closing, Some("exited"), healthy())?);
        assert!(!owner.sample(Tick::Closing, Some("exited"), malformed())?);
        assert!(owner.sample(Tick::Closing, Some("exited"), absent())?);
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
        assert!(!owner.sample(Tick::Closing, Some("exited"), absent())?);
        assert_eq!(owner.tick(now)?, Tick::Held);
        owner.sample(Tick::Held, Some("exited"), malformed())?;
        assert_eq!(owner.tick(now + GRACE + CLOSE_WAIT)?, Tick::Held);
        assert!(!owner.sample(Tick::Held, Some("exited"), absent())?);
        close(&store, &live, 3, Instant::now())?;
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        assert!(owner.sample(Tick::Closing, Some("exited"), absent())?);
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
        assert!(!owner.sample(Tick::Closing, Some("exited"), absent())?);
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
        assert_eq!(owner.tick(Instant::now())?, Tick::HangUp);
        drop(busy);
        drain_active(&store, &workers)?;
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        store.lock()?.execute_batch(
            "CREATE TRIGGER refuse_close BEFORE UPDATE OF state ON chats WHEN NEW.state='closed'
             BEGIN SELECT RAISE(ABORT,'close write failed'); END;",
        )?;
        assert!(!owner.sample(Tick::Closing, Some("exited"), absent())?);
        assert!(crate::chat::require_closed(&*store.lock()?).is_err());
        assert_eq!(owner.tick(Instant::now())?, Tick::Closing);
        store.lock()?.execute_batch("DROP TRIGGER refuse_close")?;
        assert!(!owner.sample(Tick::Closing, Some("exited"), healthy())?);
        assert!(owner.sample(Tick::Closing, Some("exited"), absent())?);
        drop(store);
        let reopened = Store::open(&root.join("state.sqlite"))?;
        crate::chat::require_closed(&*reopened.lock()?)?;
        drop(reopened);
        std::fs::remove_dir_all(root)?;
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
}
