use super::{
    launch,
    native_terminal::{Foreground, Keyboard},
    protection::Launch,
    protocol::{Action, Conversation, Mode, Read, Terminal, STOPPED},
    recording,
};
use crate::{
    domain::{PeerProcessIdentity, ProcessGenerationAnchor},
    operations::Application,
    supervisor,
};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    os::fd::AsRawFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, TryLockError,
    },
    time::{Duration, SystemTime},
};

const TAIL: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Runtime {
    pub(crate) conversations: Mutex<super::mobile::Conversations>,
    pub(crate) admission: Mutex<()>,
    pub(super) pending_commands: Mutex<HashSet<uuid::Uuid>>,
    pub(super) live: Mutex<HashMap<String, Arc<Live>>>,
    pub(super) workers: Mutex<HashMap<String, super::sessions::Worker>>,
    pub(super) sampler: OnceLock<Box<supervisor::chat_observation::Sampler>>,
    snapshots: Mutex<HashMap<(u32, String, String), RecordingCursor>>,
}

struct RecordingCursor {
    revision: i64,
    version: i64,
    end: i64,
    gaps: i64,
    next: i64,
}

pub(super) struct Live {
    pub plan: Launch,
    pub epoch: String,
    pub close: Arc<super::sessions::CloseSignal>,
    pub wakes: supervisor::chat_observation::Receiver,
    pub anchor: ProcessGenerationAnchor,
    pub birth: String,
    pub master: File,
    pub terminal: Mutex<Screen>,
}

impl Live {
    // Keep the screen-before-store order, but leave the screen available to
    // the PTY owner while another operation holds the store.
    pub(super) fn input_guards<'a>(
        &'a self,
        store: &'a crate::store::Store,
    ) -> Result<(MutexGuard<'a, Screen>, MutexGuard<'a, rusqlite::Connection>)> {
        loop {
            let screen = self.terminal.lock().map_err(|_| anyhow::anyhow!(STOPPED))?;
            match store.connection.try_lock() {
                Ok(db) => return Ok((screen, db)),
                Err(TryLockError::Poisoned(_)) => anyhow::bail!(STOPPED),
                Err(TryLockError::WouldBlock) => {
                    drop(screen);
                    drop(store.lock()?);
                }
            }
        }
    }

    pub(super) fn foreground_group(&self) -> i32 {
        unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) }
    }

    // A native terminal can have another job in front. Its keyboard checks that job.
    pub fn foreground(&self) -> bool {
        let group = self.foreground_group();
        if self.plan.native.is_some() {
            group > 0
        } else {
            group == self.anchor.process_group_id
        }
    }
    fn output_pending(&self) -> bool {
        let mut fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut fd, 1, 0) != 0 }
    }
    pub fn current_process(&self) -> Result<()> {
        let pid = self.anchor.pid;
        ensure!(
            supervisor::paired_generation_start(pid)? == self.birth
                && supervisor::process_executable_path(pid)? == self.plan.image.canonical_path
                && unsafe { libc::getpgid(pid as i32) } == self.anchor.process_group_id,
            "The protected terminal changed. Close this chat."
        );
        Ok(())
    }

    pub(super) fn open_revision(
        &self,
        app: &Application,
        db: &rusqlite::Connection,
        request: &Terminal,
    ) -> Result<i64> {
        ensure!(
            app.dispatch_enabled()
                && !app.is_draining()
                && !crate::workflow::start::restore_held(db)?,
            "Chat input is paused."
        );
        // A native key relies on the lease triggers instead of this wider query.
        if matches!(request.kind, Action::Attach | Action::Message) {
            self.plan.check_lease(db, &request.chat_id)?;
        }
        db.query_row(
            "SELECT attachment_revision FROM chats WHERE id=?1 AND epoch=?2 AND state='open' AND keyboard_requested=1",
            params![request.chat_id, request.epoch],
            |r| r.get(0),
        )
        .context("The chat is no longer open.")
    }

    // Owns the Store guard so that no Close can commit, and so signal,
    // between these checks and the ioctl.
    pub(super) fn resize(
        &self,
        app: &Application,
        mut screen: MutexGuard<'_, Screen>,
        _db: MutexGuard<'_, rusqlite::Connection>,
        peer: &PeerProcessIdentity,
        request: &Terminal,
        revision: i64,
    ) -> Result<()> {
        ensure!(
            request.expected_attachment_revision.is_none(),
            "Unexpected attachment revision."
        );
        screen.advance(peer, request, revision)?;
        if !self.foreground()
            || self.current_process().is_err()
            || !app.dispatch_enabled()
            || app.is_draining()
        {
            screen.invalidate();
            ensure!(
                self.plan.native.is_none(),
                "The terminal changed. Take the keyboard again."
            );
            anyhow::bail!("Claude or the foreground terminal changed. No input was sent.");
        }
        ensure!(request.data.is_none(), "Unexpected input.");
        launch::resize(
            &self.master,
            request.rows.context("Missing rows.")?,
            request.columns.context("Missing columns.")?,
        )
    }
}

