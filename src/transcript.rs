use crate::config::atomic_write;
use crate::domain::{AttachmentBinding, TranscriptFrame, TranscriptPage};
use anyhow::{bail, Context, Result};
use base64::Engine;
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

const MAX_TRANSCRIPT_BYTES: u64 = 10 * 1024 * 1024;
const RETAINED_TRANSCRIPT_BYTES: u64 = 6 * 1024 * 1024;

type SessionCoordinator = Arc<Mutex<SessionCoordination>>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileIdentity {
    fn of(metadata: fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn check(path: &Path, file: &File) -> Result<Self> {
        let current = fs::symlink_metadata(path)?;
        let open = Self::of(file.metadata()?);
        if !current.is_file() || Self::of(current) != open {
            bail!("transcript descriptor no longer matches its path")
        }
        Ok(open)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reader {
    Raw,
    Attachment,
    History,
    Watch,
}

#[derive(Clone)]
struct Checkpoint {
    sequence: u64,
    offset: u64,
    prefix: Option<WatchPrefix>,
    trailing_gap: bool,
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    generation: u64,
    lineage: u64,
    retention_origin: u64,
    epoch: String,
    sequence: u64,
    file: FileIdentity,
    unchanged_since_open: bool,
}

pub(crate) struct WriterIdentity {
    coordinator: Weak<Mutex<SessionCoordination>>,
    generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Retention {
    lineage: u64,
    origin: u64,
}

impl Retention {
    fn compacted_since(self, prior: Self, tip: u64, prior_tip: u64) -> bool {
        self.origin == prior.origin && self.lineage > prior.lineage && tip > prior_tip
    }
}

pub(crate) struct AttachmentStamp {
    writer: WriterIdentity,
    retention: Retention,
    pub(crate) tip: u64,
    pub(crate) unchanged_since_open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct IssuedLoss {
    after: u64,
    digest: [u8; 32],
}

impl IssuedLoss {
    fn on_page(mut after: u64, page: &Page) -> Result<Vec<Self>> {
        if page.last.is_none() {
            after = page.output.next_sequence;
        }
        let mut losses = Vec::new();
        for run in page.output.frames.chunk_by(|a, b| a.gap == b.gap) {
            if run[0].gap {
                // Bind the ordered stored records before gap-only replies normalize their epoch.
                let mut digest = Sha256::new();
                for gap in run {
                    digest.update(encoded_frame(gap)?);
                }
                losses.push(Self {
                    after,
                    digest: digest.finalize().into(),
                });
            } else {
                after = run[run.len() - 1].sequence;
            }
        }
        Ok(losses)
    }
}

// Connection-local replay evidence survives retirement. It never authorizes input.
pub(crate) struct AttachmentCursor {
    binding: AttachmentBinding,
    known_tip: u64,
    losses: Vec<IssuedLoss>,
    end: Option<(u64, u64)>,
    file: FileIdentity,
    writer: Weak<Mutex<TranscriptState>>,
    retention: Retention,
}

pub(crate) struct AttachmentRead<'a> {
    pub(crate) binding: &'a AttachmentBinding,
    pub(crate) completed: Option<u64>,
    pub(crate) cursor: &'a mut Option<AttachmentCursor>,
}

const INCOMPLETE_OUTPUT: &str =
    "Incomplete output cannot be verified. Reconnect and replay from the start.";

impl AttachmentRead<'_> {
    fn resume(&self, path: &Path, after: u64, limit: usize) -> Option<Selection> {
        let prior = self.cursor.as_ref()?;
        let (sequence, offset) = prior.end?;
        if prior.binding != *self.binding
            || sequence != after
            || self.completed.unwrap_or_default() > prior.known_tip
        {
            return None;
        }
        let cursor = Checkpoint {
            sequence: after,
            offset,
            prefix: None,
            trailing_gap: false,
        };
        read_suffix(
            path,
            &self.binding.transcript_epoch,
            after,
            prior.file,
            cursor,
            Reader::Attachment,
            limit,
        )
        .ok()
    }

    fn observe(
        &mut self,
        state: &SessionCoordination,
        tip: u64,
        after: u64,
        page: &Page,
        start: Option<u64>,
    ) -> Result<()> {
        let file = state
            .trusted
            .context("Terminal output changed. Reopen Watch and replay the output.")?;
        let output = &page.output;
        let trailing = output.frames.last().is_some_and(|frame| frame.gap);
        let retired = state.active_writer.strong_count() == 0;
        let mut known_tip = tip.max(self.completed.unwrap_or_default());
        let retention = Retention {
            lineage: state.lineage,
            origin: state.retention_origin,
        };
        let mut losses = IssuedLoss::on_page(after, page)?;
        let previous = self.cursor.take();
        if let Some(prior) = &previous {
            if prior.binding != *self.binding {
                bail!("Terminal attachment changed. Reopen Watch and replay the output.")
            }
            known_tip = known_tip.max(prior.known_tip);
            let same_writer = !retired && state.active_writer.ptr_eq(&prior.writer);
            let same =
                (retired && file == prior.file) || (same_writer && retention == prior.retention);
            let compacted =
                same_writer && retention.compacted_since(prior.retention, tip, prior.known_tip);
            let bounded = output.has_more && output.next_sequence > after;
            // Issuing a page does not prove it arrived. Only a later request
            // beyond the warning acknowledges it.
            for loss in prior.losses.iter().filter(|loss| after <= loss.after) {
                // Lookahead can trim a gap even when the retry reaches its exact cursor.
                if output.next_sequence <= loss.after && (same || (compacted && bounded)) {
                    if !losses.iter().any(|seen| seen.after == loss.after) {
                        losses.push(*loss);
                    }
                    continue;
                }
                if same {
                    continue;
                }
                let advanced = output.frames.iter().any(|frame| {
                    !frame.gap && frame.sequence > loss.after && !frame.data.is_empty()
                });
                if !advanced || (!compacted && !losses.contains(loss)) {
                    bail!(
                        "Terminal output changed after a gap. Reconnect and replay from the start."
                    )
                }
            }
        }

        // A persisted cursor is a lower bound, never permission to advance.
        // Lookahead can leave a valid page below the tip. Only a physical
        // trailing gap discloses missing output at the end of the epoch.
        let mut end = None;
        if !output.has_more && (self.completed.is_some() || retired) {
            if output.next_sequence != tip || (tip < known_tip && !trailing) {
                bail!(INCOMPLETE_OUTPUT)
            }
            if retired {
                let offset = if trailing {
                    page.last.map(|(_, offset)| offset).or(start)
                } else {
                    Some(file.len)
                };
                end = offset.map(|offset| (tip, offset));
            }
        }
        if losses.len() > MAX_PAGE_FRAMES {
            bail!(INCOMPLETE_OUTPUT)
        }
        *self.cursor = Some(AttachmentCursor {
            binding: previous.map_or_else(|| self.binding.clone(), |prior| prior.binding),
            known_tip,
            losses,
            end,
            file,
            writer: state.active_writer.clone(),
            retention,
        });
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Continuity {
    Current,
    Lost,
    Busy,
}

impl AttachmentStamp {
    fn new(coordinator: &SessionCoordinator, snapshot: &Snapshot) -> Self {
        Self {
            writer: WriterIdentity {
                coordinator: Arc::downgrade(coordinator),
                generation: snapshot.generation,
            },
            retention: Retention {
                lineage: snapshot.lineage,
                origin: snapshot.retention_origin,
            },
            tip: snapshot.sequence,
            unchanged_since_open: snapshot.unchanged_since_open,
        }
    }

    pub(crate) fn belongs_to(&self, writer: &WriterIdentity) -> bool {
        self.writer.coordinator.ptr_eq(&writer.coordinator)
            && self.writer.generation == writer.generation
    }

    pub(crate) fn same_writer(&self, previous: &Self) -> bool {
        self.belongs_to(&previous.writer)
    }

    pub(crate) fn continues(&self, previous: &Self) -> bool {
        self.same_writer(previous)
            && self.retention.lineage == previous.retention.lineage
            && self.tip >= previous.tip
    }

    // Only a new selection can cross retention. An input check always needs
    // the exact physical lineage of its last poll.
    pub(crate) fn compacted_since(&self, previous: &Self) -> bool {
        self.same_writer(previous)
            && self
                .retention
                .compacted_since(previous.retention, self.tip, previous.tip)
    }

    pub(crate) fn check(&self, epoch: &str, private: bool, wait: bool) -> Continuity {
        let Some(coordinator) = self.writer.coordinator.upgrade() else {
            return Continuity::Lost;
        };
        let mut state = match capture_lock(&coordinator, wait) {
            Ok(state) => state,
            Err(reason) => return reason,
        };
        match state.checked_snapshot(wait) {
            Ok(snapshot)
                if snapshot.epoch == epoch
                    && (!private || (snapshot.sequence == 0 && snapshot.unchanged_since_open))
                    && Self::new(&coordinator, &snapshot).continues(self) =>
            {
                Continuity::Current
            }
            Err(Continuity::Busy) => Continuity::Busy,
            _ => Continuity::Lost,
        }
    }
}

// Store may inspect an uncontended writer, but must roll back before waiting.
fn capture_lock<T>(
    lock: &Mutex<T>,
    wait: bool,
) -> Result<std::sync::MutexGuard<'_, T>, Continuity> {
    if wait {
        return lock.lock().map_err(|_| Continuity::Lost);
    }
    lock.try_lock().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => Continuity::Busy,
        std::sync::TryLockError::Poisoned(_) => Continuity::Lost,
    })
}

#[derive(Default, PartialEq, Eq)]
enum Tail {
    #[default]
    Unknown,
    Scanned,
    Appended,
}

#[derive(Default)]
struct SessionCoordination {
    writer_generation: u64,
    active_writer: Weak<Mutex<TranscriptState>>,
    lineage: u64,
    retention_origin: u64,
    trusted: Option<FileIdentity>,
    tail: Tail,
    // Each queue belongs to exactly one writer, epoch and file lineage.
    checkpoints: [VecDeque<Checkpoint>; 4],
}

impl SessionCoordination {
    fn invalidate(&mut self) {
        self.discard_file();
        self.retention_origin = self.lineage;
    }

    fn discard_file(&mut self) {
        self.trusted = None;
        self.tail = Tail::Unknown;
        self.lineage = self.lineage.wrapping_add(1);
        for queue in &mut self.checkpoints {
            queue.clear();
        }
    }

    fn snapshot(&mut self) -> Option<Snapshot> {
        self.checked_snapshot(true).ok()
    }

    fn checked_snapshot(&mut self, wait: bool) -> Result<Snapshot, Continuity> {
        if self.tail == Tail::Unknown {
            return Err(Continuity::Lost);
        }
        let trusted = self.trusted.ok_or(Continuity::Lost)?;
        let writer = self.active_writer.upgrade().ok_or(Continuity::Lost)?;
        let state = capture_lock(&writer, wait)?;
        if state.bytes_written != trusted.len || state.identity().ok() != Some(trusted) {
            self.invalidate();
            return Err(Continuity::Lost);
        }
        Ok(Snapshot {
            generation: self.writer_generation,
            lineage: self.lineage,
            retention_origin: self.retention_origin,
            epoch: state.epoch.clone(),
            sequence: state.sequence,
            file: trusted,
            unchanged_since_open: state.opened == trusted,
        })
    }

    fn checkpoint(&self, reader: Reader, after: u64, snapshot: &Snapshot) -> Option<Checkpoint> {
        if matches!(reader, Reader::Raw | Reader::Attachment)
            && self.tail == Tail::Appended
            && after == snapshot.sequence
        {
            return Some(Checkpoint {
                sequence: after,
                offset: snapshot.file.len,
                prefix: None,
                trailing_gap: false,
            });
        }
        self.checkpoints[reader as usize]
            .iter()
            .find(|cursor| {
                cursor.sequence == after && cursor.prefix.is_some() == (reader == Reader::Watch)
            })
            .cloned()
    }

    fn remember(&mut self, reader: Reader, checkpoint: Checkpoint) {
        const SLOTS_PER_READER: usize = 6;
        let queue = &mut self.checkpoints[reader as usize];
        queue.retain(|prior| prior.sequence != checkpoint.sequence);
        if queue.len() == SLOTS_PER_READER {
            queue.pop_front();
        }
        queue.push_back(checkpoint);
    }
}

static SESSION_COORDINATORS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<SessionCoordination>>>>> =
    OnceLock::new();

#[derive(Clone)]
pub struct TranscriptSink {
    inner: Arc<Mutex<TranscriptState>>,
    coordinator: SessionCoordinator,
    writer_generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscriptWatermark {
    pub epoch: String,
    pub sequence: u64,
}

struct TranscriptState {
    epoch: String,
    sequence: u64,
    bytes_written: u64,
    opened: FileIdentity,
    path: PathBuf,
    file: Option<File>,
}

impl TranscriptState {
    fn identity(&self) -> Result<FileIdentity> {
        let file = self.file.as_ref().context("transcript is closed")?;
        FileIdentity::check(&self.path, file)
    }

    fn rotate(&mut self, before: FileIdentity) -> Result<FileIdentity> {
        let retained = compacted_transcript(&self.path)?;
        // Keep the actual staged descriptor through publication. Reopening by
        // name cannot distinguish our rewrite from a same-length replacement.
        let parent = self.path.parent().context("missing transcript directory")?;
        let temp = parent.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&temp)?;
        let mut publish = || -> Result<FileIdentity> {
            file.write_all(&retained)?;
            file.sync_all()?;
            let staged = FileIdentity::check(&temp, &file)?;
            if self.identity()? != before || staged.len != retained.len() as u64 {
                bail!("transcript changed before rotation")
            }
            fs::rename(&temp, &self.path)?;
            Ok(staged)
        };
        let staged = publish().inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })?;
        File::open(parent)?.sync_all()?;
        let identity = FileIdentity::check(&self.path, &file)?;
        if identity.len != staged.len || identity.modified != staged.modified {
            bail!("transcript changed during rotation")
        }
        self.file = Some(file);
        self.bytes_written = identity.len;
        Ok(identity)
    }
}

