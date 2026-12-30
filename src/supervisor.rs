use crate::diagnostics::baseline::{Outcome, Stage};
use crate::domain::{
    same_process_start, AttachmentBinding, ExecutableFingerprint, LaunchHandshake,
    ObservedProcessIdentity, PeerProcessIdentity, ProcessGenerationAnchor, ProcessIdentity,
    Provider, RolePeerProvenance, SessionOwner,
};
use crate::providers::{PreparedLaunch, ProviderProcess};
use crate::store::{
    CmuxControl, InputLeasePurpose, MemberIdentity, SessionGeneration, SessionMember, Store,
};
use crate::transcript::{self, AttachmentStamp, Continuity, TranscriptSink};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration, Utc};
use portable_pty::{native_pty_system, MasterPty, PtySize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration as StdDuration, Instant};

const SERVICE_STOP_SETTLING_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
pub(crate) const GRACEFUL_STOP_SECONDS: i64 = 30;

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_KEYBOARD_RELEASE: std::cell::Cell<Option<Box<dyn FnOnce() -> Result<()>>>> =
        const { std::cell::Cell::new(None) };
}

#[derive(Debug, thiserror::Error)]
#[error("The terminal operation may have taken effect. Check Watch before trying again.")]
pub(crate) struct TerminalEffectUncertain;

#[derive(Debug, thiserror::Error)]
#[error("signal verified agent group")]
struct GroupSignalFailed;

#[derive(Clone)]
pub struct Supervisor {
    store: Store,
    transcripts_root: std::path::PathBuf,
    sessions: Arc<RwLock<HashMap<String, SessionEntry>>>,
    #[cfg(test)]
    process_inventory_failure: Arc<RwLock<Option<String>>>,
    #[cfg(test)]
    synthetic_attachments: Arc<RwLock<HashMap<String, AttachmentBinding>>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptOutcome {
    Requested,
    AlreadyRequested,
    Stale,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupRetainedFirstTurnStopTimeoutOutcome {
    Quiescent,
    TimedOut,
    Stale,
}

/// Whether reconciliation actually read the process table. Only `Observed`
/// permits launching, signalling or writing to a process.
#[derive(Debug)]
pub(crate) enum ProcessInventory {
    Observed,
    /// Carries a `ProcessInventoryUnavailable` error.
    Unavailable(anyhow::Error),
}

/// Attached sessions with live exact members, from one inventory taken after
/// reconciliation. When inventory is unknown every attached session counts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SessionInventory {
    Observed(Vec<String>),
    Unknown {
        attached: Vec<String>,
        reason: String,
    },
}

/// One process table read that reconciles, records, reaps and signals nothing.
pub(crate) enum ProcessSnapshot {
    /// Invocations whose exact recorded root process the table showed alive.
    Read(Vec<LiveInvocation>),
    Unavailable,
}

pub(crate) struct LiveInvocation {
    pub(crate) session_id: String,
    pub(crate) owner: SessionOwner,
    pub(crate) transcript_epoch: String,
    pub(crate) process_identity_json: String,
}

/// The operating-system process table could not be read. This is never a
/// fact about one session, so callers keep it apart from subject failures.
#[derive(Debug)]
pub(crate) struct ProcessInventoryUnavailable(anyhow::Error);

impl std::fmt::Display for ProcessInventoryUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("process inventory is unavailable")
    }
}

impl std::error::Error for ProcessInventoryUnavailable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.0)
    }
}

enum AttachedReconciliation {
    /// Every attached root was examined. `unavailable` is set when an exited
    /// root's descendants could not be inventoried and only ambiguity was
    /// recorded.
    Complete {
        inventory_observed: bool,
        unavailable: Option<anyhow::Error>,
    },
    /// A live root could not be inventoried; later roots and interrupt
    /// deadlines were left unreconciled.
    LiveRootUnverified(anyhow::Error),
}

type PtyChild = Box<dyn portable_pty::Child + Send + Sync>;

enum SessionEntry {
    Attached(Arc<SessionHandle>),
    // A startup child can still need a wait after the bounded cleanup window.
    // It has no terminal, input or signal authority.
    Wrapper(PtyChild),
    Helper(std::process::Child),
}

impl SessionEntry {
    fn attached(&self) -> Option<&Arc<SessionHandle>> {
        match self {
            Self::Attached(handle) => Some(handle),
            Self::Wrapper(_) | Self::Helper(_) => None,
        }
    }
}

#[derive(Default)]
enum AgyInspection {
    #[default]
    Idle,
    Checking,
    Unresolved(Option<std::process::Child>),
}

#[derive(Default)]
struct AgyInspectionSlot {
    closed: bool,
    state: AgyInspection,
}

#[derive(Clone, Default)]
pub(crate) struct SessionRegistry {
    sessions: Arc<RwLock<HashMap<String, SessionEntry>>>,
    // Account inspection has wait ownership only, never a task or signal target.
    inspection: Arc<Mutex<AgyInspectionSlot>>,
}

impl SessionRegistry {
    fn inspection(&self) -> std::sync::MutexGuard<'_, AgyInspectionSlot> {
        // An error path must still be able to hand off the only wait handle.
        self.inspection
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn reader_binding(
        &self,
        session: &str,
        epoch: &str,
        process: &str,
        require_eof: bool,
    ) -> Result<Option<(SessionOwner, String)>> {
        let sessions = self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?;
        let Some(entry) = sessions.get(session) else {
            return Ok(None);
        };
        let handle = entry
            .attached()
            .context("Startup cleanup is still pending")?;
        if handle.transcript_epoch != epoch
            || serde_json::to_string(&handle.process)? != process
            || (require_eof && !handle.reader.eof.load(Ordering::Acquire))
        {
            bail!("The terminal does not match the observed invocation.")
        }
        Ok(Some((
            handle.owner.clone(),
            serde_json::to_string(&handle.group_leader)?,
        )))
    }

    pub(crate) fn reader_open(
        &self,
        session: &str,
        owner: &SessionOwner,
        epoch: &str,
        process: Option<&str>,
        anchor: Option<&str>,
        capture_settled: bool,
    ) -> Result<bool> {
        let sessions = self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?;
        let Some(entry) = sessions.get(session) else {
            return Ok(false);
        };
        let Some(handle) = entry.attached() else {
            return Ok(true);
        };
        Ok(!capture_settled
            || handle.owner != *owner
            || handle.transcript_epoch != epoch
            || Some(serde_json::to_string(&handle.process)?.as_str()) != process
            || Some(serde_json::to_string(&handle.group_leader)?.as_str()) != anchor
            || !handle.reader.eof.load(Ordering::Acquire))
    }
}

#[derive(Default)]
struct TerminalReader {
    writer: Option<transcript::WriterIdentity>,
    private_output: bool,
    input_failed: AtomicBool,
    eof: AtomicBool,
    failed: AtomicBool,
    root_exit: std::sync::OnceLock<Instant>,
}

pub(crate) struct AttachmentPoll {
    pub(crate) page: crate::domain::TranscriptPage,
    pub(crate) stamp: Option<AttachmentStamp>,
    pub(crate) private_output: bool,
}

pub(crate) struct InputEvidence<'a> {
    pub(crate) stamp: Option<&'a AttachmentStamp>,
    pub(crate) notice: Option<&'a str>,
    pub(crate) acknowledged: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InputOutcome {
    Written,
    Held,
}

impl InputOutcome {
    pub(crate) fn admit(
        reserved: bool,
        status: Continuity,
        write: impl FnOnce() -> Result<()>,
    ) -> Result<Self> {
        match status {
            Continuity::Current => write().map(|()| Self::Written),
            _ if reserved => Err(TerminalEffectUncertain.into()),
            _ => Ok(Self::Held),
        }
    }
}

impl TerminalReader {
    fn from_startup(capture: &StartupCapture) -> Self {
        Self {
            writer: Some(capture.transcript.writer_identity()),
            private_output: capture.private_output,
            input_failed: AtomicBool::new(!matches!(capture.read, StartupRead::Capturing)),
            ..Self::default()
        }
    }

    fn active(&self) -> bool {
        !self.input_failed.load(Ordering::Acquire)
            && !self.eof.load(Ordering::Acquire)
            && self.root_exit.get().is_none()
    }

    fn healthy(&self, stamp: &AttachmentStamp) -> bool {
        // A withheld writer never appends. Even a repair before the first
        // poll can leave a zero cursor without proving an untouched file.
        self.writer
            .as_ref()
            .is_some_and(|writer| stamp.belongs_to(writer))
            && (!self.private_output || stamp.unchanged_since_open)
            && self.active()
    }

    fn check(&self, proof: &InputEvidence<'_>, epoch: &str, wait: bool) -> Result<Continuity> {
        if self.private_output {
            if proof.notice.is_none() || proof.notice != proof.acknowledged {
                bail!("Private setup hides terminal output. Reconnect with a matching AgentPane client to type.")
            }
        } else if proof.acknowledged.is_some() {
            bail!("The terminal changed. Reconnect before typing.")
        }
        let Some(stamp) = proof.stamp else {
            return Ok(Continuity::Lost);
        };
        let status = stamp.check(epoch, self.private_output, wait);
        Ok(if self.healthy(stamp) {
            status
        } else {
            Continuity::Lost
        })
    }
}

struct SessionHandle {
    session_id: String,
    owner: SessionOwner,
    transcript_epoch: String,
    process: ProcessIdentity,
    group_leader: ProcessGenerationAnchor,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    input: Mutex<Box<dyn Write + Send>>,
    io_boundary: Mutex<KeyboardStream>,
    known_members: Mutex<HashMap<u32, String>>,
    first_stop_requested_at: Mutex<Option<std::time::Instant>>,
    codex_helper_image: Option<Mutex<Option<ExecutableFingerprint>>>,
    codex_helper_identity: Mutex<Option<NativeHelperIdentity>>,
    role_mcp_helper: Mutex<Option<RoleMcpHelper>>,
    manager_notice: tokio::sync::Notify,
    agy_turn: Mutex<Option<crate::providers::agy_launch::RoleSession>>,
    reader_pending: Arc<AtomicBool>,
    reader: TerminalReader,
    _master: Mutex<Option<Box<dyn MasterPty + Send>>>,
}

impl SessionHandle {
    fn capture_failure(&self, store: &Store, reason: std::fmt::Arguments<'_>) {
        // Admission must stop even if the failure update is delayed or ignored.
        self.reader.input_failed.store(true, Ordering::Release);
        if let Err(error) = store.record_capture_failure(
            &self.session_id,
            &self.transcript_epoch,
            &reason.to_string(),
        ) {
            tracing::error!(session_id = %self.session_id, %error, "capture failure persistence also failed");
        }
    }
}

// Bracketed paste markers can straddle reads on the same PTY. Retain only
// control state for this invocation, never the operator's input.
#[derive(Clone, Copy, Default)]
struct KeyboardStream {
    pasting: bool,
    matched: usize,
    uncertain: bool,
}

impl KeyboardStream {
    fn has_submission(&mut self, bytes: &[u8]) -> bool {
        if self.uncertain {
            return false;
        }
        let mut submitted = false;
        for &byte in bytes {
            let marker = if self.pasting {
                b"\x1b[201~"
            } else {
                b"\x1b[200~"
            };
            if marker.get(self.matched) == Some(&byte) {
                self.matched += 1;
                if self.matched == marker.len() {
                    self.pasting = !self.pasting;
                    self.matched = 0;
                }
            } else {
                self.matched = usize::from(byte == 0x1b);
                submitted |= !self.pasting && matches!(byte, b'\r' | b'\n');
            }
        }
        submitted
    }
}

struct ReaderPending(Arc<AtomicBool>);

impl Drop for ReaderPending {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn set_nonblocking(fd: &impl AsRawFd) -> std::io::Result<()> {
    let fd = fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

enum StartupCursor {
    Ordinary,
    Deferred(Option<u64>),
    Published,
}

enum StartupRead {
    Capturing,
    Failed(String),
    UnconfirmedFailure(String),
}

struct StartupCapture {
    reader: Option<std::fs::File>,
    private_output: bool,
    transcript: TranscriptSink,
    store: Store,
    session_id: String,
    transcript_epoch: String,
    read: StartupRead,
    cursor: StartupCursor,
    launch_anchor: std::path::PathBuf,
    wait_failed: bool,
    reaped: bool,
    leader: Option<ProcessGenerationAnchor>,
    provider: Option<ProcessGenerationAnchor>,
    observed: Vec<ProcessInfo>,
}

impl StartupCapture {
    fn new(
        master: &dyn MasterPty,
        transcript: TranscriptSink,
        store: Store,
        session_id: &str,
        transcript_epoch: &str,
        launch_anchor: &std::path::Path,
    ) -> Result<Self> {
        let fd = master
            .as_raw_fd()
            .context("PTY has no readable descriptor")?;
        // Own the descriptor even if failure cleanup drops the session master.
        let reader = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?;
        let (private_output, dedicated): (bool, bool) = store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN task_workspace_plans p ON p.task_id=a.task_id
             WHERE s.id=?1 AND p.reserved_base IS NOT NULL AND
                (json_array_length(p.review_json,'$.copies')>0 OR json_array_length(p.review_json,'$.commands')>0)),
             EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id
             JOIN resume_invocations i ON i.session_id=s.id AND i.transcript_epoch=s.transcript_epoch
               AND i.resume_ordinal=s.resume_count AND i.state='spawning'
               AND i.prior_transcript_epoch!=s.transcript_epoch
             JOIN trip_review_resumes m ON m.invocation_id=i.id AND m.dedicated=1
             JOIN review_requests r ON r.id=m.request_id AND r.session_id=s.id
               AND r.role_generation_id=g.id AND r.attempt_id=a.id AND r.settings_revision=g.config_revision
               AND r.review_kind='code' AND r.candidate_hash=a.candidate_hash
               AND r.delivery_state='launching' AND r.budget_spent_at IS NULL AND r.ambiguity_state='none'
               AND r.verdict IS NULL
             WHERE s.id=?1 AND s.transcript_epoch=?2 AND s.status='launch_reserved' AND s.launch_state='spawning'
               AND s.validation_cell IS NULL AND g.role='code_reviewer' AND g.status='launch_reserved'
               AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings w WHERE w.attempt_id=a.id AND w.family='single_agent')
               AND r.id=CASE WHEN json_valid(s.invocation_input_json)
                         THEN json_extract(s.invocation_input_json,'$.review_request_id') END)",
            [session_id, transcript_epoch],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(Self {
            private_output,
            reader: Some(std::fs::File::from(reader)),
            transcript,
            store,
            session_id: session_id.to_owned(),
            transcript_epoch: transcript_epoch.to_owned(),
            read: StartupRead::Capturing,
            cursor: if dedicated {
                StartupCursor::Deferred(None)
            } else {
                StartupCursor::Ordinary
            },
            launch_anchor: launch_anchor.to_path_buf(),
            wait_failed: false,
            reaped: false,
            leader: None,
            provider: None,
            observed: Vec::new(),
        })
    }

    fn observe_members(&mut self, inventory: &[ProcessInfo]) {
        let Some(leader) = &self.leader else {
            return;
        };
        let mut known = self
            .observed
            .iter()
            .map(|row| (row.pid, row.start.clone()))
            .chain(
                [Some(leader), self.provider.as_ref()]
                    .into_iter()
                    .flatten()
                    .map(|anchor| (anchor.pid, anchor.native_start_marker.clone())),
            )
            .collect();
        for row in retain_members(&mut known, leader, leader.process_group_id, inventory) {
            if !self.has_observed(row) {
                self.observed.push(row.clone());
            }
        }
    }

    fn has_observed(&self, row: &ProcessInfo) -> bool {
        self.observed
            .iter()
            .any(|seen| seen.pid == row.pid && same_process_start(&seen.start, &row.start))
    }

    fn observed_identities(&self) -> Vec<ObservedProcessIdentity> {
        self.observed.iter().cloned().map(Into::into).collect()
    }

    fn exit_diagnostic(&self) -> Option<String> {
        let bytes = std::fs::read(&self.launch_anchor).ok()?;
        let LaunchHandshake::ProviderExited {
            leader,
            provider,
            exit_code,
            signal,
        } = serde_json::from_slice(&bytes).ok()?
        else {
            return None;
        };
        let valid_status = match (exit_code, signal) {
            (Some(code), None) => (0..=255).contains(&code),
            (None, Some(signal)) => (1..=127).contains(&signal),
            _ => false,
        };
        if self.leader.as_ref() != Some(&leader)
            || self
                .provider
                .as_ref()
                .is_some_and(|expected| expected != &provider)
            || provider.pid <= 1
            || provider.pid == leader.pid
            || provider.process_group_id != leader.process_group_id
            || provider.boot_identity != leader.boot_identity
            || provider.native_start_marker.is_empty()
            || !valid_status
        {
            return None;
        }
        Some(format!(
            "wrapper observed provider exit: code={exit_code:?}, signal={signal:?}"
        ))
    }

    fn drain_until_wrapper_exit(
        &mut self,
        child: &mut dyn portable_pty::Child,
        deadline: std::time::Instant,
    ) {
        // Reaping can precede the wrapper's wait receipt; retain the startup deadline.
        while std::time::Instant::now() < deadline {
            self.drain_available();
            match child.try_wait() {
                Ok(None) => {}
                Ok(Some(_)) => {
                    self.reaped = true;
                    break;
                }
                Err(_) => {
                    self.wait_failed = true;
                    break;
                }
            }
            std::thread::yield_now();
        }
    }

    fn record_failure(&mut self, reason: &str) {
        if !matches!(self.read, StartupRead::Capturing) {
            return;
        }
        self.read = match self.persist_failure(reason) {
            Ok(()) => StartupRead::Failed(reason.to_owned()),
            Err(error) => {
                tracing::error!(session_id = %self.session_id, %error, "startup capture failure persistence failed");
                StartupRead::UnconfirmedFailure(format!(
                    "{reason} Startup failure could not be saved."
                ))
            }
        };
    }

    fn persist_failure(&self, reason: &str) -> Result<()> {
        self.store
            .record_capture_failure(&self.session_id, &self.transcript_epoch, reason)?;
        self.store.lock()?.query_row(
            "SELECT 1 FROM sessions WHERE id=?1 AND transcript_epoch=?2
             AND capture_state='failed' AND capture_error=?3",
            rusqlite::params![self.session_id, self.transcript_epoch, reason],
            |_| Ok(()),
        )?;
        Ok(())
    }

    fn require_recorded(&self) -> std::io::Result<()> {
        if let StartupRead::UnconfirmedFailure(reason) = &self.read {
            return Err(std::io::Error::other(reason.clone()));
        }
        Ok(())
    }

    fn finish_refusal(&mut self, mut failure: SpawnFailure) -> SpawnFailure {
        let SpawnFailure::ProvenNondelivery {
            spent: true,
            owned_process_state,
            reason,
            ..
        } = &mut failure
        else {
            return failure;
        };
        let OwnedProcessState::Quiescent {
            root_pid,
            process_group_id,
            members,
        } = owned_process_state
        else {
            return failure;
        };
        self.drain_available();
        match &self.read {
            StartupRead::Capturing => drop(self.reader.take()),
            StartupRead::Failed(error) | StartupRead::UnconfirmedFailure(error) => {
                *owned_process_state = OwnedProcessState::Uncertain {
                    root_pid: *root_pid,
                    process_group_id: *process_group_id,
                    members: std::mem::take(members),
                };
                reason.push_str(&format!(" {error}"));
            }
        }
        failure
    }

    fn write_cursor(&self, sequence: u64) -> Result<()> {
        if self.store.lock()?.execute(
            "UPDATE sessions SET transcript_last_sequence=?1,updated_at=?2
             WHERE id=?3 AND transcript_epoch=?4 AND status='launch_reserved' AND launch_state='spawning'",
            rusqlite::params![sequence, Utc::now().to_rfc3339(), self.session_id, self.transcript_epoch],
        )? != 1 {
            bail!("Could not confirm the startup transcript position.")
        }
        Ok(())
    }

    // A retained review keeps its predecessor's cursor until provider exposure.
    fn publish_cursor(&mut self) -> Result<()> {
        if let StartupCursor::Deferred(sequence) = self.cursor {
            self.cursor = StartupCursor::Published;
            if let Some(sequence) = sequence {
                if let Err(error) = self.write_cursor(sequence) {
                    self.record_failure(&format!("startup transcript cursor failure: {error:#}"));
                    return Err(error);
                }
            }
        }
        self.require_recorded()?;
        Ok(())
    }

    fn drain_available(&mut self) {
        let mut buffer = [0_u8; 16 * 1024];
        // Never wait for a still-live, unaccepted process to finish its output.
        for _ in 0..64 {
            let Some(reader) = self.reader.as_mut() else {
                return;
            };
            let mut readiness = libc::pollfd {
                fd: reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut readiness, 1, 0) };
            if ready == 0 {
                return;
            }
            if ready < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                self.record_failure(&format!("startup PTY poll failure: {error}"));
                return;
            }
            match reader.read(&mut buffer) {
                Ok(0) => return,
                // portable-pty also treats a closed Unix slave's EIO as EOF.
                Err(error) if error.raw_os_error() == Some(libc::EIO) => return,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    self.record_failure(&format!("startup PTY read failure: {error}"));
                    return;
                }
                Ok(_) if self.private_output || !matches!(self.read, StartupRead::Capturing) => {}
                Ok(count) => match self.transcript.append(&buffer[..count]) {
                    Ok(Some(frame)) => {
                        if let StartupCursor::Deferred(sequence) = &mut self.cursor {
                            *sequence = Some(frame.sequence);
                        } else if let Err(error) = self.write_cursor(frame.sequence) {
                            self.record_failure(&format!(
                                "startup transcript cursor failure: {error:#}"
                            ));
                        }
                    }
                    Ok(None) => self.record_failure("startup transcript writer was replaced"),
                    Err(error) => {
                        self.record_failure(&format!("startup transcript sink failure: {error:#}"));
                    }
                },
            }
        }
    }
}

impl Drop for StartupCapture {
    fn drop(&mut self) {
        if self.reader.is_some() {
            self.drain_available();
            if let Err(error) = self.publish_cursor() {
                tracing::warn!(session_id = %self.session_id, error = %error, "startup transcript publication failed");
            }
            self.record_failure("PTY capture stopped before verified reader ownership");
        }
    }
}

fn setup_stop_timeout_receipt_matches_handle(
    receipt: &crate::store::SetupRetainedFirstTurnStopTimeoutReceipt,
    handle: &SessionHandle,
) -> bool {
    handle.session_id == receipt.session_id
        && handle.owner.is_role_generation(&receipt.generation_id)
        && handle.transcript_epoch == receipt.transcript_epoch
        && serde_json::to_string(&handle.process).ok().as_deref()
            == Some(receipt.process_identity_json.as_str())
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NativeHelperIdentity {
    pid: u32,
    native_start_marker: String,
}

#[derive(Clone, Debug)]
struct RoleMcpHelper {
    image: ExecutableFingerprint,
    identity: NativeHelperIdentity,
    keyboard_returned: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ProcessInfo {
    pub(crate) pid: u32,
    pub(crate) ppid: u32,
    pub(crate) pgid: i32,
    pub(crate) start: String,
    command: String,
}

pub(crate) fn peer_matches_managed_identity_or_descendant(
    peer: &PeerProcessIdentity,
    inventory: &[ProcessInfo],
    managed_members: &HashMap<u32, String>,
) -> Result<bool> {
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let observed = by_pid.get(&peer.pid).ok_or_else(|| {
        anyhow!(
            "process inventory cannot establish identity for control peer PID {}",
            peer.pid
        )
    })?;
    if !same_process_start(&observed.start, &peer.native_start_marker) {
        Stage::PeerMismatch.start().finish(Outcome::Mismatch);
        bail!("control peer changed before ancestry validation")
    }
    let mut current = peer.pid;
    let mut visited = HashSet::new();
    while current > 1 && visited.insert(current) {
        let info = by_pid.get(&current).ok_or_else(|| {
            anyhow!("process inventory cannot establish ancestry for PID {current}")
        })?;
        if managed_members
            .get(&current)
            .is_some_and(|start| same_process_start(start, &info.start))
        {
            return Ok(true);
        }
        current = info.ppid;
    }
    Ok(false)
}

/// A positive proof captured once while the foreground host starts.  Merely
/// being able to reach cmux later is not a routing authority: the same exact
/// ancestor executable and start identity must still exist before an automatic
/// create, health, or focus call is allowed.
#[derive(Clone, Debug)]
pub(crate) struct CmuxHostAncestry {
    pid: u32,
    native_start_marker: String,
    executable: std::path::PathBuf,
}

impl CmuxHostAncestry {
    pub(crate) fn remains_current(&self) -> bool {
        let Ok(inventory) = inventory_for(Stage::CmuxInventory) else {
            return false;
        };
        let by_pid = inventory
            .iter()
            .map(|process| (process.pid, process))
            .collect::<HashMap<_, _>>();
        let mut current = std::process::id();
        let mut visited = HashSet::new();
        while current > 1 && visited.insert(current) {
            let Some(process) = by_pid.get(&current) else {
                return false;
            };
            if current == self.pid {
                return same_process_start(&process.start, &self.native_start_marker)
                    && process_executable_path(self.pid)
                        .map(|path| path == self.executable)
                        .unwrap_or(false);
            }
            current = process.ppid;
        }
        false
    }

    pub(crate) fn verified_executable(&self) -> Option<std::path::PathBuf> {
        (self.executable.is_absolute() && self.remains_current()).then(|| self.executable.clone())
    }
}

pub(crate) fn capture_cmux_host_ancestry() -> Option<CmuxHostAncestry> {
    let inventory = inventory_for(Stage::CmuxInventory).ok()?;
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let mut current = std::process::id();
    let mut visited = HashSet::new();
    while current > 1 && visited.insert(current) {
        let process = by_pid.get(&current)?;
        if current != std::process::id() && !process.start.trim().is_empty() {
            if let Ok(executable) = process_executable_path(current) {
                if executable.file_name().and_then(|name| name.to_str()) == Some("cmux") {
                    return Some(CmuxHostAncestry {
                        pid: current,
                        native_start_marker: process.start.clone(),
                        executable,
                    });
                }
            }
        }
        current = process.ppid;
    }
    None
}

#[derive(Clone, Debug)]
pub(crate) struct PairedCmuxProof {
    pid: u32,
    start: String,
    executable: std::path::PathBuf,
    service_boot: String,
}

impl PairedCmuxProof {
    pub(crate) fn capture(peer: &PeerProcessIdentity, service_boot: &str) -> Result<Self> {
        let inventory = inventory_for(Stage::CmuxInventory)?;
        let by_pid = inventory
            .iter()
            .map(|process| (process.pid, process))
            .collect::<HashMap<_, _>>();
        let connector = by_pid
            .get(&peer.pid)
            .context("Pairing client exited before ancestry capture")?;
        if !same_process_start(&connector.start, &peer.native_start_marker) {
            bail!("Pairing client generation changed")
        }
        let mut current = connector.ppid;
        let mut visited = HashSet::new();
        while current > 1 && visited.insert(current) {
            let process = by_pid
                .get(&current)
                .context("Cannot establish the pairing client's complete ancestry")?;
            let executable = process_executable_path(current)?;
            if executable.file_name().and_then(|name| name.to_str()) == Some("cmux") {
                validate_cmux_bundle(&executable)?;
                let start = paired_generation_start(current)?;
                let observed = start_marker_for(current, Stage::CmuxPid)?;
                if !same_process_start(&observed, &process.start) {
                    bail!("cmux restarted during pairing")
                }
                let proof = Self {
                    pid: current,
                    start,
                    executable,
                    service_boot: service_boot.into(),
                };
                let refreshed = inventory_for(Stage::CmuxInventory)?;
                let mut ancestor = peer.pid;
                let mut seen = HashSet::new();
                while ancestor > 1 && ancestor != proof.pid && seen.insert(ancestor) {
                    ancestor = refreshed
                        .iter()
                        .find(|process| process.pid == ancestor)
                        .context("Pairing ancestry changed during capture")?
                        .ppid;
                }
                if ancestor != proof.pid || proof.verified_executable(service_boot).is_none() {
                    bail!("cmux generation or ancestry changed during pairing")
                }
                return Ok(proof);
            }
            current = process.ppid;
        }
        bail!("Run agentpane service pair-cmux from a terminal in the installed cmux app. Automatic routing still requires cmux endpoint access; manual agentpane attach remains available.")
    }

    pub(crate) fn verified_executable(&self, service_boot: &str) -> Option<std::path::PathBuf> {
        if self.service_boot != service_boot
            || validate_cmux_bundle(&self.executable).is_err()
            || !paired_generation_start(self.pid)
                .ok()
                .zip(process_executable_path(self.pid).ok())
                .is_some_and(|(start, executable)| {
                    self.matches_current(service_boot, &start, &executable)
                })
        {
            return None;
        }
        if paired_generation_start(self.pid).ok().as_deref() != Some(self.start.as_str()) {
            return None;
        }
        Some(self.executable.clone())
    }

    fn matches_current(
        &self,
        service_boot: &str,
        start: &str,
        executable: &std::path::Path,
    ) -> bool {
        self.service_boot == service_boot && start == self.start && executable == self.executable
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn paired_generation_start(pid: u32) -> Result<String> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    // The kernel writes the complete fixed SDK structure or the call fails.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    if written != size as i32 {
        bail!("Cannot verify the exact process generation with the kernel")
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid
        || info.pbi_uid != unsafe { libc::geteuid() }
        || info.pbi_start_tvsec == 0
    {
        bail!("Kernel process identity is unavailable or belongs to another user")
    }
    Ok(format!(
        "{}:{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn paired_generation_start(_pid: u32) -> Result<String> {
    bail!("cmux pairing requires the supported macOS kernel identity")
}

#[cfg(test)]
pub(crate) fn assert_paired_cmux_generation_contract() {
    let executable = std::path::PathBuf::from("/Applications/cmux.app/Contents/MacOS/cmux");
    let proof = PairedCmuxProof {
        pid: 4243,
        start: "100:1".into(),
        executable: executable.clone(),
        service_boot: "service-one".into(),
    };
    // Connector lifetime is intentionally absent after the capture boundary.
    assert!(proof.matches_current("service-one", &proof.start, &executable));
    assert!(!proof.matches_current("service-two", &proof.start, &executable));
    assert!(!proof.matches_current("service-one", "100:2", &executable));
    assert!(!proof.matches_current(
        "service-one",
        &proof.start,
        std::path::Path::new("/usr/local/bin/cmux")
    ));
    assert!(validate_cmux_bundle(std::path::Path::new("/usr/local/bin/cmux")).is_err());
}

fn validate_cmux_bundle(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let (home, _, uid) = crate::service::owner_identity()?;
    let system = std::path::PathBuf::from("/Applications/cmux.app/Contents/MacOS/cmux");
    let personal = home.join("Applications/cmux.app/Contents/MacOS/cmux");
    if path != system && path != personal {
        bail!("Unsupported cmux installation path: use /Applications/cmux.app or your home Applications/cmux.app; a PATH executable is not a pairing proof")
    }
    let mut current = path;
    loop {
        let metadata = std::fs::symlink_metadata(current)?;
        // macOS's system Applications container is root:admin (80), commonly
        // 0775. Only this exact privileged container may be group-writable;
        // every bundle/executable and personal Applications component stays strict.
        let system_container = current == std::path::Path::new("/Applications")
            && metadata.uid() == 0
            && metadata.gid() == 80
            && metadata.mode() & 0o7777 == 0o775;
        if metadata.file_type().is_symlink()
            || ![0, uid].contains(&metadata.uid())
            || (metadata.mode() & 0o022 != 0 && !system_container)
            || (current != path && !metadata.is_dir())
        {
            bail!("cmux bundle path has untrusted ownership or writable components")
        }
        if current == path && !metadata.is_file() {
            bail!("cmux executable is not a regular file")
        }
        if current == home || current == std::path::Path::new("/Applications") {
            break;
        }
        current = current.parent().context("cmux bundle path is incomplete")?;
    }
    if std::fs::canonicalize(path)? != path {
        bail!("cmux bundle resolves to a different path")
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn current_process_cmux_ancestry_for_tests() -> Result<CmuxHostAncestry> {
    let pid = std::process::id();
    Ok(CmuxHostAncestry {
        pid,
        native_start_marker: native_start_marker(pid)?,
        executable: process_executable_path(pid)?,
    })
}

impl From<&ProcessInfo> for SessionMember {
    fn from(process: &ProcessInfo) -> Self {
        Self {
            pid: process.pid,
            parent: Some(process.ppid),
            group: process.pgid,
            start: process.start.clone(),
        }
    }
}

impl From<ProcessInfo> for ObservedProcessIdentity {
    fn from(process: ProcessInfo) -> Self {
        Self {
            pid: process.pid,
            parent_pid: process.ppid,
            process_group_id: process.pgid,
            native_start_marker: process.start,
        }
    }
}

#[derive(Debug)]
pub enum SpawnFailure {
    ProvenNondelivery {
        spent: bool,
        reason: String,
        target_held: bool,
        owned_process_state: OwnedProcessState,
        inventory_unavailable: Option<anyhow::Error>,
    },
    DeliveryUnknown {
        reason: String,
        root_pid: Option<u32>,
        process_group_id: Option<i32>,
        members: Vec<ObservedProcessIdentity>,
    },
}

#[derive(Debug)]
pub enum OwnedProcessState {
    Quiescent {
        root_pid: Option<u32>,
        process_group_id: Option<i32>,
        members: Vec<ObservedProcessIdentity>,
    },
    Uncertain {
        root_pid: Option<u32>,
        process_group_id: Option<i32>,
        members: Vec<ObservedProcessIdentity>,
    },
}

impl OwnedProcessState {
    pub fn is_quiescent(&self) -> bool {
        matches!(self, Self::Quiescent { .. })
    }

    pub fn evidence(&self) -> (Option<u32>, Option<i32>, &[ObservedProcessIdentity]) {
        match self {
            Self::Quiescent {
                root_pid,
                process_group_id,
                members,
            }
            | Self::Uncertain {
                root_pid,
                process_group_id,
                members,
            } => (*root_pid, *process_group_id, members),
        }
    }
}

impl SpawnFailure {
    pub(crate) fn proven(error: impl std::fmt::Display) -> Self {
        Self::nondelivery(error, false, false)
    }

    fn after_intent(error: impl Into<anyhow::Error>) -> Self {
        Self::admission(error.into(), true)
    }

    fn admission(error: anyhow::Error, spent: bool) -> Self {
        let target_held = crate::delivery::target::gate::held(&error);
        Self::nondelivery(error, spent, target_held)
    }

    fn nondelivery(error: impl std::fmt::Display, spent: bool, target_held: bool) -> Self {
        Self::ProvenNondelivery {
            spent,
            target_held,
            reason: error.to_string(),
            owned_process_state: OwnedProcessState::Quiescent {
                root_pid: None,
                process_group_id: None,
                members: Vec::new(),
            },
            inventory_unavailable: None,
        }
    }

    fn inventory_unavailable(error: anyhow::Error) -> Self {
        Self::ProvenNondelivery {
            spent: false,
            target_held: false,
            reason: "no agent was started because the process table could not be read".into(),
            owned_process_state: OwnedProcessState::Quiescent {
                root_pid: None,
                process_group_id: None,
                members: Vec::new(),
            },
            inventory_unavailable: Some(error),
        }
    }

    pub fn reason(&self) -> &str {
        match self {
            Self::ProvenNondelivery { reason, .. } | Self::DeliveryUnknown { reason, .. } => reason,
        }
    }
}

impl std::fmt::Display for SpawnFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason())
    }
}

impl std::error::Error for SpawnFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ProvenNondelivery {
                target_held: true, ..
            } => Some(&crate::delivery::target::gate::Held),
            Self::ProvenNondelivery {
                inventory_unavailable: Some(error),
                ..
            } => Some(&**error),
            _ => None,
        }
    }
}

#[derive(PartialEq)]
pub(crate) struct StopTarget {
    pub(crate) session: String,
    owner: SessionOwner,
    epoch: String,
    ordinal: i64,
    process: ProcessIdentity,
    leader: ProcessGenerationAnchor,
    attempt: Option<String>,
    task: Option<String>,
    version: Option<i64>,
    requested_at: Option<String>,
    recovery: Option<String>,
    authority: Option<String>,
    setup_stop: Option<String>,
    pub(crate) reservation: Option<String>,
    pub(crate) ending: bool,
}

#[cfg(target_os = "linux")]
fn stop_generation_start(pid: u32) -> Result<String> {
    let mut stat = [0; 1024];
    let len = std::fs::File::open(format!("/proc/{pid}/stat"))?.read(&mut stat)?;
    // The command in field 2 can itself contain spaces and closing parentheses.
    let end = stat[..len]
        .iter()
        .rposition(|b| *b == b')')
        .context("Invalid kernel process identity for Stop")?;
    let start = std::str::from_utf8(&stat[end + 1..len])?
        .split_ascii_whitespace()
        .nth(19)
        .context("Missing kernel start time for Stop")?
        .parse::<u64>()?;
    if start == 0 {
        bail!("Unknown kernel start time for Stop.")
    }
    Ok(start.to_string())
}

#[cfg(not(target_os = "linux"))]
use self::paired_generation_start as stop_generation_start;

#[derive(PartialEq)]
struct StopGeneration {
    leader: String,
    provider: String,
}

impl StopGeneration {
    fn observe(target: &StopTarget) -> Result<Self> {
        let leader = stop_generation_start(target.leader.pid)?;
        let provider = if target.process.pid == target.leader.pid {
            leader.clone()
        } else {
            stop_generation_start(target.process.pid)?
        };
        Ok(Self { leader, provider })
    }

    fn require_unchanged(&self, current: &Self) -> Result<()> {
        if self != current || self.leader.is_empty() || self.provider.is_empty() {
            bail!("The recorded process generation changed before Stop.")
        }
        Ok(())
    }
}

impl StopTarget {
    pub(crate) fn setup_manager(store: &Store, setup: &str) -> Result<Option<Self>> {
        use rusqlite::OptionalExtension;

        let db = store.lock()?;
        let session: Option<String> = db.query_row(
            "SELECT s.id FROM trip_setup_operations o
             JOIN role_generations g ON g.attempt_id=o.discovery_attempt_id AND g.role='manager'
             JOIN sessions s ON s.role_generation_id=g.id
             WHERE o.id=?1 AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
             ORDER BY s.created_at DESC,s.rowid DESC LIMIT 1",
            [setup], |row| row.get(0),
        ).optional()?;
        session.map(|id| Self::read(&db, &id)).transpose()
    }

    pub(crate) fn read(db: &rusqlite::Connection, session: &str) -> Result<Self> {
        let owner = crate::store::session_owner_in(db, session)?;
        let (epoch, ordinal, process, anchor, attempt, task, version, requested_at,
            recovery, ending, authority, setup_stop, reservation) =
            db.query_row(
                "SELECT s.transcript_epoch,s.resume_count,s.process_identity_json,s.recovery_anchor_json,
                    g.attempt_id,t.id,t.version,s.interrupt_requested_at,
                    (SELECT r.id FROM recovery_records r WHERE r.session_id=s.id AND r.attempt_id=g.attempt_id
                       AND r.state='attention_required' AND r.process_identity_json=s.process_identity_json
                       AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'
                       AND json_extract(r.detail_json,'$.role_generation_id')=g.id
                       AND json_extract(r.detail_json,'$.transcript_epoch')=s.transcript_epoch
                       AND json_extract(r.detail_json,'$.interrupt_requested_at')=s.interrupt_requested_at
                       ORDER BY r.rowid DESC LIMIT 1),
                    EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=g.attempt_id),
                    g.authority_generation,
                    (SELECT json_array(c.id,c.requested_operation_id) FROM controls c
                       WHERE c.attempt_id=g.attempt_id AND c.kind='setup_manager_change'
                         AND c.state='held' ORDER BY c.created_at DESC LIMIT 1),
                    (SELECT json_array(o.operation_id,o.request_hash) FROM audit_events e
                       JOIN operation_receipts o ON o.operation_id=e.operation_id
                         AND o.actor_key='human_control'
                       WHERE e.entity_kind='session' AND e.entity_id=s.id
                         AND ((e.event_code='session.graceful_stop.recovery_reserved'
                           AND o.operation_kind='session_stop_recovery'
                           AND json_extract(o.result_json,'$.state')='stop_recovery_reserved')
                         OR (e.event_code='session.failure_stop.reserved'
                           AND o.operation_kind='human_command'
                           AND json_extract(o.result_json,'$.state')='stop_recovery_required'
                           AND EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=g.attempt_id
                             AND c.id=json_extract(o.result_json,'$.detail.control_id')
                             AND c.kind='pause_after_role' AND c.state='requested'
                             AND c.requested_operation_id=o.operation_id)))
                       ORDER BY e.rowid DESC LIMIT 1)
                 FROM sessions s LEFT JOIN role_generations g ON g.id=s.role_generation_id
                 LEFT JOIN attempts a ON a.id=g.attempt_id LEFT JOIN tasks t ON t.id=a.task_id
                 WHERE s.id=?1 AND s.status IN ('running','interrupt_requested','recovery_required')
                   AND s.launch_boot_identity=json_extract(s.recovery_anchor_json,'$.boot_identity')
                   AND s.recovery_root_pid=json_extract(s.recovery_anchor_json,'$.pid')
                   AND s.recovery_process_group_id=json_extract(s.recovery_anchor_json,'$.process_group_id')
                   AND (s.resume_count=0 OR EXISTS(SELECT 1 FROM resume_invocations ri
                     WHERE ri.session_id=s.id AND ri.transcript_epoch=s.transcript_epoch
                       AND ri.resume_ordinal=s.resume_count AND ri.process_identity_json=s.process_identity_json
                       AND ri.state IN ('running','delivery_unknown')))",
                [session],
                |r| Ok((r.get(0)?,r.get(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,
                    r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,
                    r.get(10)?,r.get(11)?,r.get(12)?)),
            ).context("The managed agent changed. Refresh Watch before requesting a stop.")?;
        let process: ProcessIdentity = serde_json::from_str(&process)?;
        let leader: ProcessGenerationAnchor = serde_json::from_str(&anchor)?;
        crate::store::require_current_anchor(db, session, &leader)?;
        if !dedicated_group(leader.pid, leader.process_group_id)
            || process.pid <= 1
            || i32::try_from(process.pid).is_err()
            || process.process_group_id != leader.process_group_id
            || (process.pid == leader.pid
                && !same_process_start(&process.native_start_marker, &leader.native_start_marker))
            || process.native_start_marker.trim().is_empty()
            || leader.native_start_marker.trim().is_empty()
        {
            bail!("The recorded process group is unsafe to stop.")
        }
        Ok(Self {
            session: session.to_owned(),
            owner,
            epoch,
            ordinal,
            process,
            leader,
            attempt,
            task,
            version,
            requested_at,
            recovery,
            ending,
            authority,
            setup_stop,
            reservation,
        })
    }

    fn matches(&self, handle: &SessionHandle) -> bool {
        self.session == handle.session_id
            && self.owner == handle.owner
            && self.epoch == handle.transcript_epoch
            && self.process == handle.process
            && self.leader == handle.group_leader
    }

    pub(crate) fn recheck(&self, db: &rusqlite::Connection) -> Result<()> {
        if Self::read(db, &self.session)? != *self {
            bail!("The reviewed Stop target changed. Refresh recovery.")
        }
        Ok(())
    }

    pub(crate) fn require_recovery(&self, db: &rusqlite::Connection) -> Result<()> {
        if self.recovery.is_none() || self.requested_at.is_none() {
            bail!("The original Stop deadline changed. Refresh recovery.")
        }
        if self.ending {
            Supervisor::end_stop_target(
                db,
                &self.session,
                self.owner.id(),
                &self.epoch,
                &serde_json::to_value(&self.process)?,
            )?;
        }
        Ok(())
    }
}

impl Supervisor {
    pub fn new(store: Store, transcripts_root: std::path::PathBuf) -> Self {
        Self {
            sessions: Arc::clone(&store.readers.sessions),
            store,
            transcripts_root,
            #[cfg(test)]
            process_inventory_failure: Arc::new(RwLock::new(None)),
            #[cfg(test)]
            synthetic_attachments: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub(crate) fn agy_inspection_pending(&self) -> bool {
        !matches!(self.store.readers.inspection().state, AgyInspection::Idle)
    }

    pub(crate) fn close_agy_inspection_admission(&self, require_idle: bool) -> bool {
        let mut slot = self.store.readers.inspection();
        if require_idle && !matches!(slot.state, AgyInspection::Idle) {
            return false;
        }
        slot.closed = true;
        true
    }

    pub(crate) fn inspect_agy_account<T>(&self, inspect: impl FnOnce() -> Result<T>) -> Result<T> {
        {
            let mut slot = self.store.readers.inspection();
            if slot.closed {
                bail!("Service is draining. AGY account inspection is unavailable.")
            }
            if !matches!(slot.state, AgyInspection::Idle) {
                bail!("AGY account inspection is still pending.")
            }
            slot.state = AgyInspection::Checking;
        }
        let mut result = inspect();
        let next = match result
            .as_mut()
            .err()
            .and_then(|error| error.downcast_mut::<crate::providers::agy::UnresolvedHelper>())
        {
            Some(helper) => AgyInspection::Unresolved(helper.0.take()),
            None => AgyInspection::Idle,
        };
        self.store.readers.inspection().state = next;
        result
    }

    pub(crate) fn reconcile_agy_inspection(&self) {
        let mut child = {
            let mut slot = self.store.readers.inspection();
            let AgyInspection::Unresolved(pending) = &mut slot.state else {
                return;
            };
            let Some(child) = pending.take() else {
                return;
            };
            slot.state = AgyInspection::Checking;
            child
        };
        let settled = matches!(child.try_wait(), Ok(Some(_)))
            && self
                .process_inventory(Stage::ReconcileInventory)
                .is_ok_and(|rows| !rows.iter().any(|row| row.pgid == child.id() as i32));
        self.store.readers.inspection().state = if settled {
            AgyInspection::Idle
        } else {
            AgyInspection::Unresolved(Some(child))
        };
    }

    fn process_inventory(&self, purpose: Stage) -> Result<Vec<ProcessInfo>> {
        #[cfg(test)]
        if let Some(reason) = self
            .process_inventory_failure
            .read()
            .map_err(|_| anyhow!("process inventory test seam lock poisoned"))?
            .clone()
        {
            return Err(ProcessInventoryUnavailable(anyhow!("{reason}")).into());
        }
        inventory_for(purpose)
    }

    #[cfg(test)]
    pub(crate) fn fail_process_inventory_for_tests(&self, reason: Option<&str>) {
        *self.process_inventory_failure.write().unwrap() = reason.map(str::to_owned);
    }

    /// Installs an explicitly synthetic live attachment only for an in-process
    /// test. Production attachment establishment always verifies the managed
    /// OS process before returning a binding.
    #[cfg(test)]
    pub(crate) fn install_synthetic_attachment_for_tests(
        &self,
        binding: AttachmentBinding,
    ) -> Result<()> {
        self.store.verify_attachment_binding(&binding)?;
        self.synthetic_attachments
            .write()
            .map_err(|_| anyhow!("synthetic attachment test seam lock poisoned"))?
            .insert(binding.session_id.clone(), binding);
        Ok(())
    }

    pub fn spawn(
        &self,
        session_id: &str,
        owner: &SessionOwner,
        transcript_epoch: &str,
        launch: &PreparedLaunch,
    ) -> std::result::Result<ProcessIdentity, SpawnFailure> {
        self.spawn_process(session_id, owner, transcript_epoch, &launch.process())
    }

    pub(crate) fn spawn_process(
        &self,
        session_id: &str,
        requested_owner: &SessionOwner,
        transcript_epoch: &str,
        launch: &ProviderProcess<'_>,
    ) -> std::result::Result<ProcessIdentity, SpawnFailure> {
        self.spawn_process_with_schedule_deadline(
            session_id,
            requested_owner,
            transcript_epoch,
            launch,
            None,
            None,
        )
    }

    fn task_git_denials(
        &self,
        session: &str,
        epoch: &str,
        owner: &SessionOwner,
        cwd: &std::path::Path,
    ) -> Result<Vec<std::path::PathBuf>> {
        use rusqlite::OptionalExtension;
        use std::path::Path;
        if matches!(owner, SessionOwner::ProviderValidationInvocation(_)) {
            return Ok(Vec::new());
        }
        let root = cwd.canonicalize()?;
        let db = self.store.lock()?;
        let row = db.query_row(
            "SELECT a.id,p.repository_path,p.repository_identity,w.path,w.repository_identity,
                    json_extract(s.launch_config_json,'$.cwd'),w.policy_json,
                    EXISTS(SELECT 1 FROM implementation_lanes l WHERE l.id=g.lane_id AND l.attempt_id=a.id),
                    a.status='capability_validation' AND s.validation_cell IS NOT NULL
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id LEFT JOIN workspaces w ON w.attempt_id=a.id
             WHERE s.id=?1 AND s.transcript_epoch=?2 AND s.status='launch_reserved' AND g.id=?3
               AND (w.id IS NULL OR w.state='ready')",
            [session,epoch,owner.id()], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,
                r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,String>(5)?,
                r.get::<_,Option<String>>(6)?,r.get::<_,bool>(7)?,r.get::<_,bool>(8)?)),
        ).optional()?.context("The task session or its workspace changed.")?;
        let (attempt, project, identity, path, registered, recorded, policy, has_lane, standalone) =
            row;
        crate::workspace::branch::verify(&db, &attempt)?;
        drop(db);
        if Path::new(&recorded) != cwd {
            bail!("The task launch folder changed.")
        }
        if path.is_none() && !identity.starts_with("git:") {
            // Standalone validation stores the canonical common directory without the git: prefix.
            if !root.join(".git").try_exists()?
                && (!Path::new(&identity).is_absolute() || Path::new(&identity) == root)
            {
                return Ok(Vec::new());
            }
            let repo = crate::workspace::inspect_for_registration(&root)?;
            if !standalone
                || Path::new(&project) != repo.root
                || Path::new(&identity) != repo.common_directory
            {
                bail!("The validation folder or its Git registration changed.")
            }
            return Ok(crate::workspace::git_protected_paths(&repo)?.to_vec());
        }
        let policy: serde_json::Value =
            serde_json::from_str(&policy.context("Missing workspace policy")?)?;
        let main =
            crate::workspace::policy_mode(&policy)? == crate::domain::WorkspaceMode::MainCheckout;
        let worktree = crate::workspace::inspect_for_registration(Path::new(
            &path.context("Missing task workspace")?,
        ))?;
        let original = crate::workspace::inspect_for_registration(Path::new(&project))?;
        if !policy.is_object()
            || original.identity != identity
            || worktree.identity != identity
            || main != (original.root == worktree.root)
            || (main && policy["workspace_ownership"] != "borrowed_checkout")
            || (!main
                && policy
                    .get("workspace_ownership")
                    .is_some_and(|v| v != "owned_worktree"))
            || registered.as_ref() != Some(&identity)
        {
            bail!("The task Git registration changed.")
        }
        let mut protected = crate::workspace::git_protected_paths(&worktree)?.to_vec();
        if root != worktree.root {
            let lane = crate::workspace::inspect_for_registration(&root)?;
            if !has_lane
                || main
                || lane.identity != identity
                || root == original.root
                || lane.root != root
                || lane.branch.is_some()
            {
                bail!("The task lane no longer matches this repository.")
            }
            protected.extend(crate::workspace::git_protected_paths(&lane)?);
        }
        if !main {
            protected.push(original.root);
        }
        if protected
            .iter()
            .any(|path| path.starts_with(&root) && !path.starts_with(root.join(".git")))
        {
            bail!("The task workspace overlaps protected project or Git files.")
        }
        Ok(protected)
    }

    pub(crate) fn require_launch_slot(&self, session: &str) -> Result<()> {
        if self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?
            .contains_key(session)
        {
            bail!("The previous process or terminal still belongs to this session.")
        }
        Ok(())
    }

    pub(crate) fn check_spawn_target(
        &self,
        session_id: &str,
        transcript_epoch: &str,
        launch_boot: Option<&str>,
    ) -> Result<()> {
        let mut db = self.store.admission_connection()?;
        let read = db.transaction()?;
        if let Some(boot) = launch_boot {
            anyhow::ensure!(
                read.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND transcript_epoch=?2
                       AND launch_boot_identity=?3 AND status='launch_reserved' AND launch_state='spawning')",
                    [session_id, transcript_epoch, boot],
                    |r| r.get::<_, bool>(0),
                )?,
                crate::delivery::target::gate::Held
            );
        }
        crate::operations::target_admission::spawn(&read, session_id, transcript_epoch)
    }

    pub(crate) fn spawn_process_with_schedule_deadline(
        &self,
        session_id: &str,
        requested_owner: &SessionOwner,
        transcript_epoch: &str,
        launch: &ProviderProcess<'_>,
        monotonic_deadline: Option<std::time::Instant>,
        dispatch_enabled: Option<&std::sync::atomic::AtomicBool>,
    ) -> std::result::Result<ProcessIdentity, SpawnFailure> {
        if self.store.compatibility_bundles.is_synthetic() {
            return Err(SpawnFailure::proven(
                "synthetic compatibility context cannot spawn a native provider",
            ));
        }
        // The handle's owner comes from the reserved row, never from the caller.
        let owner = self
            .store
            .session_owner(session_id)
            .map_err(SpawnFailure::proven)?;
        if &owner != requested_owner {
            return Err(SpawnFailure::proven(format!(
                "session {session_id} is reserved for {} {}, not {} {}",
                owner.kind(),
                owner.id(),
                requested_owner.kind(),
                requested_owner.id()
            )));
        }
        self.require_launch_slot(session_id)
            .map_err(SpawnFailure::proven)?;
        let git_denials = self.task_git_denials(session_id,transcript_epoch,&owner,launch.cwd)
            .context("Cannot verify task Git protection. Review the workspace and run the project checks again.")
            .map_err(SpawnFailure::proven)?;
        let mut managed = None;
        self.process_inventory(Stage::SessionInventory)
            .map_err(SpawnFailure::inventory_unavailable)?;
        let boot_identity = system_boot_identity().map_err(SpawnFailure::proven)?;
        let mut agy_permit = None;
        let native_launch;
        let launch = if launch.provider == Provider::Agy {
            // Reserving the conversation starts a child before the PTY launch.
            crate::providers::require_session_profile(
                &*self.store.lock().map_err(SpawnFailure::proven)?,
                &self.store.compatibility_bundles,
                session_id,
                transcript_epoch,
                launch.provider,
            )
            .map_err(SpawnFailure::proven)?;
            let record = self
                .store
                .session_json(session_id)
                .map_err(SpawnFailure::proven)?;
            let actor = crate::domain::ExecutionActor::from_key(
                record["role"].as_str().unwrap_or_default(),
            )
            .map_err(SpawnFailure::proven)?;
            let root = self
                .transcripts_root
                .parent()
                .ok_or_else(|| SpawnFailure::proven("Missing AGY instance root"))?;
            let prompt = launch
                .environment
                .iter()
                .find(|(k, _)| k == "AGENTPANE_AGY_PROMPT")
                .ok_or_else(|| SpawnFailure::proven("Missing reserved AGY prompt"))?
                .1
                .clone();
            let prior = launch
                .arguments
                .windows(2)
                .find(|pair| pair[0] == "--conversation")
                .map(|pair| pair[1].as_str());
            let scope = self
                .store
                .agy_session_scope(session_id, transcript_epoch, prior.is_some())
                .map_err(SpawnFailure::proven)?;
            if prior.is_some() {
                self.check_spawn_target(session_id, transcript_epoch, None)
                    .map_err(|error| SpawnFailure::admission(error, false))?;
            } else {
                agy_permit = Some(
                    self.store
                        .begin_spawn(
                            session_id,
                            transcript_epoch,
                            &owner,
                            &boot_identity,
                            monotonic_deadline,
                            dispatch_enabled,
                        )
                        .map_err(|error| SpawnFailure::admission(error, false))?,
                );
            }
            let role = crate::providers::agy_launch::prepare(
                launch,
                &self.store.compatibility_bundles,
                root,
                session_id,
                transcript_epoch,
                actor,
                scope,
                prompt,
                prior,
            )
            .map_err(|error| {
                match error.downcast::<crate::providers::agy::UnresolvedHelper>() {
                    Ok(helper) => {
                        if let Some(child) = helper.0 {
                            self.retain_startup_child(session_id, SessionEntry::Helper(child));
                        }
                        SpawnFailure::ProvenNondelivery {
                            spent: agy_permit.is_some(),
                            target_held: false,
                            reason: "AGY reservation cleanup could not be confirmed.".into(),
                            owned_process_state: OwnedProcessState::Uncertain {
                                root_pid: None,
                                process_group_id: None,
                                members: Vec::new(),
                            },
                            inventory_unavailable: None,
                        }
                    }
                    Err(error) => SpawnFailure::admission(error, agy_permit.is_some()),
                }
            })?;

            let role = managed.insert(role);
            native_launch = ProviderProcess {
                executable_version: launch.executable_version,
                provider: Provider::Agy,
                executable: std::path::Path::new("/usr/bin/sandbox-exec"),
                arguments: &role.arguments,
                environment: &role.environment,
                cwd: &role.session.workspace,
                supervision_executable: launch.supervision_executable,
            };
            &native_launch
        } else {
            launch
        };
        if agy_permit.is_none() && matches!(owner, SessionOwner::RoleGeneration(_)) {
            crate::providers::require_session_profile(
                &*self.store.lock().map_err(SpawnFailure::proven)?,
                &self.store.compatibility_bundles,
                session_id,
                transcript_epoch,
                launch.provider,
            )
            .map_err(SpawnFailure::proven)?;
        }
        if agy_permit.is_none() {
            self.store
                .begin_spawn(
                    session_id,
                    transcript_epoch,
                    &owner,
                    &boot_identity,
                    monotonic_deadline,
                    dispatch_enabled,
                )
                .map_err(|error| SpawnFailure::admission(error, false))?;
        }
        let transcript =
            TranscriptSink::create(&self.transcripts_root, session_id, transcript_epoch)
                .map_err(SpawnFailure::after_intent)?;
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 32,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(SpawnFailure::after_intent)?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(SpawnFailure::after_intent)?;
        let writer = pair
            .master
            .take_writer()
            .map_err(SpawnFailure::after_intent)?;
        let anchor_root = self.transcripts_root.join(".launch-anchors");
        std::fs::create_dir_all(&anchor_root).map_err(SpawnFailure::after_intent)?;
        let anchor_path = anchor_root.join(format!("{session_id}-{transcript_epoch}.json"));
        let command = launch
            .supervised_command(&anchor_path, &git_denials)
            .map_err(SpawnFailure::after_intent)?;
        match remove_launch_anchor(&anchor_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(SpawnFailure::after_intent(error)),
        }
        let mut startup_capture = StartupCapture::new(
            pair.master.as_ref(),
            transcript.clone(),
            self.store.clone(),
            session_id,
            transcript_epoch,
            &anchor_path,
        )
        .map_err(SpawnFailure::after_intent)?;
        let admission = (|| -> Result<()> {
            if let Some(permit) = agy_permit {
                self.store.recheck_agy_spawn(
                    session_id,
                    transcript_epoch,
                    &owner,
                    permit,
                    monotonic_deadline,
                    dispatch_enabled,
                )?;
            }
            if matches!(owner, SessionOwner::RoleGeneration(_)) {
                self.check_spawn_target(session_id, transcript_epoch, Some(&boot_identity))?;
            }
            Ok(())
        })();
        let mut child = admission
            .and_then(|()| {
                pair.slave
                    .spawn_command(command)
                    .with_context(|| format!("launch {} in PTY", launch.executable.display()))
            })
            .map_err(|error| startup_capture.finish_refusal(SpawnFailure::after_intent(error)))?;

        // Retain the service's slave until final capture, even if the wrapper exits.
        startup_capture.drain_available();
        let child_pid = child.process_id();
        let wrapper_group = child_pid
            .map(|pid| unsafe { libc::getpgid(pid as libc::pid_t) })
            .filter(|group| *group > 0);
        if let Some(wrapper_pid) = child_pid {
            let Some(wrapper_group) = wrapper_group else {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child,
                    "launch wrapper has no observable process group",
                ));
            };
            if !dedicated_group(wrapper_pid, wrapper_group) {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child,
                    "launch wrapper has no dedicated process group",
                ));
            }
            let wrapper_start = match start_marker_for(wrapper_pid, Stage::SessionPid) {
                Ok(start) => start,
                Err(error) => {
                    return Err(self.classify_spawn_failure(&mut startup_capture, child, error))
                }
            };
            let wrapper_anchor = ProcessGenerationAnchor {
                pid: wrapper_pid,
                process_group_id: wrapper_group,
                native_start_marker: wrapper_start,
                boot_identity: boot_identity.clone(),
            };
            startup_capture.leader = Some(wrapper_anchor.clone());
            if let Err(error) =
                self.store
                    .record_session_anchor(session_id, transcript_epoch, &wrapper_anchor)
            {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child,
                    error.context("persist launch wrapper generation anchor"),
                ));
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let (leader_anchor, provider_anchor) = loop {
            startup_capture.drain_available();
            match std::fs::read(&anchor_path) {
                Ok(bytes) => {
                    match serde_json::from_slice::<LaunchHandshake>(&bytes) {
                        Ok(LaunchHandshake::ProviderSpawned { leader, provider })
                            if leader.boot_identity == boot_identity
                                && provider.boot_identity == boot_identity =>
                        {
                            break (leader, provider)
                        }
                        Ok(LaunchHandshake::ProviderExited { .. }) => {
                            let reason = if startup_capture.exit_diagnostic().is_some() {
                                "provider exited before startup identity verification"
                            } else {
                                "launch wrapper exit receipt does not match the current generation"
                            };
                            return Err(self.classify_spawn_failure(
                                &mut startup_capture,
                                child,
                                reason,
                            ));
                        }
                        Ok(LaunchHandshake::PreProviderSpawnFailed { reason }) => {
                            return Err(self.classify_acknowledged_nondelivery(
                                &mut startup_capture,
                                child,
                                reason,
                            ));
                        }
                        Ok(_) => return Err(self.classify_spawn_failure(
                            &mut startup_capture,
                            child,
                            "launch wrapper reported a different operating-system boot identity",
                        )),
                        Err(error) if std::time::Instant::now() < deadline => {
                            let _ = error;
                        }
                        Err(error) => {
                            return Err(self.classify_spawn_failure(
                                &mut startup_capture,
                                child,
                                format!("launch wrapper anchor is malformed: {error}"),
                            ))
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(self.classify_spawn_failure(
                        &mut startup_capture,
                        child,
                        format!("read launch wrapper anchor: {error}"),
                    ))
                }
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    startup_capture.reaped = true;
                    let reason = format!(
                        "launch wrapper exited before provider spawn handshake: {status:?}"
                    );
                    if let Ok(bytes) = std::fs::read(&anchor_path) {
                        if let Ok(LaunchHandshake::PreProviderSpawnFailed { reason }) =
                            serde_json::from_slice::<LaunchHandshake>(&bytes)
                        {
                            return Err(self.classify_acknowledged_nondelivery(
                                &mut startup_capture,
                                child,
                                reason,
                            ));
                        }
                    }
                    return Err(self.classify_spawn_failure(&mut startup_capture, child, reason));
                }
                Ok(None) => {}
                Err(error) => {
                    startup_capture.wait_failed = true;
                    return Err(self.classify_spawn_failure(
                        &mut startup_capture,
                        child,
                        format!("inspect launch wrapper before provider exec: {error}"),
                    ));
                }
            }
            if std::time::Instant::now() >= deadline {
                if child_pid.is_none() {
                    return Err(self.classify_spawn_failure(
                        &mut startup_capture,
                        child,
                        "launch wrapper exposed neither its durable anchor nor a portable PID",
                    ));
                }
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child,
                    "launch wrapper did not publish its durable anchor before timeout",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let leader_pid = leader_anchor.pid;
        let pid = provider_anchor.pid;
        startup_capture.provider = Some(provider_anchor.clone());
        if startup_capture.leader.as_ref() != Some(&leader_anchor)
            || pid <= 1
            || pid == leader_pid
            || i32::try_from(pid).is_err()
            || provider_anchor.process_group_id != leader_anchor.process_group_id
            || child_pid != Some(leader_anchor.pid)
        {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child,
                "launch wrapper reported an invalid leader/provider process-group relationship",
            ));
        }
        let process_group_id = unsafe { libc::getpgid(pid as libc::pid_t) };
        if process_group_id <= 0 || process_group_id != provider_anchor.process_group_id {
            if process_group_id <= 0 {
                startup_capture.drain_until_wrapper_exit(child.as_mut(), deadline);
            }
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child,
                if process_group_id <= 0 {
                    format!("provider child {pid} is absent from the anchored process group")
                } else {
                    format!(
                        "provider child {pid} has process group {process_group_id}, expected {}",
                        provider_anchor.process_group_id
                    )
                },
            ));
        }
        let inventory = match self.process_inventory(Stage::SessionInventory) {
            Ok(inventory) => inventory,
            Err(error) => {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child,
                    format!("{error:#}"),
                ))
            }
        };
        startup_capture.observe_members(&inventory);
        let provider_parent = inventory
            .iter()
            .find(|process| process.pid == pid)
            .map(|process| process.ppid);
        if provider_parent != Some(leader_anchor.pid) {
            let reason = match provider_parent {
                None => {
                    startup_capture.drain_until_wrapper_exit(child.as_mut(), deadline);
                    format!("provider child {pid} is absent from the startup process inventory")
                }
                Some(parent) => format!(
                    "provider child {pid} has parent {parent}, expected launch wrapper {leader_pid}"
                ),
            };
            return Err(self.classify_spawn_failure(&mut startup_capture, child, reason));
        }
        let leader_start = match start_marker_for(leader_anchor.pid, Stage::SessionPid) {
            Ok(marker) => marker,
            Err(error) => {
                return Err(self.classify_spawn_failure(&mut startup_capture, child, error));
            }
        };
        if !same_process_start(&leader_start, &leader_anchor.native_start_marker) {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child,
                "process-group leader no longer matches the launch handshake generation",
            ));
        }
        let native_start_marker = match start_marker_for(pid, Stage::SessionPid) {
            Ok(marker) => marker,
            Err(error) => {
                if unsafe { libc::getpgid(pid as libc::pid_t) } <= 0 {
                    startup_capture.drain_until_wrapper_exit(child.as_mut(), deadline);
                }
                return Err(self.classify_spawn_failure(&mut startup_capture, child, error));
            }
        };
        if !same_process_start(&native_start_marker, &provider_anchor.native_start_marker) {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child,
                "provider PID no longer matches the launch wrapper generation anchor",
            ));
        }
        let process = ProcessIdentity {
            pid,
            process_group_id,
            native_start_marker: native_start_marker.clone(),
            observed_started_at: Utc::now().to_rfc3339(),
        };
        let process_json = match serde_json::to_string(&process) {
            Ok(value) => value,
            Err(error) => {
                return Err(self.classify_spawn_failure(&mut startup_capture, child, error));
            }
        };
        // cmux may expose Codex through a script shim.  By this point the
        // handshake has bound the final provider PID, so use its OS-backed
        // executable path as the fallback source for the exact helper image.
        let codex_helper_image = (launch.provider == Provider::Codex)
            .then(|| Mutex::new(codex_helper_image(launch, pid)));
        if let Err(error) = self.store.record_session_process(
            session_id,
            transcript_epoch,
            &process_json,
            pid,
            &native_start_marker,
            process_group_id,
            leader_anchor.pid,
        ) {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child,
                error.context("persist provider process identity"),
            ));
        }
        let known_members = match self.retain_owned_members(
            session_id,
            transcript_epoch,
            &process,
            &leader_anchor,
            &[],
            &inventory,
        ) {
            Ok(members) => members,
            Err(error) => {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child,
                    error.context("persist startup process members"),
                ));
            }
        };
        if let Err(error) = startup_capture.publish_cursor() {
            return Err(self.classify_spawn_failure(&mut startup_capture, child, error));
        }
        let sessions = self
            .sessions
            .write()
            .ok()
            .filter(|sessions| !sessions.contains_key(session_id));
        let Some(mut sessions) = sessions else {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child,
                "The terminal already has an owner or is unavailable.",
            ));
        };

        startup_capture.drain_available();
        let handle = Arc::new(SessionHandle {
            session_id: session_id.to_owned(),
            owner,
            transcript_epoch: transcript_epoch.to_owned(),
            process: process.clone(),
            group_leader: leader_anchor.clone(),
            child: Mutex::new(child),
            input: Mutex::new(writer),
            io_boundary: Mutex::default(),
            known_members: Mutex::new(known_members),
            first_stop_requested_at: Mutex::new(None),
            codex_helper_image,
            codex_helper_identity: Mutex::new(None),
            role_mcp_helper: Mutex::new(None),
            manager_notice: tokio::sync::Notify::new(),
            agy_turn: Mutex::new(managed.map(|m| m.session)),
            reader_pending: Arc::new(AtomicBool::new(true)),
            reader: TerminalReader::from_startup(&startup_capture),
            _master: Mutex::new(Some(pair.master)),
        });

        let store = self.store.clone();
        let tracked_session = session_id.to_owned();
        let tracked_epoch = transcript_epoch.to_owned();
        let tracked_process = process_json.clone();
        let transcript_root = self.transcripts_root.clone();
        let capture_handle = Arc::clone(&handle);
        let private_output = handle.reader.private_output;
        let startup_failed = handle.reader.input_failed.load(Ordering::Acquire);
        let read_output = move || {
            let _pending = ReaderPending(Arc::clone(&capture_handle.reader_pending));
            let mut buffer = vec![0_u8; 16 * 1024];
            let mut sink_failed = startup_failed;
            let mut capture_complete = false;
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => {
                        capture_complete = true;
                        break;
                    }
                    Ok(count) if !sink_failed && !private_output => {
                        match transcript.append(&buffer[..count]) {
                            Ok(Some(frame)) => {
                                if let Err(error) = store.set_transcript_sequence(
                                    &tracked_session,
                                    &tracked_epoch,
                                    frame.sequence,
                                ) {
                                    tracing::warn!(session_id = %tracked_session, error = %error, "transcript cursor persistence failed");
                                }
                            }
                            Ok(None) => {
                                capture_handle
                                    .reader
                                    .input_failed
                                    .store(true, Ordering::Release);
                                sink_failed = true;
                            }
                            Err(error) => {
                                capture_handle.capture_failure(
                                    &store,
                                    format_args!("transcript sink failure: {error:#}"),
                                );
                                sink_failed = true;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        if !sink_failed {
                            capture_handle
                                .capture_failure(&store, format_args!("PTY read failure: {error}"));
                        }
                        break;
                    }
                }
            }
            capture_handle
                .reader
                .input_failed
                .store(true, Ordering::Release);
            drop(reader);
            drop(transcript);
            let Ok(_boundary) = capture_handle.io_boundary.lock() else {
                tracing::error!(session_id = %tracked_session, "PTY capture boundary unavailable");
                return;
            };
            capture_handle
                .reader
                .failed
                .store(sink_failed || !capture_complete, Ordering::Release);
            capture_handle
                .reader
                .eof
                .store(capture_complete, Ordering::Release);
            if let Err(error) = store.record_terminal_observation(
                &tracked_session,
                &capture_handle.owner,
                &tracked_epoch,
                &tracked_process,
                &capture_handle.group_leader,
                capture_complete,
                sink_failed || !capture_complete,
            ) {
                tracing::error!(session_id = %tracked_session, %error, "Terminal observation persistence failed");
            }
            if capture_complete && !sink_failed {
                let output_tail = crate::transcript::recent_output_summary(
                    &transcript_root,
                    &tracked_session,
                    &tracked_epoch,
                    2048,
                )
                .ok()
                .flatten();
                match store.mark_capture_complete(
                    &tracked_session,
                    &tracked_epoch,
                    &tracked_process,
                    output_tail.as_deref(),
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        tracing::warn!(session_id = %tracked_session, "PTY capture completion no longer matches the active session binding")
                    }
                    Err(error) => {
                        tracing::error!(session_id = %tracked_session, error = %error, "capture completion persistence failed")
                    }
                }
            }
        };
        if let Err(error) = startup_capture.require_recorded().and_then(|()| {
            std::thread::Builder::new()
                .name(format!("pty-{session_id}"))
                .spawn(read_output)
        }) {
            drop(sessions);
            // The reader closure was dropped and this handle was never published.
            if let Ok(handle) = Arc::try_unwrap(handle) {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    handle
                        .child
                        .into_inner()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                    error,
                ));
            }
            return Err(SpawnFailure::DeliveryUnknown {
                reason: "Terminal reader ownership is unknown.".into(),
                root_pid: Some(leader_pid),
                process_group_id: Some(process_group_id),
                members: startup_capture.observed_identities(),
            });
        }
        sessions.insert(session_id.to_owned(), SessionEntry::Attached(handle));
        drop(sessions);

        // The accepted reader is now the sole consumer of this PTY stream.
        drop(startup_capture.reader.take());
        let _ = remove_launch_anchor(&anchor_path);
        Ok(process)
    }

    fn classify_spawn_failure(
        &self,
        capture: &mut StartupCapture,
        child: PtyChild,
        error: impl std::fmt::Display,
    ) -> SpawnFailure {
        capture.drain_available();
        let diagnostic = capture.exit_diagnostic();
        let mut reason = error.to_string();
        let owned_process_state = self.cleanup_owned_processes(capture, child);
        capture.drain_available();
        if let Some(diagnostic) = diagnostic.or_else(|| capture.exit_diagnostic()) {
            reason.push_str(&format!("; {diagnostic}"));
        }
        let (root_pid, process_group_id, members) = owned_process_state.evidence();
        SpawnFailure::DeliveryUnknown {
            reason,
            root_pid,
            process_group_id,
            members: members.to_vec(),
        }
    }

    fn classify_acknowledged_nondelivery(
        &self,
        capture: &mut StartupCapture,
        child: PtyChild,
        reason: impl std::fmt::Display,
    ) -> SpawnFailure {
        let reason = reason.to_string();
        capture.drain_available();
        let owned_process_state = self.cleanup_owned_processes(capture, child);
        capture.finish_refusal(SpawnFailure::ProvenNondelivery {
            spent: true,
            reason,
            target_held: false,
            owned_process_state,
            inventory_unavailable: None,
        })
    }

    fn retain_startup_child(&self, session: &str, child: SessionEntry) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.entry(session.to_owned()).or_insert(child);
        }
    }

    fn cleanup_owned_processes(
        &self,
        capture: &mut StartupCapture,
        mut child: PtyChild,
    ) -> OwnedProcessState {
        let leader = capture.leader.clone();
        let leader = leader.as_ref();
        let root_pid = leader.map(|anchor| anchor.pid);
        let process_group_id = leader.map(|anchor| anchor.process_group_id);
        let before = self.process_inventory(Stage::SessionInventory);
        if let Ok(inventory) = &before {
            capture.observe_members(inventory);
        }
        let mut verified = false;
        let mut reaped = capture.reaped;
        if let (Some(anchor), Ok(inventory), Ok(boot)) = (
            leader.filter(|_| !capture.wait_failed),
            &before,
            system_boot_identity(),
        ) {
            if reaped {
                verified = boot == anchor.boot_identity;
            } else {
                match child.try_wait() {
                    Ok(None)
                        if child_group_current(anchor, child.process_id(), &boot, inventory)
                            && unsafe { libc::getpgid(anchor.pid as i32) }
                                == anchor.process_group_id =>
                    {
                        // Exclusive child ownership pins the leader until the next wait.
                        verified =
                            unsafe { libc::killpg(anchor.process_group_id, libc::SIGKILL) } == 0;
                    }
                    Ok(Some(_)) => {
                        reaped = true;
                        verified = boot == anchor.boot_identity;
                    }
                    _ => {}
                }
            }
        }
        let deadline = Instant::now() + SERVICE_STOP_SETTLING_GRACE;
        while !reaped {
            match child.try_wait() {
                Ok(Some(_)) => reaped = true,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(StdDuration::from_millis(10));
                }
                _ => break,
            }
        }
        if !reaped {
            self.retain_startup_child(&capture.session_id, SessionEntry::Wrapper(child));
        }
        let absent = self
            .process_inventory(Stage::SessionInventory)
            .is_ok_and(|inventory| {
                capture.observe_members(&inventory);
                !inventory.iter().any(|row| {
                    Some(row.pgid) == process_group_id
                        || Some(row.pid) == root_pid
                        || capture.has_observed(row)
                })
            });
        let members = capture.observed_identities();
        if verified && reaped && absent {
            OwnedProcessState::Quiescent {
                root_pid,
                process_group_id,
                members,
            }
        } else {
            OwnedProcessState::Uncertain {
                root_pid,
                process_group_id,
                members,
            }
        }
    }

    pub fn reconcile(&self) -> Result<()> {
        self.reconcile_agy_inspection();
        match self.reconcile_attached()? {
            AttachedReconciliation::Complete { .. } => Ok(()),
            AttachedReconciliation::LiveRootUnverified(error) => Err(error),
        }
    }

    /// Persists the same exits and ambiguity as `reconcile` and verifies inventory
    /// even when no attached handle could be checked.
    pub(crate) fn reconcile_inventory(&self) -> Result<ProcessInventory> {
        Ok(match self.reconcile_attached()? {
            AttachedReconciliation::Complete {
                inventory_observed: true,
                unavailable: None,
            } => ProcessInventory::Observed,
            AttachedReconciliation::Complete {
                inventory_observed: false,
                unavailable: None,
            } => match self.process_inventory(Stage::ReconcileInventory) {
                Ok(_) => ProcessInventory::Observed,
                Err(error) => ProcessInventory::Unavailable(error),
            },
            AttachedReconciliation::Complete {
                unavailable: Some(error),
                ..
            }
            | AttachedReconciliation::LiveRootUnverified(error) => {
                ProcessInventory::Unavailable(error)
            }
        })
    }

    /// One reconciliation and one fresh inventory. Any inventory failure is
    /// reported as unknown rather than as an error or an empty session list.
    pub(crate) fn session_inventory(&self) -> Result<SessionInventory> {
        Ok(match self.observe_attached_sessions()? {
            Ok(active) => SessionInventory::Observed(active),
            Err(error) => SessionInventory::Unknown {
                attached: self.attached_session_ids()?,
                reason: format!("{error:#}"),
            },
        })
    }

    /// The inner error is the unavailable process table; the outer one is any
    /// other reconciliation failure.
    fn observe_attached_sessions(&self) -> Result<Result<Vec<String>>> {
        if let AttachedReconciliation::Complete {
            unavailable: Some(error),
            ..
        }
        | AttachedReconciliation::LiveRootUnverified(error) = self.reconcile_attached()?
        {
            return Ok(Err(error));
        }
        let inventory = match self.process_inventory(Stage::SessionInventory) {
            Ok(inventory) => inventory,
            Err(error) => return Ok(Err(error)),
        };
        let mut active = self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?
            .iter()
            .filter(|(_, entry)| entry.attached().is_none())
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for handle in self.handles()? {
            if handle.process.native_start_marker.is_empty() {
                active.push(handle.session_id.clone());
                continue;
            }
            self.observe_members(&handle, &inventory)?;
            if !handle.reader.eof.load(Ordering::Acquire)
                || !self.remaining_members(&handle, &inventory)?.is_empty()
                || !self
                    .session_capture_settled(&handle, &serde_json::to_string(&handle.process)?)?
            {
                active.push(handle.session_id.clone());
            }
        }
        // A service restart loses handles, but cannot erase a known open terminal
        // or prove that a spent launch without a leader never started.
        let detached = {
            let db = self.store.lock()?;
            let mut statement = db.prepare(
                "SELECT id FROM sessions WHERE status IN ('launch_reserved','running','interrupt_requested','recovery_required')
                   AND launch_state IN ('spawning','started','delivery_unknown','provider_nondelivery_cleanup_unknown')
                 UNION SELECT o.entity_id FROM audit_events o JOIN sessions s ON s.id=o.entity_id
                   WHERE o.entity_kind='session' AND o.event_code='session.terminal.unresolved'
                     AND json_extract(o.detail_json,'$.transcript_epoch')=s.transcript_epoch
                     AND NOT EXISTS(SELECT 1 FROM audit_events c WHERE c.entity_id=o.entity_id
                       AND c.event_code='session.terminal.closed' AND c.rowid>o.rowid
                       AND c.detail_json=o.detail_json)",
            )?;
            let ids = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ids
        };
        for id in detached {
            if !active.contains(&id)
                && crate::recovery::verify_session_quiescent(&self.store, &id).is_err()
            {
                active.push(id);
            }
        }
        Ok(Ok(active))
    }

    /// A session without a handle in this boot is absent here, which is unknown, not exited.
    pub(crate) fn process_snapshot(&self) -> Result<ProcessSnapshot> {
        let Ok(inventory) = self.process_inventory(Stage::SessionInventory) else {
            return Ok(ProcessSnapshot::Unavailable);
        };
        let mut live = Vec::new();
        for handle in self.handles()? {
            let root_alive = inventory.iter().any(|process| {
                process.pid == handle.process.pid
                    && process.pgid == handle.process.process_group_id
                    && same_process_start(&process.start, &handle.process.native_start_marker)
            });
            if root_alive {
                live.push(LiveInvocation {
                    session_id: handle.session_id.clone(),
                    owner: handle.owner.clone(),
                    transcript_epoch: handle.transcript_epoch.clone(),
                    process_identity_json: serde_json::to_string(&handle.process)?,
                });
            }
        }
        Ok(ProcessSnapshot::Read(live))
    }

    /// Sessions this boot holds handles for, read without process inventory.
    pub(crate) fn attached_session_ids(&self) -> Result<Vec<String>> {
        let mut sessions = self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        sessions.sort();
        Ok(sessions)
    }

    fn reconcile_attached(&self) -> Result<AttachedReconciliation> {
        self.store.reconcile_exited_runtime_probes()?;
        let mut unavailable = None;
        let mut inventory_observed = false;
        let mut observed = Vec::new();
        self.sessions
            .write()
            .map_err(|_| anyhow!("session registry poisoned"))?
            .retain(|_, entry| match entry {
                SessionEntry::Attached(_) => true,
                SessionEntry::Wrapper(child) => !matches!(child.try_wait(), Ok(Some(_))),
                SessionEntry::Helper(child) => !matches!(child.try_wait(), Ok(Some(_))),
            });
        for handle in self.handles()? {
            let exit = handle
                .child
                .lock()
                .map_err(|_| anyhow!("provider child lock poisoned"))?
                .try_wait();
            observed.push((handle, exit));
        }
        let mut pass_inventory = None;
        for (handle, child_exit) in observed {
            if handle.process.native_start_marker.is_empty() {
                // Reaping the owned child cannot prove descendant absence without its generation.
                if let Err(error) = child_exit {
                    tracing::error!(session_id = %handle.session_id, %error, "Could not poll held startup child");
                }
                continue;
            }
            let child_exit = child_exit?;
            if !handle.reader_pending.load(Ordering::Acquire)
                && !handle.reader.eof.load(Ordering::Acquire)
            {
                let _boundary = handle
                    .io_boundary
                    .lock()
                    .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
                self.terminal_closed_locked(&handle, None)?;
            }
            let inventory = match pass_inventory
                .get_or_insert_with(|| self.process_inventory(Stage::ReconcileInventory))
            {
                Ok(inventory) => inventory,
                Err(error) => {
                    let error: anyhow::Error =
                        ProcessInventoryUnavailable(anyhow!("{error:#}")).into();
                    let Some(status) = child_exit.as_ref() else {
                        self.reconcile_interrupt_deadlines()?;
                        return Ok(AttachedReconciliation::LiveRootUnverified(error));
                    };
                    if !service_stop_is_settling(
                        *handle
                            .first_stop_requested_at
                            .lock()
                            .map_err(|_| anyhow!("session stop-state lock poisoned"))?,
                        std::time::Instant::now(),
                    ) {
                        self.mark_attached_exit_ambiguous(
                            &handle,
                            &format!(
                                "provider root exited with status {status:?} while exact descendant inventory was unavailable: {error:#}"
                            ),
                        )?;
                    }
                    unavailable = Some(error);
                    continue;
                }
            };
            inventory_observed = true;
            self.observe_members(&handle, inventory)?;
            if let Some(status) = child_exit {
                let (remaining, members) = self.member_evidence(&handle, inventory)?;
                if remaining.is_empty() {
                    let absent_at = Instant::now();
                    let _boundary = handle
                        .io_boundary
                        .lock()
                        .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
                    self.settle_attached_exit_locked(
                        &handle,
                        &status,
                        absent_at,
                        &members,
                        "supervisor",
                    )?;
                } else if service_stop_is_settling(
                    *handle
                        .first_stop_requested_at
                        .lock()
                        .map_err(|_| anyhow!("session stop-state lock poisoned"))?,
                    std::time::Instant::now(),
                ) {
                    continue;
                } else {
                    self.mark_attached_exit_ambiguous(
                        &handle,
                        &format!(
                            "provider root exited with status {status:?} while {} exact recorded descendant generation(s) remained live",
                            remaining.len()
                        ),
                    )?;
                }
            }
        }
        self.reconcile_interrupt_deadlines()?;
        Ok(AttachedReconciliation::Complete {
            inventory_observed,
            unavailable,
        })
    }

    fn terminal_closed_locked(
        &self,
        handle: &SessionHandle,
        absent_at: Option<Instant>,
    ) -> Result<bool> {
        let eof = handle.reader.eof.load(Ordering::Acquire);
        if let Some(instant) = absent_at {
            let _ = handle.reader.root_exit.set(instant);
        }
        if !eof && handle.reader_pending.load(Ordering::Acquire) {
            let (Some(now), Some(first)) = (absent_at, handle.reader.root_exit.get()) else {
                return Ok(false);
            };
            if now.saturating_duration_since(*first) < SERVICE_STOP_SETTLING_GRACE {
                return Ok(false);
            }
        }
        let process = serde_json::to_string(&handle.process)?;
        let failed = handle.reader.failed.load(Ordering::Acquire);
        if !self.store.record_terminal_observation(
            &handle.session_id,
            &handle.owner,
            &handle.transcript_epoch,
            &process,
            &handle.group_leader,
            eof,
            failed,
        )? || !eof
        {
            return Ok(false);
        }
        // EOF can precede publication of process_identity_json. Retry only this
        // invocation's persistence, with the final tail, never the stream read.
        if !failed {
            let tail = transcript::recent_output_summary(
                &self.transcripts_root,
                &handle.session_id,
                &handle.transcript_epoch,
                2048,
            )
            .ok()
            .flatten();
            self.store.mark_capture_complete(
                &handle.session_id,
                &handle.transcript_epoch,
                &process,
                tail.as_deref(),
            )?;
        }
        Ok(true)
    }

    fn mark_attached_exit_ambiguous(&self, handle: &SessionHandle, reason: &str) -> Result<()> {
        if self.store.lock()?.query_row(
            "SELECT status IN ('running','interrupt_requested') FROM sessions WHERE id=?1",
            [&handle.session_id],
            |row| row.get::<_, bool>(0),
        )? {
            self.store.hold_invocation(
                &handle.session_id,
                &handle.owner,
                &handle.transcript_epoch,
                &serde_json::to_string(&handle.process)?,
                &handle.group_leader,
                reason,
            )?;
        }
        Ok(())
    }

    pub(crate) fn hold_started_invocation(
        &self,
        session: &str,
        epoch: &str,
        process: &ProcessIdentity,
        reason: &str,
    ) -> Result<()> {
        let handle = self.handle(session)?;
        if handle.transcript_epoch != epoch || handle.process != *process {
            bail!("The agent changed after launch. Refresh Watch.")
        }
        self.store.hold_invocation(
            session,
            &handle.owner,
            epoch,
            &serde_json::to_string(process)?,
            &handle.group_leader,
            reason,
        )?;
        if let Err(error) = self.interrupt_handle_once(&handle) {
            tracing::warn!(session_id = %session, %error, "Stop after launch was not confirmed");
        }
        Ok(())
    }

    fn remove_settled_handle(&self, handle: &SessionHandle) -> Result<()> {
        let mut sessions = self
            .sessions
            .write()
            .map_err(|_| anyhow!("Supervisor session map unavailable"))?;
        if !sessions
            .get(&handle.session_id)
            .and_then(SessionEntry::attached)
            .is_some_and(|current| std::ptr::eq(current.as_ref(), handle))
        {
            return Ok(());
        }
        sessions.remove(&handle.session_id);
        handle.manager_notice.notify_waiters();
        Ok(())
    }

    fn session_capture_settled(&self, handle: &SessionHandle, process_json: &str) -> Result<bool> {
        Ok(self.store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions
             WHERE id=?1 AND transcript_epoch=?2 AND process_identity_json=?3
             AND status='exited' AND json_extract(exit_json,'$.process_group_quiescent')=1
             AND capture_state IN ('complete','failed'))",
            rusqlite::params![handle.session_id, handle.transcript_epoch, process_json],
            |row| row.get(0),
        )?)
    }

    fn reconcile_interrupt_deadlines(&self) -> Result<()> {
        for receipt in self.store.interrupt_deadline_candidates()? {
            if let Some(handle) = self.attached_handle(&receipt.session_id)? {
                let exact = handle.owner.is_role_generation(&receipt.generation_id)
                    && handle.transcript_epoch == receipt.transcript_epoch
                    && serde_json::to_string(&handle.process)? == receipt.process_identity_json;
                if !exact {
                    self.store.mark_interrupt_deadline_recovery(
                        &receipt,
                        &serde_json::json!({"source":"attachment_changed"}),
                        false,
                    )?;
                    continue;
                }
                // The leader may have exited since this pass polled the children.
                // Start the reader clock here only on a fresh empty membership.
                let exit = handle
                    .child
                    .lock()
                    .map_err(|_| anyhow!("provider child lock poisoned"))?
                    .try_wait()?;
                if let Some(status) = exit {
                    let Ok(inventory) = self.process_inventory(Stage::ReconcileInventory) else {
                        self.store.mark_interrupt_deadline_recovery(
                            &receipt,
                            &serde_json::json!({"source":"inventory_unavailable"}),
                            false,
                        )?;
                        continue;
                    };
                    self.observe_members(&handle, &inventory)?;
                    let (remaining, members) = self.member_evidence(&handle, &inventory)?;
                    if remaining.is_empty() {
                        let absent_at = Instant::now();
                        let _boundary = handle
                            .io_boundary
                            .lock()
                            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
                        let settled = self.settle_attached_exit_locked(
                            &handle,
                            &status,
                            absent_at,
                            &members,
                            "stop_deadline",
                        )?;
                        if !settled
                            && crate::store::unresolved_terminal(
                                &*self.store.lock()?,
                                &handle.session_id,
                            )?
                        {
                            self.store.mark_interrupt_deadline_recovery(
                                &receipt,
                                &serde_json::json!({"source":"terminal_unresolved"}),
                                false,
                            )?;
                        }
                        continue;
                    }
                }
                if self.verify_process(&handle).is_ok() {
                    self.store.mark_interrupt_deadline_recovery(
                        &receipt,
                        &serde_json::json!({
                            "source":"attached_child_exact_process_live",
                            "pid":handle.process.pid,
                            "process_group_id":handle.process.process_group_id,
                            "native_start_marker":handle.process.native_start_marker,
                        }),
                        true,
                    )?;
                } else {
                    self.store.mark_interrupt_deadline_recovery(
                        &receipt,
                        &serde_json::json!({"source":"attached_exit_unconfirmed"}),
                        false,
                    )?;
                }
                continue;
            }

            match crate::recovery::observe_session_processes(&self.store, &receipt.session_id)? {
                crate::recovery::SessionProcessObservation::Quiescent(observation) => {
                    self.store.update_session_exit(
                        &receipt.session_id,
                        &receipt.transcript_epoch,
                        &receipt.process_identity_json,
                        &serde_json::json!({
                            "process_group_quiescent":true,
                            "source":"graceful_stop_deadline_reconciliation",
                            "verification":observation,
                            "observed_at":Utc::now().to_rfc3339(),
                        })
                        .to_string(),
                    )?;
                }
                crate::recovery::SessionProcessObservation::Live(observation) => {
                    self.store
                        .mark_interrupt_deadline_recovery(&receipt, &observation, true)?;
                }
                crate::recovery::SessionProcessObservation::Uncertain(reason) => {
                    self.store.mark_interrupt_deadline_recovery(
                        &receipt,
                        &serde_json::json!({
                            "source":"operating_system_identity_verification_uncertain",
                            "reason":reason,
                        }),
                        false,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn reconcile_setup_retained_first_turn_stop_timeout(
        &self,
        receipt: &crate::store::SetupRetainedFirstTurnStopTimeoutReceipt,
    ) -> Result<SetupRetainedFirstTurnStopTimeoutOutcome> {
        let attached = self.attached_handle(&receipt.session_id)?;
        if let Some(handle) =
            attached.filter(|handle| setup_stop_timeout_receipt_matches_handle(receipt, handle))
        {
            let child_exit = handle
                .child
                .lock()
                .map_err(|_| anyhow!("provider child lock poisoned"))?
                .try_wait()?;
            let inventory = match self.process_inventory(Stage::ReconcileInventory) {
                Ok(inventory) => inventory,
                Err(error) => {
                    let observation = serde_json::json!({
                        "source":"attached_child_with_unavailable_process_inventory",
                        "child_exit_observed":child_exit.is_some(),
                        "error":format!("{error:#}")
                    });
                    return Ok(
                        if self.store.mark_setup_retained_first_turn_stop_timed_out(
                            receipt,
                            &observation,
                            false,
                        )? {
                            SetupRetainedFirstTurnStopTimeoutOutcome::TimedOut
                        } else {
                            SetupRetainedFirstTurnStopTimeoutOutcome::Stale
                        },
                    );
                }
            };
            self.observe_members(&handle, &inventory)?;
            if let Some(status) = child_exit {
                let (remaining, members) = self.member_evidence(&handle, &inventory)?;
                if remaining.is_empty() {
                    let absent_at = Instant::now();
                    let _boundary = handle
                        .io_boundary
                        .lock()
                        .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
                    if !self.terminal_closed_locked(&handle, Some(absent_at))? {
                        return Ok(SetupRetainedFirstTurnStopTimeoutOutcome::Stale);
                    }
                    let observation = serde_json::json!({
                        "source":"attached_child_exit",
                        "status":format!("{status:?}"),
                        "success":status.success(),
                        "code":status.exit_code(),
                        "remaining_exact_members":0
                    });
                    return Ok(
                        if self.store.mark_setup_retained_first_turn_stop_quiescent(
                            receipt,
                            &observation,
                            Some(&members),
                        )? {
                            self.remove_settled_handle(&handle)?;
                            SetupRetainedFirstTurnStopTimeoutOutcome::Quiescent
                        } else {
                            SetupRetainedFirstTurnStopTimeoutOutcome::Stale
                        },
                    );
                }
                let observation = serde_json::json!({
                    "source":"attached_child_exit_with_live_exact_descendants",
                    "status":format!("{status:?}"),
                    "live_processes":remaining.iter().map(|process| serde_json::json!({
                        "pid":process.pid,
                        "process_group_id":process.pgid,
                        "native_start_marker":process.start
                    })).collect::<Vec<_>>()
                });
                return Ok(
                    if self.store.mark_setup_retained_first_turn_stop_timed_out(
                        receipt,
                        &observation,
                        true,
                    )? {
                        SetupRetainedFirstTurnStopTimeoutOutcome::TimedOut
                    } else {
                        SetupRetainedFirstTurnStopTimeoutOutcome::Stale
                    },
                );
            }
            let live = self.verify_process(&handle).is_ok();
            let observation = if live {
                serde_json::json!({
                    "source":"attached_child_exact_process_live",
                    "pid":handle.process.pid,
                    "process_group_id":handle.process.process_group_id,
                    "native_start_marker":handle.process.native_start_marker
                })
            } else {
                serde_json::json!({"source":"attached_exit_unconfirmed"})
            };
            return Ok(
                if self.store.mark_setup_retained_first_turn_stop_timed_out(
                    receipt,
                    &observation,
                    live,
                )? {
                    SetupRetainedFirstTurnStopTimeoutOutcome::TimedOut
                } else {
                    SetupRetainedFirstTurnStopTimeoutOutcome::Stale
                },
            );
        }
        match crate::recovery::observe_session_processes(&self.store, &receipt.session_id)? {
            crate::recovery::SessionProcessObservation::Quiescent(observation) => Ok(
                if self.store.mark_setup_retained_first_turn_stop_quiescent(
                    receipt,
                    &observation,
                    None,
                )? {
                    SetupRetainedFirstTurnStopTimeoutOutcome::Quiescent
                } else {
                    SetupRetainedFirstTurnStopTimeoutOutcome::Stale
                },
            ),
            crate::recovery::SessionProcessObservation::Live(observation) => Ok(
                if self.store.mark_setup_retained_first_turn_stop_timed_out(
                    receipt,
                    &observation,
                    true,
                )? {
                    SetupRetainedFirstTurnStopTimeoutOutcome::TimedOut
                } else {
                    SetupRetainedFirstTurnStopTimeoutOutcome::Stale
                },
            ),
            crate::recovery::SessionProcessObservation::Uncertain(reason) => {
                let observation = serde_json::json!({
                    "source":"operating_system_identity_verification_uncertain",
                    "reason":reason
                });
                Ok(
                    if self.store.mark_setup_retained_first_turn_stop_timed_out(
                        receipt,
                        &observation,
                        false,
                    )? {
                        SetupRetainedFirstTurnStopTimeoutOutcome::TimedOut
                    } else {
                        SetupRetainedFirstTurnStopTimeoutOutcome::Stale
                    },
                )
            }
        }
    }

    pub fn acquire_input(
        &self,
        session_id: &str,
        owner_id: &str,
        seconds: i64,
    ) -> Result<(String, String)> {
        self.acquire_input_for(
            InputLeasePurpose::HumanControl,
            session_id,
            owner_id,
            seconds,
        )
    }

    pub(crate) fn acquire_input_for(
        &self,
        purpose: InputLeasePurpose<'_>,
        session_id: &str,
        owner_id: &str,
        seconds: i64,
    ) -> Result<(String, String)> {
        if !(1..=300).contains(&seconds) {
            bail!("input lease duration must be between 1 and 300 seconds")
        }
        let handle = self.handle(session_id)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        let binding = self.live_attachment_binding_locked(&handle, None)?;
        if let InputLeasePurpose::Persistent(control) = purpose {
            if control.binding != &binding {
                return Err(crate::store::CmuxControlChanged.into());
            }
        }
        let secret = crate::auth::issue_secret();
        let process_json = serde_json::to_string(&binding.process)?;
        let expires_at = (Utc::now() + Duration::seconds(seconds)).to_rfc3339();
        self.store.acquire_input_lease_for(
            purpose,
            session_id,
            &secret,
            owner_id,
            &process_json,
            &binding.role_generation_id,
            &expires_at,
        )?;
        // Automated guidance uses a lease too, but does not take the keyboard
        // back from a helper the operator already returned.
        if !matches!(purpose, InputLeasePurpose::AutomatedGuidance) {
            if let Some(helper) = handle
                .role_mcp_helper
                .lock()
                .map_err(|_| anyhow!("role helper state poisoned"))?
                .as_mut()
            {
                helper.keyboard_returned = false;
            }
        }
        Ok((secret, expires_at))
    }

    pub fn establish_attachment(&self, session_id: &str) -> Result<AttachmentBinding> {
        self.establish_attachment_for_guidance(session_id, None)
    }

    fn establish_attachment_for_guidance(
        &self,
        session_id: &str,
        guidance_id: Option<&str>,
    ) -> Result<AttachmentBinding> {
        #[cfg(test)]
        if let Some(binding) = self
            .synthetic_attachments
            .read()
            .map_err(|_| anyhow!("synthetic attachment test seam lock poisoned"))?
            .get(session_id)
            .cloned()
        {
            self.store
                .verify_attachment_binding_for_guidance(&binding, guidance_id)?;
            return Ok(binding);
        }
        let handle = self.handle(session_id)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.live_attachment_binding_locked(&handle, guidance_id)
    }

    pub fn renew_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        seconds: i64,
    ) -> Result<String> {
        self.renew_bound_input(binding, lease_secret, seconds, None)
    }

    pub(crate) fn renew_bound_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        seconds: i64,
        control: Option<CmuxControl<'_>>,
    ) -> Result<String> {
        if !(1..=300).contains(&seconds) {
            bail!("input lease duration must be between 1 and 300 seconds")
        }
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        let expires_at = (Utc::now() + Duration::seconds(seconds)).to_rfc3339();
        self.store.renew_bound_input_lease(
            &binding.session_id,
            lease_secret,
            &serde_json::to_string(&binding.process)?,
            &binding.role_generation_id,
            &expires_at,
            control,
        )?;
        Ok(expires_at)
    }

    pub fn takeover_input(
        &self,
        binding: &AttachmentBinding,
        owner_id: &str,
        seconds: i64,
    ) -> Result<(String, String)> {
        if !(1..=300).contains(&seconds) {
            bail!("input lease duration must be between 1 and 300 seconds")
        }
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        let secret = crate::auth::issue_secret();
        let expires_at = (Utc::now() + Duration::seconds(seconds)).to_rfc3339();
        self.store.takeover_input_lease(
            &binding.session_id,
            &secret,
            owner_id,
            &serde_json::to_string(&binding.process)?,
            &binding.role_generation_id,
            &expires_at,
            &uuid::Uuid::new_v4().to_string(),
        )?;
        if let Some(helper) = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?
            .as_mut()
        {
            helper.keyboard_returned = false;
        }
        Ok((secret, expires_at))
    }

    pub fn attachment_transcript(
        &self,
        binding: &AttachmentBinding,
        after_epoch: Option<&str>,
        after_sequence: u64,
        limit_bytes: usize,
    ) -> Result<crate::domain::TranscriptPage> {
        Ok(self
            .attachment_poll(binding, after_epoch, after_sequence, limit_bytes, &mut None)?
            .page)
    }

    pub(crate) fn attachment_poll(
        &self,
        binding: &AttachmentBinding,
        after_epoch: Option<&str>,
        after_sequence: u64,
        limit_bytes: usize,
        replay: &mut Option<transcript::AttachmentCursor>,
    ) -> Result<AttachmentPoll> {
        let mut cursor = replay.take();
        let handle = self.attached_handle(&binding.session_id)?;
        let _boundary = handle
            .as_ref()
            .map(|handle| {
                handle
                    .io_boundary
                    .lock()
                    .map_err(|_| anyhow!("session I/O boundary poisoned"))
            })
            .transpose()?;
        let mut access = match self.store.attachment_transcript_access(binding) {
            Ok(access) => access,
            Err(error) => {
                let Some(handle) = handle
                    .as_ref()
                    .filter(|h| attachment_matches_handle(binding, h))
                else {
                    return Err(error);
                };
                self.reconcile_attachment_exit_locked(handle)?;
                if handle.reader.root_exit.get().is_none() {
                    return Err(error);
                }
                self.store.draining_transcript_access(binding)?
            }
        };
        // An established connection may read its exact completed binding
        // after retirement. Live and draining access still need the handle.
        if let Some(handle) = &handle {
            if !attachment_matches_handle(binding, handle) {
                bail!("terminal attachment binding no longer matches this service session")
            }
        } else if !matches!(
            access,
            crate::store::AttachmentTranscriptAccess::CaptureComplete { .. }
        ) {
            bail!(
                "session {} is not attached to this service boot",
                binding.session_id
            )
        }
        if matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
            let handle = handle
                .as_ref()
                .context("live terminal attachment is unavailable")?;
            if let Err(live_error) = self.verify_process(handle) {
                self.reconcile_attachment_exit_locked(handle)?;
                access = self.store.attachment_transcript_access(binding)?;
                if handle.reader.root_exit.get().is_some()
                    && matches!(access, crate::store::AttachmentTranscriptAccess::Live)
                {
                    access = crate::store::AttachmentTranscriptAccess::CaptureDraining;
                }

                if matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
                    return Err(live_error);
                }
            }
        }
        let completed = match access {
            crate::store::AttachmentTranscriptAccess::CaptureComplete { sequence } => {
                Some(sequence)
            }
            crate::store::AttachmentTranscriptAccess::Live
            | crate::store::AttachmentTranscriptAccess::CaptureDraining => None,
        };
        let (page, stamp) = transcript::poll_attachment(
            &self.transcripts_root,
            &binding.session_id,
            &binding.transcript_epoch,
            after_epoch,
            after_sequence,
            limit_bytes,
            Some(transcript::AttachmentRead {
                binding,
                completed,
                cursor: &mut cursor,
            }),
        )?;
        let reader = handle.as_ref().map(|h| &h.reader);
        let private_output = reader.is_some_and(|r| r.private_output);
        if private_output
            && (after_sequence != 0
                || page.next_sequence != 0
                || page.has_more
                || !page.frames.is_empty())
        {
            bail!("Cannot verify private terminal output. Reconnect before typing.")
        }
        let stamp = if matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
            let reader = reader.context("live terminal attachment is unavailable")?;
            let live = stamp.filter(|s| reader.healthy(s));
            if live.is_none() && reader.active() {
                bail!("Terminal output changed. Reopen Watch and replay the output.")
            }
            live
        } else {
            None
        };
        *replay = cursor;
        Ok(AttachmentPoll {
            page,
            stamp,
            private_output,
        })
    }

    pub fn write_input(&self, session_id: &str, lease_secret: &str, bytes: &[u8]) -> Result<()> {
        let binding = self.establish_attachment(session_id)?;
        self.write_attachment_input(&binding, lease_secret, bytes)
    }

    pub(crate) fn write_guidance_input(
        &self,
        session_id: &str,
        lease_secret: &str,
        guidance_id: &str,
        bytes: &[u8],
    ) -> Result<()> {
        {
            let connection = self.store.lock()?;
            crate::store::preflight_report_reminder(&connection, guidance_id)?;
        }
        let binding = self.establish_attachment_for_guidance(session_id, Some(guidance_id))?;
        self.write_bound_input(&binding, lease_secret, bytes, Some(guidance_id), None, None)
            .map(|_| ())
    }

    pub fn write_attachment_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        bytes: &[u8],
    ) -> Result<()> {
        self.write_bound_input(binding, lease_secret, bytes, None, None, None)
            .map(|_| ())
    }

    pub(crate) fn write_bound_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        bytes: &[u8],
        guidance_id: Option<&str>,
        control: Option<CmuxControl<'_>>,
        evidence: Option<InputEvidence<'_>>,
    ) -> Result<InputOutcome> {
        if bytes.len() > 64 * 1024 {
            bail!("one input write is limited to 64 KiB")
        }
        let reminder = {
            let connection = self.store.lock()?;
            match guidance_id {
                Some(id) if crate::store::is_report_reminder(&connection, id)? => {
                    Some(id.to_owned())
                }
                _ => Store::reminder_guidance_for_lease(&connection, &binding.session_id)?,
            }
        };
        if control.is_some() && (reminder.is_some() || guidance_id.is_some()) {
            return Err(crate::store::InputLeaseLost.into());
        }
        let handle = self.attachment_handle(binding, reminder.as_deref())?;
        let mut boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, reminder.as_deref())?;
        let human = reminder.is_none() && guidance_id.is_none();
        let check = |wait| match &evidence {
            Some(proof) if human && !bytes.is_empty() => {
                handle.reader.check(proof, &binding.transcript_epoch, wait)
            }
            _ => Ok(Continuity::Current),
        };
        let mut next = *boundary;
        let submitted = human && next.has_submission(bytes);
        let mut attempted = false;
        let mut write = |reserved| {
            let mut input = handle
                .input
                .lock()
                .map_err(|_| anyhow!("PTY input lock poisoned"))?;
            // Admission linearizes with capture here. No database or transcript
            // guard survives into the possibly partial PTY write.
            InputOutcome::admit(reserved, check(true)?, || {
                attempted = true;
                let result = input.write_all(bytes).and_then(|_| input.flush());
                if human {
                    next.uncertain |= result.is_err();
                    *boundary = next;
                }
                result?;
                Ok(())
            })
        };
        if submitted {
            if evidence.is_none() && control.is_none() {
                return self
                    .store
                    .write_keyboard_submission(binding, lease_secret, || write(false).map(|_| ()))
                    .map(|()| InputOutcome::Written);
            }
            let result =
                self.store
                    .write_bound_submission(binding, lease_secret, control, check, write);
            return if attempted && control.is_some() {
                result.context(TerminalEffectUncertain)
            } else {
                result
            };
        }
        if let Some(guidance) = reminder {
            if !self.native_idle_ready(&binding.session_id)? {
                return Err(crate::store::ReportReminderRefused(
                    "The reminder was cancelled because native work is still active.".into(),
                )
                .into());
            }
            crate::store::verify_reminder_input(
                &mut self.store.admission_connection()?,
                binding,
                lease_secret,
                &guidance,
            )?;
        } else if control.is_some() {
            self.store
                .verify_bound_input(binding, lease_secret, control)?;
        } else {
            self.store.verify_attachment_input(binding, lease_secret)?;
        }
        let result = write(false);
        if attempted && control.is_some() {
            result.context(TerminalEffectUncertain)
        } else {
            result
        }
    }

    pub fn release_input(&self, session_id: &str, lease_secret: &str) -> Result<()> {
        let binding = self.establish_attachment(session_id)?;
        self.release_attachment_input(&binding, lease_secret)
    }

    pub fn release_attachment_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
    ) -> Result<()> {
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        self.store
            .release_input_lease(&binding.session_id, lease_secret)
    }

    pub(crate) fn release_rejected_cmux_input(
        &self,
        binding: &AttachmentBinding,
        owner: &str,
        lease: &str,
        surface: &str,
        boot: &str,
        revision: i64,
        reason: &str,
    ) -> Result<bool> {
        let handle = self.attached_handle(&binding.session_id)?;
        let _io = handle
            .as_ref()
            .map(|handle| handle.io_boundary.lock())
            .transpose()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.store
            .release_rejected_cmux_input(binding, owner, lease, surface, boot, revision, reason)
    }

    pub fn resize(&self, session_id: &str, lease_secret: &str, rows: u16, cols: u16) -> Result<()> {
        let binding = self.establish_attachment(session_id)?;
        self.resize_attachment(&binding, lease_secret, rows, cols)
    }

    pub fn resize_attachment(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        rows: u16,
        cols: u16,
    ) -> Result<()> {
        self.resize_bound_attachment(binding, lease_secret, rows, cols, None)
    }

    pub(crate) fn resize_bound_attachment(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        rows: u16,
        cols: u16,
        control: Option<CmuxControl<'_>>,
    ) -> Result<()> {
        if !(10..=300).contains(&rows) || !(20..=500).contains(&cols) {
            bail!("terminal size must be 10..300 rows and 20..500 columns")
        }
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        self.store
            .verify_bound_input(binding, lease_secret, control)?;
        let result = handle
            ._master
            .lock()
            .map_err(|_| anyhow!("PTY master lock poisoned"))?
            .as_ref()
            .context("This session has no terminal to resize")?
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        if control.is_some() {
            result.context(TerminalEffectUncertain)
        } else {
            result
        }
    }

    pub fn native_idle_ready(&self, session_id: &str) -> Result<bool> {
        let handle = self.handle(session_id)?;
        self.verify_process(&handle)?;
        let inventory = inventory_for(Stage::SessionInventory)?;
        self.observe_members(&handle, &inventory)?;
        let members = self.remaining_members(&handle, &inventory)?;
        let inspect = |pid| -> Result<_> {
            Ok((
                start_marker_for(pid, Stage::SessionPid)?,
                executable_fingerprint(&process_executable_path(pid)?)?,
            ))
        };
        if handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?
            .is_some()
        {
            let helper = handle
                .role_mcp_helper
                .lock()
                .map_err(|_| anyhow!("role helper state poisoned"))?
                .clone();
            return agy_members_idle(
                handle.process.pid,
                handle.group_leader.pid,
                helper.as_ref(),
                &members,
                inspect,
            );
        }
        let observed_provider = process_executable_path(handle.process.pid).ok();
        let helper_image = handle
            .codex_helper_image
            .as_ref()
            .map(|image| latched_codex_helper_image(image, observed_provider.as_deref()))
            .transpose()?
            .flatten();
        native_members_idle(
            handle.process.pid,
            handle.group_leader.pid,
            helper_image.as_ref(),
            &handle.codex_helper_identity,
            &members,
            inspect,
        )
    }

    pub fn interrupt(&self, session_id: &str) -> Result<()> {
        self.interrupt_once(session_id).map(|_| ())
    }

    pub(crate) fn interrupt_resolved_implementer(
        &self,
        receipt: &crate::store::StoppedTurnReceipt,
    ) -> Result<bool> {
        self.interrupt_completed_turn(receipt, |store| {
            store.reserve_resolved_implementer_stop(receipt)
        })
    }

    pub(crate) fn interrupt_completed_probe_report(
        &self,
        receipt: &crate::store::StoppedTurnReceipt,
    ) -> Result<bool> {
        self.interrupt_completed_turn(receipt, |store| {
            store.reserve_completed_probe_report_stop(receipt)
        })
    }

    /// Stops the Single agent writer turn that made the receipt's report, and
    /// nothing newer: the live handle must still be that generation, epoch and
    /// process, and the store must still find the report current.
    pub(crate) fn interrupt_single_agent_report(
        &self,
        receipt: &crate::store::SingleAgentStopReceipt,
    ) -> Result<bool> {
        self.interrupt_exact_turn(
            &receipt.session_id,
            &receipt.generation_id,
            &receipt.transcript_epoch,
            Some(&receipt.process),
            |store| store.reserve_single_agent_stop(receipt),
        )
    }

    fn interrupt_completed_turn(
        &self,
        receipt: &crate::store::StoppedTurnReceipt,
        reserve: impl FnOnce(&Store) -> Result<bool>,
    ) -> Result<bool> {
        self.interrupt_exact_turn(
            &receipt.session_id,
            &receipt.generation_id,
            &receipt.transcript_epoch,
            None,
            reserve,
        )
    }

    fn interrupt_exact_turn(
        &self,
        session_id: &str,
        generation_id: &str,
        transcript_epoch: &str,
        process: Option<&ProcessIdentity>,
        reserve: impl FnOnce(&Store) -> Result<bool>,
    ) -> Result<bool> {
        let handle = self.handle(session_id)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some()
            || !handle.owner.is_role_generation(generation_id)
            || handle.transcript_epoch != transcript_epoch
            || process.is_some_and(|process| *process != handle.process)
        {
            return Ok(false);
        }
        let target = self.attached_stop_target(&handle)?;
        if !reserve(&self.store)? {
            return Ok(false);
        }
        *first_stop = Some(Instant::now());
        self.signal_reserved(&handle, target)?;

        Ok(true)
    }

    pub fn interrupt_once(&self, session_id: &str) -> Result<InterruptOutcome> {
        let handle = self.handle(session_id)?;
        self.interrupt_handle_once(&handle)
    }

    pub(crate) fn interrupt_for_end(
        &self,
        session_id: &str,
        generation: &str,
        epoch: &str,
        process: &str,
        anchor: &ProcessGenerationAnchor,
    ) -> Result<()> {
        let handle = self.handle(session_id)?;
        if !handle.owner.is_role_generation(generation)
            || handle.transcript_epoch != epoch
            || serde_json::to_string(&handle.process)? != process
            || handle.group_leader.pid != anchor.pid
            || handle.group_leader.process_group_id != anchor.process_group_id
            || handle.group_leader.boot_identity != anchor.boot_identity
            || !same_process_start(
                &handle.group_leader.native_start_marker,
                &anchor.native_start_marker,
            )
        {
            bail!("The attached process no longer matches the task invocation")
        }
        self.process_group_members(session_id)?;
        self.interrupt_handle_once(&handle)?;
        Ok(())
    }

    fn interrupt_handle_once(&self, handle: &SessionHandle) -> Result<InterruptOutcome> {
        let interrupt = Stage::SessionInterrupt.start();
        let result = self.reserve_and_signal_interrupt(handle);
        interrupt.finish(match &result {
            Ok(InterruptOutcome::Requested) => Outcome::Ok,
            Ok(InterruptOutcome::AlreadyRequested) => Outcome::Repeated,
            Err(error) if error.is::<GroupSignalFailed>() => Outcome::SignalFailed,
            Ok(InterruptOutcome::Stale) | Err(_) => Outcome::Refused,
        });
        result
    }

    fn reserve_and_signal_interrupt(&self, handle: &SessionHandle) -> Result<InterruptOutcome> {
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        let mut target = self.attached_stop_target(handle)?;
        if target.requested_at.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        self.reserve_interrupt(&mut target)?;
        *first_stop = Some(Instant::now());
        self.signal_reserved(handle, target)?;
        Ok(InterruptOutcome::Requested)
    }

    fn reserve_interrupt(&self, target: &mut StopTarget) -> Result<()> {
        let mut db = self.store.lock()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        target.recheck(&tx)?;
        let now = Utc::now().to_rfc3339();
        Store::mark_interrupt_requested_in(&tx, &target.session, &now)?;
        tx.commit()?;
        target.requested_at.get_or_insert(now);
        Ok(())
    }

    fn attached_stop_target(&self, handle: &SessionHandle) -> Result<StopTarget> {
        let target = StopTarget::read(&*self.store.lock()?, &handle.session_id)?;
        if !target.matches(handle) {
            bail!("The attached agent changed. Refresh Watch.")
        }
        self.verify_process(handle)?;
        Ok(target)
    }

    fn signal_reserved(&self, handle: &SessionHandle, mut target: StopTarget) -> Result<()> {
        if target.requested_at.is_none() {
            target.requested_at = self.store.lock()?.query_row(
                "SELECT interrupt_requested_at FROM sessions WHERE id=?1 AND status='interrupt_requested'",
                [&target.session], |r| r.get(0),
            )?;
        }
        if target.requested_at.is_none() {
            bail!("The Stop reservation is missing.")
        }
        self.signal_target(&target, Some(handle), libc::SIGINT, None)
    }

    pub(crate) fn stop_failed_session(
        &self,
        command: &crate::domain::HumanCommand,
    ) -> Result<crate::domain::OperationResult> {
        let crate::domain::HumanCommand::StopFailedSession { binding, .. } = command else {
            bail!("expected a failed-session stop command")
        };
        let request_hash = crate::store::json_hash(command)?;
        if let Some(receipt) = self.store.operation_receipt(
            command.operation_id(),
            "human_control",
            "human_command",
            &request_hash,
        )? {
            return Ok(serde_json::from_value(receipt)?);
        }
        let handle = match self.handle(&binding.session_id) {
            Ok(handle) => handle,
            Err(error) => {
                if let Some(receipt) = self.store.operation_receipt(
                    command.operation_id(),
                    "human_control",
                    "human_command",
                    &request_hash,
                )? {
                    return Ok(serde_json::from_value(receipt)?);
                }
                return Err(error);
            }
        };
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if let Some(receipt) = self.store.operation_receipt(
            command.operation_id(),
            "human_control",
            "human_command",
            &request_hash,
        )? {
            return Ok(serde_json::from_value(receipt)?);
        }
        if !handle.owner.is_role_generation(&binding.role_generation_id)
            || handle.transcript_epoch != binding.transcript_epoch
            || handle.process != binding.process_identity
        {
            bail!("The managed session changed. Refresh before choosing how to continue.")
        }
        let mut target = self.attached_stop_target(&handle)?;
        let (mut result, reserved) = self.store.reserve_failed_session_stop(command)?;
        if !reserved {
            return Ok(result);
        }
        let mut reserved_result = result.clone();
        if first_stop.is_some() {
            result.state = "stop_already_requested".into();
            result.detail["message"] = serde_json::json!("A stop was already requested. Checking its exit; task advancement stays paused until Continue or Run next.");
        } else {
            // A durable reservation is never replayed into another signal, even if delivery is uncertain.
            *first_stop = Some(std::time::Instant::now());
            target.version = result.version;
            target.reservation =
                Some(serde_json::json!([command.operation_id(), request_hash]).to_string());
            let delivered = self.signal_reserved(&handle, target);

            match delivered {
                Ok(()) => {
                    result.state = "stop_requested".into();
                    result.detail["message"] = serde_json::json!("Stop requested for this session. Checking its exit; other active agents may finish. Task advancement stays paused until Continue or Run next.");
                }
                Err(error) => {
                    result.detail["technical_details"] = serde_json::json!(format!("{error:#}")
                        .chars()
                        .take(2048)
                        .collect::<String>());
                }
            }
        }
        if let Err(error) = self.store.finish_failed_session_stop(&result) {
            reserved_result.detail["technical_details"] =
                serde_json::json!(format!("Could not record the stop outcome: {error:#}")
                    .chars()
                    .take(2048)
                    .collect::<String>());
            return Ok(reserved_result);
        }
        Ok(result)
    }

    pub(crate) fn deliver_recovery_stop(&self, target: &StopTarget, force: bool) -> Result<()> {
        target.require_recovery(&*self.store.lock()?)?;
        let handle = self.attached_handle(&target.session)?;
        let signal = if force { libc::SIGKILL } else { libc::SIGINT };
        self.signal_target(target, handle.as_deref(), signal, None)
    }

    pub(crate) fn signal_schedule_stop(
        &self,
        scheduled: &crate::domain::ScheduleNativeStopTarget,
        force: bool,
    ) -> Result<bool> {
        let binding = &scheduled.binding;
        if binding.process.is_none() {
            let mut connection = self.store.lock()?;
            let tx =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if !crate::recipes::schedule_stop_is_current_in(&tx, binding)?
                || !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM recipe_schedule_stop_targets WHERE id=?1
                 AND occurrence_id=?2 AND session_id=?3 AND transcript_epoch=?4
                 AND status!='quiescent' AND restore_invalidated_at IS NULL)",
                    rusqlite::params![
                        scheduled.id,
                        binding.occurrence_id,
                        binding.session_id,
                        binding.transcript_epoch
                    ],
                    |row| row.get::<_, bool>(0),
                )?
            {
                bail!("Scheduled stop target changed before cancellation")
            }
            let cancelled = tx.execute(
                "UPDATE sessions SET status='launch_failed',launch_state='failed',launch_error='Scheduled stop before spawning',updated_at=?1
                 WHERE id=?2 AND transcript_epoch=?3 AND launch_state='reserved' AND status='launch_reserved'",
                rusqlite::params![Utc::now().to_rfc3339(),binding.session_id,binding.transcript_epoch],
            )?;
            if cancelled != 1 {
                bail!("Scheduled startup identity is unknown; retain recovery fence")
            }
            tx.execute("UPDATE resume_invocations SET state='proven_nondelivery',updated_at=?1 WHERE session_id=?2 AND transcript_epoch=?3 AND state='reserved'",
                rusqlite::params![Utc::now().to_rfc3339(),binding.session_id,binding.transcript_epoch])?;
            tx.execute(
                "UPDATE role_generations SET status='launch_failed' WHERE id=?1",
                [&binding.role_generation_id],
            )?;
            tx.commit()?;
            return Ok(true);
        }
        let handle = self.attached_handle(&binding.session_id)?;
        let _boundary = handle
            .as_ref()
            .map(|handle| {
                handle
                    .io_boundary
                    .lock()
                    .map_err(|_| anyhow!("session I/O boundary poisoned"))
            })
            .transpose()?;
        let mut first_stop = handle
            .as_ref()
            .map(|handle| {
                handle
                    .first_stop_requested_at
                    .lock()
                    .map_err(|_| anyhow!("session stop state poisoned"))
            })
            .transpose()?;
        let mut db = self.store.lock()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut target = StopTarget::read(&tx, &binding.session_id)?;
        if !crate::recipes::schedule_stop_is_current_in(&tx, binding)?
            || !binding.matches_process(&target.owner, &target.epoch, &target.process)
            || handle
                .as_ref()
                .is_some_and(|handle| !target.matches(handle))
        {
            bail!("Scheduled stop target changed.")
        }
        let reservation = uuid::Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        // A scheduler pass can recur after a lost reply. Graceful and forced
        // delivery each spend their own authorization once for this target.
        let reserved = tx.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             SELECT ?1,?1,'service','session.schedule_stop.reserved','session',t.session_id,
               json_object('target',t.id,'force',?2,'requested_at',f.stop_requested_at),?3
             FROM recipe_schedule_stop_targets t JOIN recipe_schedule_fires f ON f.id=t.occurrence_id
             WHERE t.id=?4 AND t.occurrence_id=?5 AND t.session_id=?6 AND t.transcript_epoch=?7
               AND t.status!='quiescent' AND t.restore_invalidated_at IS NULL
               AND NOT EXISTS(SELECT 1 FROM audit_events e WHERE e.entity_kind='session'
                 AND e.entity_id=t.session_id AND e.event_code='session.schedule_stop.reserved'
                 AND json_extract(e.detail_json,'$.target')=t.id AND json_extract(e.detail_json,'$.force')=?2)",
            rusqlite::params![reservation, force, now, scheduled.id, binding.occurrence_id,
                binding.session_id, binding.transcript_epoch],
        )?;
        if reserved != 1 {
            return Ok(false);
        }
        if !force {
            if target.requested_at.is_some()
                || first_stop.as_ref().is_some_and(|stop| stop.is_some())
            {
                return Ok(false);
            }
            if tx.execute(
                "UPDATE sessions SET interrupt_requested_at=?1 WHERE id=?2
                 AND transcript_epoch=?3 AND interrupt_requested_at IS NULL",
                rusqlite::params![now, binding.session_id, binding.transcript_epoch],
            )? != 1
            {
                bail!("Scheduled Stop was already reserved.")
            }
            target.requested_at = Some(now);
        }
        tx.commit()?;
        drop(db);
        if !force {
            if let Some(stop) = first_stop.as_mut() {
                **stop = Some(Instant::now());
            }
        }
        let signal = if force { libc::SIGKILL } else { libc::SIGINT };
        self.signal_target(
            &target,
            handle.as_deref(),
            signal,
            Some((scheduled, &reservation)),
        )?;
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn force_stop_exact_managed_process(&self, session_id: &str) -> Result<()> {
        let handle = self.handle(session_id)?;
        let target = self.attached_stop_target(&handle)?;
        self.signal_target(&target, Some(&handle), libc::SIGKILL, None)
    }

    pub(crate) fn end_stop_target(
        db: &rusqlite::Connection,
        session: &str,
        generation: &str,
        epoch: &str,
        expected: &serde_json::Value,
    ) -> Result<(ProcessIdentity, ProcessGenerationAnchor)> {
        let (raw, anchor): (String, String) = db.query_row(
            "SELECT s.process_identity_json,s.recovery_anchor_json FROM sessions s
             JOIN role_generations g ON g.id=s.role_generation_id
             JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
             JOIN recovery_records r ON r.session_id=s.id AND r.attempt_id=e.attempt_id
             WHERE s.id=?1 AND g.id=?2 AND s.transcript_epoch=?3 AND e.phase!='ended'
               AND r.state='attention_required' AND r.process_identity_json=s.process_identity_json
               AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'
               AND json_extract(r.detail_json,'$.role_generation_id')=g.id
               AND json_extract(r.detail_json,'$.transcript_epoch')=s.transcript_epoch
               AND json_extract(r.detail_json,'$.interrupt_requested_at')=s.interrupt_requested_at
               AND json_extract(s.recovery_anchor_json,'$.boot_identity')=s.launch_boot_identity
               AND json_extract(s.recovery_anchor_json,'$.pid')=s.recovery_root_pid
               AND json_extract(s.recovery_anchor_json,'$.process_group_id')=s.recovery_process_group_id
               AND s.status IN ('interrupt_requested','recovery_required') AND s.desired_running=0",
            rusqlite::params![session,generation,epoch], |r| Ok((r.get(0)?,r.get(1)?)))
            .context("The End stop decision no longer matches this invocation.")?;
        let process: ProcessIdentity = serde_json::from_str(&raw)?;
        let anchor: ProcessGenerationAnchor = serde_json::from_str(&anchor)?;
        if serde_json::to_value(&process)? != *expected
            || process.pid <= 1
            || process.process_group_id <= 1
            || process.process_group_id != anchor.process_group_id
            || anchor.pid as i32 != anchor.process_group_id
            || anchor.native_start_marker.trim().is_empty()
        {
            bail!("The End stop target changed. Refresh recovery.")
        }
        Ok((process, anchor))
    }

    fn signal_target(
        &self,
        target: &StopTarget,
        attached: Option<&SessionHandle>,
        signal: libc::c_int,
        schedule: Option<(&crate::domain::ScheduleNativeStopTarget, &str)>,
    ) -> Result<()> {
        let generation = StopGeneration::observe(target)?;
        let boot = system_boot_identity()?;
        let inventory = self.process_inventory(Stage::SessionInventory)?;
        let leader = &target.leader;
        let process = &target.process;
        self.select_stop_group(target, attached, &boot, &inventory)?;
        if !same_process_start(
            &start_marker_for(process.pid, Stage::SessionPid)?,
            &process.native_start_marker,
        ) || !same_process_start(
            &start_marker_for(leader.pid, Stage::SessionPid)?,
            &leader.native_start_marker,
        ) {
            bail!("The recorded process generation changed before Stop.")
        }
        let sessions = self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?;
        let mut child = match (sessions.get(&target.session), attached) {
            (Some(SessionEntry::Attached(current)), Some(handle))
                if std::ptr::eq(current.as_ref(), handle) && target.matches(handle) =>
            {
                Some(
                    handle
                        .child
                        .lock()
                        .map_err(|_| anyhow!("provider child lock poisoned"))?,
                )
            }
            (None, None) => None,
            _ => bail!("The terminal attachment changed before Stop."),
        };
        if let Some(child) = &mut child {
            if child.process_id() != Some(leader.pid) || child.try_wait()?.is_some() {
                bail!("The attached leader is no longer active.")
            }
        }
        let mut connection = self.store.lock()?;
        let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        target.recheck(&db)?;
        if target.recovery.is_some() {
            target.require_recovery(&db)?;
        }
        if let Some((scheduled, reservation)) = schedule {
            if !crate::recipes::schedule_stop_is_current_in(&db, &scheduled.binding)?
                || !db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audit_events e JOIN recipe_schedule_stop_targets t
                   ON t.id=json_extract(e.detail_json,'$.target') AND t.session_id=e.entity_id
                 JOIN recipe_schedule_fires f ON f.id=t.occurrence_id
                 WHERE e.id=?1 AND t.id=?2 AND t.status!='quiescent'
                   AND json_extract(e.detail_json,'$.requested_at')=f.stop_requested_at
                   AND json_extract(e.detail_json,'$.force')=?3)",
                    rusqlite::params![reservation, scheduled.id, signal == libc::SIGKILL],
                    |row| row.get::<_, bool>(0),
                )?
            {
                bail!("Scheduled stop target changed before delivery.")
            }
        }
        // Store contention can outlive a detached leader. Only direct kernel
        // observations belong between writer admission and the signal.
        let group = leader.process_group_id;
        if unsafe { libc::getpgid(process.pid as libc::pid_t) } != group
            || unsafe { libc::getpgid(leader.pid as libc::pid_t) } != group
        {
            bail!("The recorded process group changed before Stop.")
        }
        generation.require_unchanged(&StopGeneration::observe(target)?)?;
        if unsafe { libc::killpg(group, signal) } != 0 {
            return Err(std::io::Error::last_os_error()).context(GroupSignalFailed);
        }
        Ok(())
    }

    fn select_stop_group(
        &self,
        target: &StopTarget,
        attached: Option<&SessionHandle>,
        boot: &str,
        inventory: &[ProcessInfo],
    ) -> Result<()> {
        let leader = &target.leader;
        let process = &target.process;
        if boot != leader.boot_identity {
            bail!("The recorded process generation changed before Stop.")
        }
        // Refusing the signal must not lose a member that this inventory saw first.
        self.retain_stop_members(target, attached, inventory)?;
        if !inventory.iter().any(|row| {
            row.pid == leader.pid
                && row.pgid == leader.process_group_id
                && same_process_start(&row.start, &leader.native_start_marker)
        }) || !inventory.iter().any(|row| {
            row.pid == process.pid
                && row.pgid == leader.process_group_id
                && (process.pid == leader.pid || row.ppid == leader.pid)
                && same_process_start(&row.start, &process.native_start_marker)
        }) {
            bail!("The recorded process generation changed before Stop.")
        }
        Ok(())
    }

    fn retain_stop_members(
        &self,
        target: &StopTarget,
        attached: Option<&SessionHandle>,
        inventory: &[ProcessInfo],
    ) -> Result<()> {
        if let Some(handle) = attached {
            if !target.matches(handle) {
                bail!("The terminal attachment changed before Stop.")
            }
            return self.observe_members(handle, inventory);
        }
        let recorded = self.store.session_members(
            &target.session,
            &target.epoch,
            &serde_json::to_string(&target.process)?,
        )?;
        self.retain_owned_members(
            &target.session,
            &target.epoch,
            &target.process,
            &target.leader,
            &recorded,
            inventory,
        )?;
        Ok(())
    }

    pub(crate) fn interrupt_setup_manager(
        &self,
        session_id: &str,
        reviewed: Option<StopTarget>,
        control: &str,
        operation: &str,
        retry: bool,
    ) -> Result<InterruptOutcome> {
        let handle = self.handle(session_id)?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        let mut target = reviewed.context("The setup manager changed before Stop.")?;
        target.setup_stop = Some(serde_json::json!([control, operation]).to_string());
        if target != self.attached_stop_target(&handle)? {
            bail!("The setup manager stop request changed. Refresh setup.")
        }
        if !retry && (first_stop.is_some() || target.requested_at.is_some()) {
            bail!("The prior manager Stop is awaiting confirmation. Check Watch.")
        }
        if target.requested_at.is_none() {
            self.reserve_interrupt(&mut target)?;
        }
        first_stop.get_or_insert_with(Instant::now);
        self.signal_reserved(&handle, target)?;

        Ok(InterruptOutcome::Requested)
    }

    pub(crate) fn request_manager_service_stop(
        &self,
        attempt_id: &str,
        phase: &str,
        receipt: &crate::store::ManagerServiceStopReceipt,
    ) -> Result<InterruptOutcome> {
        let handle = self.handle(&receipt.session_id)?;
        if !handle.owner.is_role_generation(&receipt.generation_id)
            || handle.transcript_epoch != receipt.transcript_epoch
        {
            return Ok(InterruptOutcome::Stale);
        }
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        let target = self.attached_stop_target(&handle)?;
        match self
            .store
            .claim_manager_service_stop(attempt_id, phase, receipt)?
        {
            crate::store::ManagerServiceStopClaim::Stale => Ok(InterruptOutcome::Stale),
            crate::store::ManagerServiceStopClaim::AlreadyRequested => {
                Ok(InterruptOutcome::AlreadyRequested)
            }
            crate::store::ManagerServiceStopClaim::Claimed => {
                *first_stop = Some(std::time::Instant::now());
                self.signal_reserved(&handle, target)?;
                Ok(InterruptOutcome::Requested)
            }
        }
    }

    pub(crate) fn request_setup_retained_first_turn_stop(
        &self,
        receipt: &crate::store::SetupRetainedFirstTurnStopReceipt,
    ) -> Result<InterruptOutcome> {
        let handle = self.handle(&receipt.session_id)?;
        if !handle.owner.is_role_generation(&receipt.generation_id)
            || handle.transcript_epoch != receipt.transcript_epoch
            || serde_json::to_string(&handle.process)? != receipt.process_identity_json
        {
            return Ok(InterruptOutcome::Stale);
        }
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        let target = self.attached_stop_target(&handle)?;
        match self.store.claim_setup_retained_first_turn_stop(receipt)? {
            crate::store::ManagerServiceStopClaim::Stale => Ok(InterruptOutcome::Stale),
            crate::store::ManagerServiceStopClaim::AlreadyRequested => {
                Ok(InterruptOutcome::AlreadyRequested)
            }
            crate::store::ManagerServiceStopClaim::Claimed => {
                *first_stop = Some(std::time::Instant::now());
                deliver_setup_retained_first_turn_signal(
                    &self.store,
                    &receipt.session_id,
                    &receipt.transcript_epoch,
                    handle.process.process_group_id,
                    |_| {
                        self.signal_reserved(&handle, target)
                            .map_err(std::io::Error::other)
                    },
                )?;
                Ok(InterruptOutcome::Requested)
            }
        }
    }

    pub fn active_session_ids(&self) -> Result<Vec<String>> {
        self.observe_attached_sessions()?
    }

    pub fn peer_is_managed_or_descendant(&self, peer: &PeerProcessIdentity) -> Result<bool> {
        self.peer_is_managed_for(peer, Stage::OtherInventory)
    }

    pub(crate) fn peer_is_managed_for(
        &self,
        peer: &PeerProcessIdentity,
        purpose: Stage,
    ) -> Result<bool> {
        let inventory = self.process_inventory(purpose)?;
        self.managed_peer_in(peer, &inventory)
    }

    fn managed_peer_in(
        &self,
        peer: &PeerProcessIdentity,
        inventory: &[ProcessInfo],
    ) -> Result<bool> {
        if crate::chat::owns_peer(&self.store, peer, inventory)? {
            return Ok(true);
        }
        let mut managed_members = HashMap::new();
        for handle in self.handles()? {
            managed_members
                .entry(handle.process.pid)
                .or_insert_with(|| handle.process.native_start_marker.clone());
            let known_members = handle
                .known_members
                .lock()
                .map_err(|_| anyhow!("known process member lock poisoned"))?;
            for (pid, start) in known_members.iter() {
                managed_members.entry(*pid).or_insert_with(|| start.clone());
            }
        }
        peer_matches_managed_identity_or_descendant(peer, inventory, &managed_members)
    }

    fn require_non_chat_role_peer(
        &self,
        peer: &PeerProcessIdentity,
        inventory: &[ProcessInfo],
    ) -> Result<()> {
        if crate::chat::owns_peer(&self.store, peer, inventory)? {
            bail!("Chat processes cannot use role controls.")
        }
        Ok(())
    }

    pub(crate) fn check_chat_role_source(&self, peer: &crate::task_cli::RolePeer) -> Result<()> {
        if crate::chat::active(&*self.store.lock()?)? == 0 {
            return Ok(());
        }
        peer.revalidate()?;
        let source = PeerProcessIdentity {
            pid: peer.pid(),
            native_start_marker: start_marker_for(peer.pid(), Stage::RolePid)?,
        };
        let inventory = self.process_inventory(Stage::RoleInventory)?;
        peer.revalidate()?;
        self.require_non_chat_role_peer(&source, &inventory)
    }

    pub(crate) fn notify_manager_notice(&self, session_id: &str) -> Result<()> {
        if let Some(handle) = self.attached_handle(session_id)? {
            handle.manager_notice.notify_one();
        }
        Ok(())
    }

    pub(crate) async fn wait_for_manager_notice(
        &self,
        session_id: &str,
        role_generation_id: &str,
        transcript_epoch: &str,
    ) -> Result<()> {
        let handle = self.handle(session_id)?;
        if !handle.owner.is_role_generation(role_generation_id)
            || handle.transcript_epoch != transcript_epoch
        {
            bail!("Manager notice requested for a different invocation")
        }
        // The notice is only a wake-up. Pending work stays in the store until claimed.
        let mut notified = std::pin::pin!(handle.manager_notice.notified());
        notified.as_mut().enable();
        if !Arc::ptr_eq(&handle, &self.handle(session_id)?) {
            bail!("Manager invocation changed before waiting for a notice")
        }
        notified.await;
        if !Arc::ptr_eq(&handle, &self.handle(session_id)?) {
            bail!("Manager invocation changed while waiting for a notice")
        }
        Ok(())
    }

    pub async fn await_role_attachment(
        &self,
        session_id: &str,
        role_generation_id: &str,
    ) -> Result<()> {
        const ATTACHMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
        const ATTACHMENT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);

        match self.attachment_generation_matches(session_id, role_generation_id)? {
            Some(true) => return Ok(()),
            Some(false) => {
                bail!("session {session_id} is attached to a different role generation")
            }
            None => {}
        }
        let boot_identity = tokio::task::spawn_blocking(system_boot_identity)
            .await
            .context("join operating-system boot identity lookup")??;
        if !self.store.session_is_spawning_for_attachment(
            session_id,
            role_generation_id,
            &boot_identity,
        )? {
            return Ok(());
        }

        let deadline = std::time::Instant::now() + ATTACHMENT_TIMEOUT;
        loop {
            match self.attachment_generation_matches(session_id, role_generation_id)? {
                Some(true) => return Ok(()),
                Some(false) => {
                    bail!("session {session_id} attached to a different role generation while awaiting startup")
                }
                None => {}
            }
            if !self.store.session_is_spawning_for_attachment(
                session_id,
                role_generation_id,
                &boot_identity,
            )? {
                match self.attachment_generation_matches(session_id, role_generation_id)? {
                    Some(true) => return Ok(()),
                    Some(false) => {
                        bail!("session {session_id} attached to a different role generation while awaiting startup")
                    }
                    None => {
                        bail!("session {session_id} stopped awaiting same-generation supervisor attachment")
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                bail!(
                    "session {session_id} timed out awaiting same-generation supervisor attachment"
                )
            }
            tokio::time::sleep(ATTACHMENT_POLL_INTERVAL).await;
        }
    }

    pub(crate) fn validate_role_peer(
        &self,
        session_id: &str,
        role_generation_id: &str,
        role_peer: crate::task_cli::RolePeer,
    ) -> Result<RolePeerProvenance> {
        let handle = self.handle(session_id)?;
        if !handle.owner.is_role_generation(role_generation_id) {
            bail!("session {session_id} is attached to a different role generation")
        }
        let peer_pid = role_peer.pid();
        role_peer.revalidate()?;
        let peer_start = start_marker_for(peer_pid, Stage::RolePid)?;
        let inventory = inventory_for(Stage::RoleInventory)?;
        role_peer.revalidate()?;
        self.require_non_chat_role_peer(
            &PeerProcessIdentity {
                pid: peer_pid,
                native_start_marker: peer_start.clone(),
            },
            &inventory,
        )?;
        let by_pid = inventory
            .iter()
            .map(|process| (process.pid, process))
            .collect::<HashMap<_, _>>();
        let peer = by_pid
            .get(&peer_pid)
            .copied()
            .ok_or_else(|| anyhow!("role peer PID {peer_pid} is absent from process inventory"))?;
        if !same_process_start(&peer.start, &peer_start) {
            Stage::RoleMismatch.start().finish(Outcome::Mismatch);
            bail!("role peer changed before ancestry validation")
        }
        self.observe_members(&handle, &inventory)?;
        let mut current = peer_pid;
        let mut visited = HashSet::new();
        let mut rooted = false;
        while current > 1 && visited.insert(current) {
            let process = by_pid
                .get(&current)
                .ok_or_else(|| anyhow!("role peer ancestry became unknown at PID {current}"))?;
            if process.pid == handle.process.pid
                && same_process_start(&process.start, &handle.process.native_start_marker)
            {
                rooted = true;
                break;
            }
            current = process.ppid;
        }
        if !rooted {
            bail!("role peer PID {peer_pid} is not a verified descendant of session {session_id}")
        }
        self.verify_process_for(&handle, Stage::RolePid)?;
        Ok(RolePeerProvenance {
            peer_pid,
            peer_process_group_id: peer.pgid,
            peer_start_marker: peer.start.clone(),
            managed_root_pid: handle.process.pid,
            managed_root_start_marker: handle.process.native_start_marker.clone(),
            state: "managed_process_group_untrusted_payload".to_owned(),
        })
    }

    /// Called only after the authenticated role IPC peer and its ancestry have been checked.
    pub(crate) fn record_role_tool_inventory(
        &self,
        binding: (&str, &str, &str),
        peer: &RolePeerProvenance,
        executable: &std::path::Path,
        catalog: &[String],
    ) -> Result<()> {
        let (session, generation, epoch) = binding;
        let handle = self.handle(session)?;
        if !handle.owner.is_role_generation(generation)
            || handle.transcript_epoch != epoch
            || handle.process.pid != peer.managed_root_pid
            || !same_process_start(
                &handle.process.native_start_marker,
                &peer.managed_root_start_marker,
            )
            || process_executable_path(peer.peer_pid)?.canonicalize()?
                != executable.canonicalize()?
            || !same_process_start(
                &start_marker_for(peer.peer_pid, Stage::RolePid)?,
                &peer.peer_start_marker,
            )
        {
            bail!("role tools must be listed by the current managed AgentPane helper")
        }
        if let Some(turn) = handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?
            .as_ref()
        {
            if !turn.matches_inventory(catalog) {
                bail!("AGY role helper listed tools outside the reserved inventory");
            }
        } else if !catalog.is_empty() {
            bail!("AGY role inventory requires a managed AGY session");
        }
        let mut listed = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?;
        let identity = NativeHelperIdentity {
            pid: peer.peer_pid,
            native_start_marker: peer.peer_start_marker.clone(),
        };
        if listed.as_ref().is_none_or(|h| h.identity != identity) {
            *listed = Some(RoleMcpHelper {
                image: executable_fingerprint(executable)?,
                identity,
                keyboard_returned: false,
            });
        }
        Ok(())
    }

    pub(crate) fn agy_directory(
        &self,
        session: &str,
        epoch: &str,
        query: crate::providers::agy_directory::Query,
    ) -> Result<serde_json::Value> {
        let handle = self.handle(session)?;
        anyhow::ensure!(handle.transcript_epoch == epoch, "AGY invocation changed");
        let (root, checkout, protected) = handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?
            .as_ref()
            .context("AGY turn unavailable")?
            .directory_scope()?;
        crate::providers::agy_directory::list(&root, &checkout, &protected, query)
    }

    pub(crate) fn agy_role_credential(
        &self,
        session: &str,
        peer: crate::task_cli::RolePeer,
        executable: &std::path::Path,
    ) -> Result<String> {
        let handle = self.handle(session)?;
        let SessionOwner::RoleGeneration(generation) = &handle.owner else {
            bail!("Expected an AGY role session")
        };
        self.validate_role_peer(session, generation, peer.clone())?;
        if process_executable_path(peer.pid())?.canonicalize()? != executable.canonicalize()? {
            bail!("AGY role operations require the managed AgentPane helper")
        }
        peer.revalidate()?;
        let state = handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?;
        Ok(state
            .as_ref()
            .context("AGY session is unavailable")?
            .credential
            .clone())
    }

    pub(crate) fn agy_hook(
        &self,
        bound: &crate::domain::HookInvocation,
        peer: &RolePeerProvenance,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let handle = self.handle(&bound.session_id)?;
        if handle.transcript_epoch != bound.transcript_epoch
            || !handle.owner.is_role_generation(&bound.role_generation_id)
        {
            bail!("AGY invocation changed during hook delivery");
        }
        let mut turn = handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?;
        let turn = turn.as_mut().context("AGY session is unavailable")?;
        let event = payload["hookEventName"]
            .as_str()
            .context("Missing native AGY event")?;
        let matched = payload["conversationId"].as_str() == Some(turn.native_id.as_str())
            && payload["cwd"].as_str() == turn.workspace.to_str()
            && payload["modelName"].as_str() == Some(turn.model.as_str());
        let listed = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?
            .clone();
        let returned = listed.is_some_and(|helper| {
            helper.keyboard_returned
                && start_marker_for(helper.identity.pid, Stage::RolePid).is_ok_and(|start| {
                    same_process_start(&start, &helper.identity.native_start_marker)
                })
        });
        if event == "PreInvocation" {
            if !matched || turn.conversation_mismatch {
                turn.conversation_mismatch = true;
                self.store
                    .record_agy_hook(bound, peer, payload, matched, None, false, None)?;
                return Ok(serde_json::json!({"terminationBehavior":"terminate"}));
            }
            if returned
                && turn.submitted
                && !turn.accepted
                && payload["invocationNum"] == 0
                && payload["lastUserInput"] == turn.marker
            {
                let prompt = turn
                    .prompt
                    .as_deref()
                    .context("AGY prompt already consumed")?;
                self.store
                    .record_agy_hook(bound, peer, payload, true, Some(prompt), true, None)?;
                let prompt = turn.prompt.take().context("AGY prompt already consumed")?;
                turn.accepted = true;
                return Ok(serde_json::json!({"injectSteps":[{"userMessage":prompt}]}));
            }
            if !returned || !turn.accepted || payload["lastUserInput"] == turn.marker {
                return Ok(serde_json::json!({"terminationBehavior":"terminate"}));
            }
        }
        let active = matched && !turn.conversation_mismatch && returned && turn.accepted;
        let permitted =
            (event == "PreToolUse").then(|| active && turn.allows_tool(&payload["toolCall"]));
        self.store
            .record_agy_hook(bound, peer, payload, matched, None, active, permitted)?;
        if let Some(allowed) = permitted {
            return Ok(serde_json::json!({"decision": if allowed { "allow" } else { "deny" }}));
        }
        Ok(serde_json::json!({}))
    }

    pub(crate) fn require_returned_role_helper(
        &self,
        (session, generation, epoch): (&str, &str, &str),
        peer: &RolePeerProvenance,
        tool: &str,
    ) -> Result<()> {
        let handle = self.handle(session)?;
        if handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?
            .as_ref()
            .is_some_and(|turn| {
                !turn.accepted
                    || turn.conversation_mismatch
                    || !turn.tools.iter().any(|allowed| allowed == tool)
            })
        {
            bail!("AGY has not accepted the task in the expected conversation")
        }
        let listed = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?;
        let current = listed.as_ref().is_some_and(|helper| {
            helper.keyboard_returned
                && helper.identity.pid == peer.peer_pid
                && same_process_start(
                    &helper.identity.native_start_marker,
                    &peer.peer_start_marker,
                )
        });
        if !current
            || !handle.owner.is_role_generation(generation)
            || handle.transcript_epoch != epoch
            || handle.process.pid != peer.managed_root_pid
            || !same_process_start(
                &handle.process.native_start_marker,
                &peer.managed_root_start_marker,
            )
        {
            bail!("Open /mcp in the current AGY terminal, close the panel and return keyboard control to AgentPane before using role tools")
        }
        Ok(())
    }

    pub(crate) fn role_tool_inventory_status(&self, session: &str) -> Result<Option<&'static str>> {
        let Some(handle) = self.attached_handle(session)? else {
            return Ok(None);
        };
        let Some(helper) = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?
            .clone()
        else {
            return Ok(None);
        };
        let inventory = inventory_for(Stage::RoleInventory)?;
        let live = inventory.iter().any(|process| {
            process.pid == helper.identity.pid
                && same_process_start(&process.start, &helper.identity.native_start_marker)
        });
        Ok(Some(if !live {
            "disconnected"
        } else if helper.keyboard_returned {
            "keyboard_returned"
        } else {
            "listed"
        }))
    }

    pub(crate) fn inspect_agy_startup(
        &self,
        session: &str,
        epoch: &str,
        inventory: Option<&str>,
    ) -> Result<&'static str> {
        let stage = self.agy_startup_status(session, epoch, inventory)?;
        let (status, released, accepted, turn_error): (String, bool, bool, bool) = self.store.lock()?.query_row(
            "WITH observed AS (
               SELECT h.rowid AS sequence,h.event_name,h.payload_json FROM sessions s JOIN hook_events h ON h.session_id=s.id AND h.role_generation_id=s.role_generation_id
               WHERE s.id=?1 AND s.transcript_epoch=?2 AND h.native_session_id=s.native_session_id AND h.provider='agy'
                 AND h.event_name IN ('PreInvocation','Stop') AND json_extract(h.payload_json,'$.epoch')=?2
             ) SELECT s.status,EXISTS(SELECT 1 FROM observed WHERE event_name='PreInvocation' AND json_extract(payload_json,'$.task_release')=1),
               EXISTS(SELECT 1 FROM observed WHERE event_name='PreInvocation' AND json_extract(payload_json,'$.task_accepted')=1),
               COALESCE((SELECT event_name='Stop' AND json_extract(payload_json,'$.terminationReason')='ERROR'
                 FROM observed WHERE json_extract(payload_json,'$.matched')=1 ORDER BY sequence DESC LIMIT 1),0)
             FROM sessions s WHERE s.id=?1 AND s.provider='agy' AND s.transcript_epoch=?2",
            rusqlite::params![session,epoch], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        Ok(match status.as_str() {
            "running" if turn_error && stage != Some("conversation_mismatch") => {
                "native_turn_error"
            }
            "running" if stage == Some("task_released") && accepted => "task_accepted",
            "running" => stage.unwrap_or("session_unattached"),
            "exited" if released => "exited_after_task_release",
            "exited" => "exited_before_task_release",
            "launch_reserved" => "starting",
            "launch_failed" => "launch_failed",
            "interrupt_requested" => "stopping",
            "recovery_required" => "recovery_required",
            _ => "unknown_session_state",
        })
    }

    fn agy_startup_status(
        &self,
        session: &str,
        epoch: &str,
        inventory: Option<&str>,
    ) -> Result<Option<&'static str>> {
        let Some(handle) = self.attached_handle(session)? else {
            return Ok(None);
        };
        if handle.transcript_epoch != epoch {
            return Ok(None);
        }
        let turn = handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?;
        Ok(turn.as_ref().map(|turn| match inventory {
            _ if turn.conversation_mismatch => "conversation_mismatch",
            Some("disconnected") => "reconnect_role_tools",
            Some("listed") => "return_keyboard",
            Some("keyboard_returned") if turn.accepted => "task_released",
            Some("keyboard_returned") => "waiting_for_native_turn",
            _ => "waiting_for_role_tools",
        }))
    }

    /// Record an explicit human handback for this helper generation. Disconnect,
    /// EOF, lease expiry and guidance cleanup use release_attachment_input.
    pub(crate) fn return_operator_input(
        &self,
        binding: &AttachmentBinding,
        lease: &str,
    ) -> Result<()> {
        self.return_bound_input(binding, &mut Some(lease.to_owned()), None)
    }

    pub(crate) fn return_bound_input(
        &self,
        binding: &AttachmentBinding,
        local_lease: &mut Option<String>,
        control: Option<crate::store::CmuxControl<'_>>,
    ) -> Result<()> {
        let lease = local_lease
            .as_deref()
            .context("This attachment has no keyboard lease.")?;
        let handle = self.attachment_handle(binding, None)?;
        let _io = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        let mut listed = handle
            .role_mcp_helper
            .lock()
            .map_err(|_| anyhow!("role helper state poisoned"))?;
        if listed.is_none() && control.is_none() {
            return self.store.release_input_lease(&binding.session_id, lease);
        }
        self.store.return_helper_input(binding, lease, control)?;
        // The release committed even if helper validation or the PTY write fails.
        *local_lease = None;
        #[cfg(test)]
        if let Some(after_release) = AFTER_KEYBOARD_RELEASE.take() {
            after_release()?;
        }
        let Some(helper) = listed.as_mut() else {
            return Ok(());
        };
        if !start_marker_for(helper.identity.pid, Stage::RolePid)
            .is_ok_and(|start| same_process_start(&start, &helper.identity.native_start_marker))
        {
            *listed = None;
            bail!("The AGY role helper disconnected. Reattach and open /mcp to reconnect it before returning keyboard control.");
        }
        helper.keyboard_returned = true;
        drop(listed);
        let mut agy = handle
            .agy_turn
            .lock()
            .map_err(|_| anyhow!("AGY turn state poisoned"))?;
        if let Some(turn) = agy.as_mut().filter(|turn| !turn.submitted) {
            self.check_spawn_target(&binding.session_id, &binding.transcript_epoch, None)?;
            // A failed or partial PTY write is ambiguous. Never replay the marker.
            turn.submitted = true;
            let mut input = handle
                .input
                .lock()
                .map_err(|_| anyhow!("PTY input lock poisoned"))?;
            input.write_all(turn.marker.as_bytes())?;
            input.flush()?;
            input.write_all(b"\r")?;
            input.flush()?;
        }
        Ok(())
    }

    pub fn process_group_members(&self, session_id: &str) -> Result<Vec<serde_json::Value>> {
        let Some(handle) = self.attached_handle(session_id)? else {
            // Capability inspection remains available after a PTY's exit is
            // recorded and its handle is dropped.
            let exited: bool = self.store.lock()?.query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1
                 AND status='exited' AND json_extract(exit_json,'$.process_group_quiescent')=1
                 AND capture_state IN ('complete','failed'))",
                [session_id],
                |row| row.get(0),
            )?;
            if exited {
                return Ok(Vec::new());
            }
            bail!("session {session_id} is not attached to this service boot")
        };
        let inventory = inventory_for(Stage::SessionInventory)?;
        self.observe_members(&handle, &inventory)?;
        Ok(self
            .remaining_members(&handle, &inventory)?
            .into_iter()
            .map(|member| {
                serde_json::json!({
                    "pid": member.pid, "ppid": member.ppid, "pgid": member.pgid,
                    "start": member.start, "command": member.command
                })
            })
            .collect())
    }

    fn handles(&self) -> Result<Vec<Arc<SessionHandle>>> {
        Ok(self
            .sessions
            .read()
            .map_err(|_| anyhow!("supervisor session map poisoned"))?
            .values()
            .filter_map(SessionEntry::attached)
            .cloned()
            .collect())
    }

    fn handle(&self, session_id: &str) -> Result<Arc<SessionHandle>> {
        self.attached_handle(session_id)?
            .ok_or_else(|| anyhow!("session {session_id} is not attached to this service boot"))
    }

    fn attached_handle(&self, session_id: &str) -> Result<Option<Arc<SessionHandle>>> {
        Ok(self
            .sessions
            .read()
            .map_err(|_| anyhow!("supervisor session map poisoned"))?
            .get(session_id)
            .and_then(SessionEntry::attached)
            .cloned())
    }

    fn attachment_handle(
        &self,
        binding: &AttachmentBinding,
        guidance_id: Option<&str>,
    ) -> Result<Arc<SessionHandle>> {
        let handle = self.handle(&binding.session_id)?;
        if !attachment_matches_handle(binding, &handle) {
            if let Some(guidance) = guidance_id {
                let connection = self.store.lock()?;
                if crate::store::is_report_reminder(&connection, guidance)? {
                    return Err(crate::store::ReportReminderRefused(
                        "terminal attachment binding no longer matches this service session".into(),
                    )
                    .into());
                }
            }
            bail!("terminal attachment binding no longer matches this service session")
        }
        Ok(handle)
    }

    fn live_attachment_binding_locked(
        &self,
        handle: &SessionHandle,
        guidance_id: Option<&str>,
    ) -> Result<AttachmentBinding> {
        let role_generation_id = handle
            .owner
            .require_role_generation("terminal attachment")
            .map_err(|error| anyhow!(error))?;
        self.verify_process(handle)?;
        let binding = AttachmentBinding {
            session_id: handle.session_id.clone(),
            role_generation_id: role_generation_id.to_owned(),
            transcript_epoch: handle.transcript_epoch.clone(),
            process: handle.process.clone(),
        };
        self.store
            .verify_attachment_binding_for_guidance(&binding, guidance_id)?;
        Ok(binding)
    }

    fn verify_attachment_binding_locked(
        &self,
        handle: &SessionHandle,
        binding: &AttachmentBinding,
        guidance_id: Option<&str>,
    ) -> Result<()> {
        if handle.session_id != binding.session_id
            || !handle.owner.is_role_generation(&binding.role_generation_id)
            || handle.transcript_epoch != binding.transcript_epoch
            || handle.process != binding.process
        {
            if let Some(guidance) = guidance_id {
                let connection = self.store.lock()?;
                if crate::store::is_report_reminder(&connection, guidance)? {
                    return Err(crate::store::ReportReminderRefused(
                        "terminal attachment binding no longer matches the live generation".into(),
                    )
                    .into());
                }
            }
            bail!("terminal attachment binding no longer matches the live generation")
        }
        self.verify_process(handle)?;
        self.store
            .verify_attachment_binding_for_guidance(binding, guidance_id)
    }

    /// Resolves the small window between a provider's exit and the periodic
    /// reconciler recording that exact exit. This is deliberately available
    /// only from the transcript path while the caller holds the session I/O
    /// boundary: input, lease, and resize operations remain live-only.
    fn reconcile_attachment_exit_locked(&self, handle: &SessionHandle) -> Result<()> {
        let status = handle
            .child
            .lock()
            .map_err(|_| anyhow!("provider child lock poisoned"))?
            .try_wait()?;
        let Some(status) = status else {
            return Ok(());
        };
        let inventory = self
            .process_inventory(Stage::SessionInventory)
            .context("cannot verify attachment process-group quiescence after provider exit")?;
        self.observe_members(handle, &inventory)?;
        let (remaining, members) = self.member_evidence(handle, &inventory)?;
        if remaining.is_empty() {
            self.settle_attached_exit_locked(
                handle,
                &status,
                Instant::now(),
                &members,
                "attachment_transcript_reconciliation",
            )?;
        }
        Ok(())
    }

    fn settle_attached_exit_locked(
        &self,
        handle: &SessionHandle,
        status: &portable_pty::ExitStatus,
        absent_at: Instant,
        members: &[MemberIdentity],
        source: &str,
    ) -> Result<bool> {
        if !self.terminal_closed_locked(handle, Some(absent_at))? {
            return Ok(false);
        }
        let process_json = serde_json::to_string(&handle.process)?;
        let output_tail = (!status.success())
            .then(|| {
                transcript::recent_output_summary(
                    &self.transcripts_root,
                    &handle.session_id,
                    &handle.transcript_epoch,
                    2048,
                )
                .ok()
                .flatten()
            })
            .flatten();
        let published = self.store.settle_attached_exit(
            &handle.session_id,
            &handle.transcript_epoch,
            &process_json,
            &serde_json::json!({
                "status": format!("{status:?}"),
                "observed_at": Utc::now().to_rfc3339(),
                "success": status.success(),
                "code": status.exit_code(),
                "output_tail": output_tail,
                "structured_result_required": true,
                "process_group_quiescent": true,
                "source": source
            })
            .to_string(),
            members,
        )?;
        // EOF and capture were persisted under the I/O boundary. The reader's
        // pending flag may still be set until its final stack guard drops.
        let settled = published || self.session_capture_settled(handle, &process_json)?;
        if settled {
            self.remove_settled_handle(handle)?;
        }
        Ok(settled)
    }

    pub(crate) fn attachment_generation_matches(
        &self,
        session_id: &str,
        role_generation_id: &str,
    ) -> Result<Option<bool>> {
        Ok(self
            .attached_handle(session_id)?
            .map(|handle| handle.owner.is_role_generation(role_generation_id)))
    }

    fn verify_process(&self, handle: &SessionHandle) -> Result<()> {
        self.verify_process_for(handle, Stage::SessionPid)
    }

    fn verify_process_for(&self, handle: &SessionHandle, purpose: Stage) -> Result<()> {
        let observed = start_marker_for(handle.process.pid, purpose)?;
        if !same_process_start(&observed, &handle.process.native_start_marker) {
            Stage::SessionMismatch.start().finish(Outcome::Mismatch);
            bail!(
                "PID {} no longer matches recorded process start identity",
                handle.process.pid
            )
        }
        let pgid = unsafe { libc::getpgid(handle.process.pid as libc::pid_t) };
        if pgid != handle.process.process_group_id {
            Stage::SessionMismatch.start().finish(Outcome::Mismatch);
            bail!(
                "PID {} process group changed from {} to {}",
                handle.process.pid,
                handle.process.process_group_id,
                pgid
            )
        }
        Ok(())
    }

    fn observe_members(&self, handle: &SessionHandle, inventory: &[ProcessInfo]) -> Result<()> {
        let recorded = self.recorded_members(handle)?;
        let mut known = handle
            .known_members
            .lock()
            .map_err(|_| anyhow!("known process member lock poisoned"))?;
        seed_recorded_ancestry(&mut known, &recorded, inventory);
        let observed = retain_members(
            &mut known,
            &handle.group_leader,
            handle.process.process_group_id,
            inventory,
        );
        drop(known);
        let members = observed
            .into_iter()
            .map(SessionMember::from)
            .collect::<Vec<_>>();
        self.store.retain_session_members(
            &SessionGeneration {
                session: &handle.session_id,
                epoch: &handle.transcript_epoch,
                process: Some(&handle.process),
                leader: &handle.group_leader,
            },
            &members,
        )?;
        self.store.refresh_session_members(
            &handle.session_id,
            &handle.transcript_epoch,
            &serde_json::to_string(&handle.process)?,
            &members,
        )
    }

    fn retain_owned_members(
        &self,
        session_id: &str,
        transcript_epoch: &str,
        process: &ProcessIdentity,
        leader: &ProcessGenerationAnchor,
        recorded: &[MemberIdentity],
        inventory: &[ProcessInfo],
    ) -> Result<HashMap<u32, String>> {
        let mut known = HashMap::from([
            (leader.pid, leader.native_start_marker.clone()),
            (process.pid, process.native_start_marker.clone()),
        ]);
        seed_recorded_ancestry(&mut known, recorded, inventory);
        let mut observed = retain_members(&mut known, leader, process.process_group_id, inventory);
        // The wrapper anchor and provider row already hold their exact start markers.
        observed.retain(|member| member.pid != leader.pid && member.pid != process.pid);
        self.store.retain_session_members(
            &SessionGeneration {
                session: session_id,
                epoch: transcript_epoch,
                process: Some(process),
                leader,
            },
            &observed
                .into_iter()
                .map(SessionMember::from)
                .collect::<Vec<_>>(),
        )?;
        Ok(known)
    }

    fn remaining_members(
        &self,
        handle: &SessionHandle,
        inventory: &[ProcessInfo],
    ) -> Result<Vec<ProcessInfo>> {
        Ok(self.member_evidence(handle, inventory)?.0)
    }

    fn recorded_members(&self, handle: &SessionHandle) -> Result<Vec<MemberIdentity>> {
        self.store.session_members(
            &handle.session_id,
            &handle.transcript_epoch,
            &serde_json::to_string(&handle.process)?,
        )
    }

    /// Live members and the recorded identities that settlement must recheck.
    fn member_evidence(
        &self,
        handle: &SessionHandle,
        inventory: &[ProcessInfo],
    ) -> Result<(Vec<ProcessInfo>, Vec<MemberIdentity>)> {
        let recorded = self.recorded_members(handle)?;
        let known = handle
            .known_members
            .lock()
            .map_err(|_| anyhow!("known process member lock poisoned"))?;
        let remaining = inventory
            .iter()
            .filter(|process| {
                process.pgid == handle.process.process_group_id
                    || known
                        .get(&process.pid)
                        .is_some_and(|start| same_process_start(start, &process.start))
                    || is_recorded(&recorded, process)
            })
            .cloned()
            .collect();
        Ok((remaining, recorded))
    }
}

// A recorded member can be reparented and leave the group before its child is seen.
fn seed_recorded_ancestry(
    known: &mut HashMap<u32, String>,
    recorded: &[MemberIdentity],
    inventory: &[ProcessInfo],
) {
    for row in inventory.iter().filter(|row| is_recorded(recorded, row)) {
        known.insert(row.pid, row.start.clone());
    }
}

fn is_recorded(recorded: &[MemberIdentity], process: &ProcessInfo) -> bool {
    recorded
        .iter()
        .any(|(pid, start)| *pid == process.pid && same_process_start(start, &process.start))
}

fn attachment_matches_handle(binding: &AttachmentBinding, handle: &SessionHandle) -> bool {
    handle.owner.is_role_generation(&binding.role_generation_id)
        && handle.transcript_epoch == binding.transcript_epoch
        && handle.process == binding.process
}

fn deliver_setup_retained_first_turn_signal<F>(
    store: &Store,
    session_id: &str,
    epoch: &str,
    process_group_id: i32,
    signal: F,
) -> Result<()>
where
    F: FnOnce(i32) -> std::io::Result<()>,
{
    if let Err(signal_error) = signal(process_group_id) {
        store.hold_failed_interrupt(
            session_id,
            epoch,
            &format!(
                "retained setup first-turn completion signal delivery is unknown: {signal_error}"
            ),
        )?;
        return Err(signal_error).context("signal verified retained setup provider process group");
    }
    Ok(())
}

fn service_stop_is_settling(
    first_stop_requested_at: Option<std::time::Instant>,
    observed_at: std::time::Instant,
) -> bool {
    first_stop_requested_at.is_some_and(|requested_at| {
        observed_at
            .checked_duration_since(requested_at)
            .is_some_and(|elapsed| elapsed < SERVICE_STOP_SETTLING_GRACE)
    })
}

fn codex_helper_image(
    launch: &ProviderProcess<'_>,
    provider_pid: u32,
) -> Option<ExecutableFingerprint> {
    if launch.provider != Provider::Codex {
        return None;
    }
    codex_helper_image_from_paths(
        launch.executable,
        process_executable_path(provider_pid).ok().as_deref(),
    )
}

fn codex_helper_image_from_paths(
    configured_executable: &std::path::Path,
    observed_provider_executable: Option<&std::path::Path>,
) -> Option<ExecutableFingerprint> {
    codex_helper_image_beside(configured_executable)
        .or_else(|| observed_provider_executable.and_then(codex_helper_image_beside))
}

fn codex_helper_image_beside(executable: &std::path::Path) -> Option<ExecutableFingerprint> {
    let executable = executable.canonicalize().ok()?;
    let executable_parent = executable.parent()?;
    let helper = executable_parent.join("codex-code-mode-host");
    let link_metadata = std::fs::symlink_metadata(&helper).ok()?;
    if link_metadata.file_type().is_symlink() || !link_metadata.is_file() {
        return None;
    }
    let canonical_helper = helper.canonicalize().ok()?;
    if canonical_helper != helper || canonical_helper.parent() != Some(executable_parent) {
        return None;
    }
    executable_fingerprint(&canonical_helper).ok()
}

fn latched_codex_helper_image(
    image: &Mutex<Option<ExecutableFingerprint>>,
    observed_provider_executable: Option<&std::path::Path>,
) -> Result<Option<ExecutableFingerprint>> {
    let mut image = image
        .lock()
        .map_err(|_| anyhow!("Codex helper image lock poisoned"))?;
    if image.is_none() {
        *image = observed_provider_executable.and_then(codex_helper_image_beside);
    }
    Ok(image.clone())
}

fn executable_fingerprint(path: &std::path::Path) -> Result<ExecutableFingerprint> {
    let canonical_path = path
        .canonicalize()
        .with_context(|| format!("resolve executable image {}", path.display()))?;
    let metadata = canonical_path
        .metadata()
        .with_context(|| format!("inspect executable image {}", canonical_path.display()))?;
    if !metadata.is_file() {
        bail!(
            "executable image {} is not a regular file",
            canonical_path.display()
        )
    }
    Ok(ExecutableFingerprint {
        canonical_path,
        device: metadata.dev(),
        inode: metadata.ino(),
        bytes: metadata.size(),
        modified_seconds: metadata.mtime(),
        modified_nanos: metadata.mtime_nsec(),
        sha256: None,
        helper_sha256: Default::default(),
    })
}

fn same_executable_image(
    expected: &ExecutableFingerprint,
    observed: &ExecutableFingerprint,
) -> bool {
    expected.canonical_path == observed.canonical_path
        && expected.device == observed.device
        && expected.inode == observed.inode
        && expected.bytes == observed.bytes
        && expected.modified_seconds == observed.modified_seconds
        && expected.modified_nanos == observed.modified_nanos
}

fn agy_members_idle(
    provider: u32,
    wrapper: u32,
    listed: Option<&RoleMcpHelper>,
    members: &[ProcessInfo],
    inspect: impl FnOnce(u32) -> Result<(String, ExecutableFingerprint)>,
) -> Result<bool> {
    let Some(helper) = listed.filter(|h| h.keyboard_returned) else {
        return Ok(false);
    };
    // Unlike Codex, AGY must have already authenticated this exact helper
    // through tools/list. Never learn a new identity from a process snapshot.
    let mut additional = members
        .iter()
        .filter(|p| p.pid != provider && p.pid != wrapper);
    let Some(member) = additional.next() else {
        return Ok(false);
    };
    Ok(additional.next().is_none()
        && member.pid == helper.identity.pid
        && same_process_start(&member.start, &helper.identity.native_start_marker)
        && verified_helper(provider, member, &helper.image, inspect))
}

fn verified_helper(
    provider: u32,
    helper: &ProcessInfo,
    expected: &ExecutableFingerprint,
    inspect: impl FnOnce(u32) -> Result<(String, ExecutableFingerprint)>,
) -> bool {
    helper.ppid == provider
        && !helper.start.is_empty()
        && inspect(helper.pid).is_ok_and(|(start, image)| {
            same_process_start(&start, &helper.start) && same_executable_image(expected, &image)
        })
}

fn native_members_idle<F>(
    provider_pid: u32,
    wrapper_pid: u32,
    helper_image: Option<&ExecutableFingerprint>,
    helper_identity: &Mutex<Option<NativeHelperIdentity>>,
    members: &[ProcessInfo],
    inspect_helper: F,
) -> Result<bool>
where
    F: FnOnce(u32) -> Result<(String, ExecutableFingerprint)>,
{
    let additional = members
        .iter()
        .filter(|process| process.pid != provider_pid && process.pid != wrapper_pid)
        .collect::<Vec<_>>();
    if additional.is_empty() {
        return Ok(true);
    }
    let (Some(expected_image), [helper]) = (helper_image, additional.as_slice()) else {
        return Ok(false);
    };
    if !verified_helper(provider_pid, helper, expected_image, inspect_helper) {
        return Ok(false);
    }
    let mut identity = helper_identity
        .lock()
        .map_err(|_| anyhow!("Native helper identity lock poisoned"))?;
    let observed = NativeHelperIdentity {
        pid: helper.pid,
        native_start_marker: helper.start.clone(),
    };
    match identity.as_ref() {
        Some(latched) => Ok(latched == &observed),
        None => {
            *identity = Some(observed);
            Ok(true)
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let mut buffer = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length = unsafe {
        libc::proc_pidpath(
            pid as libc::c_int,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
        )
    };
    if length <= 0 {
        bail!("could not inspect executable path for PID {pid}")
    }
    buffer.truncate(length as usize);
    Ok(std::path::PathBuf::from(OsString::from_vec(buffer)))
}

#[cfg(target_os = "linux")]
pub(crate) fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .with_context(|| format!("inspect executable path for PID {pid}"))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
    bail!("executable-path inspection is unsupported for PID {pid} on this platform")
}

fn remove_launch_anchor(path: &std::path::Path) -> std::io::Result<()> {
    let _lock = crate::cli::lock_launch_anchor_directory(path)?;
    std::fs::remove_file(path)
}

#[track_caller]
pub(crate) fn native_start_marker(pid: u32) -> Result<String> {
    let caller = std::panic::Location::caller().file();
    let purpose = if caller.ends_with("src/control.rs") {
        Stage::ConnectionPid
    } else if caller.ends_with("src/chat/sessions.rs") || caller.ends_with("src/chat/mobile.rs") {
        Stage::ChatPid
    } else if caller.ends_with("src/service/shutdown.rs") {
        Stage::ServicePid
    } else {
        Stage::OtherPid
    };
    start_marker_for(pid, purpose)
}

fn start_marker_for(pid: u32, purpose: Stage) -> Result<String> {
    purpose.start().result(read_start_marker(pid))
}

fn read_start_marker(pid: u32) -> Result<String> {
    let output = bounded_ps_output(
        Command::new("/bin/ps").args(["-o", "lstart=", "-p", &pid.to_string()]),
        StdDuration::from_secs(2),
        4096,
    )
    .with_context(|| format!("inspect start identity for PID {pid}"))?;
    let marker = String::from_utf8(output)?.trim().to_owned();
    if marker.is_empty() {
        bail!("PID {pid} has no observable start identity")
    }
    Ok(marker)
}

pub(crate) fn process_inventory() -> Result<Vec<ProcessInfo>> {
    inventory_for(Stage::OtherInventory)
}

fn inventory_for(purpose: Stage) -> Result<Vec<ProcessInfo>> {
    inventory_for_until(purpose, || false)?.context("Process inspection was cancelled")
}

pub(crate) fn process_inventory_until(
    should_yield: impl FnMut() -> bool,
) -> Result<Option<Vec<ProcessInfo>>> {
    inventory_for_until(Stage::ChatInventory, should_yield)
}

pub(crate) fn inventory_for_until(
    purpose: Stage,
    should_yield: impl FnMut() -> bool,
) -> Result<Option<Vec<ProcessInfo>>> {
    let timer = purpose.start();
    let result = bounded_ps_output_until(
        Command::new("/bin/ps").args(["-axo", "pid=,ppid=,pgid=,lstart=,comm="]),
        StdDuration::from_secs(2),
        4 * 1024 * 1024,
        should_yield,
    )
    .and_then(|bytes| {
        bytes
            .map(|data| parse_supervisor_process_inventory(&data))
            .transpose()
    });
    timer.finish(match &result {
        Ok(Some(_)) => Outcome::Ok,
        Ok(None) => Outcome::Unknown,
        Err(_) => Outcome::Failed,
    });
    result.map_err(|error| ProcessInventoryUnavailable(error).into())
}

pub(crate) fn bounded_ps_output(
    command: &mut Command,
    timeout: StdDuration,
    limit: usize,
) -> Result<Vec<u8>> {
    bounded_ps_output_until(command, timeout, limit, || false)?
        .context("Process inspection was cancelled")
}

fn bounded_ps_output_until(
    command: &mut Command,
    timeout: StdDuration,
    limit: usize,
    mut should_yield: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>> {
    use std::process::Stdio;
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start process inspection")?;
    let result = (|| -> Result<Option<Vec<u8>>> {
        let mut stdout = child
            .stdout
            .take()
            .context("missing process inspection pipe")?;
        set_nonblocking(&stdout)?;
        let mut output = Vec::new();
        let mut buffer = [0_u8; 8192];
        let mut eof = false;
        loop {
            if should_yield() {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                bail!("process inspection deadline elapsed")
            }
            if !eof {
                match stdout.read(&mut buffer) {
                    Ok(0) => eof = true,
                    Ok(count) => {
                        if output.len().saturating_add(count) > limit {
                            bail!("process inspection output exceeded its limit")
                        }
                        output.extend_from_slice(&buffer[..count]);
                        continue;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    bail!("process inspection failed: {status}")
                }
                if eof {
                    return Ok(Some(output));
                }
            }
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(StdDuration::from_millis(5)),
            );
        }
    })();
    if !matches!(result, Ok(Some(_))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

pub(crate) fn parse_supervisor_process_inventory(bytes: &[u8]) -> Result<Vec<ProcessInfo>> {
    let mut processes = Vec::new();
    for line in String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 9
            || fields[..8]
                .iter()
                .any(|field| field.contains(char::REPLACEMENT_CHARACTER))
        {
            bail!("process inventory contained a malformed row")
        }
        let (Ok(pid), Ok(ppid), Ok(pgid)) =
            (fields[0].parse(), fields[1].parse(), fields[2].parse())
        else {
            bail!("process inventory contained an unparseable identity row")
        };
        processes.push(ProcessInfo {
            pid,
            ppid,
            pgid,
            start: fields[3..8].join(" "),
            command: fields[8..].join(" "),
        });
    }
    if processes.is_empty() {
        bail!("process inventory returned no parseable processes")
    }
    Ok(processes)
}

pub fn system_boot_identity() -> Result<String> {
    let linux = std::path::Path::new("/proc/sys/kernel/random/boot_id");
    if linux.is_file() {
        let value = std::fs::read_to_string(linux)?;
        let value =
            uuid::Uuid::parse_str(value.trim()).context("Linux boot identity is not a UUID")?;
        if value.is_nil() {
            bail!("Linux boot identity is invalid")
        }
        return Ok(format!("linux:{value}"));
    }
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .output()
        .context("read operating-system boot identity")?;
    let value = String::from_utf8(output.stdout)?.trim().to_owned();
    if !output.status.success() || value.is_empty() {
        bail!("operating-system boot identity is unavailable")
    }
    let value =
        uuid::Uuid::parse_str(&value).context("macOS boot session identity is not a UUID")?;
    if value.is_nil() {
        bail!("macOS boot session identity is invalid")
    }
    Ok(format!("darwin:bootsessionuuid:{value}"))
}

pub fn boot_identity_proves_reboot(recorded: &str, current: &str) -> bool {
    fn comparable(value: &str) -> Option<(&str, uuid::Uuid)> {
        let (platform, raw) = if let Some(raw) = value.strip_prefix("linux:") {
            ("linux", raw)
        } else {
            ("darwin", value.strip_prefix("darwin:bootsessionuuid:")?)
        };
        let identity = uuid::Uuid::parse_str(raw).ok()?;
        (!identity.is_nil()).then_some((platform, identity))
    }
    matches!((comparable(recorded), comparable(current)),
        (Some((recorded_platform, recorded_id)), Some((current_platform, current_id)))
            if recorded_platform == current_platform && recorded_id != current_id)
}

pub(crate) fn discover_processes(
    root_pid: Option<u32>,
    process_group_id: Option<i32>,
    inventory: &[ProcessInfo],
    previously_observed: &[ProcessInfo],
) -> Vec<ProcessInfo> {
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let mut known = previously_observed
        .iter()
        .map(|process| (process.pid, process.start.clone()))
        .collect::<HashMap<_, _>>();
    if let Some(root) = root_pid {
        if let Some(process) = by_pid.get(&root) {
            known.insert(process.pid, process.start.clone());
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for process in inventory {
            let in_group = process_group_id == Some(process.pgid);
            let parent_known = by_pid
                .get(&process.ppid)
                .and_then(|parent| known.get(&parent.pid).map(|start| start == &parent.start))
                .unwrap_or(false);
            if (in_group || parent_known) && known.get(&process.pid) != Some(&process.start) {
                known.insert(process.pid, process.start.clone());
                changed = true;
            }
        }
    }
    inventory
        .iter()
        .filter(|process| known.get(&process.pid) == Some(&process.start))
        .cloned()
        .collect()
}

fn dedicated_group(pid: u32, group: i32) -> bool {
    // SAFETY: getpgrp only reads the calling process's group.
    group > 1 && i32::try_from(pid) == Ok(group) && group != unsafe { libc::getpgrp() }
}

fn matches_group_leader(leader: &ProcessGenerationAnchor, row: &ProcessInfo) -> bool {
    row.pid == leader.pid
        && row.ppid == std::process::id()
        && row.pgid == leader.process_group_id
        && dedicated_group(leader.pid, leader.process_group_id)
        && same_process_start(&row.start, &leader.native_start_marker)
}

/// Blocking evidence only. Signals require `matches_group_leader`.
pub(crate) fn original_group_may_remain<'a>(
    leader: &ProcessGenerationAnchor,
    mut inventory: impl Iterator<Item = (u32, i32, &'a str)>,
) -> bool {
    dedicated_group(leader.pid, leader.process_group_id)
        && inventory.all(|(pid, group, start)| {
            pid != leader.pid
                || (group == leader.process_group_id
                    && same_process_start(start, &leader.native_start_marker))
        })
}

fn retain_members<'a>(
    known: &mut HashMap<u32, String>,
    leader: &ProcessGenerationAnchor,
    process_group_id: i32,
    inventory: &'a [ProcessInfo],
) -> Vec<&'a ProcessInfo> {
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let is_known = |known: &HashMap<u32, String>, process: &ProcessInfo| {
        known
            .get(&process.pid)
            .is_some_and(|start| same_process_start(start, &process.start))
    };
    // A reparented member can leave the group later. Retain its generation
    // unless another process now holds the leader's PID.
    let original_group = leader.process_group_id == process_group_id
        && !leader.boot_identity.trim().is_empty()
        && original_group_may_remain(
            leader,
            inventory
                .iter()
                .map(|row| (row.pid, row.pgid, row.start.as_str())),
        );
    let mut changed = true;
    while changed {
        changed = false;
        for process in inventory {
            let parent_known = by_pid
                .get(&process.ppid)
                .is_some_and(|parent| is_known(known, parent));
            let in_group = original_group && process.pgid == leader.process_group_id;
            if (parent_known || in_group) && !is_known(known, process) {
                known.insert(process.pid, process.start.clone());
                changed = true;
            }
        }
    }
    inventory
        .iter()
        .filter(|process| is_known(known, process))
        .collect()
}

pub(crate) fn child_group_current(
    leader: &ProcessGenerationAnchor,
    unreaped_pid: Option<u32>,
    boot: &str,
    inventory: &[ProcessInfo],
) -> bool {
    unreaped_pid == Some(leader.pid)
        && leader.boot_identity == boot
        && inventory
            .iter()
            .any(|row| matches_group_leader(leader, row))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_inventory_keeps_start_marker_when_command_is_non_utf8() -> Result<()> {
        let rows = parse_supervisor_process_inventory(
            b"27 1 27 Mon Jan  5 09:08:07 2026 /tmp/na\xffme\n",
        )?;
        assert_eq!(rows[0].start, "Mon Jan 5 09:08:07 2026");
        assert_eq!(rows[0].command, "/tmp/na\u{fffd}me");
        assert!(parse_supervisor_process_inventory(
            b"27 1 27 M\xffn Jan  5 09:08:07 2026 /tmp/command\n",
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn process_inspection_bounds_runtime_and_output() {
        let timeout = bounded_ps_output(
            Command::new("/bin/sleep").arg("5"),
            StdDuration::from_millis(50),
            32,
        )
        .unwrap_err();
        assert!(timeout.to_string().contains("deadline"));
        let overflow = bounded_ps_output(
            Command::new("/bin/sh").args(["-c", "printf 123456789"]),
            StdDuration::from_secs(2),
            8,
        )
        .unwrap_err();
        assert!(overflow.to_string().contains("output exceeded"));
    }

    #[test]
    fn schedule_stop_rejects_stale_epoch_and_same_pid_with_changed_native_start() {
        let process = ProcessIdentity {
            pid: 42,
            process_group_id: 42,
            native_start_marker: "original start".into(),
            observed_started_at: "2030-01-01T09:00:00Z".into(),
        };
        let binding = crate::domain::ScheduleStopBinding {
            occurrence_id: "occurrence".into(),
            authorization_id: "grant".into(),
            attempt_id: "attempt".into(),
            session_id: "retained-session".into(),
            resume_invocation_id: Some("resume-1".into()),
            role_generation_id: "generation".into(),
            transcript_epoch: "resume-epoch-1".into(),
            process: Some(process.clone()),
        };
        let owner = SessionOwner::RoleGeneration("generation".into());
        assert!(binding.matches_process(&owner, "resume-epoch-1", &process));
        assert!(!binding.matches_process(&owner, "resume-epoch-2", &process));
        let mut reused = process.clone();
        reused.native_start_marker = "replacement start".into();
        assert!(!binding.matches_process(&owner, "resume-epoch-1", &reused));
        let generation = |leader: &str, provider: &str| StopGeneration {
            leader: leader.into(),
            provider: provider.into(),
        };
        let before = generation("100:1", "100:2");
        assert!(before.require_unchanged(&before).is_ok());
        let unknown = generation("", "");
        assert!(unknown.require_unchanged(&unknown).is_err());
        for after in [
            generation("100:3", "100:2"),
            generation("100:1", "100:3"),
            generation("100:1", ""),
        ] {
            assert!(before.require_unchanged(&after).is_err());
        }
        let mut observed = process.clone();
        observed.observed_started_at = "2030-01-01T09:01:00Z".into();
        assert!(!binding.matches_process(&owner, "resume-epoch-1", &observed));
        assert!(!binding.matches_process(
            &SessionOwner::RoleGeneration("new-generation".into()),
            "resume-epoch-1",
            &process
        ));
    }

    #[test]
    fn attention_process_snapshot_inventory_failure_writes_nothing() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-attention-inventory-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
        let revision = store.state_revision().unwrap();
        supervisor.fail_process_inventory_for_tests(Some("injected inventory failure"));
        assert!(matches!(
            supervisor.process_snapshot().unwrap(),
            ProcessSnapshot::Unavailable
        ));
        assert_eq!(store.state_revision().unwrap(), revision);
        assert!(supervisor.handles().unwrap().is_empty());
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM audit_events", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn synthetic_compatibility_cannot_reach_spawn_side_effects() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-synthetic-spawn-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3"))
            .unwrap()
            .with_synthetic_compatibility_for_tests("{}", "{}");
        let transcripts = root.join("transcripts");
        let supervisor = Supervisor::new(store, transcripts.clone());
        let error = supervisor
            .spawn(
                "fixture-session",
                &SessionOwner::RoleGeneration("fixture-generation".into()),
                "fixture-epoch",
                &fixture_launch(&root),
            )
            .unwrap_err();
        assert!(error.reason().contains("synthetic compatibility context"));
        assert!(!transcripts.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn spawn_refuses_an_owner_other_than_the_reserved_row_before_any_effect() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("agentpane-owner-spawn-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        reserve_fixture_provider_check(&store);
        let transcripts = root.join("transcripts");
        let supervisor = Supervisor::new(store.clone(), transcripts.clone());
        for wrong in [
            SessionOwner::RoleGeneration("shared-id".into()),
            SessionOwner::ProviderValidationInvocation("other-id".into()),
        ] {
            let error = supervisor
                .spawn("s", &wrong, "epoch", &fixture_launch(&root))
                .unwrap_err();
            assert!(matches!(error, SpawnFailure::ProvenNondelivery { .. }));
            assert!(
                error
                    .reason()
                    .contains("is reserved for provider_validation_invocation shared-id"),
                "{}",
                error.reason()
            );
        }
        let launch_state: String = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT launch_state FROM sessions WHERE id='s'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(launch_state, "reserved", "no spawn intent was recorded");
        let owner = SessionOwner::ProviderValidationInvocation("shared-id".into());
        let boot = system_boot_identity().unwrap();
        let permit = store
            .begin_spawn("s", "epoch", &owner, &boot, None, None)
            .unwrap();
        assert!(store
            .begin_spawn("s", "epoch", &owner, &boot, None, None)
            .is_err());
        assert!(crate::recovery::verify_session_quiescent(&store, "s").is_err());
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE provider_validation_invocations SET state='cancel_requested'",
                [],
            )
            .unwrap();
        let refused = store
            .recheck_agy_spawn("s", "epoch", &owner, permit, None, None)
            .unwrap_err();
        assert!(refused
            .to_string()
            .contains("reservation is stale before native spawn"));
        assert!(!transcripts.exists());
        assert!(supervisor.handles().unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();

        let (root, app, manager, explorer) =
            crate::server::web_operation_tests::server_test_application();
        let writer =
            crate::server::web_operation_tests::seed_binding(&app, "implementer", 3, "writer");
        let store = app
            .store
            .clone()
            .with_synthetic_compatibility_for_tests("{}", "{}");
        for (binding, provider, cancel) in [
            (writer, "codex", false),
            (manager, "agy", false),
            (explorer, "agy", true),
        ] {
            let id = &binding.session_id;
            let epoch = &binding.transcript_epoch;
            let generation = &binding.role_generation_id;
            let owner = SessionOwner::RoleGeneration(generation.clone());
            store.lock()?.execute(
                "UPDATE role_generations SET provider=?1,status='launch_reserved' WHERE id=?2",
                [provider, generation],
            )?;
            store.lock()?.execute(
                "UPDATE sessions SET provider=?1,status='launch_reserved',launch_state='reserved',
                    process_identity_json=NULL WHERE id=?2",
                [provider, id],
            )?;
            let permit = store.begin_spawn(id, epoch, &owner, &boot, None, None)?;
            if provider == "codex" {
                assert!(crate::recovery::verify_session_quiescent(&store, id).is_err());
            }
            if provider == "agy" {
                if cancel {
                    store.lock()?.execute(
                        "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                         VALUES('cancel','attempt','cancel','requested',1,'{}','now','now')", [],
                    )?;
                }
                let admission = store.recheck_agy_spawn(id, epoch, &owner, permit, None, None);
                if cancel {
                    assert!(admission
                        .unwrap_err()
                        .to_string()
                        .contains("reservation is stale"));
                } else {
                    admission?;
                }
            }
            let target_held = provider == "agy" && !cancel;
            let refusal = if target_held {
                let mut db = store.lock()?;
                let tx = db.transaction()?;
                tx.execute_batch(
                    "INSERT INTO workspaces VALUES('w','attempt','server-boundary-project',
                       '/workspace','base','base','{}','reserved','now','now');
                     INSERT INTO task_branch_owners VALUES(
                       'attempt','task','w',NULL,'task','base','owner','reserved');",
                )?;
                crate::operations::target_admission::spawn(&tx, id, epoch).unwrap_err()
            } else {
                anyhow!("pre-child refusal")
            };
            let failure = SpawnFailure::after_intent(refusal);
            let failure = if provider == "codex" {
                let pair = native_pty_system().openpty(PtySize::default())?;
                let mut capture = StartupCapture::new(
                    pair.master.as_ref(),
                    TranscriptSink::create(&root, id, epoch)?,
                    store.clone(),
                    id,
                    epoch,
                    &root.join("anchor"),
                )?;
                capture.finish_refusal(failure)
            } else {
                failure
            };
            assert!(store
                .finish_spawn_failure(id, generation, "stale", &failure, false)
                .is_err());
            assert_eq!(
                store.finish_spawn_failure(id, generation, epoch, &failure, false)?,
                (false, true)
            );
            assert!(store
                .finish_spawn_failure(id, generation, epoch, &failure, false)
                .is_err());
            assert_eq!(
                crate::delivery::target::gate::held(&failure.into()),
                target_held
            );
            assert!(store
                .begin_spawn(id, epoch, &owner, &boot, None, None)
                .is_err());
            assert!(app.supervisor.handles()?.is_empty());
            assert!(store.lock()?.query_row(
                "SELECT status='launch_failed' AND launch_state='failed'
                   AND json_extract(exit_json,'$.delivery')='proven_nondelivery'
                   AND capture_state='capturing' AND capture_error IS NULL
                   AND (launch_boot_identity IS NULL)=(provider!='agy')
                   AND process_identity_json IS NULL AND recovery_anchor_json IS NULL
                   AND recovery_root_pid IS NULL AND recovery_process_group_id IS NULL
                   AND NOT EXISTS(SELECT 1 FROM session_processes WHERE session_id=?1)
                 FROM sessions WHERE id=?1",
                [id],
                |row| row.get::<_, bool>(0),
            )?);
            if provider == "codex" {
                crate::recovery::verify_session_quiescent(&store, id)?;
            }
        }
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn reserve_fixture_provider_check(store: &Store) {
        store
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
                   max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
                   VALUES('b','op','h','p','[]',1,1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,
                   state,created_at,updated_at)
                   VALUES('shared-id','b',0,'codex','model','low','key','reserved','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO sessions(id,role_generation_id,provider_validation_invocation_id,provider,status,
                   launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                   VALUES('s',NULL,'shared-id','codex','launch_reserved','{}','fixture','epoch',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
            )
            .unwrap();
    }

    #[test]
    fn dedicated_recheck_preserves_capture_on_pre_child_refusal() -> Result<()> {
        refused_recheck_capture(None, false)
    }

    #[test]
    fn dedicated_recheck_preserves_capture_on_wrapper_refusal() -> Result<()> {
        for observed in [false, true] {
            refused_recheck_capture(
                Some(LaunchHandshake::PreProviderSpawnFailed {
                    reason: "wrapper refused".into(),
                }),
                observed,
            )?;
        }
        Ok(())
    }

    fn recheck_capture(
        master: &dyn MasterPty,
        dedicated: bool,
    ) -> Result<(std::path::PathBuf, Store, StartupCapture)> {
        let root = std::env::temp_dir().join(format!("agentpane-recheck-{}", uuid::Uuid::new_v4()));
        let prior = TranscriptSink::create(&root, "s", "prior")?;
        prior.append(b"review ")?;
        prior.append(b"output")?;
        let store = Store::open(&root.join("state.sqlite3"))?;
        // Start at the stored capture boundary. The target review contracts exercise admission.
        store.lock()?.execute_batch(
            r#"INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES('p','Project','/fixture','repo','base',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
               INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                 VALUES('t','p','Task','in_progress',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
               INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,candidate_hash,created_at,updated_at)
                 VALUES('a','t','context','code_review','base',1,'running','candidate',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
               INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                 VALUES('g','a','code_reviewer','codex',1,1,'launch_reserved','generation',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
               INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,executable_version,
                   native_session_id,transcript_epoch,launch_boot_identity,capability_key,capability_identity_json,
                   capture_state,exit_json,created_at,updated_at)
                 VALUES('s','g','codex','exited','finished','{}','fixture','native','prior','boot','key','{}','complete',
                   '{ "process_group_quiescent" : true }',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);"#,
        )?;
        store.set_transcript_sequence("s", "prior", prior.sequence()?)?;
        drop(prior);
        let boot = system_boot_identity()?;
        store.lock()?.execute_batch(
            r#"INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,session_id,
                   settings_revision,prompt_hash,handoff_hash,delivery_state,created_at,updated_at)
                 VALUES('repeat','a','code','candidate','g','s',1,'prompt','handoff','launching',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP);
               INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,launch_config_json,capability_key,
                   capability_identity_json,state,prior_transcript_epoch,prior_exit_json,prior_launch_boot_identity,created_at,updated_at)
                 SELECT 'turn',id,resume_count+1,'attempted',launch_config_json,capability_key,capability_identity_json,
                   'reserved',transcript_epoch,exit_json,launch_boot_identity,CURRENT_TIMESTAMP,CURRENT_TIMESTAMP FROM sessions WHERE id='s';
               UPDATE sessions SET status='launch_reserved',launch_state='reserved',transcript_epoch='attempted',
                   exit_json=NULL,resume_count=resume_count+1,invocation_input_json='{"review_request_id":"repeat"}' WHERE id='s';"#,
        )?;
        {
            let mut db = store.lock()?;
            let tx = db.transaction()?;
            if dedicated {
                tx.execute(
                    "INSERT INTO trip_review_resumes(invocation_id,request_id,dedicated) VALUES('turn','repeat',1)",
                    [],
                )?;
            }
            crate::store::PriorCapture::spend(&tx, "s", "attempted", &boot)?;
            tx.execute(
                "UPDATE sessions SET launch_state='spawning',capture_state='capturing',
                   launch_boot_identity=?1 WHERE id='s'",
                [&boot],
            )?;
            tx.commit()?;
        }

        let capture = StartupCapture::new(
            master,
            TranscriptSink::create(&root, "s", "attempted")?,
            store.clone(),
            "s",
            "attempted",
            &root.join("anchor"),
        )?;
        Ok((root, store, capture))
    }

    fn startup_output(
        master: &dyn MasterPty,
        capture: &mut StartupCapture,
        bytes: &[u8],
    ) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;

        let before = capture.transcript.sequence()?;
        let mut slave = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(master.tty_name().context("missing PTY slave")?)?;
        slave.write_all(bytes)?;
        if capture.private_output {
            let readable = |capture: &StartupCapture, timeout| {
                let mut readiness = libc::pollfd {
                    fd: capture.reader.as_ref().unwrap().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: the reader owns the descriptor and readiness is one live pollfd.
                let ready = unsafe { libc::poll(&mut readiness, 1, timeout) };
                assert!(ready >= 0 && readiness.revents & !libc::POLLIN == 0);
                ready != 0
            };
            assert!(readable(capture, 1000));
            capture.drain_available();
            assert!(!readable(capture, 0));
            assert_eq!(capture.transcript.sequence()?, before);
            return Ok(());
        }
        let deadline = std::time::Instant::now() + StdDuration::from_secs(1);
        while capture.transcript.sequence()? == before && std::time::Instant::now() < deadline {
            capture.drain_available();
            std::thread::yield_now();
        }
        assert_eq!(capture.transcript.sequence()?, before + 1);
        Ok(())
    }

    fn refused_recheck_capture(ack: Option<LaunchHandshake>, observed: bool) -> Result<()> {
        use base64::Engine;

        let pair = native_pty_system().openpty(PtySize::default())?;
        let (root, store, mut capture) = recheck_capture(pair.master.as_ref(), true)?;
        let wrapper = ack.is_some();
        let boot = system_boot_identity()?;
        let failure = match ack {
            Some(LaunchHandshake::PreProviderSpawnFailed { reason }) => {
                let leader = ProcessGenerationAnchor {
                    pid: 2_000_000_006,
                    process_group_id: 2_000_000_006,
                    native_start_marker: "refused-wrapper".into(),
                    boot_identity: boot.clone(),
                };
                store.record_session_anchor("s", "attempted", &leader)?;
                let owned_process_state = OwnedProcessState::Quiescent {
                    root_pid: Some(leader.pid),
                    process_group_id: Some(leader.process_group_id),
                    members: observed
                        .then(|| ObservedProcessIdentity {
                            pid: leader.pid,
                            parent_pid: 1,
                            process_group_id: leader.process_group_id,
                            native_start_marker: leader.native_start_marker.clone(),
                        })
                        .into_iter()
                        .collect(),
                };
                capture.leader = Some(leader);
                startup_output(pair.master.as_ref(), &mut capture, reason.as_bytes())?;
                SpawnFailure::ProvenNondelivery {
                    spent: true,
                    reason,
                    target_held: false,
                    owned_process_state,
                    inventory_unavailable: None,
                }
            }
            None => {
                let supervisor = Supervisor::new(store.clone(), root.clone());
                supervisor.check_spawn_target("s", "attempted", Some(&boot))?;
                let error = supervisor
                    .check_spawn_target("s", "attempted", Some("stale"))
                    .unwrap_err();
                SpawnFailure::after_intent(error)
            }
            _ => bail!("expected pre-provider refusal"),
        };
        let failure = capture.finish_refusal(failure);
        let leader = capture.leader.clone();
        drop(capture);
        let SpawnFailure::ProvenNondelivery {
            reason,
            owned_process_state,
            target_held,
            ..
        } = &failure
        else {
            bail!("expected proven nondelivery");
        };
        assert!(owned_process_state.is_quiescent());
        let (pid, group, members) = owned_process_state.evidence();
        assert_eq!(*target_held, !wrapper);
        assert_eq!(pid.is_some(), wrapper);
        assert_eq!(
            store.finish_spawn_failure("s", "g", "attempted", &failure, true)?,
            (false, true)
        );
        assert!(store
            .finish_spawn_failure("s", "g", "attempted", &failure, true)
            .is_err());
        let receipt: String = store.lock()?.query_row(
            "SELECT process_identity_json FROM resume_invocations WHERE id='turn'
               AND prior_exit_json='{ \"process_group_quiescent\" : true }'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(
            receipt,
            serde_json::json!({
                "provider_spawned":false, "wrapper_anchor":leader, "launch_boot_identity":boot,
                "root_pid":pid, "process_group_id":group, "observed_members":members
            })
            .to_string()
        );
        let restored: (String, Option<String>, u64) = store.lock()?.query_row(
            "SELECT s.capture_state,s.capture_error,s.transcript_last_sequence
             FROM sessions s JOIN resume_invocations i ON i.session_id=s.id AND i.resume_ordinal=s.resume_count
             JOIN trip_review_resumes m ON m.invocation_id=i.id AND m.dedicated
             JOIN review_requests r ON r.id=m.request_id AND r.session_id=s.id
             WHERE s.id='s' AND s.status='exited' AND s.transcript_epoch='prior' AND s.exit_json=i.prior_exit_json
               AND i.state='proven_nondelivery' AND r.id='repeat' AND r.delivery_state='nondelivered'
               AND r.budget_spent_at IS NULL",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let frames = transcript::read_frames(&root, "s", None, 0, 4096)?.frames;
        drop(store);
        std::fs::remove_dir_all(root)?;
        let mut expected = vec![("prior", 1, "review "), ("prior", 2, "output")];
        if wrapper {
            expected.push(("attempted", 1, reason.as_str()));
        }
        assert_eq!(frames.len(), expected.len());
        for (frame, (epoch, sequence, text)) in frames.iter().zip(expected) {
            assert_eq!((frame.epoch.as_str(), frame.sequence), (epoch, sequence));
            assert_eq!(
                base64::engine::general_purpose::STANDARD.decode(&frame.data)?,
                text.as_bytes()
            );
        }
        assert_eq!(restored, ("complete".into(), None, 2));
        Ok(())
    }

    fn startup_state(store: &Store) -> Result<(String, Option<String>, u64)> {
        Ok(store.lock()?.query_row(
            "SELECT capture_state,capture_error,transcript_last_sequence FROM sessions
             WHERE id='s' AND transcript_epoch='attempted'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    }

    #[test]
    fn dedicated_recheck_abandonment_and_ordinary_refusal_keep_attempted_output() -> Result<()> {
        for (dedicated, refused) in [(true, false), (false, false), (false, true)] {
            let pair = native_pty_system().openpty(PtySize::default())?;
            let (root, store, mut capture) = recheck_capture(pair.master.as_ref(), dedicated)?;
            startup_output(pair.master.as_ref(), &mut capture, b"diagnostic")?;
            assert_eq!(startup_state(&store)?.2, if dedicated { 2 } else { 1 });
            if refused {
                let error = capture.finish_refusal(SpawnFailure::after_intent(anyhow!("refused")));
                drop(capture);
                assert_eq!(
                    store.finish_spawn_failure("s", "g", "attempted", &error, true)?,
                    (false, true)
                );
                drop(store);
                let reopened = Store::open(&root.join("state.sqlite3"))?;
                let prior = reopened.session_json("s")?;
                assert_eq!(prior["transcript_epoch"], "prior");
                assert_eq!(prior["transcript_last_sequence"], 2);
                assert_eq!(prior["capture_state"], "complete");
                drop(reopened);
                std::fs::remove_dir_all(root)?;
                continue;
            }
            drop(capture);
            let (state, error, sequence) = startup_state(&store)?;
            assert_eq!(state, "failed");
            assert_eq!(
                error.as_deref(),
                Some("PTY capture stopped before verified reader ownership")
            );
            assert_eq!(sequence, 1);
            drop(store);
            std::fs::remove_dir_all(root)?;
        }
        for exposed in [false, true] {
            let pair = native_pty_system().openpty(PtySize::default())?;
            let (root, store, mut capture) = recheck_capture(pair.master.as_ref(), false)?;
            store.lock()?.execute_batch(
                "CREATE TEMP TRIGGER skip_cursor BEFORE UPDATE OF transcript_last_sequence
                 ON sessions BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            if exposed {
                store.lock()?.execute_batch(
                    "CREATE TEMP TRIGGER skip_failure BEFORE UPDATE OF capture_state
                     ON sessions WHEN NEW.capture_state='failed' BEGIN SELECT RAISE(IGNORE); END;",
                )?;
                let leader = ProcessGenerationAnchor {
                    pid: 2_000_000_006,
                    process_group_id: 2_000_000_006,
                    native_start_marker: "wrapper".into(),
                    boot_identity: system_boot_identity()?,
                };
                let provider = ProcessGenerationAnchor {
                    pid: leader.pid + 1,
                    native_start_marker: "provider".into(),
                    ..leader.clone()
                };
                store.record_session_anchor("s", "attempted", &leader)?;
                store.record_session_process(
                    "s",
                    "attempted",
                    &serde_json::to_string(&provider)?,
                    provider.pid,
                    &provider.native_start_marker,
                    provider.process_group_id,
                    leader.pid,
                )?;
                // The test process stands in for a member that has since left the group.
                let pid = std::process::id();
                let mut member = process(pid, 1, &native_start_marker(pid)?);
                member.pgid = leader.process_group_id;
                let mut wrapper = process(leader.pid, pid, &leader.native_start_marker);
                wrapper.pgid = leader.process_group_id;
                capture.leader = Some(leader);
                capture.provider = Some(provider);
                capture.observe_members(&[wrapper, member]);
            }
            startup_output(pair.master.as_ref(), &mut capture, b"diagnostic")?;
            let failure = if exposed {
                let supervisor = Supervisor::new(store.clone(), root.clone());
                supervisor.fail_process_inventory_for_tests(Some("unavailable"));
                capture.reaped = true;
                let error = capture.publish_cursor().unwrap_err();
                supervisor.classify_spawn_failure(
                    &mut capture,
                    Box::new(RunningChild {
                        kill_count: Default::default(),
                    }),
                    error,
                )
            } else {
                capture.finish_refusal(SpawnFailure::after_intent(anyhow!("refused")))
            };
            drop(capture);
            assert!(failure
                .reason()
                .contains("startup transcript cursor failure"));
            assert_eq!(
                store.finish_spawn_failure("s", "g", "attempted", &failure, true)?,
                (exposed, false)
            );
            let held = store.session_json("s")?;
            assert_eq!(held["transcript_epoch"], "attempted");
            assert_eq!(held["status"], "recovery_required");
            assert_eq!(held["launch_state"] == "delivery_unknown", exposed);
            assert_eq!(failure.reason().contains("could not be saved"), exposed);
            let proof: String = store.lock()?.query_row(
                "SELECT process_identity_json FROM resume_invocations WHERE id='turn'",
                [],
                |r| r.get(0),
            )?;
            let proof: serde_json::Value = serde_json::from_str(&proof)?;
            assert_eq!(
                proof.get("provider_spawned"),
                Some(&serde_json::json!((!exposed).then_some(false)))
            );
            assert_eq!(proof["wrapper_anchor"].is_object(), exposed);
            drop(store);
            if exposed {
                assert!(proof["observed_members"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["pid"] == std::process::id())));
                let reopened = Store::open(&root.join("state.sqlite3"))?;
                let blocked =
                    crate::recovery::verify_session_quiescent(&reopened, "s").unwrap_err();
                assert!(blocked.to_string().contains("remain live"), "{blocked:#}");
            }
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn dedicated_recheck_publishes_startup_cursor_before_reader_handoff() -> Result<()> {
        let pair = native_pty_system().openpty(PtySize::default())?;
        let (root, store, mut capture) = recheck_capture(pair.master.as_ref(), true)?;
        startup_output(pair.master.as_ref(), &mut capture, b"first")?;
        assert_eq!(startup_state(&store)?.2, 2);
        capture.publish_cursor()?;
        assert_eq!(startup_state(&store)?.2, 1);
        startup_output(pair.master.as_ref(), &mut capture, b"second")?;
        assert_eq!(startup_state(&store)?.2, 2);
        drop(capture.reader.take());
        let frame = capture
            .transcript
            .append(b"reader")?
            .context("reader frame")?;
        store.set_transcript_sequence("s", &frame.epoch, frame.sequence)?;
        capture.publish_cursor()?;
        let reader = TerminalReader::from_startup(&capture);
        let (_, stamp) = transcript::attachment_page(&root, "s", "attempted", None, 0, 65536)?;
        let stamp = stamp.context("startup writer")?;
        assert!(reader.healthy(&stamp));
        assert_eq!(stamp.tip, 3);
        drop(capture);
        let handle = make_handle("s", SessionOwner::RoleGeneration("g".into()));
        let process = serde_json::to_string(&handle.process)?;
        store.update_session_running("s", "attempted", &process)?;
        assert_eq!(startup_state(&store)?, ("capturing".into(), None, 3));
        assert!(store.mark_capture_complete("s", "attempted", &process, None)?);
        assert_eq!(startup_state(&store)?, ("complete".into(), None, 3));
        store.lock()?.query_row(
            "SELECT 1 FROM resume_invocations WHERE id='turn' AND state='running'
               AND prior_exit_json='{ \"process_group_quiescent\" : true }'",
            [],
            |_| Ok(()),
        )?;
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn dedicated_recheck_refusal_requires_durable_capture_failure() -> Result<()> {
        for ignore in [false, true] {
            let pair = native_pty_system().openpty(PtySize::default())?;
            let (root, store, mut capture) = recheck_capture(pair.master.as_ref(), true)?;
            if ignore {
                store.lock()?.execute_batch(
                    "CREATE TEMP TRIGGER ignore_capture_failure BEFORE UPDATE OF capture_state ON sessions
                     WHEN NEW.capture_state='failed' BEGIN SELECT RAISE(IGNORE); END;",
                )?;
            }
            // A write-only descriptor produces a real read failure during the final drain.
            capture.reader = Some(
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(capture.transcript.path()?)?,
            );
            let failure = capture.finish_refusal(SpawnFailure::after_intent(anyhow!("refused")));
            assert!(!TerminalReader::from_startup(&capture).active());
            drop(capture);
            let SpawnFailure::ProvenNondelivery {
                owned_process_state,
                reason,
                ..
            } = &failure
            else {
                bail!("capture failure cannot spend the review");
            };
            assert!(!owned_process_state.is_quiescent());
            assert!(reason.contains("startup PTY read failure:"));
            assert_eq!(reason.contains("could not be saved"), ignore);
            assert_eq!(
                store.finish_spawn_failure("s", "g", "attempted", &failure, true)?,
                (false, false)
            );
            store.lock()?.query_row(
                "SELECT 1 FROM resume_invocations i JOIN trip_review_resumes m ON m.invocation_id=i.id
                 JOIN review_requests r ON r.id=m.request_id JOIN attempts a ON a.id=r.attempt_id
                 WHERE i.id='turn' AND i.state='proven_nondelivery_cleanup_unknown'
                   AND json_type(i.process_identity_json,'$.provider_spawned')='false'
                   AND r.budget_spent_at IS NULL AND a.status='needs_recovery'",
                [],
                |_| Ok(()),
            )?;
            let watch = store.session_json("s")?;
            assert_eq!(watch["launch_error"], reason.as_str());
            assert!(watch["process_identity"].is_null());
            let (state, error, sequence) = startup_state(&store)?;
            assert_eq!(state, if ignore { "capturing" } else { "failed" });
            assert_eq!(
                error.is_some_and(|e| e.starts_with("startup PTY read failure:")),
                !ignore
            );
            assert_eq!(sequence, 2);
            let blocked = crate::recovery::verify_session_quiescent(&store, "s").unwrap_err();
            assert!(
                blocked
                    .to_string()
                    .contains("no durable process identities"),
                "{blocked:#}"
            );
            assert!(crate::workflow::end::cleanup_evidence(&*store.lock()?, "t").is_err());
            let guidance = "SELECT id FROM recovery_records WHERE session_id='s' AND attempt_id='a'
                AND state=?1 AND json_extract(detail_json,'$.reason')=?2
                AND json_type(detail_json,'$.additional_review_round_spent')='false'
                AND json_type(detail_json,'$.exact_retry_allowed_after_positive_quiescence')='false'
                AND json_type(detail_json,'$.fresh_replacement_allowed_after_positive_quiescence')='false'
                AND process_identity_json=(SELECT process_identity_json FROM resume_invocations WHERE id='turn')";
            let record: String = store.lock()?.query_row(
                guidance,
                ["attention_required", reason.as_str()],
                |row| row.get(0),
            )?;
            // Exercise preservation of both current guidance and older optimistic flags.
            store.lock()?.execute(
                r#"UPDATE recovery_records SET state='resolved_quiescent',resolved_at=CURRENT_TIMESTAMP,
                   detail_json=CASE WHEN ?2 THEN json_patch(detail_json,
                     '{"exact_retry_allowed_after_positive_quiescence":true,
                       "fresh_replacement_allowed_after_positive_quiescence":true}')
                     ELSE detail_json END WHERE id=?1"#,
                rusqlite::params![record, ignore],
            )?;
            store.preserve_proven_nondelivery_recovery_detail("s", &record)?;
            let resolved: String = store.lock()?.query_row(
                guidance,
                ["resolved_quiescent", reason.as_str()],
                |row| row.get(0),
            )?;
            assert_eq!(resolved, record);
            drop(store);
            std::fs::remove_dir_all(root)?;
        }

        for change in [
            "UPDATE sessions SET capture_state='failed',capture_error='late failure'",
            "UPDATE resume_invocations SET prior_exit_json=json_remove(prior_exit_json,'$._prior_capture.sequence')",
        ] {
            let pair = native_pty_system().openpty(PtySize::default())?;
            let (root, store, mut capture) = recheck_capture(pair.master.as_ref(), true)?;
            let failure = capture.finish_refusal(SpawnFailure::after_intent(anyhow!("refused")));
            drop(capture);
            store.lock()?.execute(change, [])?;
            store.lock()?.execute_batch(
                "CREATE TEMP TRIGGER skip_hold BEFORE INSERT ON recovery_records
                 BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            let failed = store
                .finish_spawn_failure("s", "g", "attempted", &failure, true)
                .unwrap_err();
            assert!(failed.to_string().contains("recovery hold"), "{failed:#}");
            assert_eq!(store.session_json("s")?["launch_state"], "spawning");
            store.lock()?.execute_batch("DROP TRIGGER skip_hold")?;
            let held = store
                .finish_spawn_failure("s", "g", "attempted", &failure, true)
                .unwrap_err();
            assert!(held.is::<crate::trip::TripOutcomeUnknown>(), "{held:#}");
            let watch = store.session_json("s")?;
            assert_eq!(watch["transcript_epoch"], "attempted");
            assert_eq!(watch["launch_state"], "provider_nondelivery_cleanup_unknown");
            assert!(watch["exit"].is_null());
            store.lock()?.query_row(
                "SELECT 1 FROM review_requests WHERE id='repeat' AND budget_spent_at IS NULL
                   AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE json_extract(result_json,'$.proven_nondelivery'))",
                [],
                |_| Ok(()),
            )?;
            drop(store);
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn fast_startup_exit_retains_output_without_accepting_or_replaying_launch() {
        use base64::Engine;
        use std::os::unix::fs::PermissionsExt;

        let mut row = process(4_000_001, std::process::id(), "first");
        row.pgid = row.pid as i32;
        let leader = ProcessGenerationAnchor {
            pid: row.pid,
            process_group_id: row.pgid,
            native_start_marker: row.start.clone(),
            boot_identity: "boot".into(),
        };
        let current = |pid, rows: &[ProcessInfo]| child_group_current(&leader, pid, "boot", rows);
        assert!(current(Some(row.pid), std::slice::from_ref(&row)));
        assert!(!current(None, std::slice::from_ref(&row)));
        assert!(!current(Some(row.pid), &[]));
        row.start = "reused".into();
        assert!(!current(Some(row.pid), &[row]));

        let root = std::env::temp_dir().join(format!(
            "agentpane-startup-capture-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        reserve_fixture_provider_check(&store);
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET transcript_epoch=?1 WHERE id='s'",
                ["00000000-0000-4000-8000-000000000001"],
            )
            .unwrap();
        let transcripts = root.join("transcripts");
        let prior =
            TranscriptSink::create(&transcripts, "s", "00000000-0000-4000-8000-000000000002")
                .unwrap();
        prior.append(b"retained prior epoch\n").unwrap();
        drop(prior);
        let child = root.join("startup-child");
        std::fs::write(
            &child,
            r"#!/bin/sh
printf 'LOCAL_STARTUP_STDOUT\n'
printf 'LOCAL_STARTUP_ERROR\n' >&2
printf 'started\n' >> start-count
exit 23
",
        )
        .unwrap();
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o700)).unwrap();
        let supervisor = Supervisor::new(store.clone(), transcripts.clone());
        let mut launch = fixture_launch(&root);
        launch.supervision_executable = child;
        let failure = supervisor
            .spawn(
                "s",
                &SessionOwner::ProviderValidationInvocation("shared-id".into()),
                "00000000-0000-4000-8000-000000000001",
                &launch,
            )
            .unwrap_err();
        let SpawnFailure::DeliveryUnknown {
            root_pid,
            process_group_id,
            ..
        } = &failure
        else {
            panic!("startup bytes cannot prove nondelivery: {failure}");
        };
        let inventory = process_inventory().unwrap();
        assert!(inventory.iter().all(|process| {
            Some(process.pid) != *root_pid && Some(process.pgid) != *process_group_id
        }));
        let page = transcript::read_history_page(
            &transcripts,
            "s",
            "00000000-0000-4000-8000-000000000001",
            0,
            64 * 1024,
        )
        .unwrap();
        assert!(page.frames.iter().all(|frame| {
            frame.epoch == "00000000-0000-4000-8000-000000000001"
                && !frame.gap
                && frame.encoding == "base64"
        }));
        let output = page
            .frames
            .iter()
            .flat_map(|frame| {
                base64::engine::general_purpose::STANDARD
                    .decode(&frame.data)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("LOCAL_STARTUP_STDOUT"), "{output}");
        assert!(output.contains("LOCAL_STARTUP_ERROR"), "{output}");
        assert!(!output.contains("retained prior epoch"));
        let prior = transcript::read_history_page(
            &transcripts,
            "s",
            "00000000-0000-4000-8000-000000000002",
            0,
            1024,
        )
        .unwrap();
        assert_eq!(prior.frames.len(), 1);
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&prior.frames[0].data)
                .unwrap(),
            b"retained prior epoch\n"
        );
        store
            .mark_session_delivery_ambiguous("s", failure.reason())
            .unwrap();
        supervisor.reconcile().unwrap();
        let state: (String, String, String, bool, bool, String, i64) = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT s.status,s.launch_state,s.capture_state,s.process_identity_json IS NULL,
                        s.exit_json IS NULL,i.state,(SELECT COUNT(*) FROM provider_validation_invocations)
                 FROM sessions s JOIN provider_validation_invocations i
                   ON i.id=s.provider_validation_invocation_id WHERE s.id='s'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            state,
            (
                "recovery_required".into(),
                "delivery_unknown".into(),
                "failed".into(),
                true,
                true,
                "delivery_unknown".into(),
                1,
            )
        );
        assert!(!store
            .mark_capture_complete("s", "00000000-0000-4000-8000-000000000001", "{}", None)
            .unwrap());
        assert!(supervisor.handles().unwrap().is_empty());
        assert!(store
            .mark_session_spawning("s", "00000000-0000-4000-8000-000000000001", "boot")
            .is_err());
        assert_eq!(
            std::fs::read_to_string(root.join("start-count")).unwrap(),
            "started\n"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fixture_launch(cwd: &std::path::Path) -> PreparedLaunch {
        let config = crate::domain::LaunchConfig {
            provider: Provider::Codex,
            role: crate::domain::RoleKind::Manager,
            executable: "/fixture/no-native-process".into(),
            executable_version: "fixture".into(),
            model: "fixture".into(),
            effort: "fixture".into(),
            cwd: cwd.to_path_buf(),
            argv: Vec::new(),
            environment_keys: Vec::new(),
            permission_policy: "fixture".into(),
            security_policy: serde_json::json!({}),
            hook_revision: "fixture".into(),
            capability_status: crate::domain::CapabilityStatus::Unverified,
            compatibility: None,
        };
        PreparedLaunch {
            config,
            executable: "/fixture/no-native-process".into(),
            arguments: Vec::new(),
            environment: Vec::new(),
            supervision_executable: "/fixture/no-wrapper".into(),
        }
    }

    #[derive(Debug)]
    struct RunningChild {
        kill_count: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl portable_pty::ChildKiller for RunningChild {
        fn kill(&mut self) -> std::io::Result<()> {
            self.kill_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(RunningChild {
                kill_count: self.kill_count.clone(),
            })
        }
    }

    impl portable_pty::Child for RunningChild {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(None)
        }

        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            Ok(portable_pty::ExitStatus::with_exit_code(0))
        }

        fn process_id(&self) -> Option<u32> {
            Some(42)
        }
    }

    fn image(path: &str) -> ExecutableFingerprint {
        ExecutableFingerprint {
            canonical_path: path.into(),
            device: 1,
            inode: 2,
            bytes: 3,
            modified_seconds: 4,
            modified_nanos: 5,
            sha256: None,
            helper_sha256: Default::default(),
        }
    }

    fn make_handle(session: &str, owner: SessionOwner) -> Arc<SessionHandle> {
        Arc::new(SessionHandle {
            session_id: session.into(),
            owner,
            transcript_epoch: "epoch".into(),
            process: ProcessIdentity {
                pid: 42,
                process_group_id: 42,
                native_start_marker: "fixture".into(),
                observed_started_at: "now".into(),
            },
            group_leader: ProcessGenerationAnchor {
                pid: 42,
                process_group_id: 42,
                native_start_marker: "fixture".into(),
                boot_identity: "fixture".into(),
            },
            child: Mutex::new(Box::new(RunningChild {
                kill_count: Arc::new(Default::default()),
            })),
            input: Mutex::new(Box::new(std::io::sink())),
            io_boundary: Mutex::default(),
            known_members: Mutex::new(HashMap::new()),
            first_stop_requested_at: Mutex::new(None),
            codex_helper_image: None,
            codex_helper_identity: Mutex::new(None),
            role_mcp_helper: Mutex::new(None),
            manager_notice: tokio::sync::Notify::new(),
            agy_turn: Mutex::new(None),
            reader_pending: Arc::new(AtomicBool::new(false)),
            reader: TerminalReader {
                eof: true.into(),
                ..Default::default()
            },
            _master: Mutex::new(None),
        })
    }

    fn make_binding_handle(binding: &AttachmentBinding) -> Arc<SessionHandle> {
        let mut handle = make_handle(
            &binding.session_id,
            SessionOwner::RoleGeneration(binding.role_generation_id.clone()),
        );
        let fixture = Arc::get_mut(&mut handle).unwrap();
        fixture
            .transcript_epoch
            .clone_from(&binding.transcript_epoch);
        fixture.process = binding.process.clone();
        handle
    }

    impl Supervisor {
        pub(crate) fn attach_keyboard_fixture(
            &self,
            binding: &mut AttachmentBinding,
            output: impl Write + Send + 'static,
            returned: Option<bool>,
        ) -> Result<TranscriptSink> {
            let pid = std::process::id();
            binding.process.pid = pid;
            // SAFETY: getpgrp takes no arguments and only reads the test process group.
            binding.process.process_group_id = unsafe { libc::getpgrp() };
            binding.process.native_start_marker = native_start_marker(pid)?;
            self.store.lock()?.execute(
                "UPDATE sessions SET process_identity_json=?1 WHERE id=?2",
                rusqlite::params![serde_json::to_string(&binding.process)?, binding.session_id],
            )?;
            let sink = TranscriptSink::create(
                &self.transcripts_root,
                &binding.session_id,
                &binding.transcript_epoch,
            )?;
            let pair = native_pty_system().openpty(PtySize::default())?;
            let mut capture = StartupCapture::new(
                pair.master.as_ref(),
                sink.clone(),
                self.store.clone(),
                &binding.session_id,
                &binding.transcript_epoch,
                &self.transcripts_root,
            )?;
            if capture.private_output {
                startup_output(pair.master.as_ref(), &mut capture, b"concealed setup")?;
            }
            drop(capture.reader.take());
            let mut handle = make_binding_handle(binding);
            let fixture = Arc::get_mut(&mut handle).unwrap();
            fixture.reader = TerminalReader::from_startup(&capture);
            fixture._master = Mutex::new(Some(pair.master));
            *handle.input.lock().unwrap() = Box::new(output);
            *handle.role_mcp_helper.lock().unwrap() =
                returned.map(|keyboard_returned| RoleMcpHelper {
                    image: image("/package/agentpane"),
                    identity: NativeHelperIdentity {
                        pid,
                        native_start_marker: binding.process.native_start_marker.clone(),
                    },
                    keyboard_returned,
                });
            self.sessions
                .write()
                .unwrap()
                .insert(binding.session_id.clone(), SessionEntry::Attached(handle));
            Ok(sink)
        }

        pub(crate) fn fail_keyboard_capture(&self, session: &str) -> Result<()> {
            self.handle(session)?
                .capture_failure(&self.store, format_args!("PTY read failure"));
            Ok(())
        }

        pub(crate) fn fixture_keyboard_returned(&self, session: &str) -> Option<bool> {
            self.handle(session)
                .unwrap()
                .role_mcp_helper
                .lock()
                .unwrap()
                .as_ref()
                .map(|helper| helper.keyboard_returned)
        }

        pub(crate) fn attach_manager_notice_fixture(
            &self,
            binding: &AttachmentBinding,
        ) -> Result<()> {
            let mut handle = make_binding_handle(binding);
            let leader = &mut Arc::get_mut(&mut handle).unwrap().group_leader;
            leader.pid = binding.process.pid;
            leader.process_group_id = binding.process.process_group_id;
            leader
                .native_start_marker
                .clone_from(&binding.process.native_start_marker);
            let updated = self.store.lock()?.execute(
                "UPDATE sessions SET recovery_anchor_json=?1,launch_boot_identity=?2,
                    recovery_root_pid=?3,recovery_process_group_id=?4
                 WHERE id=?5 AND role_generation_id=?6 AND transcript_epoch=?7
                    AND process_identity_json=?8",
                rusqlite::params![
                    serde_json::to_string(leader)?,
                    leader.boot_identity,
                    leader.pid,
                    leader.process_group_id,
                    binding.session_id,
                    binding.role_generation_id,
                    binding.transcript_epoch,
                    serde_json::to_string(&binding.process)?,
                ],
            )?;
            assert_eq!(updated, 1);
            self.sessions
                .write()
                .map_err(|_| anyhow!("session registry poisoned"))?
                .insert(binding.session_id.clone(), SessionEntry::Attached(handle));
            Ok(())
        }
    }

    #[test]
    fn terminal_grace_starts_at_empty_root_exit_and_closes_once() -> Result<()> {
        for (stopped, expired, failed, early) in [
            (false, false, false, false),
            (true, false, false, false),
            (true, true, false, false),
            (true, true, true, false),
            (false, false, true, false),
            (false, true, true, false),
            (false, false, false, true),
        ] {
            let (root, app, mut binding, _) =
                crate::server::web_operation_tests::server_test_application();
            let id = &binding.session_id;
            let mut handle = make_handle(
                id,
                SessionOwner::RoleGeneration(binding.role_generation_id.clone()),
            );
            let h = Arc::get_mut(&mut handle).unwrap();
            h.transcript_epoch.clone_from(&binding.transcript_epoch);
            binding.process = h.process.clone();
            h.group_leader.boot_identity = system_boot_identity()?;
            let reboot = stopped && expired && failed;
            if reboot {
                let (platform, _) = h.group_leader.boot_identity.rsplit_once(':').unwrap();
                h.group_leader.boot_identity = format!("{platform}:{}", uuid::Uuid::new_v4());
            }
            let start = Instant::now();
            *h.first_stop_requested_at.lock().unwrap() = stopped.then_some(start);
            h.reader_pending.store(true, Ordering::Release);
            h.reader.eof.store(early, Ordering::Release);
            h.reader.failed.store(failed, Ordering::Release);
            if early {
                app.store.lock()?.execute(
                    "UPDATE sessions SET process_identity_json=NULL,launch_state='spawning',status='launch_reserved' WHERE id=?1", [id],
                )?;
                assert!(!app.store.mark_capture_complete(
                    id,
                    &h.transcript_epoch,
                    &serde_json::to_string(&h.process)?,
                    None
                )?);
                assert!(!app.supervisor.terminal_closed_locked(h, None)?);
                let mut leader = process(42, std::process::id(), "reused");
                leader.pgid = 42;
                let mut member = process(44, 1, "startup member");
                member.pgid = 42;
                let unrelated = process(45, 1, "unrelated");
                app.store.lock()?.execute(
                    "UPDATE sessions SET recovery_anchor_json=?1,launch_boot_identity=?2,
                       recovery_root_pid=42,recovery_process_group_id=42 WHERE id=?3",
                    rusqlite::params![
                        serde_json::to_string(&h.group_leader)?,
                        h.group_leader.boot_identity,
                        id
                    ],
                )?;
                let collect = |leader: &ProcessInfo| {
                    app.supervisor.retain_owned_members(
                        id,
                        &h.transcript_epoch,
                        &h.process,
                        &h.group_leader,
                        &[],
                        &[leader.clone(), member.clone(), unrelated.clone()],
                    )
                };
                assert!(!collect(&leader)?.contains_key(&44));
                leader.start = h.group_leader.native_start_marker.clone();
                let known = collect(&leader)?;
                assert!(!known.contains_key(&45));
                *h.known_members.lock().unwrap() = known;
            }
            app.store.lock()?.execute(
                "UPDATE sessions SET status=CASE WHEN ?4 THEN 'interrupt_requested' ELSE 'running' END,
                  launch_state='started',process_identity_json=?1,recovery_anchor_json=?2,launch_boot_identity=?3,
                  recovery_root_pid=42,recovery_process_group_id=42,interrupt_requested_at=CASE WHEN ?4 THEN ?6 END
                 WHERE id=?5",
                rusqlite::params![serde_json::to_string(&h.process)?, serde_json::to_string(&h.group_leader)?,
                    h.group_leader.boot_identity, stopped, id,
                    (Utc::now() - Duration::seconds(GRACEFUL_STOP_SECONDS + 1)).to_rfc3339()],
            )?;
            app.supervisor
                .sessions
                .write()
                .unwrap()
                .insert(id.clone(), SessionEntry::Attached(Arc::clone(&handle)));
            assert!(app.supervisor.require_launch_slot(id).is_err());
            let h = handle.as_ref();
            if early {
                let mut leader = process(42, std::process::id(), "reused");
                leader.pgid = 42;
                let mut member = process(43, 1, "reparented");
                member.pgid = 42;
                let mut moved = member.clone();
                moved.pgid = 43;
                let outside = std::slice::from_ref(&moved);
                let mut startup_moved = process(44, 1, "startup member");
                startup_moved.pgid = 44;
                assert_eq!(
                    app.supervisor
                        .remaining_members(h, std::slice::from_ref(&startup_moved))?
                        .len(),
                    1
                );
                startup_moved.start = "new-generation".into();
                assert!(app
                    .supervisor
                    .remaining_members(h, &[startup_moved])?
                    .is_empty());
                assert!(Store::open(&app.paths.database)?.lock()?.query_row(
                    "SELECT count(*)=1 AND max(pid=44 AND native_start_marker='startup member'
                       AND process_group_id=42 AND parent_pid=1)
                     FROM session_processes WHERE session_id=?1",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?);
                app.supervisor
                    .observe_members(h, &[leader.clone(), member.clone()])?;
                assert!(app.supervisor.remaining_members(h, outside)?.is_empty());
                leader.start = h.group_leader.native_start_marker.clone();
                app.supervisor.observe_members(h, &[leader, member])?;
                app.supervisor.observe_members(h, outside)?;
                assert_eq!(app.supervisor.remaining_members(h, outside)?.len(), 1);
                assert!(app.store.lock()?.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_processes WHERE session_id=?1
                       AND pid=43 AND native_start_marker='reparented' AND process_group_id=42)",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?);
                moved.start = "new-generation".into();
                assert!(app.supervisor.remaining_members(h, &[moved])?.is_empty());
                assert!(app.supervisor.remaining_members(h, &[])?.is_empty());

                let target = StopTarget::read(&*app.store.lock()?, id)?;
                let mut stop_member = process(48, 1, "stop member");
                stop_member.pgid = 42;
                assert!(app
                    .supervisor
                    .select_stop_group(
                        &target,
                        Some(h),
                        &h.group_leader.boot_identity,
                        std::slice::from_ref(&stop_member),
                    )
                    .is_err());
                stop_member.pgid = 48;
                assert_eq!(
                    app.supervisor.remaining_members(h, &[stop_member])?.len(),
                    1
                );

                let (_, before_recovery) = app.supervisor.member_evidence(h, &[])?;
                assert!(crate::recovery::retain_group_members(
                    &app.store,
                    id,
                    &h.transcript_epoch,
                    Some(&serde_json::to_string(&h.process)?),
                    &h.group_leader,
                    &[(46, 42, "recovery member".into())],
                )?);
                assert!(!h.known_members.lock().unwrap().contains_key(&46));
                assert!(!app.supervisor.settle_attached_exit_locked(
                    h,
                    &portable_pty::ExitStatus::with_exit_code(0),
                    start,
                    &before_recovery,
                    "attachment_transcript_reconciliation",
                )?);
                assert!(app.store.lock()?.query_row(
                    "SELECT status='running' AND exit_json IS NULL FROM sessions WHERE id=?1",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?);
                let mut recovered = process(46, 1, "recovery member");
                recovered.pgid = 46;
                assert_eq!(
                    app.supervisor
                        .remaining_members(h, std::slice::from_ref(&recovered))?
                        .len(),
                    1
                );
                let mut descendant = process(47, 46, "recovery child");
                descendant.pgid = 47;
                app.supervisor
                    .observe_members(h, &[recovered.clone(), descendant.clone()])?;
                assert_eq!(app.supervisor.remaining_members(h, &[descendant])?.len(), 1);
                recovered.start = "new-generation".into();
                assert!(app
                    .supervisor
                    .remaining_members(h, &[recovered])?
                    .is_empty());
            }
            let exit = portable_pty::ExitStatus::with_exit_code(0);
            let settle = |ms| {
                let (_, members) = app.supervisor.member_evidence(h, &[])?;
                app.supervisor.settle_attached_exit_locked(
                    h,
                    &exit,
                    start + StdDuration::from_millis(ms),
                    &members,
                    "attachment_transcript_reconciliation",
                )
            };
            let counts = || {
                app.store.lock()?.query_row(
                "SELECT (SELECT count(*) FROM audit_events WHERE event_code LIKE 'session.terminal.%'),
                        (SELECT count(*) FROM recovery_records)", [],
                |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i32>(1)?)),
            ).map_err(anyhow::Error::from)
            };
            assert_eq!(settle(5000)?, early);
            assert_eq!(counts()?, (0, 0));
            let final_path = if !stopped && !expired && !failed && !early {
                let sink = TranscriptSink::create(&app.paths.transcripts, id, &h.transcript_epoch)?;
                // Capture reached disk, but its final sequence update was missed.
                sink.append(b"final")?.context("last frame")?;
                Some(sink.path()?)
            } else {
                None
            };
            if expired {
                if stopped {
                    if !reboot {
                        app.store.lock()?.execute_batch(
                            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                             VALUES('pause','attempt','pause_now','draining',1,'{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
                        )?;
                    }
                    let deadline = app.store.interrupt_deadline_candidates()?.pop().unwrap();
                    assert!(app.store.mark_interrupt_deadline_recovery(
                        &deadline,
                        &serde_json::json!({"source":"terminal_unresolved"}),
                        false,
                    )?);
                } else if failed {
                    app.store.lock()?.execute(
                        "INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at)
                         VALUES('other',?1,'attempt','attention_required','{}','now','now')", [id],
                    )?;
                    h.reader_pending.store(false, Ordering::Release);
                    assert!(!settle(5100)?);
                    assert_eq!(counts()?, (1, 2));
                    assert!(app.store.lock()?.query_row(
                        "SELECT detail_json='{}' FROM recovery_records WHERE id='other'",
                        [],
                        |r| r.get::<_, bool>(0),
                    )?);
                }
                assert!(!settle(7000)?);
                assert!(!settle(7001)?);
                assert_eq!(counts()?, (1, 2));
                let reopened = Store::open(&app.paths.database)?;
                assert!(crate::store::unresolved_terminal(&*reopened.lock()?, id)?);
                if !reboot {
                    assert!(crate::recovery::verify_session_quiescent(&reopened, id).is_err());
                }
            }
            let end = if expired { 7100 } else { 5100 };
            if !reboot {
                h.reader.eof.store(true, Ordering::Release);
                assert!(settle(end)? && settle(end)?);
                app.supervisor.require_launch_slot(id)?;
                assert_eq!(counts()?, if expired { (2, 2) } else { (0, 0) });
                assert!(app.store.lock()?.query_row(
                    "SELECT status='exited' AND json_extract(exit_json,'$.app_stop_requested')=?2
                     AND capture_state=CASE WHEN ?3 THEN 'failed' ELSE 'complete' END
                     AND (SELECT count(*) FROM workflow_execution_boundaries WHERE session_id=?1 AND kind='ended')=1
                     FROM sessions WHERE id=?1",
                    rusqlite::params![id, stopped, failed], |r| r.get::<_, bool>(0),
                )?);
            }
            if let Some(path) = final_path {
                let mut completed = None;
                let mut poll = |after: u64| {
                    app.supervisor.attachment_poll(
                        &binding,
                        (after != 0).then_some(h.transcript_epoch.as_str()),
                        after,
                        65536,
                        &mut completed,
                    )
                };
                let last = poll(0)?;
                assert!(last.stamp.is_none() && !last.page.has_more);
                assert_eq!(last.page.frames.len(), 1);
                assert_eq!(last.page.frames[0].sequence, 1);
                assert_eq!(last.page.frames[0].data, "ZmluYWw=");
                let scans = transcript::SCAN_COUNTS.get();
                for _ in 0..2 {
                    let done = poll(1)?;
                    assert!(done.stamp.is_none() && done.page.frames.is_empty());
                    assert_eq!(done.page.next_sequence, 1);
                }
                assert_eq!(transcript::SCAN_COUNTS.get(), scans);

                let prefix = std::fs::read(&path)?;
                std::fs::write(&path, b"")?;
                assert!(
                    poll(0).is_err(),
                    "forgot the previously observed final frame"
                );
                assert!(app
                    .supervisor
                    .attachment_transcript(&binding, None, 0, 65536)?
                    .frames
                    .is_empty());
                std::fs::write(&path, prefix)?;
                app.store
                    .set_transcript_sequence(id, &h.transcript_epoch, 1)?;
                assert!(poll(1)?.page.frames.is_empty());

                // The surviving first line still parses, but SQLite saw a second frame.
                app.store
                    .set_transcript_sequence(id, &h.transcript_epoch, 2)?;
                for after in [1, 2] {
                    let missing = poll(after).err().context("missing final frame accepted")?;
                    assert!(missing.to_string().contains("Incomplete output"));
                }
                let scans = transcript::SCAN_COUNTS.get();
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)?
                    .write_all(b"{")?;
                let loss = poll(1)?;
                assert!(loss.stamp.is_none() && loss.page.frames[0].gap);
                assert_eq!(loss.page.next_sequence, 1);
                let repaired = transcript::SCAN_COUNTS.get();
                assert!(repaired.0 > scans.0);
                let retry = poll(1)?;
                assert!(retry.stamp.is_none() && retry.page.frames[0].gap);
                assert_eq!(
                    retry.page.frames[0].captured_at,
                    loss.page.frames[0].captured_at
                );
                assert_eq!(transcript::SCAN_COUNTS.get(), repaired);

                let bytes = std::fs::read(&path)?;
                crate::config::atomic_write(&path, &bytes)?;
                let stale = poll(1).err().context("replacement reused the prior gap")?;
                assert_eq!(
                    stale.to_string(),
                    "Terminal output changed after a gap. Reconnect and replay from the start."
                );

                let first_end = bytes
                    .iter()
                    .position(|&b| b == b'\n')
                    .context("missing final frame")?;
                app.store
                    .set_transcript_sequence(id, &h.transcript_epoch, 0)?;
                std::fs::write(&path, &bytes[..first_end / 2])?;
                let before_torn = transcript::SCAN_COUNTS.get();
                for _ in 0..2 {
                    let unbound = poll(0).err().context("torn sole frame accepted")?;
                    assert_eq!(
                        unbound.to_string(),
                        "Incomplete output cannot be verified. Reconnect and replay from the start."
                    );
                }
                assert!(transcript::SCAN_COUNTS.get().0 > before_torn.0);
            }
            if stopped && expired {
                let reopened = crate::operations::Application::new(
                    app.paths.clone(),
                    Store::open(&app.paths.database)?,
                    std::env::current_exe()?,
                )?;
                let (terminal, version, exit): (String, i64, Option<String>) = reopened.store.lock()?.query_row(
                    "SELECT r.id,t.version,s.exit_json FROM recovery_records r JOIN sessions s ON s.id=r.session_id
                     JOIN tasks t ON t.id='task' WHERE s.id=?1 AND json_extract(r.detail_json,'$.kind')='terminal_unresolved'",
                    [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                if reboot {
                    reopened.store.lock()?.execute(
                        "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,
                           evidence_json,created_at,launch_boot_identity)
                         VALUES('check','attempt','fixture','/usr/bin/true','[]','.','recovery_required','{}','2026-01-01T00:00:00Z',?1)",
                        [&h.group_leader.boot_identity],
                    )?;
                    reopened.store.lock()?.execute_batch(
                        "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
                         VALUES('check-recovery','attempt','attention_required',json_object('check_id','check'),
                                '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
                    )?;
                } else {
                    assert!(reopened.store.lock()?.query_row(
                        "SELECT state='recovery_required' AND EXISTS(SELECT 1 FROM recovery_records
                           WHERE state='resolved_graceful_stop_quiescent'
                             AND json_extract(detail_json,'$.next_disposition')='remaining_exact_ownership')
                         FROM controls WHERE id='pause'", [], |r| r.get::<_, bool>(0),
                    )?);
                }
                let confirm =
                    |recovery_id: String, session_id: Option<String>, expected_version| {
                        let command = crate::domain::HumanCommand::ResolveRecovery {
                            operation_id: format!("confirm-{recovery_id}"),
                            recovery_id,
                            task_id: "task".into(),
                            attempt_id: "attempt".into(),
                            session_id,
                            expected_version,
                            decision: "confirm_quiescent".into(),
                            evidence: "Verify remaining ownership".into(),
                        };
                        let result = reopened.execute_human_command(&command)?;
                        assert_eq!(result.version, Some(expected_version + 1));
                        assert_eq!(
                            serde_json::to_value(&result)?,
                            serde_json::to_value(reopened.execute_human_command(&command)?)?
                        );
                        Ok::<_, anyhow::Error>(result.state)
                    };
                let state = confirm(terminal, Some(id.clone()), version)?;
                if reboot {
                    assert_eq!(state, "recovery_identity_confirmed_more_pending");
                    assert!(reopened.store.lock()?.query_row(
                        "SELECT status='needs_recovery' AND NOT EXISTS(SELECT 1 FROM restart_candidates)
                         AND EXISTS(SELECT 1 FROM recovery_records WHERE state='resolved_graceful_stop_quiescent'
                           AND json_extract(detail_json,'$.next_disposition')='remaining_exact_ownership')
                         FROM attempts WHERE id='attempt'", [], |r| r.get::<_, bool>(0),
                    )?);
                    assert_eq!(
                        confirm("check-recovery".into(), None, version + 1)?,
                        "recovery_quiescence_confirmed"
                    );
                } else {
                    assert_eq!(state, "recovery_quiescence_confirmed");
                    assert!(reopened.store.lock()?.query_row(
                        "SELECT s.exit_json=?1 AND c.state='requested' AND t.attention='pause_requested'
                           AND json_extract(c.payload_json,'$.recovered_quiescent')=1
                         FROM sessions s,controls c,tasks t WHERE s.id=?2 AND c.id='pause' AND t.id='task'",
                        rusqlite::params![exit, id], |r| r.get::<_, bool>(0),
                    )?);
                }
                assert!(reopened.store.lock()?.query_row(
                    "SELECT t.version=?1 AND t.attention=CASE WHEN ?2 THEN 'restart_parked' ELSE 'pause_requested' END
                       AND (SELECT count(*) FROM restart_candidates WHERE state='parked'
                         AND json_extract(result_json,'$.automatic_resume')=0)=?2
                       AND EXISTS(SELECT 1 FROM recovery_records WHERE state='resolved_graceful_stop_quiescent'
                         AND json_extract(detail_json,'$.next_disposition')=
                             CASE WHEN ?2 THEN 'fresh_dispatch_hold_available' ELSE 'pause_now_pending' END)
                       AND EXISTS(SELECT 1 FROM sessions WHERE id!=?3 AND status='running')
                       AND (SELECT count(*) FROM audit_events WHERE event_code='session.graceful_stop.recovery_quiescent')=1
                       AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE state='attention_required'
                         OR json_extract(detail_json,'$.next_disposition')='remaining_exact_ownership')
                     FROM tasks t WHERE t.id='task'",
                    rusqlite::params![version + 1 + i64::from(reboot), reboot, id], |r| r.get::<_, bool>(0),
                )?);
            }
            if !stopped && !expired {
                let next = make_handle(id, h.owner.clone());
                let epoch = &next.transcript_epoch;
                {
                    let db = app.store.lock()?;
                    db.execute(
                        "UPDATE sessions SET capability_key='fixture',capability_identity_json='{}'
                         WHERE id=?1 AND status='exited'",
                        [id],
                    )?;
                    db.execute(
                        "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,
                           prior_transcript_epoch,prior_exit_json,prior_launch_boot_identity,
                           prior_recovery_anchor_json,prior_recovery_root_pid,prior_recovery_process_group_id,
                           launch_config_json,capability_key,capability_identity_json,state,created_at,updated_at)
                         SELECT 'resume',id,resume_count+1,?2,transcript_epoch,exit_json,launch_boot_identity,
                           recovery_anchor_json,recovery_root_pid,recovery_process_group_id,
                           launch_config_json,capability_key,capability_identity_json,'reserved',created_at,updated_at
                         FROM sessions WHERE id=?1",
                        [id, epoch],
                    )?;
                    db.execute(
                        "UPDATE role_generations SET status='launch_reserved' WHERE id=?1",
                        [h.owner.id()],
                    )?;
                    db.execute(
                        "UPDATE sessions SET status='launch_reserved',launch_state='reserved',
                           resume_count=resume_count+1,transcript_epoch=?2,exit_json=NULL,
                           interrupt_requested_at=NULL,launch_error=NULL,readiness_state='unknown'
                         WHERE id=?1 AND status='exited'",
                        [id, epoch],
                    )?;
                }
                let admit = || {
                    app.store.begin_spawn(
                        id,
                        epoch,
                        &h.owner,
                        &h.group_leader.boot_identity,
                        None,
                        None,
                    )
                };
                if early {
                    admit()?;
                    assert!(admit().is_err());
                    app.supervisor
                        .sessions
                        .write()
                        .unwrap()
                        .insert(id.clone(), SessionEntry::Attached(Arc::clone(&next)));
                    assert!(!settle(end)?);
                    app.supervisor.remove_settled_handle(h)?;
                    assert!(Arc::ptr_eq(&app.supervisor.handle(id)?, &next));
                    assert!(app.supervisor.require_launch_slot(id).is_err());
                } else {
                    app.store.lock()?.execute(
                        "UPDATE resume_invocations SET prior_launch_boot_identity='conflict' WHERE id='resume'",
                        [],
                    )?;
                    assert!(admit().is_err());
                    if failed {
                        let error = app
                            .store
                            .refuse_reservation(id, h.owner.id(), epoch, "refused", true)
                            .unwrap_err();
                        assert!(error.is::<crate::trip::TripOutcomeUnknown>(), "{error:#}");
                    } else {
                        let reopened = Store::open(&app.paths.database)?;
                        let mut db = reopened.lock()?;
                        let tx = db.transaction()?;
                        assert!(!Store::recover_reserved_resume_in(&tx, id)?);
                        tx.commit()?;
                    }
                    let reopened = Store::open(&app.paths.database)?;
                    assert!(reopened.lock()?.query_row(
                        "SELECT s.status='recovery_required' AND s.exit_json IS NULL
                           AND s.transcript_epoch=i.transcript_epoch AND s.launch_boot_identity=?1
                           AND i.state='proven_nondelivery_cleanup_unknown' AND i.process_identity_json IS NULL
                           AND i.prior_launch_boot_identity='conflict' AND r.state='attention_required'
                           AND json_extract(r.detail_json,'$.provider_delivery')='proven_nondelivery'
                           AND json_extract(r.detail_json,'$.exact_retry_allowed_after_positive_quiescence')=0
                           AND json_extract(r.detail_json,'$.fresh_replacement_allowed_after_positive_quiescence')=0
                         FROM resume_invocations i JOIN sessions s ON s.id=i.session_id
                         JOIN recovery_records r ON r.session_id=s.id WHERE i.id='resume'",
                        [&h.group_leader.boot_identity],
                        |r| r.get::<_, bool>(0),
                    )?);
                }
            }
            std::fs::remove_dir(&app.paths.socket_dir)?;
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn manager_notice_wait_is_bound_to_one_invocation() -> Result<()> {
        use futures_util::FutureExt;

        let store = Store::open(std::path::Path::new(":memory:"))?;
        let supervisor = Supervisor::new(store, Default::default());
        let attach = || {
            let handle = make_handle("session", SessionOwner::RoleGeneration("g".into()));
            let mut sessions = supervisor.sessions.write().unwrap();
            sessions.insert("session".into(), SessionEntry::Attached(handle));
        };
        attach();
        let wait =
            |generation, epoch| supervisor.wait_for_manager_notice("session", generation, epoch);
        supervisor.notify_manager_notice("unattached")?;
        supervisor.notify_manager_notice("session")?;
        assert!(wait("old", "epoch").now_or_never().unwrap().is_err());
        assert!(wait("g", "old").now_or_never().unwrap().is_err());
        wait("g", "epoch").now_or_never().unwrap()?;

        let mut pending = std::pin::pin!(wait("g", "epoch"));
        assert!(pending.as_mut().now_or_never().is_none());
        supervisor.notify_manager_notice("session")?;
        attach();
        assert!(pending.now_or_never().unwrap().is_err());
        Ok(())
    }

    fn process(pid: u32, ppid: u32, start: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            pgid: 10,
            start: start.into(),
            command: "/package/codex-code-mode-host".into(),
        }
    }

    fn members(helper: ProcessInfo) -> Vec<ProcessInfo> {
        vec![
            process(10, 1, "wrapper"),
            process(20, 10, "provider"),
            helper,
        ]
    }

    #[test]
    fn control_peer_rejects_a_pid_when_its_captured_start_identity_differs() {
        let root =
            std::env::temp_dir().join(format!("agentpane-peer-g14-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        let supervisor = Supervisor::new(store, root.join("transcripts"));
        let pid = std::process::id();
        assert_ne!(native_start_marker(pid).unwrap(), "g14-reused-pid-start");
        let error = supervisor
            .peer_is_managed_or_descendant(
                &PeerProcessIdentity::new(pid, "g14-reused-pid-start".into()).unwrap(),
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("control peer changed before ancestry validation"));
        drop(supervisor);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn chat_peers_cannot_use_control_or_role_endpoints_after_reparenting() -> Result<()> {
        let store = Store::open(std::path::Path::new(":memory:"))?;
        store.lock()?.execute_batch(
            "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
                VALUES('chat','epoch','Private','/project','folder','boot','held','Waiting');
             INSERT INTO chat_members VALUES('chat',10,'leader',10,1),('chat',20,'child',10,0);",
        )?;
        let supervisor = Supervisor::new(store, "/unused".into());
        let mut inventory = vec![
            process(10, 1, "leader"),
            process(20, 1, "child"),
            process(21, 20, "descendant"),
        ];
        inventory[1].pgid = 20;
        inventory[2].pgid = 20;
        for process in &inventory {
            let peer = PeerProcessIdentity::new(process.pid, process.start.clone()).unwrap();
            assert!(supervisor.managed_peer_in(&peer, &inventory)?);
            assert!(supervisor
                .require_non_chat_role_peer(&peer, &inventory)
                .is_err());
        }
        inventory.remove(0);
        let child = PeerProcessIdentity::new(20, "child".into()).unwrap();
        assert!(supervisor.managed_peer_in(&child, &inventory)?);
        inventory[0].start = "replacement".into();
        let replacement = PeerProcessIdentity::new(20, "replacement".into()).unwrap();
        assert!(!supervisor.managed_peer_in(&replacement, &inventory)?);
        supervisor.require_non_chat_role_peer(&replacement, &inventory)?;
        Ok(())
    }

    #[test]
    fn control_peer_is_denied_when_an_exact_retained_member_is_reparented() {
        let inventory = vec![process(10, 1, "root-start"), process(20, 1, "member-start")];
        let managed_members = HashMap::from([
            (10, "root-start".to_owned()),
            (20, "member-start".to_owned()),
        ]);

        assert!(peer_matches_managed_identity_or_descendant(
            &PeerProcessIdentity::new(20, "member-start".into()).unwrap(),
            &inventory,
            &managed_members,
        )
        .unwrap());
    }

    #[test]
    fn padded_ps_start_markers_own_their_inventory_rows_but_not_other_starts() {
        let inventory = vec![
            process(10, 1, "Thu Oct 1 03:59:16 2026"),
            process(20, 10, "Thu Oct 1 03:59:17 2026"),
        ];
        let peer = PeerProcessIdentity::new(20, "Thu Oct  1 03:59:17 2026".into()).unwrap();
        let recorded_root = HashMap::from([(10, "Thu Oct  1 03:59:16 2026".to_owned())]);
        assert!(
            peer_matches_managed_identity_or_descendant(&peer, &inventory, &recorded_root).unwrap()
        );
        let reused_root = HashMap::from([(10, "Thu Oct  1 03:59:15 2026".to_owned())]);
        assert!(
            !peer_matches_managed_identity_or_descendant(&peer, &inventory, &reused_root).unwrap()
        );
        let replaced_peer =
            PeerProcessIdentity::new(20, "Thu Oct  1 03:59:18 2026".into()).unwrap();
        assert!(peer_matches_managed_identity_or_descendant(
            &replaced_peer,
            &inventory,
            &recorded_root
        )
        .unwrap_err()
        .to_string()
        .contains("control peer changed before ancestry validation"));
    }

    #[test]
    fn agy_idle_requires_the_returned_live_helper_and_no_other_work() {
        let helper = RoleMcpHelper {
            image: image("/package/agentpane"),
            identity: NativeHelperIdentity {
                pid: 30,
                native_start_marker: "start".into(),
            },
            keyboard_returned: true,
        };
        let observed = members(process(30, 20, "start"));
        let idle = |listed: Option<&RoleMcpHelper>, processes: &[ProcessInfo], current| {
            agy_members_idle(20, 10, listed, processes, |_| Ok(("start".into(), current))).unwrap()
        };
        assert!(idle(Some(&helper), &observed, helper.image.clone()));
        assert!(!idle(None, &observed, helper.image.clone()));
        assert!(!idle(
            Some(&RoleMcpHelper {
                keyboard_returned: false,
                ..helper.clone()
            }),
            &observed,
            helper.image.clone()
        ));
        assert!(!idle(Some(&helper), &observed, image("/other")));
        assert!(!idle(Some(&helper), &[], helper.image.clone()));
        assert!(!idle(
            Some(&helper),
            &members(process(31, 20, "start")),
            helper.image.clone()
        ));
        assert!(!idle(
            Some(&helper),
            &members(process(30, 20, "replaced")),
            helper.image.clone()
        ));
        let mut busy = observed;
        busy.push(process(31, 20, "tool"));
        assert!(!idle(Some(&helper), &busy, helper.image.clone()));
    }

    #[test]
    fn exact_codex_helper_image_is_latched_by_pid_and_start() {
        let expected = image("/package/codex-code-mode-host");
        let identity = Mutex::new(None);
        let observed = members(process(30, 20, "helper-start"));
        assert!(
            native_members_idle(20, 10, Some(&expected), &identity, &observed, |_| Ok((
                "helper-start".into(),
                expected.clone()
            )),)
            .unwrap()
        );
        assert_eq!(
            *identity.lock().unwrap(),
            Some(NativeHelperIdentity {
                pid: 30,
                native_start_marker: "helper-start".into()
            })
        );
        assert!(!native_members_idle(
            20,
            10,
            Some(&expected),
            &identity,
            &members(process(31, 20, "replacement-start")),
            |_| Ok(("replacement-start".into(), expected.clone())),
        )
        .unwrap());
    }

    #[test]
    fn codex_helper_image_falls_back_from_a_shim_to_the_observed_provider() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-codex-helper-paths-{}",
            uuid::Uuid::new_v4()
        ));
        let shim_root = root.join("cmux-cli-shims");
        let provider_root = root.join("provider");
        std::fs::create_dir_all(&shim_root).unwrap();
        std::fs::create_dir_all(&provider_root).unwrap();
        let shim = shim_root.join("codex");
        let provider = provider_root.join("codex");
        let helper = provider_root.join("codex-code-mode-host");
        std::fs::write(&shim, b"shim").unwrap();
        std::fs::write(&provider, b"provider").unwrap();
        std::fs::write(&helper, b"helper").unwrap();

        let observed = codex_helper_image_from_paths(&shim, Some(&provider)).unwrap();
        assert_eq!(observed.canonical_path, helper.canonicalize().unwrap());
        let delayed = Mutex::new(None);
        assert_eq!(
            latched_codex_helper_image(&delayed, Some(&provider))
                .unwrap()
                .unwrap()
                .canonical_path,
            helper.canonicalize().unwrap()
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_helper_classification_rejects_every_unverified_or_extra_member() {
        let expected = image("/package/codex-code-mode-host");
        let candidate = process(30, 20, "helper-start");
        let check = |expected_image: Option<&ExecutableFingerprint>,
                     members: Vec<ProcessInfo>,
                     current_start: &str,
                     current_image: ExecutableFingerprint| {
            native_members_idle(20, 10, expected_image, &Mutex::new(None), &members, |_| {
                Ok((current_start.into(), current_image))
            })
            .unwrap()
        };

        assert!(!check(
            None,
            members(candidate.clone()),
            "helper-start",
            expected.clone()
        ));
        assert!(!check(
            Some(&expected),
            members(process(30, 21, "helper-start")),
            "helper-start",
            expected.clone()
        ));
        assert!(!check(
            Some(&expected),
            members(candidate.clone()),
            "helper-start",
            image("/impostor/codex-code-mode-host")
        ));
        let mut drifted = expected.clone();
        drifted.bytes += 1;
        assert!(!check(
            Some(&expected),
            members(candidate.clone()),
            "helper-start",
            drifted
        ));
        assert!(!check(
            Some(&expected),
            members(candidate.clone()),
            "different-start",
            expected.clone()
        ));
        assert!(!native_members_idle(
            20,
            10,
            Some(&expected),
            &Mutex::new(None),
            &members(candidate.clone()),
            |_| bail!("OS lookup failed"),
        )
        .unwrap());
        let mut extra = members(candidate);
        extra.push(process(40, 30, "unknown-child"));
        assert!(!check(
            Some(&expected),
            extra,
            "helper-start",
            expected.clone()
        ));
    }

    #[test]
    fn retained_setup_signal_failure_enters_explicit_recovery() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-retained-setup-signal-failure-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        {
            let connection = store.lock().unwrap();
            connection.execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
                   VALUES('t','p','Task','Task','[]','validation','paused','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','planning','base',1,'held','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                   VALUES('s','g','codex','interrupt_requested','{}','fixture','epoch','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
            ).unwrap();
        }
        let error = deliver_setup_retained_first_turn_signal(&store, "s", "epoch", 42, |_| {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("signal verified retained setup provider process group"));
        let connection = store.lock().unwrap();
        assert_eq!(
            connection
                .query_row("SELECT status FROM sessions WHERE id='s'", [], |row| row
                    .get::<_, String>(
                    0
                ))
                .unwrap(),
            "recovery_required"
        );
        assert_eq!(
            connection.query_row(
                "SELECT COUNT(*) FROM recovery_records WHERE session_id='s' AND state='attention_required'",
                [],
                |row| row.get::<_, i64>(0),
            ).unwrap(),
            1
        );
        assert!(connection
            .query_row(
                "SELECT launch_error FROM sessions WHERE id='s'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
            .contains("signal delivery is unknown"));
        drop(connection);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn expired_attached_setup_stop_precedes_unrelated_inventory_failure() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-retained-setup-inventory-failure-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        let process = ProcessIdentity {
            pid: 42,
            process_group_id: 42,
            native_start_marker: "fixture-start".into(),
            observed_started_at: "2026-01-01T00:00:00Z".into(),
        };
        let process_json = serde_json::to_string(&process).unwrap();
        {
            let connection = store.lock().unwrap();
            connection.execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
                   VALUES('t','p','Task','Task','[]','validation','none','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','planning','base',1,'held','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
                   transcript_epoch,native_session_id,readiness_state,created_at,updated_at)
                   VALUES('s','g','codex','interrupt_requested','{}','fixture','epoch','native','idle_candidate',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
            )
            .unwrap();
            connection
                .execute(
                    "UPDATE sessions SET process_identity_json=?1 WHERE id='s'",
                    rusqlite::params![process_json],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                     VALUES('audit','operation','service','setup.retained_first_turn.stop_claimed','session','s',?1,'2026-01-01T00:00:00Z')",
                    rusqlite::params![serde_json::json!({
                        "role_generation_id":"g",
                        "transcript_epoch":"epoch",
                        "native_session_id":"native",
                        "process_identity_json":process_json,
                        "stop_event_rowid":7,
                        "timeout_at":"2999-01-01T00:00:00Z"
                    }).to_string()],
                )
                .unwrap();
        }
        let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
        let kill_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pty = native_pty_system().openpty(PtySize::default()).unwrap();
        supervisor.sessions.write().unwrap().insert(
            "s".into(),
            SessionEntry::Attached(Arc::new(SessionHandle {
                session_id: "s".into(),
                owner: SessionOwner::RoleGeneration("g".into()),
                transcript_epoch: "epoch".into(),
                process: process.clone(),
                group_leader: ProcessGenerationAnchor {
                    pid: 42,
                    process_group_id: 42,
                    native_start_marker: "fixture-start".into(),
                    boot_identity: "linux:00000000-0000-0000-0000-000000000001".into(),
                },
                child: Mutex::new(Box::new(RunningChild {
                    kill_count: kill_count.clone(),
                })),
                input: Mutex::new(Box::new(std::io::sink())),
                io_boundary: Mutex::default(),
                known_members: Mutex::new(HashMap::from([(42, "fixture-start".into())])),
                first_stop_requested_at: Mutex::new(Some(
                    std::time::Instant::now() - std::time::Duration::from_secs(31),
                )),
                codex_helper_image: None,
                codex_helper_identity: Mutex::new(None),
                role_mcp_helper: Mutex::new(None),
                manager_notice: tokio::sync::Notify::new(),
                agy_turn: Mutex::new(None),
                reader_pending: Arc::new(AtomicBool::new(false)),
                reader: TerminalReader {
                    eof: true.into(),
                    ..Default::default()
                },
                _master: Mutex::new(Some(pty.master)),
            })),
        );
        let unrelated_pty = native_pty_system().openpty(PtySize::default()).unwrap();
        supervisor.sessions.write().unwrap().insert(
            "unrelated".into(),
            SessionEntry::Attached(Arc::new(SessionHandle {
                session_id: "unrelated".into(),
                owner: SessionOwner::RoleGeneration("unrelated-generation".into()),
                transcript_epoch: "unrelated-epoch".into(),
                process: ProcessIdentity {
                    pid: 43,
                    process_group_id: 43,
                    native_start_marker: "unrelated-start".into(),
                    observed_started_at: "2026-01-01T00:00:00Z".into(),
                },
                group_leader: ProcessGenerationAnchor {
                    pid: 43,
                    process_group_id: 43,
                    native_start_marker: "unrelated-start".into(),
                    boot_identity: "linux:00000000-0000-0000-0000-000000000001".into(),
                },
                child: Mutex::new(Box::new(RunningChild {
                    kill_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                })),
                input: Mutex::new(Box::new(std::io::sink())),
                io_boundary: Mutex::default(),
                known_members: Mutex::new(HashMap::from([(43, "unrelated-start".into())])),
                first_stop_requested_at: Mutex::new(None),
                codex_helper_image: None,
                codex_helper_identity: Mutex::new(None),
                role_mcp_helper: Mutex::new(None),
                manager_notice: tokio::sync::Notify::new(),
                agy_turn: Mutex::new(None),
                reader_pending: Arc::new(AtomicBool::new(false)),
                reader: TerminalReader {
                    eof: true.into(),
                    ..Default::default()
                },
                _master: Mutex::new(Some(unrelated_pty.master)),
            })),
        );
        supervisor.fail_process_inventory_for_tests(Some("fixture inventory unavailable"));

        assert!(
            crate::coordinator::reconcile_one_setup_retained_first_turn_stop_timeout(
                &store,
                &supervisor,
            )
            .unwrap()
            .is_none()
        );
        let nonexpired = format!("{:#}", supervisor.reconcile().unwrap_err());
        assert!(nonexpired.contains("fixture inventory unavailable"));
        {
            let connection = store.lock().unwrap();
            connection
                .execute(
                    "UPDATE audit_events SET detail_json=json_set(detail_json,'$.timeout_at','2000-01-01T00:00:00Z')
                     WHERE id='audit'",
                    [],
                )
                .unwrap();
        }
        let visible = crate::coordinator::reconcile_one_setup_retained_first_turn_stop_timeout(
            &store,
            &supervisor,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            visible["action"],
            "setup_retained_first_turn_stop_timed_out"
        );
        assert_eq!(visible["session_id"], "s");
        assert_eq!(visible["automatic_resignal"], false);
        let connection = store.lock().unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM recovery_records WHERE session_id='s' AND state='attention_required'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT json_extract(detail_json,'$.exact_process_live') FROM recovery_records WHERE session_id='s'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            0
        );
        drop(connection);
        assert!(
            crate::coordinator::reconcile_one_setup_retained_first_turn_stop_timeout(
                &store,
                &supervisor,
            )
            .unwrap()
            .is_none()
        );
        assert!(format!("{:#}", supervisor.reconcile().unwrap_err())
            .contains("fixture inventory unavailable"));
        let connection = store.lock().unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM recovery_records WHERE session_id='s'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
        assert_eq!(kill_count.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(connection);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unknown_inventory_keeps_database_work_and_truthful_drain_without_process_actions() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-unknown-inventory-{}",
            uuid::Uuid::new_v4()
        ));
        let paths = crate::config::InstancePaths::resolve(Some(root.clone())).unwrap();
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let app = crate::operations::Application::new(
            paths,
            store.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        {
            let connection = store.lock().unwrap();
            connection.execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
                   VALUES('t','p','Task','Task','[]','in_progress','none','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','planning','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('g','a','manager','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
                   transcript_epoch,native_session_id,created_at,updated_at)
                   VALUES('s','g','codex','running','{}','fixture','epoch','native',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                   VALUES('pause-after-role','a','pause_after_role','requested',1,'{}','2026-01-01T00:00:01Z','2026-01-01T00:00:01Z'),
                         ('cancel-now','a','cancel','requested',1,'{}','2026-01-01T00:00:02Z','2026-01-01T00:00:02Z');",
            )
            .unwrap();
            connection
                .execute(
                    "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,
                       project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,
                       native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,
                       created_at,deadline_at,state,updated_at)
                     VALUES('permission','hook-nonce','connection-nonce','codex','p','t','a','s','g',
                       'manager',?1,'native','/tmp/project','policy','Bash','digest','{}',
                       '2026-01-01T00:00:00Z','2026-01-01T00:00:05Z','pending','2026-01-01T00:00:00Z')",
                    rusqlite::params![app.service_boot_id()],
                )
                .unwrap();
        }
        // With nothing attached the table must still be read, so a launch is
        // refused before any process exists and ends as an ordinary failed launch.
        app.supervisor
            .fail_process_inventory_for_tests(Some("fixture inventory unavailable"));
        assert!(matches!(
            app.supervisor.reconcile_inventory().unwrap(),
            ProcessInventory::Unavailable(_)
        ));
        let unattached = app.drain_status().unwrap();
        assert_eq!(unattached["quiescent"], false);
        assert_eq!(unattached["process_inventory"]["state"], "unknown");
        store
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('g-launch','a','explorer','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                   VALUES('refused-credential','g-launch','refused-token-hash','[]','2026-01-01T00:00:00Z');",
            )
            .unwrap();
        let mut launch = fixture_launch(&root);
        launch.config.role = crate::domain::RoleKind::Explorer;
        store.lock().unwrap().execute(
            "INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,executable_version,
               transcript_epoch,created_at,updated_at)
             VALUES('s-launch','g-launch','codex','launch_reserved','reserved',?1,'fixture','launch-epoch',
               '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            [serde_json::to_string(&launch.config).unwrap()],
        ).unwrap();
        let refused = app
            .supervisor
            .spawn(
                "s-launch",
                &SessionOwner::RoleGeneration("g-launch".into()),
                "launch-epoch",
                &launch,
            )
            .unwrap_err();
        assert!(matches!(
            refused,
            SpawnFailure::ProvenNondelivery {
                inventory_unavailable: Some(_),
                ..
            }
        ));
        store
            .update_session_launch_failed("s-launch", refused.reason())
            .unwrap();
        assert!(store
            .lock()
            .unwrap()
            .query_row(
                "SELECT revoked_at IS NOT NULL FROM role_credentials WHERE id='refused-credential'",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap());
        let refused = anyhow::Error::from(refused);
        assert!(refused
            .chain()
            .any(|cause| cause.is::<ProcessInventoryUnavailable>()));
        assert!(format!("{refused:#}").contains("fixture inventory unavailable"));
        assert!(app.supervisor.attached_session_ids().unwrap().is_empty());
        let kill_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pty = native_pty_system().openpty(PtySize::default()).unwrap();
        let handle = Arc::new(SessionHandle {
            session_id: "s".into(),
            owner: SessionOwner::RoleGeneration("g".into()),
            transcript_epoch: "epoch".into(),
            process: ProcessIdentity {
                pid: 42,
                process_group_id: 42,
                native_start_marker: "fixture-start".into(),
                observed_started_at: "2026-01-01T00:00:00Z".into(),
            },
            group_leader: ProcessGenerationAnchor {
                pid: 42,
                process_group_id: 42,
                native_start_marker: "fixture-start".into(),
                boot_identity: "linux:00000000-0000-0000-0000-000000000001".into(),
            },
            child: Mutex::new(Box::new(RunningChild {
                kill_count: kill_count.clone(),
            })),
            input: Mutex::new(Box::new(std::io::sink())),
            io_boundary: Mutex::default(),
            known_members: Mutex::new(HashMap::from([(42, "fixture-start".into())])),
            first_stop_requested_at: Mutex::new(None),
            codex_helper_image: None,
            codex_helper_identity: Mutex::new(None),
            role_mcp_helper: Mutex::new(None),
            manager_notice: tokio::sync::Notify::new(),
            agy_turn: Mutex::new(None),
            reader_pending: Arc::new(AtomicBool::new(false)),
            reader: TerminalReader {
                eof: true.into(),
                ..Default::default()
            },
            _master: Mutex::new(Some(pty.master)),
        });
        app.supervisor
            .sessions
            .write()
            .unwrap()
            .insert("s".into(), SessionEntry::Attached(handle.clone()));
        let state = || {
            let connection = store.lock().unwrap();
            connection
                .query_row(
                    "SELECT (SELECT state || ':' || delivery_state FROM permission_requests WHERE id='permission'),
                            (SELECT group_concat(id || ':' || state,',') FROM controls),
                            (SELECT status || ':' || COALESCE(interrupt_requested_at,'') FROM sessions WHERE id='s'),
                            (SELECT COUNT(*) FROM recovery_records)",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .unwrap()
        };

        // A pause after the role needs no process action, so it applies while
        // the same tick still expires the elapsed permission deadline.
        let paused = app.coordinator_tick().unwrap();
        assert_eq!(paused["action"], "paused", "{paused}");
        assert_eq!(
            state(),
            (
                "expired:deny_required".to_owned(),
                "pause-after-role:finished,cancel-now:requested".to_owned(),
                "running:".to_owned(),
                0
            )
        );
        // Cancelling would signal the live session, so it waits for inventory
        // instead of being dropped, completed or blamed on the attempt.
        let deferred = format!("{:#}", app.coordinator_tick().unwrap_err());
        assert!(
            deferred.contains("process inventory is unavailable"),
            "{deferred}"
        );
        assert!(
            deferred.contains("fixture inventory unavailable"),
            "{deferred}"
        );
        assert_eq!(
            state(),
            (
                "expired:deny_required".to_owned(),
                "pause-after-role:finished,cancel-now:requested".to_owned(),
                "running:".to_owned(),
                0
            )
        );
        let status = app.drain_status().unwrap();
        assert_eq!(status["quiescent"], false);
        assert_eq!(status["process_inventory"]["state"], "unknown");
        assert_eq!(status["active"], serde_json::json!(["s"]));
        // Draining still records what was running but signals nothing, and its
        // unknown entries keep every shutdown caller from treating it as done.
        let drained = app.begin_drain().unwrap();
        assert_eq!(drained["process_inventory"]["state"], "unknown");
        assert_eq!(
            drained["desired_running_captured"],
            serde_json::json!(["s"])
        );
        assert_eq!(drained["interrupt_requested"], serde_json::json!([]));
        assert_eq!(drained["active"], serde_json::json!(["s"]));
        assert!(!drained["unknown"].as_array().unwrap().is_empty());
        let draining = app.coordinator_tick().unwrap();
        assert_eq!(draining["action"], "draining");
        assert_eq!(draining["status"]["quiescent"], false);
        assert_eq!(state().2, "running:");
        assert!(format!("{:#}", app.supervisor.reconcile().unwrap_err())
            .contains("fixture inventory unavailable"));
        assert!(handle.first_stop_requested_at.lock().unwrap().is_none());
        assert_eq!(kill_count.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn failed_session_stop_signals_once_and_requires_applied_continuation() {
        use crate::domain::HumanCommand;
        use rusqlite::params;
        use serde_json::json;
        use std::sync::mpsc;
        thread_local! {
            static RESERVATION_GATE: std::cell::RefCell<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>> = const { std::cell::RefCell::new(None) };
        }
        struct ProcessGroups(Vec<i32>);
        impl Drop for ProcessGroups {
            fn drop(&mut self) {
                for group in &self.0 {
                    unsafe {
                        libc::kill(-*group, libc::SIGKILL);
                    }
                }
            }
        }
        for mode in [
            "clean",
            "history",
            "deadline",
            "validation",
            "reserved_only",
            "finalization_failure",
            "concurrent_exit",
        ] {
            let root = std::env::temp_dir().join(format!(
                "agentpane-failure-stop-{mode}-{}",
                uuid::Uuid::new_v4()
            ));
            let paths = crate::config::InstancePaths::resolve(Some(root.clone())).unwrap();
            paths.create().unwrap();
            let history_cwd = root.canonicalize().unwrap();
            let history_root = history_cwd.join("sessions");
            let history_path = history_root.join("turn.jsonl");
            let history_native = "01a0fad3-1e45-71e2-8686-83184958e2c9";
            let store = Store::open(&paths.database).unwrap();
            let app = crate::operations::Application::new(
                paths,
                store.clone(),
                std::env::current_exe().unwrap(),
            )
            .unwrap();
            store.lock().unwrap().execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
                   VALUES('t','p','Task','Task','[]','in_progress','none','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','implementation','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                   VALUES('claim','t','a','identity','running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
            ).unwrap();
            if mode == "validation" {
                store
                    .lock()
                    .unwrap()
                    .execute("UPDATE tasks SET lifecycle='validation'", [])
                    .unwrap();
            }
            let mut groups = ProcessGroups(Vec::new());
            for (session, generation, role) in
                [("s", "g", "manager"), ("other", "g-other", "implementer")]
            {
                let pty = native_pty_system().openpty(PtySize::default()).unwrap();
                let mut command = portable_pty::CommandBuilder::new("/bin/sh");
                command.args(["-c", "trap 'printf x >> \"$1\"' INT; : > \"$3\"; while [ ! -e \"$2\" ]; do :; done; exit 0", "fixture"]);
                command.arg(root.join(format!("{session}.signals")));
                command.arg(root.join(format!("{session}.exit")));
                command.arg(root.join(format!("{session}.ready")));
                let child = pty.slave.spawn_command(command).unwrap();
                let pid = child.process_id().unwrap();
                let group = unsafe { libc::getpgid(pid as libc::pid_t) };
                assert_eq!(group, pid as i32);
                groups.0.push(group);
                let process = ProcessIdentity {
                    pid,
                    process_group_id: group,
                    native_start_marker: native_start_marker(pid).unwrap(),
                    observed_started_at: Utc::now().to_rfc3339(),
                };
                let anchor = ProcessGenerationAnchor {
                    pid,
                    process_group_id: group,
                    native_start_marker: process.native_start_marker.clone(),
                    boot_identity: system_boot_identity().unwrap(),
                };
                let connection = store.lock().unwrap();
                connection.execute("INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                     VALUES(?1,'a',?2,'claude',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')", params![generation, role]).unwrap();
                connection.execute("INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
                     VALUES(?1,'t',?2,1,'{}',?1,'2026-01-01T00:00:00Z')", params![generation, role]).unwrap();
                connection.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                     VALUES(?1,?1,?2,'[]','2026-01-01T00:00:00Z')", params![generation, crate::auth::hash_secret(generation)]).unwrap();
                connection.execute("INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,executable_version,
                     native_session_id,transcript_epoch,readiness_state,process_identity_json,recovery_anchor_json,launch_boot_identity,
                     recovery_root_pid,recovery_process_group_id,created_at,updated_at)
                     VALUES(?1,?2,'claude','running','started','{}','fixture',?1,'epoch','busy',?3,?4,?5,?6,?7,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                     params![session, generation, serde_json::to_string(&process).unwrap(), serde_json::to_string(&anchor).unwrap(),anchor.boot_identity,pid,group]).unwrap();
                connection.execute("INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,
                     project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,
                     cwd,policy_fingerprint,tool_name,input_digest,input_json,created_at,deadline_at,state,updated_at)
                     VALUES(?1,?1,?1,'claude','p','t','a',?1,?2,?3,'boot',?1,'/tmp/project','policy','Read','digest','{}',
                       '2026-01-01T00:00:00Z','2999-01-01T00:00:00Z','pending','2026-01-01T00:00:00Z')",
                     params![session, generation, role]).unwrap();
                drop(connection);
                app.supervisor.sessions.write().unwrap().insert(
                    session.into(),
                    SessionEntry::Attached(Arc::new(SessionHandle {
                        session_id: session.into(),
                        owner: SessionOwner::RoleGeneration(generation.into()),
                        transcript_epoch: "epoch".into(),
                        process: process.clone(),
                        group_leader: anchor,
                        child: Mutex::new(child),
                        input: Mutex::new(pty.master.take_writer().unwrap()),
                        io_boundary: Mutex::default(),
                        known_members: Mutex::new(HashMap::from([(
                            pid,
                            process.native_start_marker,
                        )])),
                        first_stop_requested_at: Mutex::new(None),
                        codex_helper_image: None,
                        codex_helper_identity: Mutex::new(None),
                        role_mcp_helper: Mutex::new(None),
                        manager_notice: tokio::sync::Notify::new(),
                        agy_turn: Mutex::new(None),
                        reader_pending: Arc::new(AtomicBool::new(false)),
                        reader: TerminalReader {
                            eof: true.into(),
                            ..Default::default()
                        },
                        _master: Mutex::new(Some(pty.master)),
                    })),
                );
                for _ in 0..200 {
                    if root.join(format!("{session}.ready")).exists() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(root.join(format!("{session}.ready")).exists());
            }
            if mode == "history" {
                let launch = crate::domain::LaunchConfig {
                    provider: crate::domain::Provider::Codex,
                    role: crate::domain::RoleKind::Manager,
                    executable: "/unused/codex".into(),
                    executable_version: crate::providers::codex::EXACT_CODEX_VERSION.into(),
                    model: "fixture".into(),
                    effort: "max".into(),
                    cwd: history_cwd.clone(),
                    argv: Vec::new(),
                    environment_keys: Vec::new(),
                    permission_policy: "workspace-write".into(),
                    security_policy: json!({}),
                    hook_revision: crate::providers::CODEX_HOOK_REVISION.into(),
                    capability_status: crate::domain::CapabilityStatus::Supported,
                    compatibility: Some(
                        crate::provider_compatibility::BundleSet::embedded()
                            .resolve(
                                crate::domain::Provider::Codex,
                                crate::providers::codex::EXACT_CODEX_VERSION,
                                crate::domain::RoleKind::Manager,
                            )
                            .unwrap(),
                    ),
                };
                let connection = store.lock().unwrap();
                connection
                    .execute(
                        "UPDATE projects SET repository_path=?1 WHERE id='p'",
                        params![history_cwd.to_str().unwrap()],
                    )
                    .unwrap();
                connection
                    .execute(
                        "UPDATE role_generations SET provider='codex' WHERE id='g'",
                        [],
                    )
                    .unwrap();
                connection.execute("UPDATE sessions SET provider='codex',native_session_id=?1,launch_config_json=?2,executable_version=?3 WHERE id='s'",
                    params![history_native, serde_json::to_string(&launch).unwrap(), launch.executable_version]).unwrap();
                std::fs::create_dir_all(&history_root).unwrap();
            }
            let hook = |id: &str, event: &str| {
                let (provider, native, payload) = if mode == "history" {
                    (
                        "codex",
                        history_native,
                        json!({"session_id":history_native,"turn_id":id,
                        "cwd":history_cwd,"transcript_path":history_path}),
                    )
                } else {
                    ("claude", "s", json!({"error":"overloaded"}))
                };
                store.lock().unwrap().execute(
                    "INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,payload_json,
                       peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                     VALUES(?1,'s','g',?2,?3,?4,?5,1,1,'fixture','managed_process_group_untrusted_payload',?6)",
                    params![id,provider,event,native,payload.to_string(),Utc::now().to_rfc3339()],
                ).unwrap();
            };
            let failure = |id: &str, turn: &str| {
                if mode != "history" {
                    hook(id, "StopFailure");
                    return;
                }
                let records = [
                    json!({"type":"session_meta","payload":{"id":history_native,"session_id":history_native,
                        "cwd":history_cwd,"cli_version":crate::providers::codex::SOURCE_VERSION,
                        "source":"cli","originator":"codex-tui","thread_source":"user"}}),
                    json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
                    json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn,
                        "error":{"codex_error_info":"usage_limit_exceeded"}}}),
                ];
                std::fs::write(
                    &history_path,
                    records
                        .iter()
                        .map(|record| format!("{record}\n"))
                        .collect::<String>(),
                )
                .unwrap();
                let processes = app.supervisor.process_snapshot().unwrap();
                let observations = store
                    .read_codex_capacity(&history_root, &processes)
                    .unwrap();
                assert_eq!(observations.len(), 1);
                store
                    .record_codex_capacity(&observations[0].0, &observations[0].1, &processes)
                    .unwrap();
            };
            hook("start", "SessionStart");
            hook("turn", "UserPromptSubmit");
            failure("failed", "turn");
            let binding = || {
                let connection = store.lock().unwrap();
                crate::workflow::failed_session_stop_binding(&connection, "s")
                    .unwrap()
                    .unwrap()
            };
            let stale = binding();
            hook("new-turn", "UserPromptSubmit");
            let stale_command = HumanCommand::StopFailedSession {
                operation_id: "stale".into(),
                binding: stale,
            };
            assert!(app.execute_human_command(&stale_command).is_err());
            failure("new-failure", "new-turn");
            let mut wrong = binding();
            wrong
                .process_identity
                .native_start_marker
                .push_str("-wrong");
            assert!(app
                .execute_human_command(&HumanCommand::StopFailedSession {
                    operation_id: "wrong".into(),
                    binding: wrong
                })
                .is_err());
            if mode != "history" {
                store.lock().unwrap().execute("INSERT INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,transcript_epoch,
                 accepted_hook_event_id,failure_hook_event_id,failure_kind,attribution,created_at,expires_at,state)
                 VALUES('hold','a','g','s','epoch','new-turn','new-failure','overloaded','arrival_order','2026-01-01T00:00:00Z','9999-01-01','active')", []).unwrap();
            }
            let command = HumanCommand::StopFailedSession {
                operation_id: "stop".into(),
                binding: binding(),
            };
            if mode == "history" {
                let state = crate::workflow::state(&store).unwrap();
                let session = state
                    .active_sessions
                    .iter()
                    .find(|value| value["id"] == "s")
                    .unwrap();
                assert!(session["native_turn"]["failure"].is_null());
                assert_eq!(
                    session["failed_session_stop"]["failure_source"]["source"],
                    "codex_history"
                );
                let mut wrong_source = command.clone();
                if let HumanCommand::StopFailedSession { binding, .. } = &mut wrong_source {
                    binding.failure_source = crate::domain::ProviderFailureSource::FailureHook {
                        failure_hook_event_id: "new-turn".into(),
                    };
                }
                assert!(app.execute_human_command(&wrong_source).is_err());
            }
            assert!(crate::workflow::execute(&store, &command).is_err());
            assert!(!root.join("s.signals").exists());
            let count = |sql: &str| {
                store
                    .lock()
                    .unwrap()
                    .query_row(sql, [], |row| row.get::<_, i64>(0))
                    .unwrap()
            };
            assert_eq!(count("SELECT COUNT(*) FROM controls"), 0);
            let other_process =
                serde_json::to_string(&app.supervisor.handle("other").unwrap().process).unwrap();
            store.lock().unwrap().execute("INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,
                 delivery_session_id,delivery_transcript_epoch,created_at)
                 VALUES('pending-guidance','a','g-other','current input','delivery_reserved','other','epoch','2026-01-01T00:00:00Z')", []).unwrap();
            store
                .acquire_input_lease_for(
                    InputLeasePurpose::AutomatedGuidance,
                    "other",
                    "prior-lease",
                    "guidance:pending-guidance",
                    &other_process,
                    "g-other",
                    "2999-01-01T00:00:00Z",
                )
                .unwrap();
            store
                .verify_input_lease("other", "prior-lease", &other_process, "g-other")
                .unwrap();
            if mode == "clean" {
                store.lock().unwrap().execute_batch("CREATE TEMP TRIGGER refuse_failure_stop BEFORE INSERT ON operation_receipts
                    WHEN NEW.operation_id='stop' BEGIN SELECT RAISE(ABORT,'fixture receipt failure'); END;").unwrap();
                assert!(app.execute_human_command(&command).is_err());
                assert_eq!(count("SELECT COUNT(*) FROM controls"), 0);
                assert_eq!(count("SELECT COUNT(*) FROM sessions WHERE id='s' AND status='running' AND interrupt_requested_at IS NULL"), 1);
                assert_eq!(
                    count(
                        "SELECT COUNT(*) FROM role_credentials WHERE id='g' AND revoked_at IS NULL"
                    ),
                    1
                );
                assert_eq!(count("SELECT COUNT(*) FROM permission_requests WHERE id='s' AND state='pending' AND delivery_state='not_reserved'"), 1);
                assert!(!root.join("s.signals").exists());
                store
                    .lock()
                    .unwrap()
                    .execute_batch("DROP TRIGGER refuse_failure_stop;")
                    .unwrap();
            }
            if mode == "concurrent_exit" {
                let duplicate = Supervisor {
                    store: Store::open(&app.paths.database).unwrap(),
                    ..app.supervisor.clone()
                };
                let blocker = rusqlite::Connection::open(&app.paths.database).unwrap();
                blocker.execute_batch("BEGIN IMMEDIATE;").unwrap();
                store
                    .lock()
                    .unwrap()
                    .busy_handler(Some(|_| {
                        RESERVATION_GATE.with(|gate| match gate.borrow_mut().take() {
                            Some((blocked, release)) => {
                                blocked.send(()).is_ok()
                                    && release
                                        .recv_timeout(std::time::Duration::from_secs(10))
                                        .is_ok()
                            }
                            None => false,
                        })
                    }))
                    .unwrap();
                let handle = app.supervisor.handle("s").unwrap();
                let (winning, losing) = std::thread::scope(|scope| {
                    let (blocked_tx, blocked_rx) = mpsc::sync_channel(0);
                    let (release_tx, release_rx) = mpsc::sync_channel(0);
                    let application = &app;
                    let request = &command;
                    let winner = scope.spawn(move || {
                        RESERVATION_GATE
                            .with(|gate| *gate.borrow_mut() = Some((blocked_tx, release_rx)));
                        application.execute_human_command(request)
                    });
                    blocked_rx
                        .recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap();
                    assert!(handle.first_stop_requested_at.try_lock().is_err());
                    assert!(duplicate
                        .store
                        .operation_receipt(
                            command.operation_id(),
                            "human_control",
                            "human_command",
                            &crate::store::json_hash(&command).unwrap(),
                        )
                        .unwrap()
                        .is_none());
                    let references = Arc::strong_count(&handle);
                    let loser = scope.spawn(|| duplicate.stop_failed_session(&command));
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    // The extra handle reference proves the duplicate finished its first receipt read before reservation.
                    while Arc::strong_count(&handle) == references {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "duplicate never passed its initial receipt lookup"
                        );
                        std::thread::yield_now();
                    }
                    assert_eq!(Arc::strong_count(&handle), references + 1);
                    std::fs::write(root.join("s.exit"), b"").unwrap();
                    handle.child.lock().unwrap().wait().unwrap();
                    assert!(app.supervisor.verify_process(&handle).is_err());
                    blocker.execute_batch("ROLLBACK;").unwrap();
                    release_tx.send(()).unwrap();
                    (
                        winner.join().unwrap().unwrap(),
                        loser.join().unwrap().unwrap(),
                    )
                });
                store.lock().unwrap().busy_handler(None).unwrap();
                assert_eq!(winning.state, "stop_recovery_required");
                assert_eq!(
                    serde_json::to_value(&losing).unwrap(),
                    serde_json::to_value(&winning).unwrap()
                );
                assert_eq!(
                    count("SELECT COUNT(*) FROM operation_receipts WHERE operation_id='stop'"),
                    1
                );
                assert_eq!(count("SELECT COUNT(*) FROM controls WHERE kind='pause_after_role' AND state='requested'"), 1);
                assert_eq!(
                    count("SELECT COUNT(*) FROM tasks WHERE attention='pause_requested'"),
                    1
                );
                app.supervisor.sessions.write().unwrap().remove("s");
                assert_eq!(
                    serde_json::to_value(app.execute_human_command(&command).unwrap()).unwrap(),
                    serde_json::to_value(&winning).unwrap()
                );
                let mut changed_request = command.clone();
                if let HumanCommand::StopFailedSession { binding, .. } = &mut changed_request {
                    binding.failure_source = crate::domain::ProviderFailureSource::FailureHook {
                        failure_hook_event_id: "different-failure".into(),
                    };
                }
                assert!(app.execute_human_command(&changed_request).is_err());
                assert!(!root.join("s.signals").exists());
                assert!(!root.join("other.signals").exists());
                app.supervisor
                    .inspect_agy_account(|| {
                        let active = app.supervisor.active_session_ids()?;
                        assert!(active.iter().any(|id| id == "other"));
                        let drain = app.begin_drain()?;
                        assert_eq!(drain["process_inventory"]["state"], "observed");
                        assert_eq!(drain["agy_inspection_pending"], true);
                        assert_eq!(drain["interrupt_requested"], serde_json::json!(["other"]));
                        let repeat = app.begin_drain()?;
                        assert_eq!(repeat["interrupt_requested"], serde_json::json!([]));
                        assert_eq!(
                            repeat["already_interrupt_requested"],
                            serde_json::json!(["other"])
                        );
                        Ok(())
                    })
                    .unwrap();
                drop(app);
                drop(groups);
                std::fs::remove_dir_all(root).unwrap();
                continue;
            }
            if mode == "finalization_failure" {
                let diagnostic = "fixture finalization failure ".repeat(100);
                store.lock().unwrap().execute_batch(&format!(
                    "CREATE TEMP TRIGGER refuse_failure_stop_finalization BEFORE INSERT ON audit_events
                     WHEN NEW.event_code='session.failure_stop.signal_outcome'
                     BEGIN SELECT RAISE(ABORT,'{diagnostic}'); END;"
                )).unwrap();
            }
            if mode == "reserved_only" {
                assert!(store.reserve_failed_session_stop(&command).unwrap().1);
            }
            let stopped = app.execute_human_command(&command).unwrap();
            assert_eq!(
                stopped.state,
                if matches!(mode, "reserved_only" | "finalization_failure") {
                    "stop_recovery_required"
                } else {
                    "stop_requested"
                }
            );
            let conservative_receipt = if mode == "finalization_failure" {
                let diagnostic = stopped.detail["technical_details"].as_str().unwrap();
                assert!(diagnostic.contains("fixture finalization failure"));
                assert_eq!(diagnostic.chars().count(), 2048);
                let receipt = store
                    .operation_receipt(
                        command.operation_id(),
                        "human_control",
                        "human_command",
                        &crate::store::json_hash(&command).unwrap(),
                    )
                    .unwrap()
                    .unwrap();
                let mut original = serde_json::to_value(&stopped).unwrap();
                original["detail"]
                    .as_object_mut()
                    .unwrap()
                    .remove("technical_details");
                assert_eq!(receipt, original);
                assert_eq!(count("SELECT COUNT(*) FROM audit_events WHERE event_code='session.failure_stop.signal_outcome'"), 0);
                assert_eq!(
                    count("SELECT COUNT(*) FROM tasks WHERE attention='pause_requested'"),
                    1
                );
                store
                    .lock()
                    .unwrap()
                    .execute_batch("DROP TRIGGER refuse_failure_stop_finalization;")
                    .unwrap();
                Some(receipt)
            } else {
                None
            };
            for _ in 0..200 {
                if mode == "reserved_only" || root.join("s.signals").exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            app.supervisor
                .fail_process_inventory_for_tests(Some("replay must not inventory"));
            assert_eq!(
                app.execute_human_command(&command).unwrap().state,
                stopped.state
            );
            app.supervisor.fail_process_inventory_for_tests(None);
            if let Some(receipt) = conservative_receipt {
                assert_eq!(
                    store
                        .operation_receipt(
                            command.operation_id(),
                            "human_control",
                            "human_command",
                            &crate::store::json_hash(&command).unwrap(),
                        )
                        .unwrap()
                        .unwrap(),
                    receipt
                );
                assert_eq!(count("SELECT COUNT(*) FROM audit_events WHERE event_code='session.failure_stop.signal_outcome'"), 0);
            }
            let mut changed_request = command.clone();
            if let HumanCommand::StopFailedSession { binding, .. } = &mut changed_request {
                binding.failure_source = crate::domain::ProviderFailureSource::FailureHook {
                    failure_hook_event_id: "different-failure".into(),
                };
            }
            assert!(app.execute_human_command(&changed_request).is_err());
            assert!(crate::workflow::execute(&store, &command).is_err());
            assert_eq!(
                std::fs::read(root.join("s.signals")).unwrap_or_default(),
                if mode == "reserved_only" {
                    vec![]
                } else {
                    b"x".to_vec()
                }
            );
            assert!(!root.join("other.signals").exists());
            assert_eq!(
                count("SELECT COUNT(*) FROM controls WHERE kind='pause_after_role'"),
                1
            );
            assert_eq!(
                count(
                    "SELECT COUNT(*) FROM role_credentials WHERE id='g' AND revoked_at IS NOT NULL"
                ),
                1
            );
            assert_eq!(count("SELECT COUNT(*) FROM role_credentials WHERE id='g-other' AND revoked_at IS NULL"), 1);
            assert_eq!(count("SELECT COUNT(*) FROM permission_requests WHERE id='s' AND state='expired' AND delivery_state='deny_required'"), 1);
            assert_eq!(count("SELECT COUNT(*) FROM permission_requests WHERE id='other' AND state='pending' AND delivery_state='not_reserved'"), 1);
            assert!(format!(
                "{:#}",
                store
                    .verify_input_lease("other", "prior-lease", &other_process, "g-other")
                    .unwrap_err()
            )
            .contains("keeps this task paused"));
            store.release_input_lease("other", "prior-lease").unwrap();
            assert!(format!(
                "{:#}",
                store
                    .acquire_input_lease_for(
                        InputLeasePurpose::AutomatedGuidance,
                        "other",
                        "unused-lease",
                        "guidance",
                        &other_process,
                        "g-other",
                        "2999-01-01T00:00:00Z",
                    )
                    .unwrap_err()
            )
            .contains("keeps this task paused"));
            assert_eq!(
                count("SELECT COUNT(*) FROM input_leases WHERE revoked_at IS NULL"),
                0
            );
            let control = |operation: &str, action: &str| HumanCommand::Control {
                operation_id: operation.into(),
                task_id: "t".into(),
                expected_version: count("SELECT version FROM tasks WHERE id='t'"),
                action: action.into(),
                payload: json!({}),
            };
            let fenced = || {
                assert!(
                    format!("{:#}", app.resume_role_session("s", "").unwrap_err())
                        .contains("keeps this task paused")
                );
                let launch = fixture_launch(&root).config;
                assert!(format!(
                    "{:#}",
                    store
                        .reserve_role_resume("s", "forbidden", &launch, "unused")
                        .unwrap_err()
                )
                .contains("keeps this task paused"));
                assert!(format!(
                    "{:#}",
                    store
                        .reserve_session_resume("s", "forbidden", &launch, "unused")
                        .unwrap_err()
                )
                .contains("keeps this task paused"));
                assert!(format!(
                    "{:#}",
                    app.dispatch_attempt_role("a", crate::domain::RoleKind::Manager, "no input")
                        .unwrap_err()
                )
                .contains("keeps this task paused"));
                let state = crate::workflow::state(&store).unwrap();
                assert_eq!(
                    state
                        .active_sessions
                        .iter()
                        .find(|s| s["id"] == "s")
                        .unwrap()["failure_stop_fenced"],
                    true
                );
                assert!(state
                    .continuation_actions
                    .iter()
                    .all(|a| a.binding["session_id"] != "s"
                        || !matches!(
                            a.operation.as_str(),
                            "role_resume" | "validation_resume" | "restart_resume"
                        )));
            };
            assert_eq!(
                app.coordinator_tick().unwrap()["for"],
                "failed_session_quiescence"
            );
            for action in ["continue", "run_next"] {
                assert!(app
                    .execute_human_command(&control("premature", action))
                    .is_err());
            }
            fenced();
            if matches!(mode, "deadline" | "reserved_only") {
                let elapsed = Utc::now() - Duration::seconds(GRACEFUL_STOP_SECONDS + 1);
                store
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE sessions SET interrupt_requested_at=?1 WHERE id='s'",
                        params![elapsed.to_rfc3339()],
                    )
                    .unwrap();
                *app.supervisor
                    .handle("s")
                    .unwrap()
                    .first_stop_requested_at
                    .lock()
                    .unwrap() = Some(
                    std::time::Instant::now()
                        - std::time::Duration::from_secs(GRACEFUL_STOP_SECONDS as u64 + 1),
                );
                app.supervisor.reconcile().unwrap();
                assert_eq!(count("SELECT COUNT(*) FROM recovery_records WHERE session_id='s' AND state='attention_required'"), 1);
            }
            std::fs::write(root.join("s.exit"), b"").unwrap();
            for _ in 0..200 {
                app.supervisor.reconcile().unwrap();
                if count("SELECT COUNT(*) FROM sessions WHERE id='s' AND status='exited'") == 1 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(count("SELECT COUNT(*) FROM sessions WHERE id='s' AND status='exited' AND json_extract(exit_json,'$.process_group_quiescent')=1"), 1);
            assert_eq!(
                count("SELECT COUNT(*) FROM tasks WHERE attention='pause_requested'"),
                1
            );
            assert!(
                crate::workflow::execute(&store, &control("before-pause", "continue")).is_err()
            );
            fenced();
            assert_eq!(
                app.coordinator_tick().unwrap()["action"],
                "draining_control"
            );
            assert!(!root.join("other.signals").exists());
            std::fs::write(root.join("other.exit"), b"").unwrap();
            for _ in 0..200 {
                app.supervisor.reconcile().unwrap();
                if count("SELECT COUNT(*) FROM sessions WHERE status='exited'") == 2 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(app.coordinator_tick().unwrap()["action"], "paused");
            if mode == "history" {
                let holds = store
                    .lock()
                    .unwrap()
                    .prepare("SELECT id FROM provider_failure_holds WHERE state='active'")
                    .unwrap()
                    .query_map([], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                for (index, hold_id) in holds.into_iter().enumerate() {
                    let version = store
                        .lock()
                        .unwrap()
                        .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                            row.get(0)
                        })
                        .unwrap();
                    let released = app
                        .execute_human_command(&HumanCommand::ReleaseProviderFailureHold {
                            operation_id: format!("release-history-{index}"),
                            task_id: "t".into(),
                            attempt_id: "a".into(),
                            session_id: "s".into(),
                            hold_id,
                            expected_task_version: version,
                        })
                        .unwrap();
                    assert_eq!(released.state, "released");
                }
            } else {
                store
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE provider_failure_holds SET expires_at='2000-01-01'",
                        [],
                    )
                    .unwrap();
            }
            let before_work = count("SELECT (SELECT COUNT(*) FROM sessions)+(SELECT COUNT(*) FROM launch_permits)+(SELECT COUNT(*) FROM guidance_messages)+(SELECT SUM(resume_count) FROM sessions)");
            app.coordinator_tick().unwrap();
            fenced();
            assert_eq!(count("SELECT COUNT(*) FROM tasks t JOIN attempts a ON a.task_id=t.id WHERE t.attention='paused' AND a.status='held'"), 1);
            assert_eq!(count("SELECT (SELECT COUNT(*) FROM sessions)+(SELECT COUNT(*) FROM launch_permits)+(SELECT COUNT(*) FROM guidance_messages)+(SELECT SUM(resume_count) FROM sessions)"), before_work);
            let reopened = Store::open(&app.paths.database).unwrap();
            assert_eq!(
                crate::store::failure_stop_fence(&reopened.lock().unwrap(), "a").unwrap(),
                Some(true)
            );
            drop(reopened);
            crate::workflow::execute(&store, &control("stale-continue", "continue")).unwrap();
            store
                .lock()
                .unwrap()
                .execute("UPDATE tasks SET version=version+1", [])
                .unwrap();
            assert_eq!(
                app.coordinator_tick().unwrap()["action"],
                "continue_rejected"
            );
            fenced();
            if mode == "clean" {
                crate::workflow::execute(&store, &control("failed-continue", "continue")).unwrap();
                store.lock().unwrap().execute_batch("CREATE TRIGGER refuse_continuation BEFORE UPDATE OF status ON attempts
                    WHEN NEW.status='running' BEGIN SELECT RAISE(ABORT,'fixture continuation failure'); END;").unwrap();
                assert_eq!(
                    app.coordinator_tick().unwrap()["action"],
                    "control_rejected"
                );
                fenced();
                store
                    .lock()
                    .unwrap()
                    .execute_batch("DROP TRIGGER refuse_continuation;")
                    .unwrap();
            }
            if mode == "validation" {
                crate::workflow::execute(&store, &control("changed-run-next", "run_next")).unwrap();
                store
                    .lock()
                    .unwrap()
                    .execute("UPDATE attempts SET phase='pending' WHERE id='a'", [])
                    .unwrap();
                assert_eq!(
                    app.coordinator_tick().unwrap()["action"],
                    "control_rejected"
                );
                fenced();
                store
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE attempts SET phase='implementation' WHERE id='a'",
                        [],
                    )
                    .unwrap();
            }
            let action = if mode == "validation" {
                "run_next"
            } else {
                "continue"
            };
            crate::workflow::execute(&store, &control("continue", action)).unwrap();
            fenced();
            assert_eq!(
                app.coordinator_tick().unwrap()["action"],
                if action == "continue" {
                    "continued"
                } else {
                    "one_step_enabled"
                }
            );
            let connection = store.lock().unwrap();
            assert_eq!(
                crate::store::failure_stop_fence(&connection, "a").unwrap(),
                None
            );
            drop(connection);
            assert!(crate::workflow::state(&store)
                .unwrap()
                .active_sessions
                .iter()
                .all(|s| s["failure_stop_fenced"] == false));
            assert_eq!(
                std::fs::read(root.join("s.signals")).unwrap_or_default(),
                if mode == "reserved_only" {
                    vec![]
                } else {
                    b"x".to_vec()
                }
            );
            assert!(!root.join("other.signals").exists());
            drop(app);
            drop(groups);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn graceful_stop_deadline_stays_durable_across_an_explicit_safe_retry() {
        exercise_stop_deadline(false, false, None);
        exercise_stop_deadline(false, true, Some("delivery unconfirmed"));
        exercise_stop_deadline(false, true, None);
    }

    #[test]
    fn graceful_stop_deadline_preserves_end_and_retries_only_the_reviewed_invocation() {
        exercise_stop_deadline(true, false, None);
    }

    fn exercise_cleanup_hold(root: &std::path::Path, seed: &dyn Fn(&Store)) {
        let leader = ProcessGenerationAnchor {
            pid: 2_000_000_006,
            process_group_id: 2_000_000_006,
            native_start_marker: "wrapper".into(),
            boot_identity: system_boot_identity().unwrap(),
        };
        let group = leader.process_group_id;
        let pid = std::process::id();
        let birth = native_start_marker(pid).unwrap();
        for (case, start) in [
            ("live", birth.as_str()),
            ("replaced", "earlier birth"),
            ("mismatched", "earlier birth"),
            ("resumed", "earlier birth"),
        ] {
            let paths = crate::config::InstancePaths::resolve(Some(root.join(case))).unwrap();
            paths.create().unwrap();
            let store = Store::open(&paths.database).unwrap();
            seed(&store);
            let resumed = case == "resumed";
            {
                let db = store.lock().unwrap();
                db.execute(
                    "UPDATE role_generations SET status='launch_reserved' WHERE id='g'",
                    [],
                )
                .unwrap();
                db.execute(
                    "UPDATE sessions SET status='launch_reserved',launch_state='spawning',
                       launch_boot_identity=?1,resume_count=?2 WHERE id='s'",
                    rusqlite::params![leader.boot_identity, i64::from(resumed)],
                )
                .unwrap();
                if resumed {
                    db.execute(
                        "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,prior_transcript_epoch,
                           launch_config_json,capability_key,capability_identity_json,state,created_at,updated_at)
                         VALUES('turn','s',1,'epoch','prior','{}','fixture','{}','spawning',
                           '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                        [],
                    )
                    .unwrap();
                }
            }
            store.record_session_anchor("s", "epoch", &leader).unwrap();
            let failure = SpawnFailure::ProvenNondelivery {
                spent: true,
                target_held: false,
                reason: "wrapper".into(),
                inventory_unavailable: None,
                owned_process_state: OwnedProcessState::Uncertain {
                    root_pid: Some(leader.pid),
                    process_group_id: Some(group),
                    members: Vec::new(),
                },
            };
            assert_eq!(
                store
                    .finish_spawn_failure("s", "g", "epoch", &failure, resumed)
                    .unwrap(),
                (false, false)
            );
            let hold = || {
                store
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT id,process_identity_json FROM recovery_records
                         WHERE session_id='s' AND state='attention_required'",
                        [],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                    )
                    .unwrap()
            };
            let replace_identity = |identity: &str| {
                assert_eq!(
                    store
                        .lock()
                        .unwrap()
                        .execute(
                            "UPDATE recovery_records SET process_identity_json=?1 WHERE session_id='s'",
                            [identity],
                        )
                        .unwrap(),
                    1
                );
            };
            let current = |identity: &str| {
                crate::workflow::nondelivery_recovery_identity_current(
                    &store.lock().unwrap(),
                    "s",
                    identity,
                )
                .unwrap()
            };
            let count = |store: &Store| {
                store
                    .lock()
                    .unwrap()
                    .query_row("SELECT count(*) FROM session_processes", [], |r| {
                        r.get::<_, i64>(0)
                    })
                    .unwrap()
            };
            let observe = |store: &Store, epoch: &str, rows: &[(u32, i32, String)]| {
                crate::recovery::retain_group_members(store, "s", epoch, None, &leader, rows)
            };
            let (record, before) = hold();
            assert!(current(&before));
            let member = (pid, group, start.to_owned());
            let rows = std::slice::from_ref(&member);
            if case == "mismatched" {
                let mut anticipated: serde_json::Value = serde_json::from_str(&before).unwrap();
                anticipated["observed_members"] = serde_json::json!([{
                    "pid":pid,"parent_pid":null,"process_group_id":group,"native_start_marker":start
                }]);
                replace_identity(&anticipated.to_string());
                assert!(observe(&store, "epoch", rows).is_err());
                assert_eq!(count(&store), 0);
                assert!(!current(&hold().1));
                let unrelated = r#"{"provider_spawned":false}"#;
                replace_identity(unrelated);
                assert!(observe(&store, "epoch", rows).unwrap());
                assert_eq!(hold().1, unrelated);
                assert!(!current(unrelated));
                std::fs::remove_dir(&paths.socket_dir).unwrap();
                continue;
            }
            let reused = (leader.pid, group, "reused".to_owned());
            assert!(!observe(&store, "epoch", &[reused, member.clone()]).unwrap());
            assert!(observe(&store, "replaced", rows).is_err());
            let readonly = Store::open_current_readonly(&paths.database).unwrap();
            assert!(!observe(&readonly, "epoch", rows).unwrap());
            drop(readonly);
            store
                .lock()
                .unwrap()
                .execute_batch(
                    "CREATE TEMP TRIGGER skip_member BEFORE INSERT ON session_processes
                     BEGIN SELECT RAISE(IGNORE); END;",
                )
                .unwrap();
            assert!(observe(&store, "epoch", rows).is_err());
            store
                .lock()
                .unwrap()
                .execute_batch("DROP TRIGGER skip_member;")
                .unwrap();
            assert_eq!(count(&store), 0);
            assert_eq!(hold().1, before);

            assert!(observe(&store, "epoch", rows).unwrap());
            let respaced = (pid, group, start.replace(' ', "  "));
            assert!(!observe(&store, "epoch", &[respaced]).unwrap());
            assert_eq!(count(&store), 1);
            let after = hold().1;
            assert!(current(&after));
            assert_eq!(after == before, resumed);
            if resumed {
                std::fs::remove_dir(&paths.socket_dir).unwrap();
                continue;
            }
            assert!(!current(&before));
            let version = store
                .lock()
                .unwrap()
                .query_row("SELECT version FROM tasks WHERE id='t'", [], |r| r.get(0))
                .unwrap();
            drop(store);

            let store = Store::open(&paths.database).unwrap();
            let app = crate::operations::Application::new(
                paths,
                store.clone(),
                std::env::current_exe().unwrap(),
            )
            .unwrap();
            let confirmed =
                app.execute_human_command(&crate::domain::HumanCommand::ResolveRecovery {
                    operation_id: "confirm-cleanup".into(),
                    task_id: "t".into(),
                    attempt_id: "a".into(),
                    recovery_id: record,
                    session_id: Some("s".into()),
                    expected_version: version,
                    decision: "confirm_quiescent".into(),
                    evidence: "wrapper gone".into(),
                });
            if case == "live" {
                assert!(confirmed.is_err());
                let blocked = crate::recovery::verify_session_quiescent(&store, "s").unwrap_err();
                assert!(blocked.to_string().contains("remain live"), "{blocked:#}");
            } else {
                confirmed.unwrap();
                let late = (2_000_000_008, group, "late".to_owned());
                assert!(!observe(&store, "epoch", &[late]).unwrap());
                assert_eq!(count(&store), 1);
            }
            std::fs::remove_dir(&app.paths.socket_dir).unwrap();
        }
    }

    fn exercise_stop_deadline(ending: bool, read_failed: bool, interrupt_error: Option<&str>) {
        let root = std::env::temp_dir().join(format!(
            "agentpane-graceful-stop-deadline-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        use std::os::unix::process::CommandExt;
        struct ProcessGroupCleanup(i32);
        impl Drop for ProcessGroupCleanup {
            fn drop(&mut self) {
                let _ = unsafe { libc::kill(-self.0, libc::SIGKILL) };
            }
        }
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "trap '' INT; while :; do sleep 1; done"]);
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let process_group_id = (0..20)
            .find_map(|_| {
                let group = unsafe { libc::getpgid(pid as libc::pid_t) };
                if group == pid as i32 {
                    Some(group)
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    None
                }
            })
            .expect("fixture child must own an isolated process group");
        let _cleanup = ProcessGroupCleanup(process_group_id);
        let identity = ProcessIdentity {
            pid,
            process_group_id,
            native_start_marker: native_start_marker(pid).unwrap(),
            observed_started_at: "2026-01-01T00:00:00Z".into(),
        };
        let identity_json = serde_json::to_string(&identity).unwrap();
        let anchor = ProcessGenerationAnchor {
            pid,
            process_group_id,
            native_start_marker: identity.native_start_marker.clone(),
            boot_identity: system_boot_identity().unwrap(),
        };
        let requested_at = (Utc::now() - Duration::seconds(GRACEFUL_STOP_SECONDS + 1)).to_rfc3339();
        let seed = |store: &Store| {
            let connection = store.lock().unwrap();
            connection
                .execute_batch(
                    "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                       VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,created_at,updated_at)
                       VALUES('t','p','Task','Task','[]','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                       VALUES('a','t','context','implementation','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                       VALUES('claim','t','a','identity','running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                       VALUES('g','a','implementer','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                       VALUES('s','g','codex','interrupt_requested','{}','fixture','epoch','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
                       VALUES('setting','t','implementer',1,'{}','g','2026-01-01T00:00:00Z');",
                )
                .unwrap();
        };
        seed(&store);
        if !ending && !read_failed {
            exercise_cleanup_hold(&root, &seed);
        }
        {
            let connection = store.lock().unwrap();
            connection
                .execute(
                    "UPDATE sessions SET process_identity_json=?1,interrupt_requested_at=?2,
                            recovery_root_pid=?3,recovery_process_group_id=?4,
                            recovery_anchor_json=?5,launch_boot_identity=?6 WHERE id='s'",
                    rusqlite::params![
                        identity_json,
                        requested_at,
                        pid,
                        process_group_id,
                        serde_json::to_string(&anchor).unwrap(),
                        anchor.boot_identity,
                    ],
                )
                .unwrap();
        }
        assert!(crate::recovery::reconcile_prior_boot(&store)
            .unwrap()
            .is_empty());
        {
            let connection = store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row("SELECT status FROM sessions WHERE id='s'", [], |row| {
                        row.get::<_, String>(0)
                    })
                    .unwrap(),
                "interrupt_requested"
            );
        }
        if ending {
            store
                .record_session_process(
                    "s",
                    "epoch",
                    &identity_json,
                    pid,
                    &identity.native_start_marker,
                    process_group_id,
                    std::process::id(),
                )
                .unwrap();
            let connection = store.lock().unwrap();
            connection.execute_batch(
                "UPDATE tasks SET lifecycle='ending',attention='pause_requested' WHERE id='t';
                 UPDATE sessions SET desired_running=0,launch_state='started' WHERE id='s';
                 INSERT INTO task_ends(task_id,end_id,version,choice,phase,reason,scope_hash,review_key,updated_at)
                 VALUES('t','end',1,'keep','held','Waiting','scope','review','now');"
            ).unwrap();
            assert!(crate::recovery::restart_session_facts(
                &connection,
                &store.compatibility_bundles,
                Some("s"),
            )
            .unwrap()
            .is_empty());
        }
        let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
        if read_failed {
            store.lock().unwrap().execute_batch(
                r#"UPDATE sessions SET launch_state='started',resume_count=2,desired_running=0,
                       native_session_id='retained' WHERE id='s';
                   INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,prior_transcript_epoch,
                       launch_config_json,capability_key,capability_identity_json,state,process_identity_json,created_at,updated_at)
                   VALUES('previous','s',1,'previous-epoch','first-epoch','{}','fixture','{}','proven_nondelivery',NULL,
                          '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                   INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,prior_transcript_epoch,
                       launch_config_json,capability_key,capability_identity_json,state,process_identity_json,created_at,updated_at)
                   SELECT 'current',id,2,transcript_epoch,'first-epoch',launch_config_json,'fixture','{}',
                          'running',process_identity_json,created_at,updated_at FROM sessions WHERE id='s';
                   INSERT INTO restart_candidates(session_id,attempt_id,task_id,source,state,reason,result_json,created_at,updated_at)
                   VALUES('s','a','t','planned_shutdown','resumed','exact native resume is running',
                     '{"last_admission":{"id":"admission","expected_resume_ordinal":2},
                       "last_resume_outcome":{"admission_id":"admission","expected_resume_ordinal":2,
                         "state":"resumed","delivery":"running","invocation_state":"running"},
                       "agentpane_restart_v1":{"version":1,"replacement_failures":1,"capacity_deferrals":0,
                         "next_due_at":null,"admission":null,"batch_history":[],
                         "batch":{"operation_id":"restart","ordinal":1,"members":["s"],"membership":"completed"}}}',
                     '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"#,
            ).unwrap();
            for _ in 0..2 {
                assert!(store
                    .record_terminal_observation(
                        "s",
                        &SessionOwner::RoleGeneration("g".into()),
                        "epoch",
                        &identity_json,
                        &anchor,
                        false,
                        true,
                    )
                    .unwrap());
            }
            if let Some(reason) = interrupt_error {
                store.hold_failed_interrupt("s", "epoch", reason).unwrap();
            }
            assert!(child.try_wait().unwrap().is_none());
            assert!(store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT status='interrupt_requested' AND interrupt_requested_at=?1
                    AND capture_state='failed' AND exit_json IS NULL FROM sessions WHERE id='s'",
                    [&requested_at],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap());
        }
        supervisor.reconcile().unwrap();
        {
            let connection = store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT s.status,s.interrupt_requested_at,
                                json_extract(r.detail_json,'$.automatic_signal'),
                                json_extract(r.detail_json,'$.automatic_force_stop')
                           FROM sessions s
                           JOIN recovery_records r ON r.session_id=s.id
                          WHERE s.id='s' AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, i64>(2)?,
                                row.get::<_, i64>(3)?,
                            ))
                        },
                    )
                    .unwrap(),
                ("recovery_required".into(), requested_at.clone(), 0, 0)
            );
        }
        if ending {
            let projection = crate::workflow::state(&store).unwrap();
            for action in ["retry_graceful_stop", "force_stop_exact_process"] {
                assert!(projection.continuation_actions.iter().any(|a| a.enabled
                    && a.operation == action
                    && a.binding["session_id"] == "s"
                    && a.binding["transcript_epoch"] == "epoch"));
            }
            let reviewed = serde_json::to_value(&identity).unwrap();
            let target = StopTarget::read(&store.lock().unwrap(), "s").unwrap();
            assert!(Supervisor::end_stop_target(
                &store.lock().unwrap(),
                "s",
                "g",
                "replaced",
                &reviewed
            )
            .is_err());
            let mut stale = reviewed.clone();
            stale["native_start_marker"] = "other birth".into();
            assert!(
                Supervisor::end_stop_target(&store.lock().unwrap(), "s", "g", "epoch", &stale)
                    .is_err()
            );
            assert!(child.try_wait().unwrap().is_none());

            let member_pid = 2_000_000_009;
            let recorded = |store: &Store, pid: u32| {
                use rusqlite::OptionalExtension;
                store
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT process_group_id,parent_pid FROM session_processes
                         WHERE session_id='s' AND pid=?1",
                        [pid],
                        |r| Ok((r.get::<_, i32>(0)?, r.get::<_, Option<u32>>(1)?)),
                    )
                    .optional()
                    .unwrap()
            };
            let mut leader_row = process(pid, 1, &identity.native_start_marker);
            leader_row.pgid = process_group_id;
            let mut member = process(member_pid, 1, "stop member");
            member.pgid = process_group_id;
            let mut replaced = leader_row.clone();
            replaced.start = "other birth".into();
            let boot = anchor.boot_identity.as_str();
            assert!(supervisor
                .select_stop_group(&target, None, boot, &[replaced, member.clone()])
                .is_err());
            let rows = [leader_row, member.clone()];
            let mut stale_target = StopTarget::read(&store.lock().unwrap(), "s").unwrap();
            stale_target.epoch = "replaced".into();
            assert!(supervisor
                .select_stop_group(&stale_target, None, boot, &rows)
                .is_err());
            assert!(supervisor
                .select_stop_group(&target, None, "other boot", &rows)
                .is_err());
            assert!(recorded(&store, member_pid).is_none());
            let record_provider = |process_json: &str| {
                store
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE sessions SET process_identity_json=?1 WHERE id='s'",
                        [process_json],
                    )
                    .unwrap();
            };
            let mut provider = identity.clone();
            provider.pid = 2_000_000_011;
            provider.native_start_marker = "provider".into();
            record_provider(&serde_json::to_string(&provider).unwrap());
            let provider_gone = StopTarget::read(&store.lock().unwrap(), "s").unwrap();
            let denied = supervisor
                .select_stop_group(&provider_gone, None, boot, &rows)
                .unwrap_err();
            assert!(denied
                .to_string()
                .contains("generation changed before Stop"));
            record_provider(&identity_json);
            assert!(recorded(&store, member_pid).is_some());
            supervisor
                .select_stop_group(&target, None, boot, &rows)
                .unwrap();
            member.pgid = member_pid as i32;
            supervisor
                .retain_stop_members(&target, None, std::slice::from_ref(&member))
                .unwrap();
            let mut moved_child = process(2_000_000_012, member_pid, "moved child");
            moved_child.pgid = moved_child.pid as i32;
            let mut reused_parent = member.clone();
            reused_parent.start = "later birth".into();
            supervisor
                .select_stop_group(
                    &target,
                    None,
                    boot,
                    &[rows[0].clone(), reused_parent, moved_child.clone()],
                )
                .unwrap();
            assert!(recorded(&store, moved_child.pid).is_none());
            supervisor
                .select_stop_group(
                    &target,
                    None,
                    boot,
                    &[rows[0].clone(), member.clone(), moved_child.clone()],
                )
                .unwrap();
            let reopened = Store::open(&root.join("state.sqlite3")).unwrap();
            assert_eq!(
                recorded(&reopened, member_pid),
                Some((process_group_id, Some(1)))
            );
            assert_eq!(
                recorded(&reopened, moved_child.pid),
                Some((moved_child.pgid, Some(member_pid)))
            );
            let retained = reopened
                .lock()
                .unwrap()
                .prepare(
                    "SELECT pid,native_start_marker,process_group_id FROM session_processes
                     WHERE session_id='s'",
                )
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<(u32, String, i32)>>>()
                .unwrap();
            drop(reopened);
            let absent = |inventory: &[(u32, i32, String)]| {
                crate::recovery::verify_generation_absent_evidence(
                    "session",
                    "s",
                    &retained,
                    Some(process_group_id),
                    Some(&anchor),
                    Some(anchor.boot_identity.as_str()),
                    &anchor.boot_identity,
                    inventory,
                )
            };
            assert!(absent(&[(member_pid, member.pgid, member.start)]).is_err());
            assert!(absent(&[(member_pid, member.pgid, "later birth".into())]).is_ok());
            assert!(absent(&[(moved_child.pid, moved_child.pgid, moved_child.start)]).is_err());
            assert!(absent(&[(moved_child.pid, moved_child.pgid, "later birth".into())]).is_ok());
            assert!(absent(&[]).is_ok());

            let end_pid = member_pid + 1;
            crate::workflow::end::retain_task_members_for_tests(
                &store,
                "t",
                &[(end_pid, process_group_id, "end member".into())],
            )
            .unwrap();
            assert_eq!(recorded(&store, end_pid), Some((process_group_id, None)));

            supervisor.deliver_recovery_stop(&target, false).unwrap();
            assert_eq!(store.lock().unwrap().query_row(
                "SELECT t.lifecycle||':'||t.version||':'||c.state FROM tasks t JOIN claims c ON c.task_id=t.id WHERE t.id='t'",
                [], |row|row.get::<_,String>(0)).unwrap(), "ending:1:running");
            supervisor.deliver_recovery_stop(&target, true).unwrap();
            child.wait().unwrap();
            supervisor.reconcile().unwrap();
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT count(*) FROM claims c JOIN task_ends e ON e.task_id=c.task_id
                 WHERE c.state='running' AND e.phase='held'
                   AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=c.attempt_id)",
                        [],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                1
            );
            drop(supervisor);
            drop(store);
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
        if read_failed {
            assert!(child.try_wait().unwrap().is_none());
            assert!(crate::recovery::verify_session_quiescent(&store, "s").is_err());
            assert!(store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT json_extract(detail_json,'$.exact_process_live')
                    AND EXISTS(SELECT 1 FROM occupied_claims WHERE id='claim')
                 FROM recovery_records WHERE session_id='s'
                   AND json_extract(detail_json,'$.kind')='graceful_stop_deadline'",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap());
        }
        let mut target = StopTarget::read(&store.lock().unwrap(), "s").unwrap();
        target.require_recovery(&store.lock().unwrap()).unwrap();
        supervisor.reserve_interrupt(&mut target).unwrap();
        supervisor.deliver_recovery_stop(&target, false).unwrap();
        {
            let connection = store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT interrupt_requested_at FROM sessions WHERE id='s'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap(),
                requested_at
            );
        }
        supervisor.deliver_recovery_stop(&target, true).unwrap();
        child.wait().unwrap();
        supervisor.reconcile().unwrap();
        let store = if read_failed {
            let connection = store.lock().unwrap();
            assert!(connection.query_row(
                "SELECT status='recovery_required' AND interrupt_requested_at=?1 AND exit_json IS NULL
                   AND EXISTS(SELECT 1 FROM occupied_claims WHERE id='claim')
                   AND (SELECT count(*) FROM recovery_records WHERE session_id='s'
                        AND state='attention_required' AND json_extract(detail_json,'$.kind')='graceful_stop_deadline')=1
                   AND (SELECT count(*) FROM recovery_records WHERE session_id='s'
                        AND state='attention_required' AND json_extract(detail_json,'$.kind')='terminal_unresolved')=1
                   AND (SELECT count(*) FROM audit_events WHERE event_code='session.terminal.unresolved')=1
                   AND (SELECT count(*) FROM audit_events WHERE event_code='session.graceful_stop.deadline_elapsed')=1
                 FROM sessions WHERE id='s'", [&requested_at], |r| r.get::<_, bool>(0),
            ).unwrap());
            let (recovery_id, version) = connection
                .query_row(
                    "SELECT r.id,t.version FROM recovery_records r JOIN attempts a ON a.id=r.attempt_id
                     JOIN tasks t ON t.id=a.task_id WHERE r.session_id='s'
                       AND json_extract(r.detail_json,'$.kind')='terminal_unresolved'",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )
                .unwrap();
            drop(connection);
            drop(supervisor);
            drop(store);
            let store = Store::open(&root.join("state.sqlite3")).unwrap();
            let paths = crate::config::InstancePaths::resolve(Some(root.clone())).unwrap();
            paths.create().unwrap();
            let app = crate::operations::Application::new(
                paths,
                store.clone(),
                std::env::current_exe().unwrap(),
            )
            .unwrap();
            let command = crate::domain::HumanCommand::ResolveRecovery {
                operation_id: "confirm-terminal".into(),
                task_id: "t".into(),
                attempt_id: "a".into(),
                recovery_id: recovery_id.clone(),
                session_id: Some("s".into()),
                expected_version: version,
                decision: "confirm_quiescent".into(),
                evidence: "Check the recorded terminal after restart".into(),
            };
            let error = app.execute_human_command(&command).unwrap_err();
            assert!(
                format!("{error:#}").contains("Terminal output may still be open"),
                "{error:#}"
            );
            let (platform, _) = anchor.boot_identity.rsplit_once(':').unwrap();
            let prior_boot = format!("{platform}:{}", uuid::Uuid::new_v4());
            for sql in [
                "UPDATE sessions SET launch_boot_identity=?1,
                 recovery_anchor_json=json_set(recovery_anchor_json,'$.boot_identity',?1) WHERE id='s'",
                "UPDATE audit_events SET detail_json=json_set(detail_json,'$.boot_identity',?1)
                 WHERE entity_id='s' AND event_code='session.terminal.unresolved'",
                "UPDATE recovery_records SET detail_json=json_set(detail_json,'$.boot_identity',?1)
                 WHERE session_id='s' AND json_extract(detail_json,'$.kind')='terminal_unresolved'",
            ] {
                assert_eq!(store.lock().unwrap().execute(sql, [&prior_boot]).unwrap(), 1);
            }
            let set_ordinal = |ordinal: i64| {
                store
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE restart_candidates SET result_json=json_set(result_json,
                     '$.last_resume_outcome.expected_resume_ordinal',?1) WHERE session_id='s'",
                        [ordinal],
                    )
                    .unwrap()
            };
            let (expected_error, expected_state) = if interrupt_error.is_some() {
                (
                    "completed restart is missing its session evidence",
                    "delivery_unknown",
                )
            } else {
                assert_eq!(set_ordinal(1), 1);
                ("completed restart does not match", "running")
            };
            let error = app.execute_human_command(&command).unwrap_err();
            assert!(
                format!("{error:#}").contains(expected_error),
                "expected {expected_error:?}, got {error:#}"
            );
            assert!(store.lock().unwrap().query_row(
                "SELECT i.state=?1 AND i.error IS ?2 AND s.status='recovery_required'
                   AND s.interrupt_requested_at=?3 AND s.capture_state='failed' AND s.exit_json IS NULL
                   AND (SELECT count(*) FROM recovery_records WHERE state='attention_required')=2
                   AND EXISTS(SELECT 1 FROM recovery_records WHERE id=?5 AND state='attention_required')
                   AND EXISTS(SELECT 1 FROM recovery_records WHERE session_id=s.id
                     AND json_extract(detail_json,'$.kind')='graceful_stop_deadline'
                     AND json_extract(detail_json,'$.interrupt_requested_at')=?3 AND state='attention_required')
                   AND EXISTS(SELECT 1 FROM occupied_claims WHERE id='claim')
                   AND (SELECT version FROM tasks WHERE id='t')=?4
                   AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id='confirm-terminal')
                 FROM resume_invocations i JOIN sessions s ON s.id=i.session_id WHERE i.id='current'",
                rusqlite::params![expected_state, interrupt_error, requested_at, version, recovery_id],
                |r| r.get::<_, bool>(0),
            ).unwrap());
            if interrupt_error.is_some() {
                std::fs::remove_dir(&app.paths.socket_dir).unwrap();
                drop(app);
                drop(store);
                std::fs::remove_dir_all(root).unwrap();
                return;
            }
            assert_eq!(set_ordinal(2), 1);
            // Public confirmation needs its own transaction before we model the
            // later Stop. Carry the exact producer bytes into each rollback case.
            let confirmed_refusal = |epoch: &str| {
                let mut paths = app.paths.clone();
                paths.database = root.join(format!("{epoch}.sqlite3"));
                let history = Store::open(&paths.database).unwrap();
                seed(&history);
                let wrapper = (epoch == "wrapper-epoch").then_some(ProcessGenerationAnchor {
                    pid: 46,
                    process_group_id: 46,
                    native_start_marker: "wrapper".into(),
                    boot_identity: prior_boot.clone(),
                });
                let anchor = wrapper.as_ref().map(|a| serde_json::to_string(a).unwrap());
                {
                    let mut db = history.lock().unwrap();
                    let tx = db.transaction().unwrap();
                    tx.execute_batch(
                        "UPDATE role_generations SET status='launch_reserved' WHERE id='g';",
                    )
                    .unwrap();
                    tx.execute(
                        r#"UPDATE sessions SET status='launch_reserved',launch_state='reserved',resume_count=3,
                           transcript_epoch=?1,native_session_id='retained',capability_key='fixture',
                           capability_identity_json='{}',capture_state='complete',recovery_process_group_id=41,
                           process_identity_json='{"pid":42,"process_group_id":41,"native_start_marker":"prior","observed_started_at":"2026-01-01T00:00:00Z"}'
                           WHERE id='s'"#, [epoch],
                    ).unwrap();
                    tx.execute_batch(
                        r#"INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,
                             prior_transcript_epoch,prior_exit_json,prior_recovery_process_group_id,
                             launch_config_json,capability_key,capability_identity_json,state,created_at,updated_at)
                           SELECT 'ordinary',id,3,transcript_epoch,'restart-epoch','{"process_group_quiescent":true}',41,
                             '{}','fixture','{}','reserved',created_at,updated_at FROM sessions WHERE id='s';"#,
                    ).unwrap();
                    crate::store::PriorCapture::spend(&tx, "s", epoch, &prior_boot).unwrap();
                    tx.execute(
                        "UPDATE sessions SET launch_state='spawning',launch_boot_identity=?1,
                           recovery_anchor_json=?2,recovery_process_group_id=NULL,process_identity_json=NULL WHERE id='s'",
                        rusqlite::params![prior_boot, anchor],
                    ).unwrap();
                    tx.commit().unwrap();
                }
                let failure = SpawnFailure::ProvenNondelivery {
                    spent: true,
                    target_held: false,
                    reason: "wrapper".into(),
                    inventory_unavailable: None,
                    owned_process_state: OwnedProcessState::Uncertain {
                        root_pid: wrapper.as_ref().map(|a| a.pid),
                        process_group_id: wrapper.as_ref().map(|a| a.process_group_id),
                        members: Vec::new(),
                    },
                };
                assert_eq!(
                    history
                        .finish_spawn_failure("s", "g", epoch, &failure, true)
                        .unwrap(),
                    (false, false)
                );
                let (record, version) = history.lock().unwrap().query_row(
                    "SELECT id,(SELECT version FROM tasks WHERE id='t') FROM recovery_records WHERE session_id='s'",
                    [], |r| Ok((r.get(0)?, r.get(1)?)),
                ).unwrap();
                let recovery = crate::operations::Application::new(
                    paths,
                    history.clone(),
                    std::env::current_exe().unwrap(),
                )
                .unwrap();
                recovery
                    .execute_human_command(&crate::domain::HumanCommand::ResolveRecovery {
                        operation_id: "confirm-wrapper".into(),
                        task_id: "t".into(),
                        attempt_id: "a".into(),
                        recovery_id: record,
                        session_id: Some("s".into()),
                        expected_version: version,
                        decision: "confirm_quiescent".into(),
                        evidence: "wrapper gone".into(),
                    })
                    .unwrap();
                let db = history.lock().unwrap();
                db.query_row(
                    "SELECT i.prior_exit_json,i.process_identity_json,r.detail_json,s.exit_json,
                            s.recovery_root_pid,s.recovery_anchor_json
                     FROM sessions s JOIN resume_invocations i ON i.session_id=s.id
                     JOIN recovery_records r ON r.session_id=s.id AND r.process_identity_json=i.process_identity_json
                     WHERE r.state='resolved_quiescent' AND json_type(s.exit_json,'$.verification.admission_proof')='null'
                       AND json_type(r.detail_json,'$.verification.admission_proof') IS NULL
                       AND json_type(r.detail_json,'$.verification.ownership_proof')='text'",
                    [], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?, r.get::<_, Option<i64>>(4)?, r.get::<_, Option<String>>(5)?)),
                ).unwrap()
            };
            // Roll back each later turn so public confirmation still covers the restart itself.
            for (stopped, prior) in [
                (3, "restart-epoch"),
                (4, "ordinary-epoch"),
                (5, "ordinary-epoch"),
                (4, "wrapper-epoch"),
                (4, "childless-epoch"),
            ] {
                let refusal = matches!(prior, "wrapper-epoch" | "childless-epoch")
                    .then(|| confirmed_refusal(prior));
                let mut db = store.lock().unwrap();
                let mut tx = db.transaction().unwrap();
                tx.execute(
                    r#"UPDATE sessions SET status='exited',resume_count=?1,exit_json='{"process_group_quiescent":true}' WHERE id='s'"#,
                    [stopped],
                ).unwrap();
                tx.execute(
                    r#"UPDATE resume_invocations SET resume_ordinal=?1,prior_recovery_process_group_id=CASE WHEN ?1=3 THEN 41 ELSE 44 END,
                         prior_exit_json='{"process_group_quiescent":true}' WHERE id='current'"#,
                    [stopped],
                ).unwrap();
                tx.execute_batch(
                    r#"UPDATE role_generations SET status='exited' WHERE id='g';
                       UPDATE recovery_records SET state='resolved_quiescent'
                         WHERE session_id='s' AND json_extract(detail_json,'$.kind')='terminal_unresolved';
                       INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,prior_transcript_epoch,
                         launch_config_json,capability_key,capability_identity_json,state,process_identity_json,created_at,updated_at)
                       VALUES('restart','s',2,'restart-epoch','first-epoch','{}','fixture','{}','exited',
                         '{"pid":42,"process_group_id":41,"native_start_marker":"prior","observed_started_at":"2026-01-01T00:00:00Z"}',
                         '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"#,
                ).unwrap();
                tx.execute(
                    r#"INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,
                         prior_transcript_epoch,prior_exit_json,prior_recovery_process_group_id,
                         launch_config_json,capability_key,capability_identity_json,state,error,process_identity_json,created_at,updated_at)
                       SELECT 'ordinary','s',3,'ordinary-epoch','restart-epoch',prior_exit_json,41,
                         '{}','fixture','{}','exited',NULL,
                         '{"pid":45,"process_group_id":44,"native_start_marker":"ordinary","observed_started_at":"2026-01-01T00:00:01Z"}',
                         created_at,updated_at FROM resume_invocations WHERE id='current' AND ?1>=4
                       UNION ALL
                       SELECT 'refused','s',4,'refused-epoch','ordinary-epoch',prior_exit_json,44,
                         '{}','fixture','{}','proven_nondelivery','preflight',NULL,created_at,updated_at
                         FROM resume_invocations WHERE id='current' AND ?1=5"#,
                    [stopped],
                ).unwrap();
                let now = Utc::now().to_rfc3339();
                Store::finish_current_resume(&tx, "s", &now).unwrap();
                let settle = |tx: &mut rusqlite::Transaction<'_>| {
                    Store::settle_confirmed_terminal_stop(tx, "s", &recovery_id, &now)
                };
                let error = settle(&mut tx).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("completed restart does not match"),
                    "{error:#}"
                );
                tx.execute(
                    "UPDATE resume_invocations SET prior_transcript_epoch=?1 WHERE id='current'",
                    [prior],
                )
                .unwrap();
                if let Some((capture, process, detail, exit, leader, wrapper)) = refusal {
                    tx.execute(
                        "UPDATE resume_invocations SET state='proven_nondelivery_cleanup_unknown',error='wrapper',
                           transcript_epoch=?1,prior_exit_json=?2,process_identity_json=?3 WHERE id='ordinary'",
                        rusqlite::params![prior, capture, process],
                    ).unwrap();
                    tx.execute(
                        "UPDATE resume_invocations SET prior_exit_json=?1,prior_launch_boot_identity=?2,
                           prior_recovery_root_pid=?3,prior_recovery_process_group_id=?3,prior_recovery_anchor_json=?4
                         WHERE id='current'",
                        rusqlite::params![exit, prior_boot, leader, wrapper],
                    ).unwrap();
                    let error = settle(&mut tx).unwrap_err();
                    assert!(
                        error
                            .to_string()
                            .contains("Missing resolved resume refusal"),
                        "{error:#}"
                    );
                    tx.execute(
                        "INSERT INTO recovery_records(id,attempt_id,session_id,state,process_identity_json,
                           detail_json,created_at,updated_at,resolved_at)
                         VALUES('wrapper-hold','a','s','resolved_quiescent',?1,?2,?3,?3,?3)",
                        rusqlite::params![process, detail, now],
                    ).unwrap();
                    tx.execute(
                        "UPDATE resume_invocations SET prior_exit_json=json_remove(prior_exit_json,
                           '$.verification.admission_proof') WHERE id='current'",
                        [],
                    )
                    .unwrap();
                    assert!(settle(&mut tx).is_err());
                    tx.execute(
                        "UPDATE resume_invocations SET prior_exit_json=json_set(?1,
                           '$.verification.ownership_proof','changed') WHERE id='current'",
                        [&exit],
                    )
                    .unwrap();
                    assert!(settle(&mut tx).is_err());
                    tx.execute(
                        "UPDATE resume_invocations SET prior_exit_json=?1 WHERE id='current'",
                        [exit],
                    )
                    .unwrap();
                }
                if stopped == 5 {
                    tx.execute(
                        "UPDATE resume_invocations SET prior_exit_json=prior_exit_json||' ' WHERE id='refused'",
                        [],
                    ).unwrap();
                    assert!(settle(&mut tx).is_err());
                    tx.execute(
                        "UPDATE resume_invocations SET prior_exit_json=rtrim(prior_exit_json) WHERE id='refused'",
                        [],
                    ).unwrap();
                }
                assert!(settle(&mut tx).unwrap());
                assert!(tx.query_row(
                    "SELECT state='parked' AND json_extract(result_json,'$.last_resume_outcome.expected_resume_ordinal')=2
                       AND json_extract(result_json,'$.fresh_dispatch_requires_explicit_continue')=1
                       AND EXISTS(SELECT 1 FROM recovery_records WHERE state='resolved_graceful_stop_quiescent'
                         AND json_extract(detail_json,'$.next_disposition')='fresh_dispatch_hold_available')
                       AND EXISTS(SELECT 1 FROM resume_invocations WHERE id='restart' AND state='exited' AND updated_at=created_at)
                       AND (?1!=5 OR EXISTS(SELECT 1 FROM resume_invocations WHERE id='refused'
                         AND state='proven_nondelivery' AND error='preflight' AND updated_at=created_at))
                       AND EXISTS(SELECT 1 FROM resume_invocations WHERE id='current' AND resume_ordinal=?1 AND state='exited')
                     FROM restart_candidates WHERE session_id='s'", [stopped], |r| r.get::<_, bool>(0),
                ).unwrap());
                tx.rollback().unwrap();
            }
            let confirmed = app.execute_human_command(&command).unwrap();
            assert_eq!(confirmed.version, Some(version + 1));
            assert_eq!(confirmed.state, "recovery_quiescence_confirmed");
            assert_eq!(
                serde_json::to_value(app.execute_human_command(&command).unwrap()).unwrap(),
                serde_json::to_value(confirmed).unwrap()
            );
            assert!(store.lock().unwrap().query_row(
                "SELECT t.version=?1 AND s.capture_state='failed'
                   AND json_extract(s.exit_json,'$.app_stop_requested')=1
                   AND json_extract(s.exit_json,'$.verification.verification.source')='operating_system_boot_changed'
                   AND (SELECT count(*) FROM sessions)=1
                   AND (SELECT count(*) FROM operation_receipts WHERE operation_id='confirm-terminal')=1
                   AND EXISTS(SELECT 1 FROM resume_invocations WHERE id='current' AND state='exited'
                     AND transcript_epoch=s.transcript_epoch AND process_identity_json=s.process_identity_json)
                   AND EXISTS(SELECT 1 FROM resume_invocations WHERE id='previous'
                     AND state='proven_nondelivery' AND updated_at=created_at)
                   AND EXISTS(SELECT 1 FROM restart_candidates WHERE session_id=s.id AND state='parked'
                     AND json_extract(result_json,'$.agentpane_restart_v1.batch.membership')='completed'
                     AND json_extract(result_json,'$.agentpane_restart_v1.replacement_failures')=1
                     AND json_extract(result_json,'$.last_resume_outcome.delivery')='running'
                     AND json_extract(result_json,'$.fresh_dispatch_requires_explicit_continue')=1
                     AND json_extract(result_json,'$.automatic_resume')=0
                     AND json_extract(result_json,'$.fresh_dispatch_started')=0)
                   AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE state='attention_required')
                   AND NOT EXISTS(SELECT 1 FROM audit_events WHERE event_code='session.terminal.closed')
                   AND (SELECT count(*) FROM audit_events WHERE event_code='session.graceful_stop.recovery_quiescent')=1
                 FROM tasks t JOIN sessions s ON s.id='s' WHERE t.id='t'",
                [version + 1], |r| r.get::<_, bool>(0),
            ).unwrap());
            std::fs::remove_dir(&app.paths.socket_dir).unwrap();
            store
        } else {
            store
        };
        let connection = store.lock().unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT s.status,s.interrupt_requested_at,
                            json_extract(r.detail_json,'$.interrupt_requested_at'),
                            (SELECT COUNT(*) FROM recovery_records pending
                              WHERE pending.session_id=s.id AND pending.state='attention_required'
                                AND json_extract(pending.detail_json,'$.kind')='graceful_stop_deadline'),
                            r.state,json_extract(r.detail_json,'$.next_disposition'),
                            claim.state,a.status,t.attention,
                            json_extract(rc.result_json,'$.native_resume_forbidden')
                       FROM sessions s
                       JOIN role_generations g ON g.id=s.role_generation_id
                       JOIN attempts a ON a.id=g.attempt_id
                       JOIN tasks t ON t.id=a.task_id
                       JOIN claims claim ON claim.attempt_id=a.id
                       JOIN recovery_records r ON r.session_id=s.id
                       JOIN restart_candidates rc ON rc.session_id=s.id
                      WHERE s.id='s' AND json_extract(r.detail_json,'$.kind')='graceful_stop_deadline'",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, i64>(3)?,
                            row.get::<_, String>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, String>(6)?,
                            row.get::<_, String>(7)?,
                            row.get::<_, String>(8)?,
                            row.get::<_, i64>(9)?,
                        ))
                    },
                )
                .unwrap(),
            (
                "exited".into(),
                None,
                requested_at.clone(),
                0,
                "resolved_graceful_stop_quiescent".into(),
                "fresh_dispatch_hold_available".into(),
                "running".into(),
                "restart_parked".into(),
                "restart_parked".into(),
                1,
            )
        );
        drop(connection);
        let projection = crate::workflow::state(&store).unwrap();
        let continuation = projection
            .continuation_actions
            .iter()
            .find(|action| action.operation == "continue" && action.binding["session_id"] == "s")
            .unwrap();
        assert!(matches!(
            continuation.kind,
            crate::domain::ContinuationActionKind::ContinueFreshDispatch
        ));
        assert!(projection.continuation_actions.iter().all(|action| {
            action.binding["session_id"] != "s"
                || !matches!(
                    action.operation.as_str(),
                    "retry_graceful_stop"
                        | "force_stop_exact_process"
                        | "restart_resume"
                        | "role_resume"
                )
        }));
        if read_failed {
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
        let version: i64 = store
            .lock()
            .unwrap()
            .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            crate::workflow::execute(
                &store,
                &crate::domain::HumanCommand::Control {
                    operation_id: "graceful-stop-next-current-control".into(),
                    task_id: "t".into(),
                    expected_version: version,
                    action: "continue".into(),
                    payload: serde_json::json!({}),
                },
            )
            .unwrap()
            .state,
            "control_requested"
        );
        let continue_paths =
            crate::config::InstancePaths::resolve(Some(root.join("graceful-stop-continue")))
                .unwrap();
        continue_paths.create().unwrap();
        let continue_app = crate::operations::Application::new(
            continue_paths,
            store.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        let continue_state = |control_id: &str| {
            let connection = store.lock().unwrap();
            connection
                .query_row(
                    "SELECT rc.state,t.attention,a.status,c.state,claim.state
                       FROM restart_candidates rc
                       JOIN attempts a ON a.id=rc.attempt_id
                       JOIN tasks t ON t.id=a.task_id
                       JOIN claims claim ON claim.attempt_id=a.id
                       JOIN controls c ON c.attempt_id=a.id AND c.requested_operation_id=?1
                      WHERE rc.session_id='s'",
                    [control_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                        ))
                    },
                )
                .unwrap()
        };
        {
            let connection = store.lock().unwrap();
            connection
                .execute_batch(
                    "CREATE TRIGGER graceful_stop_continue_ownership_boundary
                     AFTER UPDATE OF state ON restart_candidates
                     WHEN NEW.session_id='s' AND NEW.state='released_fresh_dispatch'
                     BEGIN
                       UPDATE claims SET state='unknown' WHERE id='claim';
                     END;",
                )
                .unwrap();
        }
        let parked_continue = continue_state("graceful-stop-next-current-control");
        let rejected_continue = continue_app.coordinator_tick().unwrap();
        assert_eq!(rejected_continue["action"], "control_rejected");
        assert_eq!(
            continue_state("graceful-stop-next-current-control"),
            (
                parked_continue.0,
                parked_continue.1,
                parked_continue.2,
                "rejected".into(),
                parked_continue.4,
            )
        );
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER graceful_stop_continue_ownership_boundary;")
            .unwrap();
        let version: i64 = store
            .lock()
            .unwrap()
            .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            crate::workflow::execute(
                &store,
                &crate::domain::HumanCommand::Control {
                    operation_id: "graceful-stop-atomic-continue".into(),
                    task_id: "t".into(),
                    expected_version: version,
                    action: "continue".into(),
                    payload: serde_json::json!({}),
                },
            )
            .unwrap()
            .state,
            "control_requested"
        );
        let continued = continue_app.coordinator_tick().unwrap();
        assert_eq!(continued["action"], "continued");
        assert_eq!(
            continue_state("graceful-stop-atomic-continue"),
            (
                "released_fresh_dispatch".into(),
                "none".into(),
                "running".into(),
                "finished".into(),
                "running".into(),
            )
        );
        let manager_store = Store::open(&root.join("manager-stop-switch.sqlite3")).unwrap();
        let manager_process = serde_json::json!({
            "pid": 101,
            "process_group_id": 101,
            "native_start_marker": "manager-stop",
            "observed_started_at": "2026-01-01T00:00:00Z",
        })
        .to_string();
        {
            let connection = manager_store.lock().unwrap();
            connection
                .execute_batch(
                    "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                       VALUES('manager-project','Manager project','/tmp/manager-project','manager-identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
                       VALUES('manager-task','manager-project','Manager stop','Manager stop','[]','in_progress','needs_recovery','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                       VALUES('manager-attempt','manager-task','context','implementation','base',1,'needs_recovery','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                       VALUES('manager-claim','manager-task','manager-attempt','manager-identity','unknown','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                       VALUES('manager-generation','manager-attempt','manager','codex',1,1,'recovery_required','manager-authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
                             ('live-implementer-generation','manager-attempt','implementer','codex',1,1,'running','implementer-authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,native_session_id,transcript_epoch,created_at,updated_at)
                       VALUES('manager-session','manager-generation','codex','recovery_required','{}','fixture','manager-native','manager-stop-epoch','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z'),
                             ('live-implementer-session','live-implementer-generation','codex','running','{}','fixture','live-native','live-epoch','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
                       VALUES('manager-setting','manager-task','manager',1,'{}','manager-generation','2026-01-01T00:00:00Z'),
                             ('live-implementer-setting','manager-task','implementer',1,'{}','live-implementer-generation','2026-01-01T00:00:00Z');
                     INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                       VALUES('manager-stop-control','manager-attempt','manager_stop','held',1,'{\"manager_session_id\":\"manager-session\",\"quiescent\":false}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                     INSERT INTO capabilities(id,provider,executable_version,role,mode,config_hash,status,evidence_reference,gaps_json,checked_at,proof_json)
                       VALUES('manager-capability','codex','fixture','manager','interactive_pty','manager-capability-key','supported','fixture','[]','2026-01-01T00:00:00Z','{\"fixture\":true}');",
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE sessions SET process_identity_json=?1,capability_key='manager-capability-key'
                     WHERE id='manager-session'",
                    rusqlite::params![manager_process],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO recovery_records(id,session_id,attempt_id,state,process_identity_json,detail_json,created_at,updated_at)
                     VALUES('manager-stop-recovery','manager-session','manager-attempt','attention_required',?1,
                       '{\"kind\":\"graceful_stop_deadline\",\"role_generation_id\":\"manager-generation\",\"transcript_epoch\":\"manager-stop-epoch\"}',
                       '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                    rusqlite::params![manager_process],
                )
                .unwrap();
        }
        assert!(manager_store
            .update_session_exit(
                "manager-session",
                "manager-stop-epoch",
                &manager_process,
                &serde_json::json!({"process_group_quiescent": true}).to_string(),
            )
            .unwrap());
        {
            let connection = manager_store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT t.attention,a.status,c.state,claim.state,
                                json_extract(c.payload_json,'$.native_resume_forbidden'),
                                json_extract(c.payload_json,'$.resume_fence_generation_id'),
                                (SELECT COUNT(*) FROM restart_candidates WHERE attempt_id=a.id),
                                r.state
                         FROM tasks t JOIN attempts a ON a.task_id=t.id
                         JOIN claims claim ON claim.attempt_id=a.id
                         JOIN controls c ON c.attempt_id=a.id
                         JOIN recovery_records r ON r.id='manager-stop-recovery'
                         WHERE a.id='manager-attempt' AND c.id='manager-stop-control'",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, i64>(4)?,
                                row.get::<_, String>(5)?,
                                row.get::<_, i64>(6)?,
                                row.get::<_, String>(7)?,
                            ))
                        },
                    )
                    .unwrap(),
                (
                    "none".into(),
                    "running".into(),
                    "held".into(),
                    "running".into(),
                    1,
                    "manager-generation".into(),
                    0,
                    "resolved_graceful_stop_quiescent".into(),
                )
            );
            assert_eq!(
                connection
                    .query_row(
                        "SELECT status FROM sessions WHERE id='live-implementer-session'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .unwrap(),
                "running"
            );
        }
        {
            let connection = manager_store.lock().unwrap();
            connection
                .execute(
                    "UPDATE controls
                     SET payload_json=json_remove(payload_json,
                       '$.native_resume_forbidden','$.resume_fence_generation_id')
                     WHERE id='manager-stop-control'",
                    [],
                )
                .unwrap();
        }
        let stale_launch = crate::domain::LaunchConfig {
            provider: crate::domain::Provider::Codex,
            role: crate::domain::RoleKind::Manager,
            executable: std::path::PathBuf::from("/fixture/not-used-before-fence"),
            executable_version: "fixture".into(),
            model: "fixture".into(),
            effort: "fixture".into(),
            cwd: root.clone(),
            argv: Vec::new(),
            environment_keys: Vec::new(),
            permission_policy: "fixture".into(),
            security_policy: serde_json::json!({}),
            hook_revision: "fixture".into(),
            capability_status: crate::domain::CapabilityStatus::Unverified,
            compatibility: None,
        };
        let manager_projection = crate::workflow::state(&manager_store).unwrap();
        assert!(manager_projection
            .continuation_actions
            .iter()
            .all(|action| {
                action.binding["session_id"] != "manager-session"
                    || !matches!(action.operation.as_str(), "role_resume" | "restart_resume")
            }));
        assert!(manager_store
            .reserve_role_resume(
                "manager-session",
                "manager-stale-resume",
                &stale_launch,
                "manager-stale-token",
            )
            .unwrap_err()
            .to_string()
            .contains("settled manager-stop intent"));
        let manager_version: i64 = manager_store
            .lock()
            .unwrap()
            .query_row(
                "SELECT version FROM tasks WHERE id='manager-task'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            crate::workflow::execute(
                &manager_store,
                &crate::domain::HumanCommand::Control {
                    operation_id: "manager-stop-continue".into(),
                    task_id: "manager-task".into(),
                    expected_version: manager_version,
                    action: "continue_manager".into(),
                    payload: serde_json::json!({}),
                },
            )
            .unwrap()
            .state,
            "manager_stop_released"
        );
        {
            let connection = manager_store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT t.attention,a.status,claim.state,c.state,
                                (SELECT COUNT(*) FROM restart_candidates WHERE attempt_id=a.id),r.state
                         FROM tasks t JOIN attempts a ON a.task_id=t.id
                         JOIN claims claim ON claim.attempt_id=a.id
                         JOIN controls c ON c.id='manager-stop-control'
                         JOIN recovery_records r ON r.id='manager-stop-recovery'
                         WHERE a.id='manager-attempt'",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, i64>(4)?,
                                row.get::<_, String>(5)?,
                            ))
                        },
                    )
                    .unwrap(),
                (
                    "none".into(),
                    "running".into(),
                    "running".into(),
                    "cancelled".into(),
                    0,
                    "resolved_graceful_stop_quiescent".into(),
                )
            );
        }

        let switch_process = serde_json::json!({
            "pid": 102,
            "process_group_id": 102,
            "native_start_marker": "switch-stop",
            "observed_started_at": "2026-01-01T00:01:00Z",
        })
        .to_string();
        {
            let connection = manager_store.lock().unwrap();
            connection
                .execute_batch(
                    "UPDATE tasks SET attention='needs_recovery' WHERE id='manager-task';
                     UPDATE attempts SET status='needs_recovery' WHERE id='manager-attempt';
                     UPDATE claims SET state='unknown' WHERE id='manager-claim';
                     UPDATE role_generations SET status='stopping' WHERE id='manager-generation';
                     INSERT INTO switch_intents(id,attempt_id,role,old_generation_id,requested_settings_revision,handoff_json,state,created_at,updated_at)
                       VALUES('recovered-switch','manager-attempt','manager','manager-generation',2,'{}','stopping_old','2026-01-01T00:01:00Z','2026-01-01T00:01:00Z');
                     INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                       VALUES('recovered-switch-control','manager-attempt','manager_change','switching',2,'{\"old_generation_id\":\"manager-generation\"}','2026-01-01T00:01:00Z','2026-01-01T00:01:00Z');",
                )
                .unwrap();
            connection
                .execute(
                    "UPDATE sessions SET status='recovery_required',transcript_epoch='switch-stop-epoch',
                         process_identity_json=?1,exit_json=NULL WHERE id='manager-session'",
                    rusqlite::params![switch_process],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO recovery_records(id,session_id,attempt_id,state,process_identity_json,detail_json,created_at,updated_at)
                     VALUES('switch-stop-recovery','manager-session','manager-attempt','attention_required',?1,
                       '{\"kind\":\"graceful_stop_deadline\",\"role_generation_id\":\"manager-generation\",\"transcript_epoch\":\"switch-stop-epoch\"}',
                       '2026-01-01T00:01:00Z','2026-01-01T00:01:00Z')",
                    rusqlite::params![switch_process],
                )
                .unwrap();
        }
        assert!(manager_store
            .update_session_exit(
                "manager-session",
                "switch-stop-epoch",
                &switch_process,
                &serde_json::json!({"process_group_quiescent": true}).to_string(),
            )
            .unwrap());
        {
            let connection = manager_store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT t.attention,a.status,claim.state,switch.state,control.state,
                                json_extract(switch.handoff_json,'$.native_resume_forbidden'),
                                json_extract(control.payload_json,'$.resume_fence_generation_id'),
                                (SELECT COUNT(*) FROM restart_candidates WHERE attempt_id=a.id),recovery.state
                         FROM tasks t JOIN attempts a ON a.task_id=t.id
                         JOIN claims claim ON claim.attempt_id=a.id
                         JOIN switch_intents switch ON switch.id='recovered-switch'
                         JOIN controls control ON control.id='recovered-switch-control'
                         JOIN recovery_records recovery ON recovery.id='switch-stop-recovery'
                         WHERE a.id='manager-attempt'",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, String>(4)?,
                                row.get::<_, i64>(5)?,
                                row.get::<_, String>(6)?,
                                row.get::<_, i64>(7)?,
                                row.get::<_, String>(8)?,
                            ))
                        },
                    )
                    .unwrap(),
                (
                    "none".into(),
                    "running".into(),
                    "running".into(),
                    "rejected".into(),
                    "failed".into(),
                    1,
                    "manager-generation".into(),
                    0,
                    "resolved_graceful_stop_quiescent".into(),
                )
            );
        }
        let switch_projection = crate::workflow::state(&manager_store).unwrap();
        assert!(switch_projection.continuation_actions.iter().all(|action| {
            action.binding["session_id"] != "manager-session"
                || !matches!(action.operation.as_str(), "role_resume" | "restart_resume")
        }));
        assert!(switch_projection.continuation_actions.iter().any(|action| {
            action.operation == "refresh_and_reconcile"
                && action.binding["switch_intent_id"] == "recovered-switch"
        }));
        assert!(manager_store
            .reserve_role_resume(
                "manager-session",
                "switch-stale-resume",
                &stale_launch,
                "switch-stale-token",
            )
            .unwrap_err()
            .to_string()
            .contains("rejected exact-generation switch"));
        {
            let connection = manager_store.lock().unwrap();
            connection
                .execute(
                    "UPDATE switch_intents SET state='stopping_old' WHERE id='recovered-switch'",
                    [],
                )
                .unwrap();
        }
        let active_switch_projection = crate::workflow::state(&manager_store).unwrap();
        assert!(active_switch_projection
            .continuation_actions
            .iter()
            .all(|action| {
                action.binding["session_id"] != "manager-session"
                    || !matches!(action.operation.as_str(), "role_resume" | "restart_resume")
            }));
        assert!(manager_store
            .reserve_role_resume(
                "manager-session",
                "active-switch-stale-resume",
                &stale_launch,
                "active-switch-stale-token",
            )
            .unwrap_err()
            .to_string()
            .contains("active exact-generation switch"));

        {
            let connection = manager_store.lock().unwrap();
            connection
                .execute_batch(
                    "UPDATE tasks SET attention='needs_recovery' WHERE id='manager-task';
                     UPDATE attempts SET status='needs_recovery' WHERE id='manager-attempt';
                     UPDATE claims SET state='unknown' WHERE id='manager-claim';
                     INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
                       VALUES('unknown-claim-continue','manager-attempt','continue','requested',3,'{}','2026-01-01T00:02:00Z','2026-01-01T00:02:00Z');",
                )
                .unwrap();
        }
        let generic_continue_paths =
            crate::config::InstancePaths::resolve(Some(root.join("manager-stop-generic-continue")))
                .unwrap();
        generic_continue_paths.create().unwrap();
        let generic_continue_app = crate::operations::Application::new(
            generic_continue_paths,
            manager_store.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        let generic_continue = generic_continue_app.coordinator_tick().unwrap();
        assert_eq!(generic_continue["action"], "control_rejected");
        assert!(generic_continue["reason"].as_str().unwrap().contains(
            "cannot normalize task or attempt while repository claim ownership is unknown"
        ));
        {
            let connection = manager_store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT t.attention,a.status,claim.state,c.state
                         FROM tasks t JOIN attempts a ON a.task_id=t.id
                         JOIN claims claim ON claim.attempt_id=a.id
                         JOIN controls c ON c.id='unknown-claim-continue'
                         WHERE a.id='manager-attempt'",
                        [],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                            ))
                        },
                    )
                    .unwrap(),
                (
                    "needs_recovery".into(),
                    "needs_recovery".into(),
                    "unknown".into(),
                    "rejected".into(),
                )
            );
        }
    }

    #[test]
    fn current_process_executable_path_is_os_backed_and_fingerprintable() {
        let from_pid = executable_fingerprint(
            &process_executable_path(std::process::id()).expect("current process executable path"),
        )
        .expect("current process executable fingerprint");
        let from_runtime =
            executable_fingerprint(&std::env::current_exe().expect("current test executable path"))
                .expect("current test executable fingerprint");
        assert!(same_executable_image(&from_runtime, &from_pid));
    }

    #[test]
    fn cmux_authority_returns_only_its_current_absolute_executable() {
        let ancestry = current_process_cmux_ancestry_for_tests().unwrap();
        let executable = ancestry.verified_executable().unwrap();
        assert!(executable.is_absolute());
        assert!(same_executable_image(
            &executable_fingerprint(&executable).unwrap(),
            &executable_fingerprint(&std::env::current_exe().unwrap()).unwrap(),
        ));
    }

    #[test]
    fn keyboard_submission_tracks_split_paste_and_mixed_terminal_reads() {
        let mut stream = KeyboardStream::default();
        assert!(!stream.has_submission(b"text\t\x7f\x1b[A\x03"));
        assert!(stream.has_submission(b"\r"));
        assert!(stream.has_submission(b"reply\n\x1b[B"));
        assert!(stream.has_submission(b"next\rmore\x1b[20"));
        assert!(!stream.has_submission(b"0~one\r\ntwo\x1b[2"));
        assert!(!stream.has_submission(b"01~"));
        assert!(stream.has_submission(b"\r\x1b[C"));

        let paste = b"\x1b[200~a\rb\nc\x1b[201~";
        for split in 0..=paste.len() {
            let mut stream = KeyboardStream::default();
            assert!(!stream.has_submission(&paste[..split]));
            assert!(!stream.has_submission(&paste[split..]));
            assert!(stream.has_submission(b"\r"));
        }
        assert!(stream.has_submission(b"\x1b[200~line\n\x1b[201~\r"));
    }

    #[test]
    fn report_reminder_write_boundaries_preserve_ordinary_guidance_and_lease_cleanup() {
        use std::os::unix::process::CommandExt;
        for refusal in [
            "policy",
            "report",
            "turn",
            "control",
            "permission",
            "lease",
            "final_verifier",
            "final_reviewer",
            "post_paste_claim",
            "revoked_attachment",
            "revoked_locked_attachment",
            "write_failure",
        ] {
            let root = std::env::temp_dir().join(format!(
                "agentpane-guidance-lease-cleanup-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let store = Store::open(&root.join("state.sqlite3")).unwrap();
            let mut child = std::process::Command::new("/bin/sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .unwrap();
            let pid = child.id();
            let process = ProcessIdentity {
                pid,
                process_group_id: pid as i32,
                native_start_marker: native_start_marker(pid).unwrap(),
                observed_started_at: "2026-01-01T00:00:00Z".into(),
            };
            let (session, generation, epoch) = (
                "6f1c2b9e-3a4d-4e5f-8a7b-1c2d3e4f5a60",
                "6f1c2b9e-3a4d-4e5f-8a7b-1c2d3e4f5a61",
                "6f1c2b9e-3a4d-4e5f-8a7b-1c2d3e4f5a62",
            );
            {
                let connection = store.lock().unwrap();
                connection.execute_batch(&format!(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
                   VALUES('t','p','Task','Task','[]','in_progress','none','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','implementation','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('{generation}','a','implementer','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
                   transcript_epoch,readiness_state,created_at,updated_at)
                   VALUES('{session}','{generation}','codex','running','{{}}','fixture','{epoch}','idle_candidate',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
                   VALUES('guidance','a','{generation}','Use the smaller scope','queued','2026-01-01T00:00:00Z');
                 CREATE TRIGGER fail_guidance_reservation BEFORE UPDATE OF state ON guidance_messages
                   WHEN NEW.state='delivery_reserved'
                   BEGIN SELECT RAISE(ABORT,'injected guidance reservation failure'); END;"
            ))
            .unwrap();
                connection
                    .execute(
                        "UPDATE sessions SET process_identity_json=?1 WHERE id=?2",
                        rusqlite::params![serde_json::to_string(&process).unwrap(), session],
                    )
                    .unwrap();
            }
            let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
            let terminal_input = root.join("terminal-input");
            let pty = native_pty_system().openpty(PtySize::default()).unwrap();
            supervisor.sessions.write().unwrap().insert(
                session.into(),
                SessionEntry::Attached(Arc::new(SessionHandle {
                    session_id: session.into(),
                    owner: SessionOwner::RoleGeneration(generation.into()),
                    transcript_epoch: epoch.into(),
                    process: process.clone(),
                    group_leader: ProcessGenerationAnchor {
                        pid,
                        process_group_id: process.process_group_id,
                        native_start_marker: process.native_start_marker.clone(),
                        boot_identity: system_boot_identity().unwrap(),
                    },
                    child: Mutex::new(Box::new(RunningChild {
                        kill_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                    })),
                    input: Mutex::new(Box::new(std::fs::File::create(&terminal_input).unwrap())),
                    io_boundary: Mutex::default(),
                    known_members: Mutex::new(HashMap::from([(
                        pid,
                        process.native_start_marker.clone(),
                    )])),
                    first_stop_requested_at: Mutex::new(None),
                    codex_helper_image: None,
                    codex_helper_identity: Mutex::new(None),
                    role_mcp_helper: Mutex::new(None),
                    manager_notice: tokio::sync::Notify::new(),
                    agy_turn: Mutex::new(None),
                    reader_pending: Arc::new(AtomicBool::new(false)),
                    reader: TerminalReader {
                        eof: true.into(),
                        ..Default::default()
                    },
                    _master: Mutex::new(Some(pty.master)),
                })),
            );

            let failed = crate::roles::RoleService::new(store.clone(), supervisor.clone())
                .deliver_guidance("guidance")
                .unwrap_err();
            assert!(
                format!("{failed:#}").contains("injected guidance reservation failure"),
                "{failed:#}"
            );
            assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT g.state || ' ' || lease.owner_id || ' ' || (lease.revoked_at IS NOT NULL)
                     FROM guidance_messages g JOIN input_leases lease ON lease.session_id=?1
                     WHERE g.id='guidance'",
                    rusqlite::params![session],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            "queued guidance:guidance 1"
        );
            assert!(std::fs::read(&terminal_input).unwrap().is_empty());
            // Nothing still owns the terminal, so a person can take input at once.
            let (human_lease, _) = supervisor.acquire_input(session, "human", 30).unwrap();
            supervisor.release_input(session, &human_lease).unwrap();
            {
                let connection = store.lock().unwrap();
                connection.execute_batch(
                r#"DROP TRIGGER fail_guidance_reservation;
                 UPDATE guidance_messages SET state='cancelled' WHERE id='guidance';
                 UPDATE projects SET settings_json='{"role_report_reminders":true}';
                 UPDATE attempts SET plan_hash='approved-plan',plan_approved_at='2026-01-01T00:00:00Z',legacy_migration_required=0;"#,
            ).unwrap();
                connection
                    .execute(
                        "UPDATE projects SET repository_path=?1",
                        rusqlite::params![root.to_str().unwrap()],
                    )
                    .unwrap();
                connection.execute("UPDATE sessions SET launch_state='started',native_session_id=?1 WHERE id=?2",
                rusqlite::params![uuid::Uuid::new_v4().to_string(),session]).unwrap();
                connection.execute("INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
                VALUES('settings','t','implementer',1,'{}',?1,'2026-01-01T00:00:00Z')",rusqlite::params![generation]).unwrap();
                connection.execute("INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                VALUES('credential',?1,?2,'[\"report_hook\",\"report_result\"]','2026-01-01T00:00:00Z')",
                rusqlite::params![generation,crate::auth::hash_secret("reminder-token")]).unwrap();
                connection.execute("INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
                detected_json,workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
                VALUES('p','ready','fixture','compatible','{}',?1,?2,?3,?4,'2026-01-01T00:00:00Z')",
                rusqlite::params![crate::trip::WORKFLOW_ID, crate::trip::PACKAGE_VERSION,
                    crate::trip::source_hash(), crate::trip::overlay_hash()]).unwrap();
                connection
                    .execute(
                        "UPDATE attempts SET workflow_version=?1,workflow_hash=?2",
                        rusqlite::params![
                            crate::trip::WORKFLOW_ID,
                            crate::workflow_resources::workflow_hash()
                        ],
                    )
                    .unwrap();
            }
            let context = store.role_context("reminder-token").unwrap();
            let native = store.native_session_id(session).unwrap().unwrap();
            let hook = |event: &str, payload: serde_json::Value| {
                let mut payload = payload;
                payload["hook_event_name"] = event.into();
                payload["session_id"] = native.clone().into();
                payload["cwd"] = root.to_str().unwrap().into();
                store
                    .save_hook_event(
                        &context,
                        &crate::domain::HookEnvelope {
                            provider: context.provider,
                            payload,
                        },
                        &crate::domain::RolePeerProvenance {
                            peer_pid: pid,
                            peer_process_group_id: pid as i32,
                            peer_start_marker: process.native_start_marker.clone(),
                            managed_root_pid: pid,
                            managed_root_start_marker: process.native_start_marker.clone(),
                            state: "managed_process_group_untrusted_payload".into(),
                        },
                    )
                    .unwrap()
            };
            hook("SessionStart", serde_json::json!({}));
            hook(
                "UserPromptSubmit",
                serde_json::json!({"prompt":"implement"}),
            );
            assert_eq!(
                hook(
                    "Stop",
                    serde_json::json!({"background_tasks":[],"session_crons":[]})
                )["safe_idle_boundary"],
                true
            );
            let selected = {
                let connection = store.lock().unwrap();
                crate::workflow::report_reminder_binding(&connection, session, None)
                    .unwrap()
                    .unwrap()
            };
            let first = store.reserve_report_reminder(&selected).unwrap().unwrap();
            let first_id = first["guidance_id"].as_str().unwrap();
            let roles = crate::roles::RoleService::new(store.clone(), supervisor.clone());
            if matches!(
                refusal,
                "post_paste_claim" | "revoked_attachment" | "revoked_locked_attachment"
            ) {
                let body: String = store
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT body FROM guidance_messages WHERE id=?1",
                        rusqlite::params![first_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                let submitted = crate::roles::guidance_submission("codex", None, &body).unwrap();
                let (lease, _) = supervisor
                    .acquire_input_for(
                        InputLeasePurpose::AutomatedGuidance,
                        session,
                        &format!("guidance:{first_id}"),
                        30,
                    )
                    .unwrap();
                assert!(store
                    .reserve_guidance_delivery(first_id, session, epoch, None, &submitted, 1)
                    .map(|outcome| outcome == crate::store::GuidanceReservation::Reserved)
                    .unwrap());
                let paste = format!("\x1b[200~{submitted}\x1b[201~");
                if refusal == "post_paste_claim" {
                    supervisor
                        .write_guidance_input(session, &lease, first_id, paste.as_bytes())
                        .unwrap();
                    store.lock().unwrap().execute_batch(
                        "UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false'));",
                    ).unwrap();
                    assert!(store
                        .cancel_stale_report_reminder(first_id)
                        .unwrap()
                        .is_none());
                    let second_request = roles.deliver_guidance(first_id).unwrap();
                    assert_eq!(
                        second_request["action"],
                        "guidance_delivery_already_claimed"
                    );
                    assert_eq!(second_request["state"], "delivery_reserved");
                    let connection = store.lock().unwrap();
                    assert_eq!(connection.query_row(
                        "SELECT state || ':' || (written_at IS NULL) FROM guidance_messages WHERE id=?1",
                        rusqlite::params![first_id], |row| row.get::<_, String>(0),
                    ).unwrap(), "delivery_reserved:1");
                    assert_eq!(
                        connection
                            .query_row(
                                "SELECT readiness_state FROM sessions WHERE id=?1",
                                rusqlite::params![session],
                                |row| row.get::<_, String>(0),
                            )
                            .unwrap(),
                        "idle_verified"
                    );
                    assert_eq!(connection.query_row(
                        "SELECT COUNT(*) FROM audit_events WHERE event_code='role.report_reminder.cancelled'",
                        [], |row| row.get::<_, i64>(0),
                    ).unwrap(), 0);
                    assert_eq!(connection.query_row(
                        "SELECT owner_id || ':' || (revoked_at IS NULL) FROM input_leases WHERE session_id=?1",
                        rusqlite::params![session], |row| row.get::<_, String>(0),
                    ).unwrap(), format!("guidance:{first_id}:1"));
                    drop(connection);
                    assert!(supervisor
                        .write_guidance_input(session, &lease, first_id, b"\r")
                        .unwrap_err()
                        .is::<crate::store::ReportReminderRefused>());
                    assert_eq!(std::fs::read(&terminal_input).unwrap(), paste.as_bytes());
                    assert!(roles.retry_ready_guidance().unwrap().is_empty());
                } else {
                    let binding = supervisor.establish_attachment(session).unwrap();
                    assert!(crate::store::require_current_report_reminder(
                        &store.lock().unwrap(),
                        first_id
                    )
                    .unwrap());
                    store
                        .lock()
                        .unwrap()
                        .execute(
                            "UPDATE role_generations SET status='stopping' WHERE id=?1",
                            rusqlite::params![generation],
                        )
                        .unwrap();
                    let refused = if refusal == "revoked_attachment" {
                        supervisor
                            .establish_attachment_for_guidance(session, Some(first_id))
                            .unwrap_err()
                    } else {
                        supervisor
                            .write_bound_input(
                                &binding,
                                &lease,
                                paste.as_bytes(),
                                Some(first_id),
                                None,
                                None,
                            )
                            .unwrap_err()
                    };
                    assert!(
                        refused.is::<crate::store::ReportReminderRefused>(),
                        "{refused:#}"
                    );
                    assert!(refused.to_string().contains("terminal attachment is stale"));
                    assert!(!supervisor
                        .establish_attachment(session)
                        .unwrap_err()
                        .is::<crate::store::ReportReminderRefused>());
                    let cancelled = store
                        .cancel_report_reminder_before_write(first_id, &refused.to_string())
                        .unwrap();
                    assert_eq!(cancelled["state"], "cancelled");
                    assert_eq!(cancelled["readiness_restored"], false);
                    let connection = store.lock().unwrap();
                    assert_eq!(
                        connection
                            .query_row(
                                "SELECT readiness_state FROM sessions WHERE id=?1",
                                rusqlite::params![session],
                                |row| row.get::<_, String>(0),
                            )
                            .unwrap(),
                        "idle_verified"
                    );
                    assert_eq!(
                        connection
                            .query_row("SELECT COUNT(*) FROM recovery_records", [], |row| row
                                .get::<_, i64>(0),)
                            .unwrap(),
                        0
                    );
                    assert_eq!(connection.query_row(
                        "SELECT a.status || ':' || t.attention FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id='a'",
                        [], |row| row.get::<_, String>(0),
                    ).unwrap(), "running:none");
                    assert!(std::fs::read(&terminal_input).unwrap().is_empty());
                }
                store
                    .release_report_reminder_input(session, &lease, first_id)
                    .unwrap();
                child.kill().unwrap();
                child.wait().unwrap();
                let _ = std::fs::remove_dir_all(root);
                continue;
            }
            if refusal == "write_failure" {
                let handle = supervisor.handle(session).unwrap();
                *handle.input.lock().unwrap() =
                    Box::new(std::fs::File::open(&terminal_input).unwrap());
                let uncertain = roles.deliver_guidance(first_id).unwrap_err();
                assert!(!uncertain.is::<crate::store::ReportReminderRefused>());
                assert!(format!("{uncertain:#}").contains("not confirmed"));
                let connection = store.lock().unwrap();
                assert_eq!(
                    connection
                        .query_row(
                            "SELECT state FROM guidance_messages WHERE id=?1",
                            rusqlite::params![first_id],
                            |row| row.get::<_, String>(0),
                        )
                        .unwrap(),
                    "delivery_unknown"
                );
                assert_eq!(
                    connection
                        .query_row(
                            "SELECT readiness_state FROM sessions WHERE id=?1",
                            rusqlite::params![session],
                            |row| row.get::<_, String>(0),
                        )
                        .unwrap(),
                    "idle_verified"
                );
                drop(connection);
                assert!(roles.retry_ready_guidance().unwrap().is_empty());
                assert!(std::fs::read(&terminal_input).unwrap().is_empty());
                child.kill().unwrap();
                child.wait().unwrap();
                let _ = std::fs::remove_dir_all(root);
                continue;
            }
            let mutation = match refusal {
            "policy" => "UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false'));".to_owned(),
            "report" => format!("INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,evidence_json,metadata_json,created_at)
                VALUES('arrived-report','arrived-report','{session}','{generation}','blocked','Needs a decision','[]','{{}}','{}');",Utc::now().to_rfc3339()),
            "turn" => format!("INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,payload_json,
                peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                VALUES('new-turn','{session}','{generation}','codex','UserPromptSubmit','{native}','{{}}',42,42,'peer','managed_process_group_untrusted_payload','{}');
                UPDATE sessions SET readiness_state='busy';",Utc::now().to_rfc3339()),
            "control" => "UPDATE tasks SET attention='paused';".to_owned(),
            "permission" => format!("INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,
                project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,
                native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,
                created_at,deadline_at,state,updated_at)
                VALUES('permission','nonce','connection','codex','p','t','a','{session}','{generation}',
                'implementer','boot','{native}','/tmp','policy','Read','digest','{{}}',
                '2026-03-01T00:00:00Z','2999-01-01T00:00:00Z','pending','2026-03-01T00:00:00Z');"),
            "lease" => format!("UPDATE input_leases SET owner_id='human',lease_id_hash='{}' WHERE session_id='{session}';",
                crate::auth::hash_secret("replacement-human-lease")),
            "final_verifier" | "final_reviewer" => format!(
                "UPDATE role_generations SET role='{refusal}' WHERE id='{generation}';
                 UPDATE role_settings SET role='{refusal}' WHERE id='settings';"),
            _ => unreachable!(),
        };
            store
                .lock()
                .unwrap()
                .execute_batch(&format!(
            "CREATE TRIGGER change_before_reminder_paste AFTER UPDATE OF readiness_state ON sessions
             WHEN NEW.readiness_state='idle_verified'
             BEGIN {mutation} END;",
        ))
                .unwrap();
            let cancelled = roles.deliver_guidance(first_id).unwrap();
            assert_eq!(cancelled["state"], "cancelled");
            let restored = !matches!(refusal, "turn" | "final_verifier" | "final_reviewer");
            assert_eq!(cancelled["readiness_restored"], restored);
            assert!(std::fs::read(&terminal_input).unwrap().is_empty());
            {
                let connection = store.lock().unwrap();
                let readiness = match refusal {
                    "turn" => "busy",
                    "final_verifier" | "final_reviewer" => "idle_verified",
                    _ => "idle_candidate",
                };
                assert_eq!(
                    connection
                        .query_row(
                            "SELECT readiness_state FROM sessions WHERE id=?1",
                            rusqlite::params![session],
                            |row| row.get::<_, String>(0)
                        )
                        .unwrap(),
                    readiness
                );
                assert_eq!(
                    connection
                        .query_row("SELECT COUNT(*) FROM recovery_records", [], |row| row
                            .get::<_, i64>(0))
                        .unwrap(),
                    0
                );
                assert_eq!(
                    connection
                        .query_row(
                            "SELECT COUNT(*) FROM input_leases WHERE revoked_at IS NULL",
                            [],
                            |row| row.get::<_, i64>(0)
                        )
                        .unwrap(),
                    if refusal == "lease" { 1 } else { 0 }
                );
                if refusal == "lease" {
                    assert_eq!(
                        connection
                            .query_row(
                                "SELECT owner_id FROM input_leases WHERE session_id=?1",
                                rusqlite::params![session],
                                |row| row.get::<_, String>(0)
                            )
                            .unwrap(),
                        "human"
                    );
                }
                connection
                    .execute_batch(
                        "DROP TRIGGER change_before_reminder_paste;
                UPDATE tasks SET attention='none';
                UPDATE permission_requests SET state='denied';
                UPDATE role_generations SET role='implementer';
                UPDATE role_settings SET role='implementer';
                UPDATE guidance_messages SET state='queued' WHERE id='guidance';",
                    )
                    .unwrap();
            }
            if refusal == "lease" {
                supervisor
                    .release_input(session, "replacement-human-lease")
                    .unwrap();
            }
            if !restored {
                hook(
                    "Stop",
                    serde_json::json!({"background_tasks":[],"session_crons":[]}),
                );
            }
            if refusal == "policy" {
                store.lock().unwrap().execute_batch("UPDATE role_generations SET role='manager'; UPDATE guidance_messages SET reason='awaiting_supported_idle_boundary' WHERE id='guidance';").unwrap();
                let version = || -> i64 {
                    store
                        .lock()
                        .unwrap()
                        .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                            row.get(0)
                        })
                        .unwrap()
                };
                let edit = |id: &str, body: String, revision: i64| {
                    crate::domain::HumanCommand::EditGuidance {
                        operation_id: id.into(),
                        task_id: "t".into(),
                        guidance_id: "guidance".into(),
                        expected_revision: revision,
                        expected_version: version(),
                        body,
                    }
                };
                let bad = edit("invalid-edit", " ".into(), 1);
                assert!(crate::workflow::execute(&store, &bad).is_err());
                let large = edit("oversized-edit", "x".repeat(65536), 1);
                assert!(crate::workflow::execute(&store, &large).is_err());
                let valid = edit("valid-edit", "Use the smaller scope".into(), 1);
                let applied = crate::workflow::execute(&store, &valid).unwrap();
                assert_eq!(
                    crate::workflow::execute(&store, &valid).unwrap().entity_id,
                    applied.entity_id
                );
                store.lock().unwrap().execute_batch("INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at) SELECT 'cancel-note',attempt_id,role_generation_id,'cancel me','queued','awaiting_supported_idle_boundary',created_at FROM guidance_messages WHERE id='guidance';").unwrap();
                let cancel = crate::domain::HumanCommand::CancelGuidance {
                    operation_id: "cancel-note".into(),
                    task_id: "t".into(),
                    guidance_id: "cancel-note".into(),
                    expected_revision: 1,
                    expected_version: version(),
                };
                crate::workflow::execute(&store, &cancel).unwrap();
                let cancelled = store
                    .reserve_guidance_delivery("cancel-note", session, epoch, None, "cancel me", 1)
                    .unwrap();
                assert_eq!(cancelled, crate::store::GuidanceReservation::Cancelled);
                store
                    .lock()
                    .unwrap()
                    .execute_batch("UPDATE role_generations SET role='implementer';")
                    .unwrap();
                // Commit the edit after the old body is prepared, during the exact lease UPSERT.
                store.lock().unwrap().execute_batch("CREATE TRIGGER edit_before_guidance_reservation AFTER UPDATE ON input_leases
                    WHEN NEW.owner_id='guidance:guidance' AND NEW.revoked_at IS NULL
                     AND (SELECT message_revision FROM guidance_messages WHERE id='guidance')=2
                    BEGIN UPDATE guidance_messages SET body='Use the smaller scope now',message_revision=3,reason='human_guidance_edited' WHERE id='guidance'; END;").unwrap();
                let deferred = roles.retry_ready_guidance().unwrap();
                assert_eq!(deferred[0]["action"], "guidance_deferred");
                assert!(std::fs::read(&terminal_input).unwrap().is_empty());
                {
                    let connection = store.lock().unwrap();
                    let effects: (i64, i64, i64) = connection
                        .query_row(
                            "SELECT (SELECT COUNT(*) FROM input_leases WHERE revoked_at IS NULL),
                         (SELECT COUNT(*) FROM recovery_records),
                         (SELECT COUNT(*) FROM guidance_messages WHERE id='guidance'
                          AND state='queued' AND message_revision=3 AND submitted_text IS NULL)",
                            [],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .unwrap();
                    assert_eq!(effects, (0, 0, 1));
                    connection
                        .execute_batch("DROP TRIGGER edit_before_guidance_reservation;")
                        .unwrap();
                }
                store.lock().unwrap().execute_batch(
                    "UPDATE role_generations SET role='manager';
                     UPDATE role_settings SET role='manager' WHERE id='settings';
                     INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,reason,created_at)
                     SELECT 'first',attempt_id,role_generation_id,'never submit','queued','awaiting_supported_idle_boundary','2000-01-01'
                     FROM guidance_messages WHERE id='guidance';").unwrap();
                let busy = roles
                    .deliver_next_after_selection(session, || {
                        store
                            .lock()
                            .unwrap()
                            .execute(
                                "UPDATE sessions SET readiness_state='busy' WHERE id=?1",
                                [session],
                            )
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                assert_eq!(busy["action"], "guidance_deferred");
                assert!(std::fs::read(&terminal_input).unwrap().is_empty());
                assert_eq!(
                    store
                        .lock()
                        .unwrap()
                        .query_row(
                            "SELECT count(*) FROM guidance_messages
                    WHERE id IN ('first','guidance') AND state='queued'",
                            [],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                    2
                );
                store
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE sessions SET readiness_state='idle_candidate' WHERE id=?1",
                        [session],
                    )
                    .unwrap();
                let current = roles
                    .deliver_next_after_selection(session, || {
                        let cancel = crate::domain::HumanCommand::CancelGuidance {
                            operation_id: "race-cancel".into(),
                            task_id: "t".into(),
                            guidance_id: "first".into(),
                            expected_revision: 1,
                            expected_version: version(),
                        };
                        crate::workflow::execute(&store, &cancel).unwrap();
                    })
                    .unwrap()
                    .unwrap();
                assert_eq!(current["state"], "written_awaiting_submit");
                let observed = String::from_utf8(std::fs::read(&terminal_input).unwrap()).unwrap();
                assert!(!observed.contains("never submit"));
                assert_eq!(observed.matches("Use the smaller scope now").count(), 1);
                assert_eq!(
                    store
                        .lock()
                        .unwrap()
                        .query_row("SELECT COUNT(*) FROM recovery_records", [], |r| r
                            .get::<_, i64>(0))
                        .unwrap(),
                    0
                );
                assert!(String::from_utf8(std::fs::read(&terminal_input).unwrap())
                    .unwrap()
                    .contains("Use the smaller scope now"));
                store
                    .lock()
                    .unwrap()
                    .execute_batch("UPDATE role_generations SET role='manager';")
                    .unwrap();
                let late = edit("reservation-first", "late text".into(), 3);
                assert!(crate::workflow::execute(&store, &late).is_err());
                let late_cancel = crate::domain::HumanCommand::CancelGuidance {
                    operation_id: "late-cancel".into(),
                    task_id: "t".into(),
                    guidance_id: "guidance".into(),
                    expected_revision: 3,
                    expected_version: version(),
                };
                assert!(crate::workflow::execute(&store, &late_cancel).is_err());
                assert_eq!(current["acknowledged"], false);
                assert!(roles.deliver_next_for_session(session).unwrap().is_none());
            }
            let ordinary = if refusal == "policy" {
                serde_json::json!({"state":"written_awaiting_submit"})
            } else {
                roles.deliver_guidance("guidance").unwrap()
            };
            assert_eq!(ordinary["state"], "written_awaiting_submit");
            let ordinary_bytes = std::fs::read(&terminal_input).unwrap();
            assert!(ordinary_bytes.ends_with(b"\r"));
            hook(
                "UserPromptSubmit",
                serde_json::json!({"prompt":if refusal == "policy" {"Use the smaller scope now"} else {"Use the smaller scope"}}),
            );
            if refusal == "policy" {
                let db = store.lock().unwrap();
                assert!(db
                    .query_row(
                        "SELECT state='submitted' AND acknowledged_at IS NULL
                    AND delivery_session_id=?1 AND NOT EXISTS(SELECT 1 FROM recovery_records)
                    AND EXISTS(SELECT 1 FROM guidance_messages WHERE id='first'
                        AND state='cancelled' AND submitted_text IS NULL)
                    FROM guidance_messages WHERE id='guidance'",
                        [session],
                        |r| r.get::<_, bool>(0)
                    )
                    .unwrap());
                assert_eq!(
                    String::from_utf8(std::fs::read(&terminal_input).unwrap())
                        .unwrap()
                        .matches("Use the smaller scope now")
                        .count(),
                    1
                );
                db.execute_batch(
                    "UPDATE role_generations SET role='implementer';
                    UPDATE role_settings SET role='implementer' WHERE id='settings';",
                )
                .unwrap();
            }
            hook(
                "Stop",
                serde_json::json!({"background_tasks":[],"session_crons":[]}),
            );
            store.lock().unwrap().execute_batch("UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('true')); ").unwrap();
            let second = {
                let connection = store.lock().unwrap();
                crate::workflow::report_reminder_binding(&connection, session, None)
                    .unwrap()
                    .unwrap()
            };
            let second = store.reserve_report_reminder(&second).unwrap().unwrap();
            assert_eq!(second["ordinal"], 2);
            if refusal != "policy" {
                let delivered = roles
                    .deliver_guidance(second["guidance_id"].as_str().unwrap())
                    .unwrap();
                assert_eq!(delivered["state"], "written_awaiting_submit");
                assert_eq!(delivered["acknowledged"], false);
                assert_eq!(delivered["report_reminder"], true);
                let bytes = std::fs::read(&terminal_input).unwrap();
                assert!(bytes[ordinary_bytes.len()..].ends_with(b"\x1b[201~\r"));
                let submitted: String = store
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT submitted_text FROM guidance_messages WHERE id=?1",
                        rusqlite::params![second["guidance_id"].as_str()],
                        |row| row.get(0),
                    )
                    .unwrap();
                hook("UserPromptSubmit", serde_json::json!({"prompt":submitted}));
                assert_eq!(
                    store
                        .lock()
                        .unwrap()
                        .query_row(
                            "SELECT state FROM guidance_messages WHERE id=?1",
                            rusqlite::params![second["guidance_id"].as_str()],
                            |row| row.get::<_, String>(0)
                        )
                        .unwrap(),
                    "submitted"
                );
                let acknowledgement = store
                    .acknowledge_guidance(&context, second["guidance_id"].as_str().unwrap())
                    .unwrap_err();
                assert!(acknowledgement
                    .to_string()
                    .contains("only the current manager"));
            } else {
                store.lock().unwrap().execute_batch(
            "CREATE TRIGGER disable_before_reminder_enter AFTER UPDATE OF state ON guidance_messages
             WHEN NEW.state='written_awaiting_submit'
             BEGIN UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false')); END;",
        ).unwrap();
                let uncertain = roles
                    .deliver_guidance(second["guidance_id"].as_str().unwrap())
                    .unwrap_err();
                store
                    .lock()
                    .unwrap()
                    .execute_batch("DROP TRIGGER disable_before_reminder_enter;")
                    .unwrap();
                assert!(format!("{uncertain:#}").contains("not confirmed"));
                let bytes = std::fs::read(&terminal_input).unwrap();
                let reminder_bytes = &bytes[ordinary_bytes.len()..];
                assert!(reminder_bytes.starts_with(b"\x1b[200~Inspect your current role context."));
                assert!(reminder_bytes.ends_with(b"\x1b[201~"));
                assert!(!reminder_bytes.contains(&b'\r'));
                {
                    let connection = store.lock().unwrap();
                    assert_eq!(
                        connection
                            .query_row(
                                "SELECT state FROM guidance_messages WHERE id=?1",
                                rusqlite::params![second["guidance_id"].as_str()],
                                |row| row.get::<_, String>(0)
                            )
                            .unwrap(),
                        "delivery_unknown"
                    );
                    assert_eq!(
                        connection
                            .query_row(
                                "SELECT readiness_state FROM sessions WHERE id=?1",
                                rusqlite::params![session],
                                |row| row.get::<_, String>(0)
                            )
                            .unwrap(),
                        "idle_verified"
                    );
                }
                assert!(roles.retry_ready_guidance().unwrap().is_empty());
                assert_eq!(std::fs::read(&terminal_input).unwrap(), bytes);
            }
            child.kill().unwrap();
            child.wait().unwrap();
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn a_provider_hold_after_guidance_selection_refuses_its_input_lease_but_not_a_person() {
        use std::os::unix::process::CommandExt;
        let root = std::env::temp_dir().join(format!(
            "agentpane-guidance-provider-hold-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id();
        let process = ProcessIdentity {
            pid,
            process_group_id: pid as i32,
            native_start_marker: native_start_marker(pid).unwrap(),
            observed_started_at: "2026-01-01T00:00:00Z".into(),
        };
        let process_json = serde_json::to_string(&process).unwrap();
        let leader = ProcessGenerationAnchor {
            pid,
            process_group_id: process.process_group_id,
            native_start_marker: process.native_start_marker.clone(),
            boot_identity: system_boot_identity().unwrap(),
        };
        let (session, generation, epoch) = (
            "7a2d3c0f-4b5e-4f60-9b8c-2d3e4f5a6b70",
            "7a2d3c0f-4b5e-4f60-9b8c-2d3e4f5a6b71",
            "7a2d3c0f-4b5e-4f60-9b8c-2d3e4f5a6b72",
        );
        {
            let connection = store.lock().unwrap();
            connection.execute_batch(&format!(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','Project','/tmp/project','identity','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,attention,created_at,updated_at)
                   VALUES('t','p','Task','Task','[]','in_progress','none','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','implementation','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('{generation}','a','implementer','codex',1,1,'running','authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
                   transcript_epoch,readiness_state,created_at,updated_at)
                   VALUES('{session}','{generation}','codex','running','{{}}','fixture','{epoch}','idle_candidate',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
                 INSERT INTO guidance_messages(id,attempt_id,role_generation_id,body,state,created_at)
                   VALUES('guidance','a','{generation}','Use the smaller scope','queued','2026-01-01T00:00:00Z');
                 INSERT INTO hook_events(id,session_id,role_generation_id,provider,event_name,native_session_id,
                   payload_json,peer_pid,peer_process_group_id,peer_start_marker,provenance_state,received_at)
                   VALUES('failure','{session}','{generation}','codex','StopFailure',NULL,'{{}}',42,42,'peer',
                   'managed_process_group_untrusted_payload','2026-01-01T00:00:00Z');"
            ))
            .unwrap();
            connection
                .execute(
                    "UPDATE sessions SET process_identity_json=?1,recovery_anchor_json=?2,
                       launch_boot_identity=?3,recovery_root_pid=?4,recovery_process_group_id=?5
                     WHERE id=?6",
                    rusqlite::params![
                        process_json,
                        serde_json::to_string(&leader).unwrap(),
                        leader.boot_identity,
                        leader.pid,
                        leader.process_group_id,
                        session
                    ],
                )
                .unwrap();
        }
        store
            .record_session_process(
                session,
                epoch,
                &process_json,
                pid,
                &process.native_start_marker,
                process.process_group_id,
                std::process::id(),
            )
            .unwrap();
        // The idle check's process refresh lands the hold between selection and acquisition.
        store
            .lock()
            .unwrap()
            .execute_batch(&format!(
                "CREATE TRIGGER provider_hold_after_selection AFTER UPDATE OF last_seen_at ON session_processes
                 WHEN NEW.session_id='{session}' AND NEW.pid={pid}
                 BEGIN
                   INSERT OR IGNORE INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,
                     transcript_epoch,failure_hook_event_id,failure_kind,attribution,created_at,state)
                   VALUES('hold','a','{generation}','{session}','{epoch}','failure','billing_error',
                     'arrival_order','2026-01-01T00:00:00Z','active');
                 END;"
            ))
            .unwrap();
        let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
        let terminal_input = root.join("terminal-input");
        let pty = native_pty_system().openpty(PtySize::default()).unwrap();
        supervisor.sessions.write().unwrap().insert(
            session.into(),
            SessionEntry::Attached(Arc::new(SessionHandle {
                session_id: session.into(),
                owner: SessionOwner::RoleGeneration(generation.into()),
                transcript_epoch: epoch.into(),
                process: process.clone(),
                group_leader: leader,
                child: Mutex::new(Box::new(RunningChild {
                    kill_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                })),
                input: Mutex::new(Box::new(std::fs::File::create(&terminal_input).unwrap())),
                io_boundary: Mutex::default(),
                known_members: Mutex::new(HashMap::from([(
                    pid,
                    process.native_start_marker.clone(),
                )])),
                first_stop_requested_at: Mutex::new(None),
                codex_helper_image: None,
                codex_helper_identity: Mutex::new(None),
                role_mcp_helper: Mutex::new(None),
                manager_notice: tokio::sync::Notify::new(),
                agy_turn: Mutex::new(None),
                reader_pending: Arc::new(AtomicBool::new(false)),
                reader: TerminalReader {
                    eof: true.into(),
                    ..Default::default()
                },
                _master: Mutex::new(Some(pty.master)),
            })),
        );
        let facts = || {
            store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT (SELECT state||':'||COALESCE(delivery_session_id,'none')
                             FROM guidance_messages WHERE id='guidance')
                        ||'|'||(SELECT COUNT(*) FROM input_leases)
                        ||'|'||(SELECT COUNT(*) FROM recovery_records)
                        ||'|'||COALESCE((SELECT state FROM provider_failure_holds WHERE id='hold'),'none')",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap()
        };
        assert_eq!(facts(), "queued:none|0|0|none");

        let queued = crate::roles::RoleService::new(store.clone(), supervisor.clone())
            .deliver_guidance("guidance")
            .unwrap();
        assert_eq!(
            (
                queued["state"].as_str(),
                queued["reason"].as_str(),
                queued["hold_id"].as_str()
            ),
            (Some("queued"), Some("provider_failure_hold"), Some("hold")),
            "{queued}"
        );
        assert_eq!(facts(), "queued:none|0|0|active");
        assert!(std::fs::read(&terminal_input).unwrap().is_empty());
        let (lease, _) = supervisor.acquire_input(session, "human", 30).unwrap();
        let binding = supervisor.establish_attachment(session).unwrap();
        let handle = supervisor.handle(session).unwrap();
        // Force a zero-row release even after the helper's lease check passed.
        store
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER refuse_release BEFORE UPDATE OF revoked_at ON input_leases
                 BEGIN SELECT RAISE(IGNORE); END;",
            )
            .unwrap();
        for listed in [false, true] {
            *handle.role_mcp_helper.lock().unwrap() = listed.then(|| RoleMcpHelper {
                image: image("/package/agentpane"),
                identity: NativeHelperIdentity {
                    pid,
                    native_start_marker: process.native_start_marker.clone(),
                },
                keyboard_returned: false,
            });
            let error = supervisor
                .return_operator_input(&binding, &lease)
                .unwrap_err();
            assert!(error.is::<crate::store::InputLeaseLost>(), "{error:#}");
            assert_eq!(
                handle
                    .role_mcp_helper
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|helper| helper.keyboard_returned),
                listed.then_some(false)
            );
            assert!(std::fs::read(&terminal_input).unwrap().is_empty());
        }
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT owner_id FROM input_leases WHERE session_id=?1 AND revoked_at IS NULL",
                    rusqlite::params![session],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            "human"
        );
        child.kill().unwrap();
        child.wait().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}