struct Owner {
    peer: PeerProcessIdentity,
    binding: String,
    sequence: i64,
    revision: i64,
}

#[derive(Clone, Copy)]
enum Observation {
    Direct(SystemTime),
    Shared(supervisor::chat_observation::Time),
}

#[derive(Default)]
pub(super) struct Screen {
    pub(super) conversation: Conversation,
    pub(super) input: Option<Arc<std::process::ChildStdin>>,
    // Present only for a native terminal, which has no message stream.
    pub(super) keyboard: Option<Keyboard>,
    tail: VecDeque<u8>,
    end: i64,
    owner: Option<Owner>,
    used: HashSet<String>,
    observed: Option<Observation>,
    pub(super) monitored: Arc<AtomicBool>,
    presented: Option<(PeerProcessIdentity, i64)>,
}

impl Screen {
    pub(super) fn new(native: bool) -> Self {
        Self {
            keyboard: native.then(Keyboard::default),
            ..Self::default()
        }
    }
    pub(super) fn observe(&mut self, at: SystemTime) {
        self.record_observation(Observation::Direct(at));
    }
    pub(super) fn observe_shared(&mut self, at: supervisor::chat_observation::Time) {
        self.record_observation(Observation::Shared(at));
    }
    fn record_observation(&mut self, at: Observation) {
        if !self.monitored.load(Ordering::Acquire) {
            self.invalidate();
        }
        self.observed = Some(at);
        self.monitored.store(true, Ordering::Release);
    }
    pub(super) fn lose_observation(&mut self) {
        self.monitored.store(false, Ordering::Release);
        self.observed = None;
        self.invalidate();
    }
    pub(super) fn observation_expired(&self) -> bool {
        self.observed.is_some() && !self.fresh()
    }
    pub(super) fn fresh(&self) -> bool {
        self.observed.is_some_and(|observation| match observation {
            Observation::Direct(at) => at.elapsed().is_ok_and(|age| age < Duration::from_secs(4)),
            Observation::Shared(at) => at.fresh(),
        }) && self.monitored.load(Ordering::Acquire)
    }
    pub fn invalidate(&mut self) {
        self.owner = None;
    }
    pub(super) fn retire(&mut self) {
        self.lose_observation();
        self.input = None;
        self.conversation.stop();
        if let Some(keyboard) = &mut self.keyboard {
            keyboard.ended = true;
        }
    }
    pub(super) fn stopped(&self) -> bool {
        self.keyboard
            .as_ref()
            .map_or_else(|| self.conversation.stopped(), |keyboard| keyboard.ended)
    }
    // A limited chat may end cleanly only between replies.
    pub(super) fn can_end(&self) -> bool {
        self.keyboard.is_some() || self.conversation.ready()
    }
    pub(super) fn observe_job(&mut self, live: &Live, foreground: &Foreground) {
        if self
            .keyboard
            .as_mut()
            .is_some_and(|keyboard| keyboard.observe(live, foreground))
        {
            self.invalidate();
        }
    }
    pub(super) fn check_job(&mut self, live: &Live) {
        if self
            .keyboard
            .as_mut()
            .is_some_and(|keyboard| keyboard.check(live))
        {
            self.invalidate();
        }
    }
    pub(super) fn owns(
        &self,
        peer: &PeerProcessIdentity,
        request: &Terminal,
        revision: i64,
    ) -> bool {
        self.owner.as_ref().is_some_and(|owner| {
            owner.peer == *peer && owner.revision == revision && owner.binding == request.binding
        })
    }
    pub(super) fn release(&mut self, peer: &PeerProcessIdentity, binding: &str) {
        if self
            .owner
            .as_ref()
            .is_some_and(|owner| owner.peer == *peer && owner.binding == binding)
        {
            self.invalidate();
        }
    }
    fn detach_peer(&mut self, peer: &PeerProcessIdentity) -> bool {
        let owned = self.owner.as_ref().is_some_and(|owner| owner.peer == *peer);
        if owned {
            self.invalidate();
        }
        owned
    }
    pub(super) fn receive(&mut self, bytes: &[u8]) -> Result<Option<String>> {
        if self.keyboard.is_some() {
            self.output(bytes);
            return Ok(None);
        }
        // Publish readiness and the corresponding output under the same screen lock.
        let display = self.conversation.receive(bytes)?;
        if let Some(text) = &display {
            self.output(text.as_bytes());
        }
        Ok(display)
    }
    pub fn output(&mut self, data: &[u8]) {
        self.end += data.len() as i64;
        self.tail.extend(data);
        let excess = self.tail.len().saturating_sub(TAIL);
        self.tail.drain(..excess);
    }
    pub(super) fn live(&self, request: &Read) -> Result<Value> {
        ensure!(
            (0..=self.end).contains(&request.cursor),
            "Refresh the terminal cursor."
        );
        let first = self.end - self.tail.len() as i64;
        let mut from = request.cursor.max(first);
        if request.cursor < first {
            // Only a gap loses the leading bytes of a scalar split across pages.
            from += self.tail.iter().take_while(|&&b| b & 0xc0 == 0x80).count() as i64;
        }
        let data = self
            .tail
            .iter()
            .skip((from - first) as usize)
            .take(recording::FRAME)
            .copied()
            .collect::<Vec<_>>();
        let mut page = recording::page(
            request,
            &data,
            from + data.len() as i64,
            self.end,
            request.cursor < first,
        );
        if let Some(keyboard) = &self.keyboard {
            page["job"] = keyboard.revision().into();
            page["input_ready"] = (keyboard.ready() && self.fresh()).into();
        } else {
            page["turn_pending"] = Value::Bool(self.conversation.turn_pending());
        }
        Ok(page)
    }
    pub(super) fn present(&mut self, peer: &PeerProcessIdentity, request: &Read) -> Result<Value> {
        let page = self.live(request)?;
        let continuous = request.cursor == 0
            || self
                .presented
                .as_ref()
                .is_some_and(|(reader, next)| reader == peer && *next == request.cursor);
        if !continuous || page["gap"] == true {
            self.detach_peer(peer);
        }
        // A fresh review can start at the retained tail after rotation.
        self.presented = if continuous && (page["gap"] == false || request.cursor == 0) {
            Some((
                peer.clone(),
                page["next"].as_i64().context("Missing live cursor")?,
            ))
        } else {
            None
        };
        Ok(page)
    }
    pub(super) fn attach(
        &mut self,
        peer: &PeerProcessIdentity,
        request: &Terminal,
        revision: i64,
    ) -> Result<()> {
        // A program can repaint without pause. Native input follows an unbroken
        // display of this job, while a limited chat needs settled output.
        let reviewed = match &self.keyboard {
            Some(keyboard) => {
                keyboard.ready()
                    && request.expected_job == Some(keyboard.revision())
                    && self.presented.as_ref().is_some_and(|(reader, next)| {
                        reader == peer && request.expected_output == Some(*next)
                    })
            }
            None => {
                request.expected_job.is_none()
                    && self.end > 0
                    && request.expected_output == Some(self.end)
                    && self
                        .presented
                        .as_ref()
                        .is_some_and(|(reader, next)| reader == peer && *next == self.end)
            }
        };
        ensure!(
            self.fresh()
                && request.sequence == 0
                && request.expected_attachment_revision == Some(revision)
                && reviewed
                && request.data.is_none()
                && request.rows.is_none()
                && request.columns.is_none()
                && self.used.len() < 8192
                && self.used.insert(request.binding.clone()),
            "Attachment changed. Refresh and explicitly attach again."
        );
        self.owner = Some(Owner {
            peer: peer.clone(),
            binding: request.binding.clone(),
            sequence: 0,
            revision: revision + 1,
        });
        if let Some(keyboard) = &mut self.keyboard {
            keyboard.writing = false;
        }
        Ok(())
    }
    pub(super) fn advance(
        &mut self,
        peer: &PeerProcessIdentity,
        request: &Terminal,
        revision: i64,
    ) -> Result<()> {
        if !self.fresh() {
            self.invalidate();
            anyhow::bail!("The terminal was interrupted. Attach again.");
        }
        let owner = self.owner.as_mut().context("Attach to this chat again.")?;
        ensure!(
            owner.peer == *peer && owner.binding == request.binding && owner.revision == revision,
            "This terminal belongs to a different attachment."
        );
        if owner.sequence.checked_add(1) != Some(request.sequence) {
            self.invalidate();
            anyhow::bail!("Terminal sequence changed. Attach again without replaying input.")
        }
        if matches!(request.kind, Action::Input)
            && !(self.keyboard.as_ref().is_some_and(|k| !k.writing)
                && self
                    .presented
                    .as_ref()
                    .is_some_and(|(reader, _)| reader == peer))
        {
            self.invalidate();
            anyhow::bail!("Terminal input was out of order. Take the keyboard again.");
        }
        if matches!(request.kind, Action::Message)
            && (self.end == 0
                || request.expected_output != Some(self.end)
                || !self
                    .presented
                    .as_ref()
                    .is_some_and(|(reader, next)| reader == peer && *next == self.end))
        {
            self.invalidate();
            anyhow::bail!("The terminal changed. Review the current output and attach again.");
        }
        owner.sequence = request.sequence;
        Ok(())
    }