impl TranscriptSink {
    pub(crate) fn writer_identity(&self) -> WriterIdentity {
        WriterIdentity {
            coordinator: Arc::downgrade(&self.coordinator),
            generation: self.writer_generation,
        }
    }

    pub fn create(root: &Path, session_id: &str, epoch: &str) -> Result<Self> {
        fs::create_dir_all(root)?;
        let path = transcript_path(root, session_id)?;
        let coordinator = session_coordinator(&path)?;
        let mut coordination = coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
        coordination.invalidate();
        coordination.writer_generation = coordination.writer_generation.saturating_add(1);
        let writer_generation = coordination.writer_generation;
        if let Some(active_writer) = coordination.active_writer.upgrade() {
            let mut active_writer = active_writer
                .lock()
                .map_err(|_| anyhow::anyhow!("superseded transcript lock poisoned"))?;
            let _closed_file = active_writer.file.take();
        }
        coordination.active_writer = Weak::new();
        let stored = recover_incomplete_tail(&path, &mut coordination)?;
        let sequence = epoch_sequence(&stored, epoch)?;
        if path.exists() && path.metadata()?.len() >= MAX_TRANSCRIPT_BYTES {
            coordination.invalidate();
            compact_transcript(&path)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("open transcript {}", path.display()))?;
        let identity = FileIdentity::check(&path, &file)?;
        if coordination.trusted == Some(identity) || (identity.len == 0 && sequence == 0) {
            coordination.trusted = Some(identity);
            coordination.tail = Tail::Scanned;
        } else {
            coordination.invalidate();
        }
        let inner = Arc::new(Mutex::new(TranscriptState {
            epoch: epoch.to_owned(),
            sequence,
            bytes_written: identity.len,
            opened: identity,
            path,
            file: Some(file),
        }));
        coordination.active_writer = Arc::downgrade(&inner);
        Ok(Self {
            inner,
            coordinator: coordinator.clone(),
            writer_generation,
        })
    }

    pub fn append(&self, bytes: &[u8]) -> Result<Option<TranscriptFrame>> {
        let mut coordination = self
            .coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
        if self.writer_generation != coordination.writer_generation {
            return Ok(None);
        }
        let result = self.append_locked(bytes, &mut coordination);
        if result.is_err() {
            coordination.invalidate();
        }
        result.map(Some)
    }

    fn append_locked(
        &self,
        bytes: &[u8],
        coordination: &mut SessionCoordination,
    ) -> Result<TranscriptFrame> {
        let mut state = self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript lock poisoned"))?;
        let mut before = state.identity()?;
        if coordination.trusted != Some(before) || state.bytes_written != before.len {
            coordination.invalidate();
            let path = state.path.clone();
            drop(state);
            recover_incomplete_tail(&path, coordination)?;
            state = self
                .inner
                .lock()
                .map_err(|_| anyhow::anyhow!("transcript lock poisoned"))?;
            before = state.identity()?;
            if coordination.trusted != Some(before) || state.bytes_written != before.len {
                bail!("transcript changed during append recovery")
            }
        }
        let frame = TranscriptFrame {
            epoch: state.epoch.clone(),
            sequence: state
                .sequence
                .checked_add(1)
                .context("transcript sequence exhausted")?,
            captured_at: Utc::now().to_rfc3339(),
            encoding: "base64".to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            gap: false,
        };
        let encoded = encoded_frame(&frame)?;
        if encoded.len() as u64 > MAX_TRANSCRIPT_BYTES - RETAINED_TRANSCRIPT_BYTES {
            anyhow::bail!("transcript frame exceeds the bounded retention window")
        }
        if state.bytes_written.saturating_add(encoded.len() as u64) > MAX_TRANSCRIPT_BYTES {
            before = state.rotate(before)?;
            coordination.discard_file();
        }
        if state.bytes_written.saturating_add(encoded.len() as u64) > MAX_TRANSCRIPT_BYTES {
            anyhow::bail!("transcript frame cannot fit within the bounded retention file")
        }
        if state.identity()? != before {
            bail!("transcript changed before writing output")
        }
        let file = state
            .file
            .as_mut()
            .context("current transcript file is unavailable")?;
        file.write_all(&encoded)?;
        file.flush()?;
        let after = state.identity()?;
        if after.device != before.device
            || after.inode != before.inode
            || after.len != before.len + encoded.len() as u64
        {
            bail!("transcript changed while appending output")
        }
        state.bytes_written = after.len;
        state.sequence = frame.sequence;
        coordination.trusted = Some(after);
        coordination.tail = Tail::Appended;
        Ok(frame)
    }

    pub fn path(&self) -> Result<PathBuf> {
        Ok(self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript lock poisoned"))?
            .path
            .clone())
    }

    pub fn sequence(&self) -> Result<u64> {
        Ok(self
            .inner
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript lock poisoned"))?
            .sequence)
    }
}

/// Returns the current in-memory writer watermark when this service boot owns
/// the transcript. An attachment can use it to prove that a poll cursor is
/// already current without reparsing the retained file.
pub fn current_watermark(root: &Path, session_id: &str) -> Result<Option<TranscriptWatermark>> {
    let path = transcript_path(root, session_id)?;
    let coordinator = session_coordinator(&path)?;
    let mut coordination = coordinator
        .lock()
        .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
    Ok(coordination.snapshot().map(|state| TranscriptWatermark {
        epoch: state.epoch,
        sequence: state.sequence,
    }))
}

fn encoded_frame(frame: &TranscriptFrame) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn session_coordinator(path: &Path) -> Result<SessionCoordinator> {
    let coordinators = SESSION_COORDINATORS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut coordinators = coordinators
        .lock()
        .map_err(|_| anyhow::anyhow!("transcript coordinator registry poisoned"))?;
    coordinators.retain(|_, coordinator| coordinator.strong_count() > 0);
    if let Some(coordinator) = coordinators.get(path).and_then(Weak::upgrade) {
        return Ok(coordinator);
    }
    let coordinator = Arc::new(Mutex::new(SessionCoordination::default()));
    coordinators.insert(path.to_path_buf(), Arc::downgrade(&coordinator));
    Ok(coordinator)
}

fn transcript_path(root: &Path, session_id: &str) -> Result<PathBuf> {
    if session_id.is_empty()
        || session_id.len() > 128
        || !session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        bail!("transcript session ID must match [A-Za-z0-9_-]{{1,128}}")
    }
    let path = root.join(format!("{session_id}.jsonl"));
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            bail!("transcript path is not an owned regular file")
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("inspect transcript {}", path.display()))
        }
    }
    Ok(path)
}

#[cfg(test)]
thread_local! {
    pub(crate) static SCAN_COUNTS: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0,0,0)) };
}

