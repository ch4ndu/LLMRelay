use super::{
    launch,
    protection::Launch,
    protocol::{Action, Mode, Read, Terminal},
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
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

const TAIL: usize = 1024 * 1024;
pub(super) const KEYBOARD_UNVERIFIED: &str = "Viewing only. AgentPane can’t verify the current Claude conversation and account for this terminal. You can still resize or close it.";

#[derive(Default)]
pub(crate) struct Runtime {
    pub(crate) conversations: Mutex<super::mobile::Conversations>,
    pub(crate) admission: Mutex<()>,
    pub(super) pending_commands: Mutex<HashSet<uuid::Uuid>>,
    pub(super) live: Mutex<HashMap<String, Arc<Live>>>,
    pub(super) workers: Mutex<HashMap<String, std::thread::JoinHandle<()>>>,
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
    pub anchor: ProcessGenerationAnchor,
    pub birth: String,
    pub master: File,
    pub terminal: Mutex<Screen>,
}

impl Live {
    pub fn foreground(&self) -> bool {
        unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) == self.anchor.process_group_id }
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
}

struct Owner {
    peer: PeerProcessIdentity,
    binding: String,
    sequence: i64,
    revision: i64,
    reviewed_output: Option<i64>,
}

#[derive(Default)]
pub(super) struct Screen {
    tail: VecDeque<u8>,
    end: i64,
    owner: Option<Owner>,
    used: HashSet<String>,
    observed: Option<SystemTime>,
    presented: Option<(PeerProcessIdentity, i64)>,
}

impl Screen {
    pub fn observe(&mut self) -> bool {
        let lost = self.observed.is_some() && !self.fresh();
        if lost {
            self.invalidate();
        }
        self.observed = Some(SystemTime::now());
        lost
    }
    fn fresh(&self) -> bool {
        self.observed
            .is_some_and(|at| at.elapsed().is_ok_and(|age| age < Duration::from_secs(4)))
    }
    pub fn invalidate(&mut self) {
        self.owner = None;
    }
    fn detach_peer(&mut self, peer: &PeerProcessIdentity) -> bool {
        let owned = self.owner.as_ref().is_some_and(|owner| owner.peer == *peer);
        if owned {
            self.invalidate();
        }
        owned
    }
    pub fn output(&mut self, data: &[u8]) {
        if let Some(owner) = self.owner.as_mut() {
            owner.reviewed_output = None;
        }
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
        let from = request.cursor.max(first);
        let data = self
            .tail
            .iter()
            .skip((from - first) as usize)
            .take(recording::FRAME)
            .copied()
            .collect::<Vec<_>>();
        Ok(recording::page(
            request,
            &data,
            from + data.len() as i64,
            self.end,
            request.cursor < first,
        ))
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
            self.presented = None;
        } else {
            self.presented = Some((
                peer.clone(),
                page["next"].as_i64().context("Missing live cursor")?,
            ));
        }
        Ok(page)
    }
    pub(super) fn attach(
        &mut self,
        peer: &PeerProcessIdentity,
        request: &Terminal,
        revision: i64,
    ) -> Result<()> {
        ensure!(
            request.sequence == 0
                && request.expected_attachment_revision == Some(revision)
                && self.end > 0
                && request.expected_output == Some(self.end)
                && self
                    .presented
                    .as_ref()
                    .is_some_and(|(reader, next)| reader == peer && *next == self.end)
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
            reviewed_output: request.expected_output,
        });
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
            && (owner.reviewed_output != Some(self.end)
                || request.expected_output != Some(self.end))
        {
            self.invalidate();
            anyhow::bail!("The terminal changed. Review the current output and attach again.");
        }
        if matches!(request.kind, Action::Resize | Action::Input) {
            owner.reviewed_output = None;
        }
        owner.sequence = request.sequence;
        Ok(())
    }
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
    let identity = match request.kind {
        Action::Detach => Ok(()),
        Action::Attach => handle
            .plan
            .revalidate(app)
            .and_then(|_| handle.current_process()),
        Action::Input | Action::Resize => handle.plan.check_input(app),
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
    let mut screen = handle
        .terminal
        .lock()
        .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?;
    if !screen.fresh() || (!matches!(request.kind, Action::Detach) && !handle.foreground()) {
        screen.invalidate();
        anyhow::bail!("The foreground terminal changed. Review the session and attach again.");
    }
    if matches!(request.kind, Action::Attach | Action::Input) && handle.output_pending() {
        screen.detach_peer(peer);
        anyhow::bail!("New terminal output is pending. Review it before attaching again.");
    }
    let db = app.store.lock()?;
    let revision: i64 = db
        .query_row(
            "SELECT attachment_revision FROM chats WHERE id=?1 AND epoch=?2 AND state='open'",
            params![request.chat_id, request.epoch],
            |r| r.get(0),
        )
        .context("The chat is no longer open.")?;
    ensure!(
        app.dispatch_enabled() && !app.is_draining() && !crate::workflow::start::restore_held(&db)?,
        "Chat input is paused."
    );
    let kind = match request.kind {
        Action::Attach => {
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
            // A lost detach on selection change must not leave an input owner behind.
            let others = app
                .chats
                .live
                .lock()
                .map_err(|_| anyhow::anyhow!("Chat inventory unavailable."))?
                .iter()
                .filter(|(id, _)| *id != &request.chat_id)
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
            "attach"
        }
        action => {
            ensure!(
                request.expected_attachment_revision.is_none(),
                "Unexpected attachment revision."
            );
            screen.advance(peer, &request, revision)?;
            drop(db);
            if !matches!(action, Action::Detach)
                && (!handle.foreground()
                    || handle.current_process().is_err()
                    || !app.dispatch_enabled()
                    || app.is_draining())
            {
                screen.invalidate();
                anyhow::bail!("Claude or the foreground terminal changed. No input was sent.");
            }
            match action {
                Action::Input => {
                    // A launch UUID and a separate CLI sign-in query do not attest the foreground conversation.
                    screen.invalidate();
                    anyhow::bail!(KEYBOARD_UNVERIFIED)
                }
                Action::Resize => {
                    ensure!(request.data.is_none(), "Unexpected input.");
                    launch::resize(
                        &handle.master,
                        request.rows.context("Missing rows.")?,
                        request.columns.context("Missing columns.")?,
                    )?;
                    "resize"
                }
                Action::Detach => {
                    ensure!(
                        request.data.is_none()
                            && request.rows.is_none()
                            && request.columns.is_none(),
                        "Unexpected detach fields."
                    );
                    screen.invalidate();
                    "detach"
                }
                Action::Attach => anyhow::bail!("Invalid attachment."),
            }
        }
    };
    Ok(
        json!({"kind":kind,"chat_id":request.chat_id,"epoch":request.epoch,
        "binding":request.binding,"sequence":request.sequence}),
    )
}