    pub(super) fn message(
        &mut self,
        peer: &PeerProcessIdentity,
        request: &Terminal,
        revision: i64,
    ) -> Result<Vec<u8>> {
        ensure!(
            matches!(request.kind, Action::Message) && self.conversation.ready(),
            "Wait for the current reply. Do not resend an unconfirmed message."
        );
        self.advance(peer, request, revision)?;
        self.conversation
            .begin(request.data.as_deref().context("Missing message.")?)
    }

    pub(super) fn commit(
        &mut self,
        peer: &PeerProcessIdentity,
        request: &Terminal,
        revision: i64,
        pipe: &impl AsRawFd,
    ) -> Result<()> {
        let authorized = request.expected_output == Some(self.end)
            && self
                .presented
                .as_ref()
                .is_some_and(|(reader, next)| reader == peer && *next == self.end)
            && self.owner.as_ref().is_some_and(|owner| {
                owner.peer == *peer
                    && owner.revision == revision
                    && owner.binding == request.binding
                    && owner.sequence == request.sequence
            })
            && self.fresh();
        if !authorized {
            // A partial JSON body may already be in the pipe. Never finish it on reattach.
            self.retire();
            anyhow::bail!(STOPPED);
        }
        self.conversation.commit(pipe)
    }
}

pub(crate) fn apply_observation_status(runtime: &Runtime, chat: &mut Value) -> Result<()> {
    let Some(rows) = chat["rows"].as_array_mut() else {
        return Ok(());
    };
    for row in rows {
        if !matches!(row["state"].as_str(), Some("opening" | "open")) {
            continue;
        }
        let session = runtime
            .live
            .lock()
            .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
            .get(row["id"].as_str().unwrap_or_default())
            .filter(|live| row["epoch"] == live.epoch)
            .cloned();
        let Some(live) = session else {
            continue;
        };
        if !live.terminal.lock().is_ok_and(|screen| screen.fresh()) {
            let warning =
                "Process monitoring is unavailable. Input is paused until monitoring resumes.";
            row["keyboard_available"] = false.into();
            row["keyboard_reason"] = warning.into();
            if row["paused"] == false || live.plan.native.is_some() {
                let reason = row["reason"].as_str().unwrap_or_default();
                row["reason"] = format!("{reason} {warning}").into();
            }
        }
    }
    Ok(())
}