struct Record {
    frame: TranscriptFrame,
    bytes: usize,
    end: u64,
}

fn epoch_sequence(records: &[Record], epoch: &str) -> Result<u64> {
    let mut last = 0;
    for record in records.iter().filter(|r| r.frame.epoch == epoch) {
        if !record.frame.gap && record.frame.sequence <= last {
            bail!("non-monotone transcript sequence")
        }
        last = last.max(record.frame.sequence);
    }
    Ok(last)
}

#[derive(Default)]
struct Scan {
    records: Vec<Record>,
    complete: Vec<u8>,
    torn: bool,
}

fn scan_complete_frames(file: &File) -> Result<Scan> {
    #[cfg(test)]
    SCAN_COUNTS.with(|counts| {
        let (opens, bytes, frames) = counts.get();
        counts.set((opens + 1, bytes, frames));
    });
    let mut reader = BufReader::new(file);
    let mut scan = Scan::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = reader.read_until(b'\n', &mut line)?;
        #[cfg(test)]
        SCAN_COUNTS.with(|counts| {
            let (opens, bytes, frames) = counts.get();
            counts.set((opens, bytes + count, frames + usize::from(count > 0)));
        });
        if count == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            scan.torn = true;
            break;
        }
        let Ok(frame) = serde_json::from_slice::<TranscriptFrame>(&line) else {
            scan.torn = true;
            break;
        };
        scan.complete.extend_from_slice(&line);
        scan.records.push(Record {
            frame,
            bytes: count,
            end: scan.complete.len() as u64,
        });
    }
    Ok(scan)
}

#[derive(Clone, Copy, Default)]
enum PlainTextState {
    #[default]
    Text,
    Escape,
    EscapeIntermediate,
    Csi,
    Osc,
    OscEscape,
    String,
    StringEscape,
}

/// Incremental UTF-8 decoding and terminal-control stripping, mirrored by
/// RecordedDecoder in the desktop history reader.
#[derive(Clone, Default)]
pub(crate) struct PlainTerminalText {
    state: PlainTextState,
    utf8_pending: Vec<u8>,
    previous_cr: bool,
    skip_leading_continuations: bool,
}

impl PlainTerminalText {
    // Missing bytes may include the start of a terminal string. Only a
    // string terminator safely ends every such control, including DCS.
    pub(crate) fn after_gap() -> Self {
        Self {
            state: PlainTextState::String,
            skip_leading_continuations: true,
            ..Self::default()
        }
    }

    // Watch omits an unfinished first line. Let a paired LF reach that
    // filter as an empty line when the preceding CR was on the prior page.
    pub(crate) fn take_pending_cr(&mut self) -> bool {
        std::mem::take(&mut self.previous_cr)
    }

    pub(crate) fn at_text_boundary(&self) -> bool {
        matches!(self.state, PlainTextState::Text)
            && self.utf8_pending.is_empty()
            && !self.previous_cr
    }

    pub(crate) fn observe_recovery(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            // On the terminal ESC interrupts CSI and may start a new string.
            // Leave the conservative recorded-text and phone filters unchanged.
            if byte == 0x1b && matches!(self.state, PlainTextState::Csi) {
                self.state = PlainTextState::Text;
            }
            self.push_byte(byte, &mut |_| {});
        }
    }

    pub(crate) fn push_frame(
        &mut self,
        frame: &TranscriptFrame,
        out: &mut impl FnMut(char),
    ) -> bool {
        match frame.encoding.as_str() {
            "utf8" => self.push_text(&frame.data, out),
            "base64" => {
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&frame.data)
                else {
                    return false;
                };
                self.push_bytes(&bytes, out);
            }
            _ => return false,
        }
        true
    }

    fn push_bytes(&mut self, bytes: &[u8], out: &mut impl FnMut(char)) {
        // A lost UTF-8 lead can make a continuation look like C1 ST (0x9c).
        // The ambiguous run can span several retained frames.
        let bytes = if self.skip_leading_continuations {
            let Some(start) = bytes.iter().position(|b| !(0x80..=0xbf).contains(b)) else {
                return;
            };
            self.skip_leading_continuations = false;
            &bytes[start..]
        } else {
            bytes
        };
        for byte in bytes {
            self.push_byte(*byte, out);
        }
    }

    fn push_text(&mut self, text: &str, out: &mut impl FnMut(char)) {
        if !text.is_empty() {
            self.skip_leading_continuations = false;
        }
        self.finish(out);
        for character in text.chars() {
            self.push_character(character, out);
        }
    }

    fn finish(&mut self, out: &mut impl FnMut(char)) {
        if !self.utf8_pending.is_empty() {
            self.utf8_pending.clear();
            self.push_character('\u{fffd}', out);
        }
    }

    fn reset(&mut self, out: &mut impl FnMut(char)) {
        self.finish(out);
        *self = Self::default();
    }

    fn push_byte(&mut self, byte: u8, out: &mut impl FnMut(char)) {
        if !self.utf8_pending.is_empty() {
            if (0x80..=0xbf).contains(&byte) {
                self.utf8_pending.push(byte);
                let expected = match self.utf8_pending[0] {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    _ => 4,
                };
                if self.utf8_pending.len() == expected {
                    let pending = std::mem::take(&mut self.utf8_pending);
                    match std::str::from_utf8(&pending) {
                        Ok(value) => {
                            for character in value.chars() {
                                self.push_character(character, out);
                            }
                        }
                        Err(_) => self.push_character('\u{fffd}', out),
                    }
                }
                return;
            }
            self.utf8_pending.clear();
            self.push_character('\u{fffd}', out);
            self.push_byte(byte, out);
            return;
        }

        match byte {
            0x00..=0x7f | 0x80..=0x9f => {
                if let Some(character) = char::from_u32(byte as u32) {
                    self.push_character(character, out);
                }
            }
            0xc2..=0xf4 => self.utf8_pending.push(byte),
            _ => self.push_character('\u{fffd}', out),
        }
    }

    fn push_character(&mut self, character: char, out: &mut impl FnMut(char)) {
        let paired_lf = self.previous_cr && character == '\n';
        self.previous_cr = matches!(self.state, PlainTextState::Text) && character == '\r';
        if paired_lf {
            return;
        }
        self.state = match self.state {
            PlainTextState::Escape => match character {
                '\u{1b}' => PlainTextState::Escape,
                '[' => PlainTextState::Csi,
                ']' => PlainTextState::Osc,
                'P' | 'X' | '^' | '_' => PlainTextState::String,
                '\u{20}'..='\u{2f}' => PlainTextState::EscapeIntermediate,
                _ => PlainTextState::Text,
            },
            PlainTextState::EscapeIntermediate => match character {
                '\u{1b}' => PlainTextState::Escape,
                '\u{20}'..='\u{2f}' => PlainTextState::EscapeIntermediate,
                _ => PlainTextState::Text,
            },
            PlainTextState::Csi => {
                if ('@'..='~').contains(&character) {
                    PlainTextState::Text
                } else {
                    PlainTextState::Csi
                }
            }
            PlainTextState::Osc => match character {
                '\u{7}' | '\u{9c}' => PlainTextState::Text,
                '\u{1b}' => PlainTextState::OscEscape,
                _ => PlainTextState::Osc,
            },
            PlainTextState::OscEscape => match character {
                '\\' | '\u{9c}' => PlainTextState::Text,
                '\u{1b}' => PlainTextState::OscEscape,
                _ => PlainTextState::Osc,
            },
            PlainTextState::String => match character {
                '\u{9c}' => PlainTextState::Text,
                '\u{1b}' => PlainTextState::StringEscape,
                _ => PlainTextState::String,
            },
            PlainTextState::StringEscape => match character {
                '\\' | '\u{9c}' => PlainTextState::Text,
                '\u{1b}' => PlainTextState::StringEscape,
                _ => PlainTextState::String,
            },
            PlainTextState::Text => match character {
                '\u{1b}' => PlainTextState::Escape,
                '\u{9b}' => PlainTextState::Csi,
                '\u{9d}' => PlainTextState::Osc,
                '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => PlainTextState::String,
                '\r' => {
                    out('\n');
                    PlainTextState::Text
                }
                '\n' | '\t' => {
                    out(character);
                    PlainTextState::Text
                }
                _ if !character.is_control() => {
                    out(character);
                    PlainTextState::Text
                }
                _ => PlainTextState::Text,
            },
        };
    }
}

/// Returns a small printable tail suitable for an exited-session status row.
/// The transcript remains the source of truth; this summary is intentionally
/// bounded and strips terminal control sequences before persistence/display.
struct BoundedPlainText {
    decoder: PlainTerminalText,
    text: VecDeque<char>,
    retained_chars: usize,
}

impl BoundedPlainText {
    fn new(max_chars: usize) -> Self {
        Self {
            decoder: PlainTerminalText::default(),
            text: VecDeque::new(),
            retained_chars: max_chars
                .max(1)
                .saturating_mul(4)
                .clamp(max_chars.max(1), 32 * 1024),
        }
    }

    fn push_frame(&mut self, frame: &TranscriptFrame, epoch: &str) {
        let Self {
            decoder,
            text,
            retained_chars,
        } = self;
        let mut emit = |character| retain_tail(text, *retained_chars, character);
        if frame.gap || frame.epoch != epoch || !decoder.push_frame(frame, &mut emit) {
            decoder.reset(&mut emit);
        }
    }

    fn finish(mut self) -> String {
        let Self {
            decoder,
            text,
            retained_chars,
        } = &mut self;
        decoder.finish(&mut |character| retain_tail(text, *retained_chars, character));
        self.text.into_iter().collect()
    }
}

fn retain_tail(text: &mut VecDeque<char>, retained_chars: usize, character: char) {
    text.push_back(character);
    while text.len() > retained_chars {
        text.pop_front();
    }
}

fn recorded_boundary(frame: &TranscriptFrame, reason: &str) -> String {
    format!(
        "\n[recorded output {reason} at exact epoch {}, frame {}]\n",
        frame.epoch, frame.sequence
    )
}

/// The authoritative plain text of retained frames. Decoder state carries across adjacent
/// frames and resets only at an epoch change, a gap or an undecodable frame.
pub(crate) fn recorded_history_text(frames: &[TranscriptFrame]) -> String {
    let mut output = String::new();
    let mut emit = |character: char| output.push(character);
    let mut plain = PlainTerminalText::default();
    let mut epoch: Option<&str> = None;
    for frame in frames {
        if epoch.is_some_and(|epoch| epoch != frame.epoch) {
            plain.reset(&mut emit);
            recorded_boundary(frame, "changed")
                .chars()
                .for_each(&mut emit);
        }
        if frame.gap {
            plain.reset(&mut emit);
            recorded_boundary(frame, "gap").chars().for_each(&mut emit);
        }
        epoch = Some(frame.epoch.as_str());
        if !plain.push_frame(frame, &mut emit) {
            plain.reset(&mut emit);
            "[recorded output frame could not be decoded]\n"
                .chars()
                .for_each(&mut emit);
        }
    }
    plain.finish(&mut emit);
    output
}

pub fn recent_output_summary(
    root: &Path,
    session_id: &str,
    epoch: &str,
    max_chars: usize,
) -> Result<Option<String>> {
    let path = transcript_path(root, session_id)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let records = scan_complete_frames(&File::open(path)?)?.records;
    let mut plain = BoundedPlainText::new(max_chars);
    for record in records {
        plain.push_frame(&record.frame, epoch);
    }
    let printable = plain.finish();
    let normalized = printable
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let summary = normalized
        .chars()
        .rev()
        .take(max_chars)
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>();
    Ok((!summary.is_empty()).then_some(summary))
}

fn rewrite_and_sync_active(
    path: &Path,
    bytes: &[u8],
    coordination: &mut SessionCoordination,
) -> Result<FileIdentity> {
    coordination.invalidate();
    let active = coordination.active_writer.upgrade();
    let mut active_state = active
        .as_ref()
        .map(|writer| {
            writer
                .lock()
                .map_err(|_| anyhow::anyhow!("active transcript lock poisoned"))
        })
        .transpose()?;
    if let Some(state) = active_state.as_mut() {
        let _closed_file = state.file.take();
    }
    atomic_write(path, bytes)?;
    let reopened = if active_state.is_some() {
        OpenOptions::new().append(true).open(path)?
    } else {
        File::open(path)?
    };
    let identity = FileIdentity::check(path, &reopened)?;
    if identity.len != bytes.len() as u64 {
        bail!("transcript changed during recovery")
    }
    if let Some(state) = active_state.as_mut() {
        state.file = Some(reopened);
        state.bytes_written = identity.len;
    }
    Ok(identity)
}

fn recover_incomplete_tail(
    path: &Path,
    coordination: &mut SessionCoordination,
) -> Result<Vec<Record>> {
    recover_selection(path, coordination, false)
}

fn recover_selection(
    path: &Path,
    coordination: &mut SessionCoordination,
    verify_repair: bool,
) -> Result<Vec<Record>> {
    recover_locked(path, coordination, verify_repair).inspect_err(|_| coordination.invalidate())
}

fn recover_locked(
    path: &Path,
    coordination: &mut SessionCoordination,
    verify_repair: bool,
) -> Result<Vec<Record>> {
    if !path.try_exists()? {
        coordination.invalidate();
        return Ok(Vec::new());
    }
    let file = File::open(path).with_context(|| format!("open transcript {}", path.display()))?;
    let mut identity = FileIdentity::check(path, &file)?;
    if coordination.trusted != Some(identity) {
        coordination.invalidate();
    }
    let mut scan = scan_complete_frames(&file)?;
    if FileIdentity::check(path, &file)? != identity {
        bail!("transcript changed during full scan")
    }
    if scan.torn {
        let gap = TranscriptFrame {
            epoch: format!("transcript-recovery-{}", uuid::Uuid::new_v4()),
            sequence: 1,
            captured_at: Utc::now().to_rfc3339(),
            encoding: "utf8".to_owned(),
            data: "an incomplete or malformed app transcript tail was discarded during crash recovery; complete earlier output was preserved"
                .to_owned(),
            gap: true,
        };
        let encoded = encoded_frame(&gap)?;
        scan.complete.extend_from_slice(&encoded);
        scan.records.push(Record {
            frame: gap,
            bytes: encoded.len(),
            end: scan.complete.len() as u64,
        });
        identity = rewrite_and_sync_active(path, &scan.complete, coordination)?;
        if verify_repair {
            // Repair reopens by name. Prove the reopened file contains the
            // selected records before publishing a reusable final boundary.
            let repaired = File::open(path)?;
            if FileIdentity::check(path, &repaired)? != identity
                || scan_complete_frames(&repaired)?.complete != scan.complete
                || FileIdentity::check(path, &repaired)? != identity
            {
                bail!("transcript changed during attachment recovery")
            }
        }
    }
    if let Some(writer) = coordination.active_writer.upgrade() {
        let mut state = writer
            .lock()
            .map_err(|_| anyhow::anyhow!("active transcript lock poisoned"))?;
        if state.identity().ok() != Some(identity) {
            coordination.invalidate();
            return Ok(scan.records);
        }
        state.bytes_written = identity.len;
        let observed = epoch_sequence(&scan.records, &state.epoch)?;
        if observed < state.sequence {
            // Keep assigning fresh sequences, but never advertise a missing tail.
            coordination.invalidate();
        } else if coordination.tail == Tail::Unknown || observed != state.sequence {
            state.sequence = observed;
            coordination.tail = Tail::Scanned;
        }
    }
    coordination.trusted = Some(identity);
    Ok(scan.records)
}

fn compact_transcript(path: &Path) -> Result<()> {
    let compacted = compacted_transcript(path)?;
    atomic_write(path, &compacted)
}

fn compacted_transcript(path: &Path) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("open transcript {}", path.display()))?;
    let identity = FileIdentity::check(path, &file)?;
    let mut retained = std::collections::VecDeque::<Vec<u8>>::new();
    let mut retained_bytes = 0_u64;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        let count = reader.read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        if line.last() != Some(&b'\n') || serde_json::from_slice::<TranscriptFrame>(&line).is_err()
        {
            continue;
        }
        retained_bytes += line.len() as u64;
        retained.push_back(line.clone());
        while retained_bytes > RETAINED_TRANSCRIPT_BYTES {
            let Some(removed) = retained.pop_front() else {
                break;
            };
            retained_bytes -= removed.len() as u64;
        }
    }
    if FileIdentity::check(path, reader.get_ref())? != identity {
        bail!("transcript changed during compaction")
    }
    let gap = TranscriptFrame {
        epoch: format!("retention-{}", uuid::Uuid::new_v4()),
        sequence: 1,
        captured_at: Utc::now().to_rfc3339(),
        encoding: "utf8".to_owned(),
        data: "older app transcript output was evicted by the 10 MiB retention bound".to_owned(),
        gap: true,
    };
    let mut compacted = encoded_frame(&gap)?;
    for frame in retained {
        compacted.extend(frame);
    }
    Ok(compacted)
}

const MAX_PAGE_FRAMES: usize = 512;
pub const MAX_HISTORY_PAGE_BYTES: usize = 512 * 1024;
const HISTORY_EXPORT_DIRECTORY: &str = "history-exports";
const MAX_HISTORY_EXPORT_BYTES: u64 = 16 * 1024 * 1024;

pub fn read_frames(
    root: &Path,
    session_id: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
) -> Result<TranscriptPage> {
    read_page(
        root,
        session_id,
        after_epoch,
        after_sequence,
        requested_bytes,
        Reader::Raw,
        None,
    )
    .map(|(page, ..)| page)
}

/// An attachment can recover at the recent tail, but never follow another epoch.
pub fn read_attachment_frames(
    root: &Path,
    session_id: &str,
    bound_epoch: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
) -> Result<TranscriptPage> {
    attachment_page(
        root,
        session_id,
        bound_epoch,
        after_epoch,
        after_sequence,
        requested_bytes,
    )
    .map(|(page, _)| page)
}

pub(crate) fn attachment_page(
    root: &Path,
    session_id: &str,
    bound_epoch: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
) -> Result<(TranscriptPage, Option<AttachmentStamp>)> {
    poll_attachment(
        root,
        session_id,
        bound_epoch,
        after_epoch,
        after_sequence,
        requested_bytes,
        None,
    )
}

pub(crate) fn poll_attachment(
    root: &Path,
    session_id: &str,
    bound_epoch: &str,
    after_epoch: Option<&str>,
    after_sequence: u64,
    requested_bytes: usize,
    attachment: Option<AttachmentRead<'_>>,
) -> Result<(TranscriptPage, Option<AttachmentStamp>)> {
    if after_epoch.is_some_and(|epoch| epoch != bound_epoch) {
        bail!("attachment transcript cursor epoch does not match its binding")
    }
    read_page(
        root,
        session_id,
        Some(bound_epoch),
        after_sequence,
        requested_bytes,
        Reader::Attachment,
        attachment,
    )
    .map(|(page, _, stamp)| (page, stamp))
}

/// History resumes at the earliest retained frame after an evicted cursor.
pub fn read_history_page(
    root: &Path,
    session_id: &str,
    epoch: &str,
    after_sequence: u64,
    limit_bytes: usize,
) -> Result<TranscriptPage> {
    read_page(
        root,
        session_id,
        Some(epoch),
        after_sequence,
        limit_bytes,
        Reader::History,
        None,
    )
    .map(|(page, ..)| page)
}

pub(crate) fn read_watch_page(
    root: &Path,
    session_id: &str,
    epoch: &str,
    after: u64,
) -> Result<(TranscriptPage, WatchPrefix)> {
    read_page(
        root,
        session_id,
        Some(epoch),
        after,
        16 * 1024,
        Reader::Watch,
        None,
    )
    .map(|(page, prefix, _)| (page, prefix))
}

// A page can start in the middle of a character, control string or private line.
#[derive(Clone)]
pub(crate) struct WatchPrefix {
    decoder: PlainTerminalText,
    previous: u64,
    line_start: bool,
    gap: bool,
}

impl Default for WatchPrefix {
    fn default() -> Self {
        Self {
            decoder: PlainTerminalText::default(),
            previous: 0,
            line_start: true,
            gap: false,
        }
    }
}

impl WatchPrefix {
    fn advance(&mut self, frame: &TranscriptFrame) {
        if !frame.gap && self.previous.checked_add(1) != Some(frame.sequence) {
            self.lose_boundary();
        }
        self.previous = frame.sequence;
        let line_start = &mut self.line_start;
        if frame.gap
            || !self
                .decoder
                .push_frame(frame, &mut |c| *line_start = c == '\n')
        {
            self.lose_boundary();
        }
    }

    fn lose_boundary(&mut self) {
        self.decoder = PlainTerminalText::after_gap();
        self.line_start = false;
        self.gap = true;
    }