fn live(app: &Application, id: &str, epoch: &str) -> Result<Arc<Live>> {
    app.chats
        .live
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
        .get(id)
        .filter(|l| l.epoch == epoch)
        .cloned()
        .context("This terminal is no longer attached.")
}

pub(super) fn read(app: &Application, peer: &PeerProcessIdentity, request: Read) -> Result<Value> {
    ensure!(
        request.chat_id.len() <= 128 && request.epoch.len() <= 128,
        "Invalid chat."
    );
    if matches!(request.mode, Mode::Live) {
        let handle = live(app, &request.chat_id, &request.epoch)?;
        let mut terminal = handle
            .terminal
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?;
        return terminal.present(peer, &request);
    }
    let db = app.store.lock()?;
    ensure!(
        super::native::records_output(&db, &request.chat_id),
        "AgentPane does not record this terminal."
    );
    let (revision, version, end, gaps, paused, retained_end): (i64, i64, i64, i64, bool, i64) = db
        .query_row(
            "SELECT recording_revision,version,used_bytes+dropped_bytes,gaps,paused,
                    coalesce((SELECT offset+length(bytes) FROM chat_output WHERE chat_id=?1 ORDER BY offset DESC LIMIT 1),0)
             FROM chats WHERE id=?1 AND epoch=?2",
            params![request.chat_id, request.epoch],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .context("Recording unavailable.")?;
    let key = (
        peer.pid,
        peer.native_start_marker.clone(),
        request.epoch.clone(),
    );
    let mut snapshots = app
        .chats
        .snapshots
        .lock()
        .map_err(|_| anyhow::anyhow!("Recording unavailable."))?;
    if request.cursor != 0 {
        let prior = snapshots
            .get(&key)
            .context("Start reading the recording again.")?;
        // The retained frames stay fixed. A paused stream may add one trailing gap.
        let suffix = paused
            && end > prior.end
            && retained_end <= prior.end
            && gaps == prior.gaps + i64::from(retained_end == prior.end);
        ensure!(
            prior.next == request.cursor
                && revision == prior.revision
                && version == prior.version
                && ((end == prior.end && gaps == prior.gaps) || suffix),
            "Recording changed. Start the export again."
        );
    }
    let page = recording::saved(&db, &request, end)?;
    if page["more"] == true {
        if snapshots.len() >= 128 && !snapshots.contains_key(&key) {
            snapshots.clear();
        }
        snapshots.insert(
            key,
            RecordingCursor {
                revision,
                version,
                end,
                gaps,
                next: page["next"].as_i64().context("Missing cursor")?,
            },
        );
    } else {
        snapshots.remove(&key);
    }
    Ok(page)
}

pub(super) fn send(
    app: &Application,
    peer: &PeerProcessIdentity,
    request: Terminal,
) -> Result<Value> {
    let handle = live(app, &request.chat_id, &request.epoch)?;
    let binding = uuid::Uuid::parse_str(&request.binding).context("Invalid attachment.")?;
    ensure!(
        binding.to_string() == request.binding && binding.get_version_num() == 4,
        "Use a new attachment."
    );
    if handle.plan.native.is_some() {
        let kind = super::native_terminal::send(app, &handle, peer, &request)?;
        return Ok(reply(kind, &request));
    }
    let identity = match request.kind {
        Action::Input => anyhow::bail!("This chat accepts only complete messages."),
        Action::Detach => Ok(()),
        Action::Attach | Action::Message => handle
            .plan
            .revalidate(app)
            .and_then(|_| handle.current_process()),
        Action::Resize => handle.plan.check_input(app),
    };
    if let Err(error) = identity {
        handle
            .terminal
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?
            .invalidate();
        return Err(error);
    }
    let _intake = app
        .intake_lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat admission unavailable."))?;
    let (mut screen, db) = handle.input_guards(&app.store)?;
    if !screen.fresh() || (!matches!(request.kind, Action::Detach) && !handle.foreground()) {
        screen.invalidate();
        anyhow::bail!("The foreground terminal changed. Review the session and attach again.");
    }
    if matches!(request.kind, Action::Attach | Action::Message) && handle.output_pending() {
        screen.detach_peer(peer);
        anyhow::bail!("New terminal output is pending. Review it before attaching again.");
    }
    let revision = handle.open_revision(app, &db, &request)?;
    let kind = match request.kind {
        Action::Message => {
            let pipe = screen
                .input
                .clone()
                .context("This chat cannot receive messages.")?;
            let body = screen.message(peer, &request, revision)?;
            drop(db);
            drop(screen);
            drop(_intake);

            // The CLI cannot receive a complete JSON line until the final ownership check.
            let delivery = (|| -> Result<()> {
                launch::write_body(&*pipe, &body)?;
                handle.plan.revalidate(app)?;
                handle.current_process()?;
                ensure!(
                    supervisor::paired_generation_start(peer.pid)? == peer.native_start_marker,
                    STOPPED
                );
                let _intake = app
                    .intake_lock
                    .lock()
                    .map_err(|_| anyhow::anyhow!(STOPPED))?;
                let (mut screen, db) = handle.input_guards(&app.store)?;
                let revision = handle.open_revision(app, &db, &request)?;
                ensure!(handle.foreground() && !handle.output_pending(), STOPPED);
                screen.commit(peer, &request, revision, &*pipe)
            })();
            if delivery.is_err() {
                handle
                    .terminal
                    .lock()
                    .map_err(|_| anyhow::anyhow!(STOPPED))?
                    .retire();
                anyhow::bail!(STOPPED);
            }
            "message"
        }
        Action::Attach => {
            ensure!(!screen.conversation.stopped(), "This chat is stopping.");
            screen.attach(peer, &request, revision)?;
            let published = db.execute(
                "UPDATE chats SET attachment_revision=attachment_revision+1
                WHERE id=?1 AND epoch=?2 AND state='open' AND attachment_revision=?3",
                params![request.chat_id, request.epoch, revision],
            );
            if !matches!(published, Ok(1)) {
                screen.invalidate();
                anyhow::bail!("Attachment changed. Refresh and explicitly attach again.");
            }
            drop(db);
            drop(screen);
            release_others(app, peer, &request.chat_id)?;
            "attach"
        }
        Action::Input => anyhow::bail!("This chat accepts only complete messages."),
        Action::Resize => {
            handle.resize(app, screen, db, peer, &request, revision)?;
            "resize"
        }
        Action::Detach => {
            ensure!(
                request.expected_attachment_revision.is_none(),
                "Unexpected attachment revision."
            );
            screen.advance(peer, &request, revision)?;
            ensure!(
                request.data.is_none() && request.rows.is_none() && request.columns.is_none(),
                "Unexpected detach fields."
            );
            screen.invalidate();
            "detach"
        }
    };
    Ok(reply(kind, &request))
}

fn reply(kind: &str, request: &Terminal) -> Value {
    json!({"kind":kind,"chat_id":request.chat_id,"epoch":request.epoch,
        "binding":request.binding,"sequence":request.sequence})
}

// A lost detach on selection change must not leave an input owner behind.
pub(super) fn release_others(
    app: &Application,
    peer: &PeerProcessIdentity,
    chat: &str,
) -> Result<()> {
    let others = app
        .chats
        .live
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
        .iter()
        .filter(|(id, _)| *id != chat)
        .map(|(id, other)| (id.clone(), other.clone()))
        .collect::<Vec<_>>();
    for (id, other) in others {
        if other
            .terminal
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?
            .detach_peer(peer)
        {
            app.store.lock()?.execute(
                "UPDATE chats SET attachment_revision=attachment_revision+1 WHERE id=?1",
                [id],
            )?;
        }
    }
    Ok(())
}