    pub(crate) fn projection(mut self) -> (PlainTerminalText, bool, bool) {
        let unknown_start = self.decoder.take_pending_cr() || !self.line_start;
        (self.decoder, unknown_start, self.gap)
    }
}

struct Page {
    output: TranscriptPage,
    reader: Reader,
    limit: usize,
    bytes: usize,
    last: Option<(usize, u64)>,
}

impl Page {
    fn new(reader: Reader, epoch: Option<&str>, after: u64, limit: usize) -> Self {
        Self {
            output: TranscriptPage {
                frames: Vec::new(),
                next_epoch: epoch.map(str::to_owned),
                next_sequence: after,
                has_more: false,
            },
            reader,
            limit,
            bytes: 0,
            last: None,
        }
    }

    // Lookahead proves there is more, but neither it nor preceding gaps move
    // the issued boundary. The first real frame always fits, even if oversize.
    fn push(&mut self, record: Record) -> Result<bool> {
        let frames = &mut self.output.frames;
        let real = self.reader == Reader::Raw || !record.frame.gap;
        let missing = self.reader != Reader::Raw
            && real
            && self.output.next_sequence.checked_add(1) != Some(record.frame.sequence)
            && !frames.last().is_some_and(|frame| frame.gap);
        let exceeds_bytes = self.last.is_some()
            && (real || self.reader == Reader::Attachment)
            && self.bytes + record.bytes > self.limit;
        if exceeds_bytes || frames.len() + usize::from(missing) >= MAX_PAGE_FRAMES {
            let (index, _) = self.last.context("too many gaps for one transcript page")?;
            frames.truncate(index + 1);
            self.output.has_more = true;
            return Ok(false);
        }
        if real {
            if missing {
                frames.push(missing_before(&record.frame, self.output.next_sequence));
            }
            self.last = Some((frames.len(), record.end));
            if self.reader == Reader::Raw {
                self.output.next_epoch = Some(record.frame.epoch.clone());
            }
            self.output.next_sequence = record.frame.sequence;
        }
        self.bytes += record.bytes;
        frames.push(record.frame);
        Ok(true)
    }
}

struct Selection {
    page: Page,
    start: Option<u64>,
    prefix: WatchPrefix,
    preceding: Vec<Record>,
}

fn read_page(
    root: &Path,
    session_id: &str,
    epoch: Option<&str>,
    after: u64,
    limit: usize,
    reader: Reader,
    mut attachment: Option<AttachmentRead<'_>>,
) -> Result<(TranscriptPage, WatchPrefix, Option<AttachmentStamp>)> {
    if matches!(reader, Reader::History | Reader::Watch) {
        uuid::Uuid::parse_str(epoch.context("missing history epoch")?)
            .context("history epoch must be a UUID")?;
    }
    let limit = limit.clamp(1024, MAX_HISTORY_PAGE_BYTES);
    let path = transcript_path(root, session_id)?;
    let coordinator = session_coordinator(&path)?;
    let completed = attachment
        .as_ref()
        .is_some_and(|read| read.completed.is_some());
    let live_attachment = reader == Reader::Attachment && !completed;
    let stamp =
        |snapshot: &Snapshot| live_attachment.then(|| AttachmentStamp::new(&coordinator, snapshot));
    let mut state = coordinator
        .lock()
        .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
    let mut warm = attachment
        .as_ref()
        .filter(|_| state.active_writer.strong_count() == 0)
        .and_then(|read| read.resume(&path, after, limit));
    let active = state.snapshot().filter(|s| Some(s.epoch.as_str()) == epoch);
    let cursor = active
        .as_ref()
        .and_then(|s| state.checkpoint(reader, after, s));
    if let (Some(snapshot), Some(cursor)) = (&active, cursor) {
        let idle_gap = reader == Reader::Watch && cursor.trailing_gap;
        if after == snapshot.sequence && (cursor.offset == snapshot.file.len || idle_gap) {
            let mut prefix = cursor.prefix.clone().unwrap_or_default();
            if idle_gap {
                // Project the known trailing loss only for this idle reply.
                // A later append resumes before the gap and consumes it.
                prefix.lose_boundary();
            }
            state.remember(reader, cursor);
            let page = Page::new(reader, epoch, after, limit);
            if let Some(read) = &mut attachment {
                read.observe(&state, snapshot.sequence, after, &page, None)?;
            }
            return Ok((page.output, prefix, stamp(snapshot)));
        }
        match read_suffix(
            &path,
            &snapshot.epoch,
            snapshot.sequence,
            snapshot.file,
            cursor,
            reader,
            limit,
        ) {
            Ok(page) if state.snapshot().as_ref() == Some(snapshot) => warm = Some(page),
            _ => state.invalidate(),
        }
    }
    let (mut selection, snapshot, physical_tip) = if let Some(selection) = warm {
        let tip = active.as_ref().map(|snapshot| snapshot.sequence);
        (selection, active, tip)
    } else {
        let mut stored = recover_selection(&path, &mut state, attachment.is_some())?;
        if matches!(reader, Reader::Raw | Reader::Attachment)
            && path.metadata()?.len() > MAX_TRANSCRIPT_BYTES
        {
            let compacted = compacted_transcript(&path)?;
            rewrite_and_sync_active(&path, &compacted, &mut state)?;
            stored = recover_selection(&path, &mut state, attachment.is_some())?;
        }
        let mut physical_tip = None;
        if let Some(read) = &mut attachment {
            let last = stored
                .iter()
                .rev()
                .find(|r| !r.frame.gap && Some(r.frame.epoch.as_str()) == epoch);
            let tip = last.map_or(0, |r| r.frame.sequence);
            let verify_end = completed || state.active_writer.strong_count() == 0;
            if verify_end && after > tip {
                bail!(INCOMPLETE_OUTPUT)
            }
            if verify_end && last.is_none() {
                if stored.iter().any(|r| r.frame.gap) {
                    bail!(INCOMPLETE_OUTPUT)
                }
                let page = Page::new(reader, epoch, after, limit);
                read.observe(&state, 0, after, &page, None)?;
                return Ok((page.output, WatchPrefix::default(), None));
            }
            physical_tip = Some(tip);
        }
        let snapshot = state.snapshot();
        let matching = snapshot
            .as_ref()
            .filter(|s| Some(s.epoch.as_str()) == epoch);
        let mut selection = full_page(stored, reader, epoch, after, limit, matching)
            .inspect_err(|_| state.invalidate())?;
        if matching.is_none() && attachment.is_none() {
            selection.start = None;
        }
        let snapshot = snapshot
            .filter(|s| selection.page.output.next_epoch.as_deref() == Some(s.epoch.as_str()));
        (selection, snapshot, physical_tip)
    };
    let gap_epoch = if reader == Reader::Attachment
        && selection.page.last.is_none()
        && !selection.page.output.frames.is_empty()
    {
        // A later watermark could skip a frame appended after this selection.
        let bound = epoch.context("missing attachment epoch")?;
        let next = selection
            .page
            .output
            .frames
            .iter()
            .filter(|gap| gap.epoch == bound)
            .map(|gap| gap.sequence)
            .chain(snapshot.as_ref().map(|s| s.sequence))
            .fold(after, u64::max);
        selection.page.output.next_sequence = next;
        Some(bound)
    } else {
        None
    };
    if let (Some(mut read), Some(tip)) = (attachment, physical_tip) {
        read.observe(&state, tip, after, &selection.page, selection.start)?;
    }
    if let Some(bound) = gap_epoch {
        for gap in &mut selection.page.output.frames {
            gap.epoch = bound.to_owned();
            gap.sequence = selection.page.output.next_sequence;
        }
    }
    let evidence = snapshot.as_ref().and_then(stamp);
    drop(state);
    let (page, prefix) = finish_selection(selection, &coordinator, snapshot, after)?;
    Ok((page, prefix, evidence))
}

fn finish_selection(
    selection: Selection,
    coordinator: &SessionCoordinator,
    snapshot: Option<Snapshot>,
    after: u64,
) -> Result<(TranscriptPage, WatchPrefix)> {
    let Selection {
        page,
        start,
        mut prefix,
        preceding,
    } = selection;
    for record in preceding {
        prefix.advance(&record.frame);
    }
    if let Some(snapshot) = snapshot {
        let reader = page.reader;
        let initial = start.map(|offset| Checkpoint {
            sequence: after,
            offset,
            prefix: (reader == Reader::Watch).then(|| prefix.clone()),
            trailing_gap: page.last.is_none() && !page.output.frames.is_empty(),
        });
        let end = page.last.and_then(|(index, offset)| {
            if page.output.next_sequence > snapshot.sequence || page.output.frames[index].gap {
                return None;
            }
            let advanced = (reader == Reader::Watch).then(|| {
                let mut advanced = prefix.clone();
                // A stale-request warning is not part of the retained prefix.
                let skip = usize::from(start.is_none() && after != 0);
                for frame in page.output.frames[..=index].iter().skip(skip) {
                    advanced.advance(frame);
                }
                advanced
            });
            Some(Checkpoint {
                sequence: page.output.next_sequence,
                offset,
                prefix: advanced,
                trailing_gap: index + 1 < page.output.frames.len(),
            })
        });
        // A writer may have appended, rotated or been replaced during decoding.
        let mut state = coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
        if state.snapshot().as_ref() == Some(&snapshot) {
            for cursor in initial.into_iter().chain(end) {
                state.remember(reader, cursor);
            }
        }
    }
    Ok((page.output, prefix))
}

fn read_suffix(
    path: &Path,
    epoch: &str,
    tip: u64,
    identity: FileIdentity,
    cursor: Checkpoint,
    reader: Reader,
    limit: usize,
) -> Result<Selection> {
    use std::io::{Read, Seek, SeekFrom};

    let mut page = Page::new(reader, Some(epoch), cursor.sequence, limit);
    let mut offset = cursor.offset;
    if offset > identity.len || cursor.sequence > tip {
        bail!("transcript checkpoint is beyond the writer")
    }
    let mut file = File::open(path)?;
    if FileIdentity::check(path, &file)? != identity {
        bail!("transcript changed before seek")
    }
    if offset < identity.len {
        file.seek(SeekFrom::Start(offset))?;
        let mut input = BufReader::new(file.take(identity.len - offset));
        let mut line = Vec::new();
        while offset < identity.len {
            line.clear();
            let bytes = input.read_until(b'\n', &mut line)?;
            offset += bytes as u64;
            if line.last() != Some(&b'\n') || offset > identity.len {
                bail!("incomplete transcript suffix")
            }
            let frame: TranscriptFrame = serde_json::from_slice(&line)?;
            if frame.gap && reader == Reader::Raw {
                bail!("raw replay needs the gap cursor")
            }
            if !frame.gap
                && (frame.epoch != epoch
                    || frame.sequence <= page.output.next_sequence
                    || frame.sequence > tip)
            {
                bail!("transcript suffix lost continuity")
            }
            if !page.push(Record {
                frame,
                bytes,
                end: offset,
            })? {
                break;
            }
        }
        if FileIdentity::check(path, input.get_ref().get_ref())? != identity {
            bail!("transcript changed during seek")
        }
    }
    if !page.output.has_more && page.output.next_sequence != tip {
        bail!("transcript suffix did not reach the writer")
    }
    Ok(Selection {
        page,
        start: Some(cursor.offset),
        prefix: cursor.prefix.unwrap_or_default(),
        preceding: Vec::new(),
    })
}

fn full_page(
    stored: Vec<Record>,
    reader: Reader,
    epoch: Option<&str>,
    after: u64,
    limit: usize,
    active: Option<&Snapshot>,
) -> Result<Selection> {
    let mut page = Page::new(reader, epoch, after, limit);
    let mut records = if reader == Reader::Raw {
        stored
    } else {
        let epoch = epoch.context("missing bound epoch")?;
        if active.is_none() {
            epoch_sequence(&stored, epoch)?;
        }
        epoch_records(stored, epoch)
    };
    let found = match epoch {
        None => Some(0),
        Some(epoch) if after == 0 && reader == Reader::Raw => {
            records.iter().position(|r| r.frame.epoch == epoch)
        }
        Some(_) if after == 0 && !records.is_empty() => Some(0),
        Some(epoch) => records
            .iter()
            .position(|r| {
                r.frame.epoch == epoch
                    && r.frame.sequence == after
                    && (matches!(reader, Reader::Raw | Reader::Attachment) || !r.frame.gap)
            })
            .map(|index| index + 1),
    };
    let mut start = found.and_then(|index| {
        if after == 0 {
            let first = records.get(index)?;
            Some(first.end - first.bytes as u64)
        } else {
            let previous = records.get(index.checked_sub(1)?)?;
            (!previous.frame.gap).then_some(previous.end)
        }
    });
    let index = if let Some(index) = found {
        index
    } else if matches!(reader, Reader::History | Reader::Watch) {
        let epoch = epoch.context("missing history epoch")?;
        let later = records
            .iter()
            .position(|r| !r.frame.gap && r.frame.sequence > after);
        let message = match later {
            _ if after == 0 => "no output for this epoch is retained".to_owned(),
            Some(index) => format!(
                "output after frame {after} before frame {} of this epoch was removed by the 10 MiB retention limit",
                records[index].frame.sequence
            ),
            None => format!(
                "output after frame {after} of this epoch was removed by the 10 MiB retention limit"
            ),
        };
        page.output.frames.push(history_gap(epoch, after, message));
        later.unwrap_or(records.len())
    } else if after == 0 && active.is_some_and(|s| s.sequence == 0) {
        start = active.map(|s| s.file.len);
        records.len()
    } else {
        let gap = history_gap(
            "retention-recovery",
            0,
            "requested app transcript cursor is unavailable; replaying retained recent output"
                .into(),
        );
        page.bytes = encoded_frame(&gap)?.len();
        page.output.frames.push(gap);
        let mut bytes = page.bytes;
        let mut index = records.len();
        let mut selected_output = false;
        let skip_delivered = reader == Reader::Attachment
            && records
                .iter()
                .any(|r| !r.frame.gap && r.frame.sequence > after);
        while index > 0 {
            let candidate = &records[index - 1];
            if skip_delivered && !candidate.frame.gap && candidate.frame.sequence <= after {
                break;
            }
            if selected_output
                && (bytes + candidate.bytes > limit || records.len() - index + 1 >= MAX_PAGE_FRAMES)
            {
                break;
            }
            index -= 1;
            bytes += candidate.bytes;
            selected_output |= reader == Reader::Raw || !candidate.frame.gap;
        }
        index
    };

    let suffix = records.split_off(index);
    for record in suffix {
        if !page.push(record)? {
            break;
        }
    }
    if reader == Reader::Raw && start.is_none() && found.is_none() && page.last.is_none() {
        page.output.next_epoch = None;
        page.output.next_sequence = 0;
    }
    Ok(Selection {
        page,
        start,
        prefix: WatchPrefix::default(),
        preceding: if reader == Reader::Watch {
            records
        } else {
            Vec::new()
        },
    })
}

fn history_gap(epoch: &str, sequence: u64, data: String) -> TranscriptFrame {
    TranscriptFrame {
        epoch: epoch.to_owned(),
        sequence,
        captured_at: Utc::now().to_rfc3339(),
        encoding: "utf8".to_owned(),
        data,
        gap: true,
    }
}

fn missing_before(frame: &TranscriptFrame, previous: u64) -> TranscriptFrame {
    let sequence = frame.sequence;
    let message = if previous == 0 {
        format!("output before frame {sequence} of this epoch was removed by the 10 MiB retention limit")
    } else {
        format!("output after frame {previous} before frame {sequence} is unavailable")
    };
    history_gap(&frame.epoch, sequence.saturating_sub(1), message)
}

fn epoch_records(stored: Vec<Record>, epoch: &str) -> Vec<Record> {
    stored
        .into_iter()
        .skip_while(|r| r.frame.epoch != epoch)
        .filter(|r| r.frame.gap || r.frame.epoch == epoch)
        .collect()
}

fn retained_epoch_selection(root: &Path, session_id: &str, epoch: &str) -> Result<Vec<Record>> {
    uuid::Uuid::parse_str(epoch).context("history epoch must be a UUID")?;
    let path = transcript_path(root, session_id)?;
    let coordinator = session_coordinator(&path)?;
    let stored = {
        let mut coordination = coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
        recover_incomplete_tail(&path, &mut coordination)?
    };
    let mut records = epoch_records(stored, epoch);
    if let Some(first) = records
        .first()
        .filter(|r| !r.frame.gap && r.frame.sequence > 1)
    {
        let leading = Record {
            frame: missing_before(&first.frame, 0),
            bytes: 0,
            end: first.end - first.bytes as u64,
        };
        records.insert(0, leading);
    }
    Ok(records)
}

#[derive(Clone, Debug)]
pub struct HistoryExport {
    pub path: PathBuf,
    pub export_hash: String,
    pub high_water_sequence: u64,
    pub retention: serde_json::Value,
    pub text: String,
}

/// Generates the one plain-text export for a session epoch from every retained
/// frame. Identical content reuses the existing file; changed content replaces
/// it by atomic rename, so a pager that already opened the prior file keeps its
/// snapshot. The path is always generated here, never supplied by a caller.
pub fn write_history_export(
    transcripts: &Path,
    artifacts: &Path,
    session_id: &str,
    epoch: &str,
) -> Result<HistoryExport> {
    let frames = retained_epoch_selection(transcripts, session_id, epoch)?
        .into_iter()
        .map(|record| record.frame)
        .collect::<Vec<_>>();
    let retained = frames
        .iter()
        .filter(|frame| !frame.gap && frame.epoch == epoch)
        .map(|frame| frame.sequence);
    let first_retained = retained.clone().min();
    let high_water_sequence = retained.max().unwrap_or(0);
    let gap_count = frames.iter().filter(|frame| frame.gap).count();
    let note = match (first_retained, gap_count) {
        (None, _) => "No output for this epoch is retained.",
        (Some(_), 0) => "All retained output for this epoch is included.",
        (Some(_), _) => {
            "Some output for this epoch was not retained; each gap is marked where it occurs."
        }
    };
    let mut text = format!(
        "AgentPane recorded output (read-only)\nSession: {session_id}\nEpoch: {epoch}\nRetained through frame: {high_water_sequence}\n{note}\n\n"
    );
    text.push_str(&recorded_history_text(&frames));
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let export_hash = hex::encode(Sha256::digest(text.as_bytes()));
    let directory = history_export_directory(artifacts)?;
    let path = directory.join(format!("{session_id}-{epoch}.txt"));
    let unchanged = fs::symlink_metadata(&path)
        .ok()
        .filter(|metadata| metadata.is_file())
        .and_then(|_| fs::read(&path).ok())
        .is_some_and(|existing| existing == text.as_bytes());
    if !unchanged {
        atomic_write(&path, text.as_bytes())?;
    }
    Ok(HistoryExport {
        path,
        export_hash,
        high_water_sequence,
        retention: serde_json::json!({
            "first_retained_sequence": first_retained,
            "high_water_sequence": high_water_sequence,
            "gap_count": gap_count,
            "complete": gap_count == 0 && first_retained.is_some_and(|sequence| sequence <= 1),
        }),
        text,
    })
}

/// Resolves a generated export only when the file is still the exact bytes the
/// service bound to a history view.
pub fn validated_history_export(
    artifacts: &Path,
    session_id: &str,
    epoch: &str,
    expected_hash: &str,
) -> Result<PathBuf> {
    uuid::Uuid::parse_str(session_id).context("history session must be a UUID")?;
    uuid::Uuid::parse_str(epoch).context("history epoch must be a UUID")?;
    let path = history_export_directory(artifacts)?.join(format!("{session_id}-{epoch}.txt"));
    open_bound_history_export(&path, expected_hash)?;
    Ok(path)
}

/// Opens a generated export once, without following links, and checks the
/// bytes read through that handle against the hash bound to the view. The file
/// is returned rewound, so an atomic replacement of the path afterwards cannot
/// change what this reader shows; a replacement before the open is refused.
pub fn open_bound_history_export(path: &Path, expected_hash: &str) -> Result<File> {
    use std::io::{Read, Seek};
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .with_context(|| format!("history export {} is unavailable", path.display()))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_HISTORY_EXPORT_BYTES {
        bail!("history export is not a bounded generated regular file")
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_HISTORY_EXPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read history export {}", path.display()))?;
    if bytes.len() as u64 > MAX_HISTORY_EXPORT_BYTES
        || hex::encode(Sha256::digest(&bytes)) != expected_hash
    {
        bail!("history output changed after this pane was requested; reopen the pane from History in AgentPane")
    }
    file.rewind()?;
    Ok(file)
}

/// Disposable exports are reclaimed at service start. A pager from an earlier
/// boot keeps reading its open file; authoritative transcripts are untouched.
pub fn reclaim_history_exports(artifacts: &Path) -> Result<usize> {
    let directory = artifacts.join(HISTORY_EXPORT_DIRECTORY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error).with_context(|| format!("read {}", directory.display())),
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_file() || file_type.is_symlink() {
            fs::remove_file(entry.path())
                .with_context(|| format!("remove history export {}", entry.path().display()))?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn history_export_directory(artifacts: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let directory = artifacts.join(HISTORY_EXPORT_DIRECTORY);
    fs::create_dir_all(&directory).with_context(|| format!("create {}", directory.display()))?;
    let metadata = fs::symlink_metadata(&directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        bail!("history export directory must be an owned directory, not a link")
    }
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    Ok(directory)
}

pub fn initialize_gap_transcript(
    root: &Path,
    session_id: &str,
    epoch: &str,
    reason: &str,
) -> Result<()> {
    let path = transcript_path(root, session_id)?;
    let coordinator = session_coordinator(&path)?;
    let mut coordination = coordinator
        .lock()
        .map_err(|_| anyhow::anyhow!("transcript session lock poisoned"))?;
    if path.exists() {
        return Ok(());
    }
    coordination.invalidate();
    let frame = TranscriptFrame {
        epoch: epoch.to_owned(),
        sequence: 1,
        captured_at: Utc::now().to_rfc3339(),
        encoding: "utf8".to_owned(),
        data: reason.to_owned(),
        gap: true,
    };
    let bytes = encoded_frame(&frame)?;
    atomic_write(&path, &bytes)
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn transcript_paths_reject_traversal_and_symlink_targets_without_mutation() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-transcript-paths-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let outside = root.parent().unwrap().join(format!(
            "agentpane-transcript-outside-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        let sentinel = b"malformed outside transcript sentinel";
        std::fs::write(&outside, sentinel).unwrap();
        assert!(read_frames(&root, "../outside", None, 0, 1024).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), sentinel);

        std::os::unix::fs::symlink(&outside, root.join("linked.jsonl")).unwrap();
        assert!(read_frames(&root, "linked", None, 0, 1024).is_err());
        assert_eq!(std::fs::read(&outside).unwrap(), sentinel);
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_file(outside);
    }

    #[test]
    fn recent_output_summary_is_bounded_and_strips_terminal_controls() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-transcript-summary-{}",
            uuid::Uuid::new_v4()
        ));
        let session = uuid::Uuid::new_v4().to_string();
        let epoch = uuid::Uuid::new_v4().to_string();
        let sink = TranscriptSink::create(&root, &session, &epoch).unwrap();
        sink.append(
            b"prompt\r\n\x1b]0;SECRET-OSC\x07\x1bPSECRET-DCS\x07SECRET-DCS-AFTER-BEL\x1b\\\x1b_SECRET-APC\x1b\\\x1b^SECRET-PM\x1b\\\x1b[31mInvalid model identifier gpt-missing\x1b[0m\r\n",
        )
        .unwrap();
        sink.append(
            "\u{9d}SECRET-C1-OSC\u{9c}\u{90}SECRET-C1-DCS\u{9c}\u{9f}SECRET-C1-APC\u{9c}\u{9e}SECRET-C1-PM\u{9c}safe\n"
                .as_bytes(),
        )
        .unwrap();
        let mut long_osc = b"\x1b]0;".to_vec();
        long_osc.extend(std::iter::repeat_n(b'S', 20 * 1024));
        long_osc.extend_from_slice(b"SECRET-LONG-OSC");
        sink.append(&long_osc).unwrap();
        sink.append(b"SECRET-SPLIT\x9csafe-after-long\n\x9dSECRET-RAW-OSC\x9c\x90SECRET-RAW-DCS\x9c\x98SECRET-RAW-SOS\x9c\x9fSECRET-RAW-APC\x9c\x9eSECRET-RAW-PM\x9c\x9b31mraw-csi-safe\n\x1b")
            .unwrap();
        sink.append(b"]SECRET-SPLIT-FRAME\x07trailing-safe\n")
            .unwrap();
        sink.append(&[0xc2]).unwrap();
        let mut split_utf8_c1 = vec![0x9d];
        split_utf8_c1.extend_from_slice(b"SECRET-SPLIT-UTF8-C1");
        split_utf8_c1.push(0xc2);
        sink.append(&split_utf8_c1).unwrap();
        sink.append(b"\x9cvalid-utf8-c1-safe\n").unwrap();
        sink.append(b"double-escape-left\x1b").unwrap();
        sink.append(b"\x1b]SECRET-DOUBLE-ESC-OSC\x07double-escape-safe\n")
            .unwrap();
        sink.append(b"escape-left\x1b(").unwrap();
        sink.append(
            b"Bescape-middle\x1b)0escape-next\x1b#8escape-safe\x7f\x85control-filter-safe\n",
        )
        .unwrap();
        let summary = recent_output_summary(&root, &session, &epoch, 4096)
            .unwrap()
            .unwrap();
        assert!(summary.contains("Invalid model identifier gpt-missing"));
        assert!(summary.contains("safe-after-long"));
        assert!(summary.contains("raw-csi-safe"));
        assert!(summary.contains("valid-utf8-c1-safe"));
        assert!(summary.contains("double-escape-leftdouble-escape-safe"));
        assert!(
            summary.ends_with("escape-leftescape-middleescape-nextescape-safecontrol-filter-safe")
        );
        assert!(!summary.contains("Bescape-middle"));
        assert!(!summary.contains("0escape-next"));
        assert!(!summary.contains("8escape-safe"));
        assert!(!summary.contains('\u{7f}'));
        assert!(!summary.contains('\u{85}'));
        assert!(!summary.contains('\u{1b}'));
        assert!(!summary.contains("SECRET"));
        let bounded = recent_output_summary(&root, &session, &epoch, 32)
            .unwrap()
            .unwrap();
        assert!(bounded.chars().count() <= 32);
        drop(sink);
        let _ = std::fs::remove_dir_all(root);
    }

    fn frame(epoch: &str, sequence: u64, bytes: &[u8]) -> TranscriptFrame {
        TranscriptFrame {
            epoch: epoch.to_owned(),
            sequence,
            captured_at: "2026-01-01T00:00:00Z".to_owned(),
            encoding: "base64".to_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            gap: false,
        }
    }

    fn gap(epoch: &str, sequence: u64, text: &str) -> TranscriptFrame {
        TranscriptFrame {
            epoch: epoch.to_owned(),
            sequence,
            captured_at: "2026-01-01T00:00:00Z".to_owned(),
            encoding: "utf8".to_owned(),
            data: text.to_owned(),
            gap: true,
        }
    }

    /// Literal vectors for the Rust and Swift recorded output readers.
    fn recorded_history_vectors() -> Vec<(&'static str, Vec<TranscriptFrame>, &'static str)> {
        vec![
            (
                "split_utf8",
                vec![
                    frame("epoch-a", 1, &[0xe2, 0x82]),
                    frame("epoch-a", 2, &[0xac, b'!']),
                ],
                "\u{20ac}!",
            ),
            (
                "split_csi_osc",
                vec![
                    frame("epoch-a", 1, b"red\x1b[3"),
                    frame("epoch-a", 2, b"1mtext\x1b]0;tit"),
                    frame("epoch-a", 3, b"le\x07done"),
                ],
                "redtextdone",
            ),
            (
                "retention_gap",
                vec![
                    frame("epoch-a", 1, &[0xe2, 0x82]),
                    gap("epoch-a", 2, "lost"),
                    frame("epoch-a", 3, b"after"),
                ],
                "\u{fffd}\n[recorded output gap at exact epoch epoch-a, frame 2]\nlostafter",
            ),
            (
                "epoch_boundary",
                vec![
                    frame("epoch-a", 1, b"\x1b]0;unterminated"),
                    frame("epoch-b", 1, b"next\r\n"),
                ],
                "\n[recorded output changed at exact epoch epoch-b, frame 1]\nnext\n",
            ),
            (
                "split_crlf_and_controls",
                vec![
                    frame("a", 1, b"a\rb\nc\r"),
                    frame("a", 2, b"\nd\r\x1b[0m\ne\r\r\n"),
                ],
                "a\nb\nc\nd\n\ne\n\n",
            ),
            (
                "cr_before_boundaries",
                vec![
                    frame("a", 1, b"a\r"),
                    gap("a", 2, "\nlost\r"),
                    frame("b", 1, b"\nb"),
                ],
                "a\n\n[recorded output gap at exact epoch a, frame 2]\n\nlost\n\n[recorded output changed at exact epoch b, frame 1]\n\nb",
            ),
            (
                "invalid_frame",
                vec![
                    frame("a", 1, b"\x1b]hidden"),
                    TranscriptFrame {
                        data: "!".into(),
                        ..frame("a", 2, b"")
                    },
                    frame("a", 3, b"visible"),
                ],
                "[recorded output frame could not be decoded]\nvisible",
            ),
        ]
    }

    #[test]
    fn recorded_history_text_matches_the_shared_literal_vectors() {
        for (name, frames, expected) in recorded_history_vectors() {
            assert_eq!(recorded_history_text(&frames), expected, "{name}");
        }
    }

    #[test]
    fn summary_resets_at_missing_or_unrelated_output() {
        let mut summary = BoundedPlainText::new(128);
        for item in [
            frame("a", 1, b"line\r"),
            frame("a", 2, b"\n\x1b]hidden"),
            gap("a", 3, "missing"),
            frame("a", 4, b"visible\x1bP"),
            frame("b", 1, b"unrelated"),
            frame("a", 5, b"again"),
        ] {
            summary.push_frame(&item, "a");
        }
        assert_eq!(summary.finish(), "line\nvisibleagain");
    }

    fn history_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("agentpane-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn history_pages_stay_on_one_epoch_and_reach_the_final_retained_frame() {
        let root = history_root("history-pages");
        let session = uuid::Uuid::new_v4().to_string();
        let first = uuid::Uuid::new_v4().to_string();
        let second = uuid::Uuid::new_v4().to_string();
        let sink = TranscriptSink::create(&root, &session, &first).unwrap();
        for index in 0..40 {
            sink.append(format!("line {index:02} {}\n", "x".repeat(120)).as_bytes())
                .unwrap();
        }
        sink.append(b"FINAL-MARKER\n").unwrap();
        drop(sink);
        let later = TranscriptSink::create(&root, &session, &second).unwrap();
        later.append(b"other epoch\n").unwrap();
        let follow = |after| read_history_page(&root, &session, &second, after, 1024).unwrap();
        let attach = |after| {
            read_attachment_frames(&root, &session, &second, Some(&second), after, 65536).unwrap()
        };
        assert_eq!(follow(0).next_sequence, 1);
        assert!(attach(1).frames.is_empty());
        let scans = SCAN_COUNTS.get();
        let marker = later.append(b"new arrival\n").unwrap().unwrap();
        let reply = attach(1);
        assert_eq!(reply.frames[0].data, marker.data);
        let expected = serde_json::to_value(reply).unwrap();
        assert_eq!(serde_json::to_value(attach(1)).unwrap(), expected);
        assert_eq!(follow(1).frames[0].data, marker.data);
        assert_eq!(follow(0).frames.len(), 2);
        assert_eq!(SCAN_COUNTS.get(), scans);

        let path = later.path().unwrap();
        let replacement = root.join("replacement");
        std::fs::copy(&path, root.join("cold.jsonl")).unwrap();
        let cold = read_attachment_frames(&root, "cold", &second, Some(&second), 1, 65536).unwrap();
        assert_eq!(serde_json::to_value(cold).unwrap(), expected);
        let scans = SCAN_COUNTS.get();
        let mut bytes = std::fs::read(&path).unwrap();
        let original_len = bytes.len();
        bytes.truncate(original_len - encoded_frame(&marker).unwrap().len());
        let mut changed = marker;
        changed.data = base64::engine::general_purpose::STANDARD.encode(b"replacement\n");
        bytes.extend(encoded_frame(&changed).unwrap());
        assert_eq!(bytes.len(), original_len);
        std::fs::write(&path, bytes).unwrap();
        later.append(b"after mutation\n").unwrap();
        assert_eq!(follow(1).frames[0].data, changed.data);
        assert!(SCAN_COUNTS.get().0 > scans.0);
        assert!(attach(3).frames.is_empty());
        let scans = SCAN_COUNTS.get();
        std::fs::copy(&path, &replacement).unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert_eq!(follow(1).frames[0].data, changed.data);
        assert!(current_watermark(&root, &session).unwrap().is_none());
        assert!(attach(3).frames.is_empty());
        assert_eq!(SCAN_COUNTS.get().0, scans.0 + 2);
        drop(later);

        let mut after = 0;
        let mut frames = Vec::new();
        let mut pages = 0;
        loop {
            let page = read_history_page(&root, &session, &first, after, 1024).unwrap();
            pages += 1;
            frames.extend(page.frames);
            if !page.has_more {
                break;
            }
            assert!(page.next_sequence > after, "the cursor always advances");
            after = page.next_sequence;
        }
        assert!(pages > 1, "a 1 KiB page cannot hold the whole epoch");
        assert!(frames
            .iter()
            .all(|frame| frame.epoch == first && !frame.gap));
        assert_eq!(
            frames
                .iter()
                .map(|frame| frame.sequence)
                .collect::<Vec<_>>(),
            (1..=41).collect::<Vec<_>>()
        );
        let text = recorded_history_text(&frames);
        assert!(text.ends_with("FINAL-MARKER\n"));
        assert!(!text.contains("other epoch"));

        // Retention later evicts the frame an issued cursor names, keeping
        // more of the epoch than one page plus the later epoch.
        let issued = read_history_page(&root, &session, &first, 0, 1024)
            .unwrap()
            .next_sequence;
        assert!(issued < 20);
        let path = root.join(format!("{session}.jsonl"));
        let mut compacted =
            encoded_frame(&gap("retention-fixture", 1, "older output was evicted")).unwrap();
        for line in std::fs::read(&path)
            .unwrap()
            .split_inclusive(|byte| *byte == b'\n')
        {
            let stored: TranscriptFrame = serde_json::from_slice(line).unwrap();
            if stored.epoch != first || stored.sequence >= 20 {
                compacted.extend_from_slice(line);
            }
        }
        std::fs::write(&path, compacted).unwrap();

        let mut after = issued;
        let mut resumed = Vec::new();
        let mut pages = 0;
        loop {
            let page = read_history_page(&root, &session, &first, after, 1024).unwrap();
            pages += 1;
            resumed.extend(page.frames);
            if !page.has_more {
                break;
            }
            assert!(page.next_sequence > after, "the cursor always advances");
            after = page.next_sequence;
        }
        assert!(pages > 1, "the retained remainder spans several pages");
        assert!(resumed[0].gap);
        assert!(resumed[0]
            .data
            .contains(&format!("after frame {issued} before frame 20")));
        assert_eq!(resumed[1].sequence, 20);
        assert!(recorded_history_text(&resumed[1..2]).contains("line 19"));
        assert_eq!(resumed.iter().filter(|frame| frame.gap).count(), 1);
        assert_eq!(
            resumed
                .iter()
                .filter(|frame| !frame.gap)
                .map(|frame| frame.sequence)
                .collect::<Vec<_>>(),
            (20..=41).collect::<Vec<_>>()
        );
        let text = recorded_history_text(&resumed);
        assert!(text.ends_with("FINAL-MARKER\n"));
        assert!(!text.contains("other epoch"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn history_of_an_epoch_with_evicted_frames_starts_with_an_explicit_gap() {
        let root = history_root("history-gap");
        let session = uuid::Uuid::new_v4().to_string();
        let epoch = uuid::Uuid::new_v4().to_string();
        let mut bytes = Vec::new();
        for sequence in 5..=6 {
            bytes.extend(encoded_frame(&frame(&epoch, sequence, b"kept\n")).unwrap());
        }
        std::fs::write(root.join(format!("{session}.jsonl")), bytes).unwrap();
        let page = read_history_page(&root, &session, &epoch, 0, 4096).unwrap();
        assert!(page.frames[0].gap);
        assert_eq!(page.frames[0].epoch, epoch);
        assert!(page.frames[0].data.contains("before frame 5"));
        assert_eq!(page.frames.len(), 3);
        let resumed = read_history_page(&root, &session, &epoch, 5, 4096).unwrap();
        assert!(resumed.frames.iter().all(|frame| !frame.gap));
        let path = root.join(format!("{session}.jsonl"));
        let mut retained = std::fs::read(&path).unwrap();
        retained.extend(encoded_frame(&frame(&epoch, 8, b"last\n")).unwrap());
        std::fs::write(path, retained).unwrap();
        let bound = read_attachment_frames(&root, &session, &epoch, None, 0, 4096).unwrap();
        assert!(bound.frames[0].gap && bound.frames[3].gap);
        assert_eq!(bound.frames[4].sequence, 8);
        let resumed = read_history_page(&root, &session, &epoch, 6, 4096).unwrap();
        assert!(resumed.frames[0].gap);
        assert_eq!(resumed.next_sequence, 8);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn history_export_is_generated_reused_and_refused_after_change() {
        use std::os::unix::fs::MetadataExt;
        let root = history_root("history-export");
        let transcripts = root.join("transcripts");
        let artifacts = root.join("artifacts");
        let session = uuid::Uuid::new_v4().to_string();
        let epoch = uuid::Uuid::new_v4().to_string();
        let sink = TranscriptSink::create(&transcripts, &session, &epoch).unwrap();
        sink.append(b"\x1b[32mgreen\x1b[0m line\r").unwrap();
        sink.append(b"\nFINAL-MARKER\n").unwrap();

        let export = write_history_export(&transcripts, &artifacts, &session, &epoch).unwrap();
        assert_eq!(
            export.path,
            artifacts
                .join("history-exports")
                .join(format!("{session}-{epoch}.txt"))
        );
        let text = std::fs::read_to_string(&export.path).unwrap();
        assert!(text.starts_with("AgentPane recorded output (read-only)\n"));
        assert!(text.contains(
            "Retained through frame: 2\nAll retained output for this epoch is included."
        ));
        assert!(text.ends_with("green line\nFINAL-MARKER\n"));
        assert!(!text.contains('\u{1b}'));
        assert_eq!(export.high_water_sequence, 2);
        assert_eq!(export.retention["complete"], true);
        assert_eq!(
            validated_history_export(&artifacts, &session, &epoch, &export.export_hash).unwrap(),
            export.path
        );

        let inode = std::fs::metadata(&export.path).unwrap().ino();
        let again = write_history_export(&transcripts, &artifacts, &session, &epoch).unwrap();
        assert_eq!(again.export_hash, export.export_hash);
        assert_eq!(std::fs::metadata(&export.path).unwrap().ino(), inode);

        let mut pager_input = open_bound_history_export(&export.path, &export.export_hash).unwrap();
        sink.append(b"later output\n").unwrap();
        let changed = write_history_export(&transcripts, &artifacts, &session, &epoch).unwrap();
        assert_ne!(changed.export_hash, export.export_hash);
        assert_eq!(changed.high_water_sequence, 3);
        assert_eq!(pager_input.metadata().unwrap().ino(), inode);
        let mut shown = String::new();
        std::io::Read::read_to_string(&mut pager_input, &mut shown).unwrap();
        assert_eq!(
            shown, text,
            "the verified handle keeps the bound snapshot from its first byte after replacement"
        );
        for stale in [
            open_bound_history_export(&export.path, &export.export_hash)
                .map(|_| ())
                .unwrap_err(),
            validated_history_export(&artifacts, &session, &epoch, &export.export_hash)
                .map(|_| ())
                .unwrap_err(),
        ] {
            assert!(
                stale
                    .to_string()
                    .contains("changed after this pane was requested"),
                "{stale:#}"
            );
        }

        // The link target holds exactly the bound bytes, so only refusing to
        // follow the link can reject it.
        let elsewhere = root.join("elsewhere.txt");
        std::fs::write(&elsewhere, changed.text.as_bytes()).unwrap();
        std::fs::remove_file(&changed.path).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &changed.path).unwrap();
        assert!(open_bound_history_export(&changed.path, &changed.export_hash).is_err());
        assert!(
            validated_history_export(&artifacts, &session, &epoch, &changed.export_hash).is_err()
        );
        assert_eq!(reclaim_history_exports(&artifacts).unwrap(), 1);
        assert!(std::fs::symlink_metadata(&changed.path).is_err());
        assert!(transcripts.join(format!("{session}.jsonl")).exists());
        drop(sink);
        let _ = std::fs::remove_dir_all(root);
    }
}
