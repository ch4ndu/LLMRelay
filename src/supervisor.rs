use crate::domain::{
    same_process_start, AttachmentBinding, ExecutableFingerprint, LaunchHandshake,
    ObservedProcessIdentity, PeerProcessIdentity, ProcessGenerationAnchor, ProcessIdentity,
    Provider, RolePeerProvenance, SessionOwner,
};
use crate::providers::{PreparedLaunch, ProviderProcess};
use crate::store::{InputLeasePurpose, Store};
use crate::transcript::{self, TranscriptSink};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{Duration, Utc};
use portable_pty::{native_pty_system, MasterPty, PtySize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::time::{Duration as StdDuration, Instant};

const SERVICE_STOP_SETTLING_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
pub(crate) const GRACEFUL_STOP_SECONDS: i64 = 30;

#[derive(Clone)]
pub struct Supervisor {
    #[cfg(test)]
    diagnostic_commands: Arc<Mutex<HashMap<(String, String, String), Option<serde_json::Value>>>>,
    store: Store,
    transcripts_root: std::path::PathBuf,
    sessions: Arc<RwLock<HashMap<String, Arc<SessionHandle>>>>,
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

struct SessionHandle {
    session_id: String,
    owner: SessionOwner,
    transcript_epoch: String,
    process: ProcessIdentity,
    group_leader: ProcessGenerationAnchor,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    input: Mutex<Box<dyn Write + Send>>,
    conversation_input: Mutex<Option<VecDeque<PendingConversationWrite>>>,
    io_boundary: Mutex<()>,
    known_members: Mutex<HashMap<u32, String>>,
    first_stop_requested_at: Mutex<Option<std::time::Instant>>,
    codex_helper_image: Option<Mutex<Option<ExecutableFingerprint>>>,
    codex_helper_identity: Mutex<Option<NativeHelperIdentity>>,
    role_mcp_helper: Mutex<Option<RoleMcpHelper>>,
    manager_notice: tokio::sync::Notify,
    agy_turn: Mutex<Option<crate::providers::agy_launch::RoleSession>>,
    reader_pending: Arc<AtomicBool>,
    launch_anchor_cleanup_pending: AtomicBool,
    _master: Mutex<Option<Box<dyn MasterPty + Send>>>,
}

impl SessionHandle {
    fn awaiting_anchor_cleanup(&self) -> bool {
        self.launch_anchor_cleanup_pending.load(Ordering::Acquire)
    }

    fn conversation_reader_pending(&self) -> bool {
        matches!(&self.owner, SessionOwner::Conversation(_))
            && self.reader_pending.load(Ordering::Acquire)
    }
}

const CONVERSATION_WRITE_TIMEOUT: StdDuration = StdDuration::from_secs(10);
const CONVERSATION_OPERATION_TIMEOUT: StdDuration = StdDuration::from_secs(600);

struct ReaderPending(Arc<AtomicBool>);

impl Drop for ReaderPending {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct ConversationInput<'a>(&'a SessionHandle);

impl Drop for ConversationInput<'_> {
    fn drop(&mut self) {
        let mut input = self
            .0
            .conversation_input
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *input = None;
    }
}

struct PendingConversationWrite {
    bytes: Vec<u8>,
    written: usize,
    deadline: Instant,
    method: Option<String>,
    id: Option<String>,
    delivered: mpsc::Sender<()>,
}

impl PendingConversationWrite {
    fn write_available(&mut self, input: &mut impl Write) -> Result<bool> {
        if Instant::now() >= self.deadline {
            bail!("Conversation input delivery deadline elapsed")
        }
        match input.write(&self.bytes[self.written..]) {
            Ok(0) => bail!("Conversation input pipe closed during delivery"),
            Ok(count) => {
                self.written += count;
                Ok(self.written == self.bytes.len())
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) =>
            {
                Ok(false)
            }
            Err(error) => Err(error).context("write native conversation input"),
        }
    }

    fn confirm_delivery(
        self,
        deadlines: &mut ConversationTurnDeadlines,
        now: Instant,
    ) -> Result<()> {
        if self.method.is_some() {
            let operation = self
                .id
                .context("Conversation turn frame has no operation ID")?;
            deadlines.0.insert(
                operation,
                ConversationTurnDeadline {
                    at: now + CONVERSATION_OPERATION_TIMEOUT,
                    turn: None,
                },
            );
        }
        let _ = self.delivered.send(());
        Ok(())
    }
}

#[derive(Default)]
struct ConversationTurnDeadlines(HashMap<String, ConversationTurnDeadline>);

struct ConversationTurnDeadline {
    at: Instant,
    turn: Option<String>,
}

impl ConversationTurnDeadlines {
    fn next(&self) -> Option<Instant> {
        self.0.values().map(|deadline| deadline.at).min()
    }

    fn check_elapsed(
        &mut self,
        store: &Store,
        conversation: &str,
        generation: &str,
        now: Instant,
    ) -> Result<()> {
        if self.next().is_none_or(|next| now < next) {
            return Ok(());
        }
        let connection = store.lock()?;
        let mut pending = connection.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM conversation_operations
             WHERE operation_id=?1 AND conversation_id=?2 AND generation=?3
             AND state IN ('sending','bound'))",
        )?;
        for (operation, deadline) in &self.0 {
            if now >= deadline.at
                && pending.query_row(
                    rusqlite::params![operation, conversation, generation],
                    |row| row.get::<_, bool>(0),
                )?
            {
                bail!("Conversation turn deadline elapsed")
            }
        }
        self.0.retain(|_, deadline| now < deadline.at);
        Ok(())
    }

    fn acknowledge(
        &mut self,
        store: &Store,
        conversation: &str,
        generation: &str,
        operation: &str,
    ) -> Result<()> {
        let Some(deadline) = self.0.get_mut(operation) else {
            return Ok(());
        };
        let (state, turn): (String, Option<String>) = store.lock()?.query_row(
            "SELECT state,native_turn_id FROM conversation_operations
             WHERE operation_id=?1 AND conversation_id=?2 AND generation=?3",
            rusqlite::params![operation, conversation, generation],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if state == "bound" {
            deadline.turn = turn;
        } else if state != "sending" {
            self.0.remove(operation);
        }
        Ok(())
    }

    fn complete(&mut self, turn: &str) {
        self.0
            .retain(|_, deadline| deadline.turn.as_deref() != Some(turn));
    }
}

fn queue_conversation_frame(
    handle: &SessionHandle,
    value: &serde_json::Value,
) -> Result<mpsc::Receiver<()>> {
    let mut bytes = serde_json::to_vec(value)?;
    if bytes.len() > crate::providers::codex_app_server::MAX_FRAME_BYTES {
        bail!("Conversation input frame exceeds its limit")
    }
    bytes.push(b'\n');
    let mut input = handle
        .conversation_input
        .lock()
        .map_err(|_| anyhow!("Conversation input lock unavailable"))?;
    let input = input.as_mut().context("Conversation input closed")?;
    if input.len() >= 8 {
        bail!("Conversation input queue reached its limit")
    }
    let (delivered, receipt) = mpsc::channel();
    input.push_back(PendingConversationWrite {
        bytes,
        written: 0,
        deadline: Instant::now() + CONVERSATION_WRITE_TIMEOUT,
        method: value["method"]
            .as_str()
            .filter(|method| method.starts_with("turn/"))
            .map(str::to_owned),
        id: value["id"].as_str().map(str::to_owned),
        delivered,
    });
    Ok(receipt)
}

fn set_nonblocking(fd: &impl AsRawFd) -> std::io::Result<()> {
    let fd = fd.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn poll_conversation_pipes(
    stdout: libc::c_int,
    stdin: Option<libc::c_int>,
    deadline: Option<Instant>,
) -> Result<[libc::c_short; 2]> {
    let mut descriptors = [
        libc::pollfd {
            fd: stdout,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: stdin.unwrap_or(-1),
            events: libc::POLLOUT,
            revents: 0,
        },
    ];
    // Incoming work can be queued while only the provider's output is armed.
    let wake_at = deadline.map_or_else(
        || Instant::now() + StdDuration::from_millis(50),
        |deadline| deadline.min(Instant::now() + StdDuration::from_millis(50)),
    );
    loop {
        let remaining = wake_at.saturating_duration_since(Instant::now());
        let ms = remaining.as_nanos().div_ceil(1_000_000) as libc::c_int;
        if unsafe { libc::poll(descriptors.as_mut_ptr(), 2, ms) } >= 0 {
            return Ok([descriptors[0].revents, descriptors[1].revents]);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error).context("poll conversation pipes");
        }
        if Instant::now() >= wake_at {
            return Ok([0, 0]);
        }
    }
}

fn conversation_network_disabled(sandbox: &serde_json::Value) -> bool {
    sandbox["type"] == "readOnly"
        && matches!(
            sandbox.get("networkAccess"),
            None | Some(serde_json::Value::Bool(false))
        )
}

struct StartupCapture {
    reader: Option<std::fs::File>,
    transcript: TranscriptSink,
    store: Store,
    session_id: String,
    transcript_epoch: String,
    failed: bool,
    launch_anchor: std::path::PathBuf,
    leader: Option<ProcessGenerationAnchor>,
    provider: Option<ProcessGenerationAnchor>,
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
        Ok(Self {
            reader: Some(std::fs::File::from(reader)),
            transcript,
            store,
            session_id: session_id.to_owned(),
            transcript_epoch: transcript_epoch.to_owned(),
            failed: false,
            launch_anchor: launch_anchor.to_path_buf(),
            leader: None,
            provider: None,
        })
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
            if !matches!(child.try_wait(), Ok(None)) {
                break;
            }
            std::thread::yield_now();
        }
    }

    fn record_failure(&mut self, reason: &str) {
        if self.failed {
            return;
        }
        self.failed = true;
        if let Err(error) =
            self.store
                .record_capture_failure(&self.session_id, &self.transcript_epoch, reason)
        {
            tracing::error!(session_id = %self.session_id, error = %error, "startup capture failure persistence failed");
        }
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
                Ok(count) if !self.failed => match self.transcript.append(&buffer[..count]) {
                    Ok(Some(frame)) => {
                        if let Err(error) = self.store.set_transcript_sequence(
                            &self.session_id,
                            &self.transcript_epoch,
                            frame.sequence,
                        ) {
                            tracing::warn!(session_id = %self.session_id, error = %error, "startup transcript cursor persistence failed");
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.record_failure(&format!("startup transcript sink failure: {error:#}"));
                    }
                },
                Ok(_) => {}
            }
        }
    }
}

impl Drop for StartupCapture {
    fn drop(&mut self) {
        if self.reader.is_some() {
            self.drain_available();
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
struct ProcessInfo {
    pid: u32,
    ppid: u32,
    pgid: i32,
    start: String,
    command: String,
}

fn peer_matches_managed_identity_or_descendant(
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
        let Ok(inventory) = process_inventory() else {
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
    let inventory = process_inventory().ok()?;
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
        let inventory = process_inventory()?;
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
                if !same_process_start(&native_start_marker(current)?, &process.start) {
                    bail!("cmux restarted during pairing")
                }
                let proof = Self {
                    pid: current,
                    start,
                    executable,
                    service_boot: service_boot.into(),
                };
                let refreshed = process_inventory()?;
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
fn paired_generation_start(pid: u32) -> Result<String> {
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
        bail!("Cannot establish the exact cmux kernel generation")
    }
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid
        || info.pbi_uid != unsafe { libc::geteuid() }
        || info.pbi_start_tvsec == 0
    {
        bail!("cmux kernel process identity is unavailable or belongs to another user")
    }
    Ok(format!(
        "{}:{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(not(target_os = "macos"))]
fn paired_generation_start(_pid: u32) -> Result<String> {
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
        reason: String,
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
    fn proven(error: impl std::fmt::Display) -> Self {
        Self::ProvenNondelivery {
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
                inventory_unavailable: Some(error),
                ..
            } => Some(&**error),
            _ => None,
        }
    }
}

impl Supervisor {
    pub(crate) fn spawn_conversation(
        &self,
        session: &str,
        conversation: &str,
        generation: &str,
        operation: &str,
        prepared: crate::providers::codex_app_server::PreparedConversation,
        supervision_executable: &std::path::Path,
        resume_thread: Option<String>,
    ) -> Result<()> {
        use std::process::Stdio;
        if self.store.compatibility_bundles.is_synthetic() {
            bail!("Synthetic compatibility cannot launch a native conversation.")
        }
        let owner = SessionOwner::Conversation(conversation.to_owned());
        if self.store.session_owner(session)? != owner {
            bail!("Conversation session owner changed before launch.")
        }
        let boot = system_boot_identity()?;
        let anchor_root = self.transcripts_root.join(".launch-anchors");
        std::fs::create_dir_all(&anchor_root)?;
        let anchor_path = anchor_root.join(format!("{session}-{generation}.json"));
        if anchor_path.exists() {
            bail!("Conversation launch anchor already exists; this generation cannot be replayed.")
        }
        crate::providers::require_unchanged_artifact(
            &self.store.compatibility_bundles,
            Provider::Codex,
            &prepared.identity.executable_version,
            &prepared.identity.executable,
            "conversation",
        )?;
        self.store
            .mark_session_spawning(session, generation, &boot)?;
        // Use the same app-owned group wrapper as PTY launches, with pipes.
        let mut command = Command::new(supervision_executable);
        command.env_clear();
        for key in [
            "HOME",
            "PATH",
            "SHELL",
            "TMPDIR",
            "USER",
            "LOGNAME",
            "LANG",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .arg("internal-launch")
            .arg("--anchor")
            .arg(&anchor_path)
            .arg("--executable")
            .arg(&prepared.identity.executable.canonical_path)
            .arg("--")
            .args(&prepared.arguments)
            .current_dir(&prepared.identity.repository_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                self.store
                    .conversation_proven_spawn_failure(conversation, session)?;
                return Err(error).context("start local conversation wrapper");
            }
        };
        let root_pid = child.id();
        // The Child stays locally owned until either the complete live handle
        // or a cleanup-only handle is installed. No post-spawn `?` escapes it.
        let root_start = native_start_marker(root_pid);
        let mut cleanup_identity = None;
        let setup = (|| -> Result<_> {
            let root_start = root_start.as_ref().map_err(|error| anyhow!("{error:#}"))?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let (leader, provider) = loop {
                if let Ok(bytes) = std::fs::read(&anchor_path) {
                    if bytes.len() > 16 * 1024 {
                        bail!("Conversation launch handshake is oversized")
                    }
                    match serde_json::from_slice::<LaunchHandshake>(&bytes)? {
                        LaunchHandshake::ProviderSpawned { leader, provider } => {
                            break (leader, provider)
                        }
                        LaunchHandshake::PreProviderSpawnFailed { .. } => {
                            bail!("Conversation wrapper could not start the provider")
                        }
                        LaunchHandshake::ProviderExited { .. } => {
                            bail!("Conversation provider exited during startup")
                        }
                    }
                }
                if child.try_wait()?.is_some() {
                    bail!("Conversation wrapper exited before its handshake")
                }
                if std::time::Instant::now() >= deadline {
                    bail!("Conversation startup acknowledgement is unknown")
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            if leader.pid != root_pid
                || leader.process_group_id != root_pid as i32
                || provider.process_group_id != leader.process_group_id
                || provider.pid == root_pid
                || leader.boot_identity != boot
                || provider.boot_identity != boot
                || !same_process_start(root_start, &leader.native_start_marker)
                || !same_process_start(&native_start_marker(root_pid)?, &leader.native_start_marker)
                || !same_process_start(
                    &native_start_marker(provider.pid)?,
                    &provider.native_start_marker,
                )
            {
                bail!("Conversation process generation does not match its launch anchor")
            }
            let process = ProcessIdentity {
                pid: provider.pid,
                process_group_id: provider.process_group_id,
                native_start_marker: provider.native_start_marker.clone(),
                observed_started_at: Utc::now().to_rfc3339(),
            };
            cleanup_identity = Some((leader.clone(), process.clone()));
            let inventory = self.process_inventory()?;
            if !inventory.iter().any(|p| {
                p.pid == provider.pid && p.ppid == root_pid && p.pgid == leader.process_group_id
            }) {
                bail!("Conversation provider is not an exact child of its owned wrapper")
            }
            self.store
                .record_session_anchor(session, generation, &leader)?;
            let process_json = serde_json::to_string(&process)?;
            self.store.record_session_process(
                session,
                generation,
                &process_json,
                provider.pid,
                &provider.native_start_marker,
                provider.process_group_id,
                root_pid,
                None,
            )?;
            self.store
                .update_session_running(session, generation, &process_json)?;
            let input = child
                .stdin
                .take()
                .context("Conversation input pipe is unavailable")?;
            set_nonblocking(&input).context("configure conversation input")?;
            let stdout = child
                .stdout
                .take()
                .context("Conversation output pipe is unavailable")?;
            let stderr = child
                .stderr
                .take()
                .context("Conversation diagnostic pipe is unavailable")?;
            let sessions = self
                .sessions
                .write()
                .map_err(|_| anyhow!("Supervisor session map unavailable"))?;
            Ok((leader, provider, process, input, stdout, stderr, sessions))
        })();
        let reader_pending = Arc::new(AtomicBool::new(false));
        let make_handle = |child: std::process::Child,
                           leader: ProcessGenerationAnchor,
                           process: ProcessIdentity,
                           conversation_input,
                           known| {
            Arc::new(SessionHandle {
                session_id: session.into(),
                owner: owner.clone(),
                transcript_epoch: generation.into(),
                process,
                group_leader: leader.clone(),
                child: Mutex::new(Box::new(child)),
                input: Mutex::new(Box::new(std::io::sink())),
                conversation_input: Mutex::new(conversation_input),
                io_boundary: Mutex::new(()),
                known_members: Mutex::new(known),
                first_stop_requested_at: Mutex::new(None),
                codex_helper_image: None,
                codex_helper_identity: Mutex::new(None),
                role_mcp_helper: Mutex::new(None),
                manager_notice: tokio::sync::Notify::new(),
                agy_turn: Mutex::new(None),
                reader_pending: Arc::clone(&reader_pending),
                launch_anchor_cleanup_pending: AtomicBool::new(false),
                _master: Mutex::new(None),
            })
        };
        let (input, stdout, mut stderr) = match setup {
            Ok((leader, provider, process, input, stdout, stderr, mut sessions)) => {
                let known = HashMap::from([
                    (root_pid, leader.native_start_marker.clone()),
                    (provider.pid, provider.native_start_marker.clone()),
                ]);
                let handle = make_handle(child, leader, process, Some(VecDeque::new()), known);
                reader_pending.store(true, Ordering::Release);
                sessions.insert(session.into(), handle);
                (input, stdout, stderr)
            }
            Err(error) => {
                let start = root_start.unwrap_or_default();
                let leader = ProcessGenerationAnchor {
                    pid: root_pid,
                    process_group_id: root_pid as i32,
                    native_start_marker: start.clone(),
                    boot_identity: boot,
                };
                let process = ProcessIdentity {
                    pid: root_pid,
                    process_group_id: root_pid as i32,
                    native_start_marker: start.clone(),
                    observed_started_at: Utc::now().to_rfc3339(),
                };
                let (leader, process) = cleanup_identity.unwrap_or((leader, process));
                let known = HashMap::from([
                    (root_pid, start.clone()),
                    (process.pid, process.native_start_marker.clone()),
                ]);
                let handle = make_handle(child, leader.clone(), process, None, known);
                // Restore the map's single-entry insertion invariant while its
                // exclusive guard is held, keeping exact stop/drain usable.
                let mut sessions = self
                    .sessions
                    .write()
                    .unwrap_or_else(|error| error.into_inner());
                sessions.insert(session.into(), handle);
                self.sessions.clear_poison();
                drop(sessions);
                let _ = self.store.record_session_spawn_uncertainty(
                    session,
                    Some(root_pid),
                    Some(root_pid as i32),
                    &[],
                );
                let _ = self
                    .store
                    .record_session_anchor(session, generation, &leader);
                let _ = self.store.conversation_hold(
                    conversation,
                    "Conversation startup is uncertain; ownership remains held until exact cleanup is verified.",
                );
                // Never signal an unverified/reused PID or group. Reconcile is
                // bounded and releases only after observing exact quiescence.
                if !start.is_empty() {
                    let _ = self.force_stop_exact_managed_process(session);
                    let _ = self.reconcile();
                }
                return Err(error);
            }
        };
        // Diagnostics are drained and discarded. Native stderr can contain
        // account/configuration material and is never a transcript or API event.
        let supervisor = self.clone();
        let conversation_id = conversation.to_owned();
        let diagnostic_supervisor = self.clone();
        let diagnostic_conversation = conversation.to_owned();
        let diagnostic_generation = generation.to_owned();
        let diagnostic_session = session.to_owned();
        let started = std::thread::Builder::new()
            .name(format!("conversation-stderr-{session}"))
            .spawn(move || {
                let mut buffer = [0_u8; 4096];
                loop {
                    match stderr.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            let _ = diagnostic_supervisor.store.conversation_hold_generation(
                                &diagnostic_conversation,
                                &diagnostic_generation,
                                "The native diagnostic pipe failed; inspect this conversation before continuing.",
                            );
                            let _ = diagnostic_supervisor.interrupt_once(&diagnostic_session);
                            break;
                        }
                    }
                }
            });
        if let Err(error) = started {
            tracing::error!(session_id = %session, %error, "Conversation diagnostic reader could not start");
            let _ = self.store.conversation_hold(
                conversation,
                "Conversation diagnostics could not be drained.",
            );
            reader_pending.store(false, Ordering::Release);
            let _ = self.force_stop_exact_managed_process(session);
            let _ = self.reconcile();
            bail!("Conversation diagnostic reader could not start")
        }
        let tracked_session = session.to_owned();
        let tracked_generation = generation.to_owned();
        let tracked_operation = operation.to_owned();
        let reader_completion = Arc::clone(&reader_pending);
        let start = std::thread::Builder::new()
            .name(format!("conversation-stdout-{session}"))
            .spawn(move || {
                let _pending = ReaderPending(reader_completion);
                supervisor.run_conversation_reader(
                    input,
                    stdout,
                    &tracked_session,
                    &conversation_id,
                    &tracked_generation,
                    &tracked_operation,
                    &prepared,
                    resume_thread.as_deref(),
                );
            });
        if let Err(error) = start {
            tracing::error!(session_id = %session, %error, "Conversation output reader could not start");
            let _ = self
                .store
                .conversation_hold(conversation, "Conversation output reader could not start.");
            reader_pending.store(false, Ordering::Release);
            let _ = self.force_stop_exact_managed_process(session);
            let _ = self.reconcile();
            bail!("Conversation output reader could not start")
        }
        Ok(())
    }

    pub(crate) fn send_conversation(
        &self,
        session: &str,
        conversation: &str,
        generation: &str,
        operation: &str,
        effort: &str,
    ) -> Result<()> {
        let handle = self.handle(session)?;
        let receipt =
            self.queue_conversation_turn(&handle, conversation, generation, operation, effort)?;
        if receipt.recv().is_err() {
            self.store.conversation_hold_generation(
                conversation,
                generation,
                "The message may have been delivered; it will not be sent again.",
            )?;
            bail!("Conversation message delivery is unknown. Inspect before retrying.")
        }
        Ok(())
    }

    fn queue_conversation_turn(
        &self,
        handle: &SessionHandle,
        conversation: &str,
        generation: &str,
        operation: &str,
        effort: &str,
    ) -> Result<mpsc::Receiver<()>> {
        let _boundary = conversation_io_boundary(handle)?;
        self.verify_process(handle)?;
        if handle.owner != SessionOwner::Conversation(conversation.into())
            || handle.transcript_epoch != generation
        {
            bail!("Conversation process generation changed")
        }
        let (thread, input, kind, turn) =
            self.store
                .conversation_send_intent(conversation, generation, operation)?;
        let frame = crate::providers::codex_app_server::turn_request(
            operation,
            &thread,
            &input,
            effort,
            if kind == "steer" {
                turn.as_deref()
            } else {
                None
            },
        );
        queue_conversation_frame(handle, &frame).or_else(|error| {
            self.store.conversation_hold_generation(
                conversation,
                generation,
                "The message may have been delivered; it will not be sent again.",
            )?;
            Err(error.context("Conversation message delivery is unknown. Inspect before retrying."))
        })
    }

    pub(crate) fn interrupt_conversation(
        &self,
        session: &str,
        conversation: &str,
        generation: &str,
        operation: &str,
    ) -> Result<bool> {
        let handle = self.handle(session)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("Conversation I/O unavailable"))?;
        self.verify_process(&handle)?;
        if handle.owner != SessionOwner::Conversation(conversation.into())
            || handle.transcript_epoch != generation
        {
            bail!("Conversation process generation changed")
        }
        if let Some(frame) =
            self.store
                .conversation_interrupt_send_intent(conversation, generation, operation)?
        {
            let receipt = queue_conversation_frame(&handle, &frame)?;
            drop(_boundary);
            receipt
                .recv()
                .context("Conversation interrupt ended before delivery")?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn disconnect_idle_conversation(
        &self,
        operation: &str,
        request: &serde_json::Value,
        conversation: &str,
        session: &str,
        generation: &str,
    ) -> Result<serde_json::Value> {
        if let Some(receipt) = self.store.conversation_receipt(operation, request)? {
            return Ok(receipt);
        }
        let handle = self.handle(session)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("Conversation I/O unavailable"))?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("Conversation stop state unavailable"))?;
        if handle.owner != SessionOwner::Conversation(conversation.into())
            || handle.transcript_epoch != generation
            || first_stop.is_some()
        {
            bail!("The conversation session changed or is already stopping. Refresh and inspect its outcome.")
        }
        self.verify_process(&handle)?;
        let (result, fresh) = self.store.conversation_reserve_disconnect(
            operation,
            request,
            conversation,
            session,
            generation,
            &serde_json::to_string(&handle.process)?,
        )?;
        if !fresh {
            return Ok(result);
        }
        // Reserve in memory before either verification or delivery can fail.
        // EOF cleanup and replay also consult the durable disconnect receipt.
        *first_stop = Some(std::time::Instant::now());
        let delivered = self
            .verify_process(&handle)
            .and_then(|()| {
                // The same managed group has just been verified under its I/O boundary.
                if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGINT) } != 0 {
                    return Err(std::io::Error::last_os_error())
                        .context("disconnect verified idle conversation");
                }
                Ok(())
            })
            .is_ok();
        self.store
            .conversation_disconnect_delivery(operation, delivered)?;
        self.store
            .conversation_receipt(operation, request)?
            .context(
            "Disconnect receipt is unavailable; refresh and inspect before taking another action.",
        )
    }

    // Only the existing stdout reader completes these requests. Waiter cancellation
    // leaves the exact generation and RPC ownership in this registry.
    #[cfg(test)]
    pub(crate) fn diagnostic_command(
        &self,
        session: &str,
        generation: &str,
        rpc: &str,
        argv: &[String],
        cwd: &std::path::Path,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value> {
        if argv.is_empty() || timeout.is_zero() || timeout > std::time::Duration::from_secs(10) {
            bail!("Invalid bounded diagnostic command")
        }
        let handle = self.handle(session)?;
        let _boundary = handle
            .io_boundary
            .try_lock()
            .map_err(|_| anyhow!("Diagnostic I/O unavailable"))?;
        self.verify_process(&handle)?;
        if !matches!(&handle.owner, SessionOwner::Conversation(_))
            || handle.transcript_epoch != generation
        {
            bail!("Diagnostic conversation generation changed")
        }
        let key = (session.into(), generation.into(), rpc.into());
        let mut pending = self
            .diagnostic_commands
            .lock()
            .map_err(|_| anyhow!("Diagnostic registry unavailable"))?;
        if pending.contains_key(&key) || pending.len() >= 3 {
            bail!("Diagnostic request already owned or allowance exhausted")
        }
        let frame = serde_json::json!({"id":rpc,"method":"command/exec","params":{
            "command":argv,"cwd":cwd,"timeoutMs":timeout.as_millis(),"outputBytesCap":2048
        }});
        pending.insert(key, None);
        drop(pending);
        let receipt = queue_conversation_frame(&handle, &frame)?;
        drop(_boundary);
        receipt
            .recv()
            .context("Diagnostic input ended before delivery")?;
        Ok(
            serde_json::json!({"session_id":session,"generation":generation,"rpc_id":rpc,
            "process":handle.process,"group":handle.group_leader}),
        )
    }

    #[cfg(test)]
    fn route_diagnostic_command(
        &self,
        session: &str,
        generation: &str,
        frame: &[u8],
    ) -> Result<bool> {
        if frame.len() > crate::providers::codex_app_server::MAX_FRAME_BYTES {
            bail!("Diagnostic frame exceeds the native transport bound")
        }
        let value: serde_json::Value = serde_json::from_slice(frame)?;
        if value.get("method").is_some() {
            return Ok(false);
        }
        let Some(id) = value["id"].as_str() else {
            return Ok(false);
        };
        let mut pending = self
            .diagnostic_commands
            .lock()
            .map_err(|_| anyhow!("Diagnostic registry unavailable"))?;
        let Some(result) = pending.get_mut(&(session.into(), generation.into(), id.into())) else {
            return Ok(false);
        };
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Terminal {
            id: String,
            result: Output,
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct Output {
            exit_code: i32,
            stdout: String,
            stderr: String,
        }
        let terminal = serde_json::from_slice::<Terminal>(frame);
        let valid = terminal.as_ref().is_ok_and(|terminal| {
            terminal.id == id
                && terminal.result.stdout.len() <= 2048
                && terminal.result.stderr.len() <= 2048
                && value["result"]["exitCode"] == terminal.result.exit_code
        });
        if result.is_some() || !valid {
            *result = None;
            bail!("Malformed diagnostic terminal response; diagnostic quiescence unknown")
        }
        let body = &value["result"];
        *result = Some(body.clone());
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn diagnostic_result(
        &self,
        session: &str,
        generation: &str,
        rpc: &str,
    ) -> Result<Option<serde_json::Value>> {
        Ok(self
            .diagnostic_commands
            .lock()
            .map_err(|_| anyhow!("Diagnostic registry unavailable"))?
            .get(&(session.into(), generation.into(), rpc.into()))
            .cloned()
            .flatten())
    }

    #[cfg(test)]
    pub(crate) fn diagnostic_pending(&self) -> Result<Vec<(String, String, String)>> {
        Ok(self
            .diagnostic_commands
            .lock()
            .map_err(|_| anyhow!("Diagnostic registry unavailable"))?
            .iter()
            .filter(|(_, result)| result.is_none())
            .map(|(key, _)| key.clone())
            .collect())
    }

    fn run_conversation_reader(
        &self,
        mut input: std::process::ChildStdin,
        stdout: std::process::ChildStdout,
        session: &str,
        conversation: &str,
        generation: &str,
        operation: &str,
        prepared: &crate::providers::codex_app_server::PreparedConversation,
        resume_thread: Option<&str>,
    ) {
        if self
            .read_conversation(
                &mut input,
                stdout,
                session,
                conversation,
                generation,
                operation,
                prepared,
                resume_thread,
            )
            .is_err()
        {
            let _ = self.store.conversation_hold_generation(
                conversation,
                generation,
                "The native conversation outcome is unknown. Refresh and inspect it; the request will not be replayed.",
            );
            let _ = self.interrupt_once(session);
        }
    }

    fn read_conversation(
        &self,
        input: &mut std::process::ChildStdin,
        mut stdout: std::process::ChildStdout,
        session: &str,
        conversation: &str,
        generation: &str,
        operation: &str,
        prepared: &crate::providers::codex_app_server::PreparedConversation,
        resume_thread: Option<&str>,
    ) -> Result<()> {
        use crate::providers::codex_app_server::{self as adapter, Projection};
        let handle = self.handle(session)?;
        let _close_input = ConversationInput(&handle);
        let initialize_id = uuid::Uuid::new_v4().to_string();
        let thread_id = uuid::Uuid::new_v4().to_string();
        let history_id = uuid::Uuid::new_v4().to_string();
        set_nonblocking(input).context("configure conversation input")?;
        set_nonblocking(&stdout).context("configure conversation output")?;
        queue_conversation_frame(&handle, &adapter::initialize(&initialize_id))?;
        let startup_deadline = Instant::now() + CONVERSATION_OPERATION_TIMEOUT;
        let mut turn_deadlines = ConversationTurnDeadlines::default();
        let mut pending = Vec::new();
        let mut buffer = [0_u8; 8192];
        let mut initialized = false;
        let mut bound = false;
        let mut validated_history = Vec::new();
        type PendingEvent = (String, Option<String>, &'static str, serde_json::Value);
        let mut awaiting_ack: HashMap<String, Vec<PendingEvent>> = HashMap::new();
        let mut buffered_count = 0;
        loop {
            let now = Instant::now();
            if !bound && now >= startup_deadline {
                bail!("Conversation startup deadline elapsed")
            }
            turn_deadlines.check_elapsed(&self.store, conversation, generation, now)?;
            let write_deadline = handle
                .conversation_input
                .lock()
                .map_err(|_| anyhow!("Conversation input lock unavailable"))?
                .as_ref()
                .context("Conversation input closed")?
                .front()
                .map(|frame| frame.deadline);
            let timeout = [
                (!bound).then_some(startup_deadline),
                turn_deadlines.next(),
                write_deadline,
            ]
            .into_iter()
            .flatten()
            .min();
            if write_deadline.is_some_and(|deadline| now >= deadline) {
                bail!("Conversation input delivery deadline elapsed")
            }
            let ready = poll_conversation_pipes(
                stdout.as_raw_fd(),
                write_deadline.map(|_| input.as_raw_fd()),
                timeout,
            )?;
            if ready[1] != 0 && ready[0] & libc::POLLHUP == 0 {
                let _boundary = conversation_io_boundary(&handle)?;
                let stopping = handle
                    .first_stop_requested_at
                    .lock()
                    .map_err(|_| anyhow!("Conversation stop state unavailable"))?;
                let current: bool = self.store.lock()?.query_row(
                    "SELECT EXISTS(SELECT 1 FROM conversations WHERE id=?1 AND generation=?2
                      AND binding_valid=1 AND state NOT IN ('history_only','recovery_required'))",
                    rusqlite::params![conversation, generation],
                    |row| row.get(0),
                )?;
                if stopping.is_some() || !current {
                    bail!("Conversation stopped before input delivery completed")
                }
                let mut outgoing = handle
                    .conversation_input
                    .lock()
                    .map_err(|_| anyhow!("Conversation input lock unavailable"))?;
                let queue = outgoing.as_mut().context("Conversation input closed")?;
                let frame = queue.front_mut().context("No pending conversation frame")?;
                if frame.write_available(input)? {
                    let frame = queue
                        .pop_front()
                        .context("No completed conversation frame")?;
                    frame.confirm_delivery(&mut turn_deadlines, Instant::now())?;
                }
            }
            if ready[0] == 0 {
                continue;
            }
            match stdout.read(&mut buffer) {
                Ok(0) => {
                    let _boundary = conversation_io_boundary(&handle)?;
                    let undelivered = handle
                        .conversation_input
                        .lock()
                        .map_err(|_| anyhow!("Conversation input lock unavailable"))?
                        .take()
                        .is_some_and(|queue| !queue.is_empty());
                    if pending.is_empty() {
                        if undelivered {
                            self.store.conversation_hold_generation(
                                conversation,
                                generation,
                                "The native transport closed before input delivery completed.",
                            )?;
                        } else {
                            self.store
                                .conversation_transport_closed(conversation, generation)?;
                        }
                    } else {
                        self.store
                            .conversation_transport_truncated(conversation, generation)?;
                    }
                    let _ = self.interrupt_once(session);
                    return Ok(());
                }
                Ok(count) => pending.extend_from_slice(&buffer[..count]),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    continue
                }
                Err(error) => return Err(error.into()),
            }
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let frame = pending.drain(..=end).collect::<Vec<_>>();
                #[cfg(test)]
                if self.route_diagnostic_command(session, generation, &frame)? {
                    continue;
                }
                let projection = adapter::project(&frame)?;
                if let Projection::Response { id, .. } = &projection {
                    let awaiting_delivery = handle
                        .conversation_input
                        .lock()
                        .map_err(|_| anyhow!("Conversation input lock unavailable"))?
                        .as_ref()
                        .is_some_and(|queue| {
                            queue.iter().any(|frame| frame.id.as_ref() == Some(id))
                        });
                    if awaiting_delivery {
                        bail!("Native response arrived before its request was delivered")
                    }
                }
                match projection {
                    Projection::Response {
                        id,
                        result: _,
                        failed,
                    } if id == initialize_id && !initialized => {
                        if failed {
                            bail!("Native initialization was rejected")
                        }
                        initialized = true;
                        queue_conversation_frame(
                            &handle,
                            &serde_json::json!({"method":"initialized"}),
                        )?;
                        if let Some(thread) = resume_thread {
                            queue_conversation_frame(
                                &handle,
                                &serde_json::json!({"id":history_id,"method":"thread/read","params":{"threadId":thread,"includeTurns":true}}),
                            )?;
                        } else {
                            queue_conversation_frame(
                                &handle,
                                &adapter::thread_request(&thread_id, prepared, None),
                            )?;
                        }
                    }
                    Projection::Response { id, result, failed }
                        if id == history_id && initialized && !bound =>
                    {
                        if failed {
                            bail!("Native history reconciliation is unavailable")
                        }
                        validated_history = self
                            .store
                            .conversation_validate_history(conversation, &result["thread"])?;
                        queue_conversation_frame(
                            &handle,
                            &adapter::thread_request(&thread_id, prepared, resume_thread),
                        )?;
                    }
                    Projection::Response { id, result, failed }
                        if id == thread_id && initialized && !bound =>
                    {
                        if failed {
                            bail!("Native thread admission was rejected")
                        }
                        if result["model"].as_str()
                            != Some(prepared.identity.profile.model.as_str())
                            || result["modelProvider"].as_str() != Some("openai")
                            || result["reasoningEffort"].as_str()
                                != Some(prepared.identity.profile.effort.as_str())
                            || result["cwd"].as_str() != prepared.identity.repository_root.to_str()
                            || result["approvalPolicy"].as_str() != Some("never")
                            || !conversation_network_disabled(&result["sandbox"])
                        {
                            bail!("Native thread settings do not match the admitted conversation identity")
                        }
                        let native = result["thread"]["id"]
                            .as_str()
                            .context("Native thread acknowledgement lacks its identity")?;
                        if resume_thread.is_some_and(|expected| expected != native) {
                            bail!("Native resume returned a different thread")
                        }
                        self.store
                            .conversation_bind_thread(conversation, generation, native)?;
                        bound = true;
                        if resume_thread.is_some() {
                            self.store.conversation_resume_bound(
                                conversation,
                                generation,
                                operation,
                            )?;
                        } else {
                            self.queue_conversation_turn(
                                &handle,
                                conversation,
                                generation,
                                operation,
                                &prepared.identity.profile.effort,
                            )?;
                        }
                    }
                    Projection::Response { id, result, failed } if bound => {
                        self.store.conversation_response(
                            conversation,
                            generation,
                            &id,
                            &result,
                            failed,
                        )?;
                        turn_deadlines.acknowledge(&self.store, conversation, generation, &id)?;
                        if let Some(events) = awaiting_ack.remove(&id) {
                            buffered_count -= events.len();
                            for (thread, turn, kind, payload) in events {
                                self.store.conversation_event(
                                    conversation,
                                    generation,
                                    &thread,
                                    turn.as_deref(),
                                    kind,
                                    &payload,
                                )?;
                                if let ("turn_completed", Some(turn)) = (kind, turn.as_deref()) {
                                    turn_deadlines.complete(turn);
                                }
                            }
                        }
                    }
                    Projection::Response { .. } => bail!("Unexpected native response rejected"),
                    Projection::Event {
                        thread,
                        turn,
                        kind,
                        payload,
                    } if bound => {
                        if self.store.conversation_restored_usage(
                            conversation,
                            generation,
                            &thread,
                            turn.as_deref(),
                            kind,
                            &validated_history,
                        )? {
                            continue;
                        }
                        if let Some(operation) = self.store.conversation_pending_turn_send(
                            conversation,
                            generation,
                            &thread,
                            turn.as_deref(),
                        )? {
                            if buffered_count >= 32 {
                                bail!("Native pre-acknowledgement event limit exceeded")
                            }
                            awaiting_ack
                                .entry(operation)
                                .or_default()
                                .push((thread, turn, kind, payload));
                            buffered_count += 1;
                        } else {
                            self.store.conversation_event(
                                conversation,
                                generation,
                                &thread,
                                turn.as_deref(),
                                kind,
                                &payload,
                            )?;
                            if let ("turn_completed", Some(turn)) = (kind, turn.as_deref()) {
                                turn_deadlines.complete(turn);
                            }
                        }
                    }
                    Projection::Deny {
                        id,
                        thread,
                        turn,
                        method,
                        response,
                    } => {
                        self.store.conversation_native_denial(
                            conversation,
                            generation,
                            &thread,
                            &turn,
                            &id,
                            &method,
                        )?;
                        queue_conversation_frame(&handle, &response)?;
                    }
                    Projection::Ignore | Projection::Event { .. } => {}
                }
            }
            if pending.len() > adapter::MAX_FRAME_BYTES {
                bail!("Native conversation frame exceeds its limit")
            }
            if bound && self.store.conversation_ready_to_stop(conversation)? {
                if let Err(error) = self.interrupt_once(session) {
                    // An exited provider may still have complete frames in the pipe.
                    if self.verify_process(&handle).is_ok() {
                        return Err(error);
                    }
                }
            }
        }
    }

    pub fn new(store: Store, transcripts_root: std::path::PathBuf) -> Self {
        Self {
            #[cfg(test)]
            diagnostic_commands: Arc::new(Mutex::new(HashMap::new())),
            store,
            transcripts_root,
            sessions: Arc::new(RwLock::new(HashMap::new())),
            #[cfg(test)]
            process_inventory_failure: Arc::new(RwLock::new(None)),
            #[cfg(test)]
            synthetic_attachments: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn process_inventory(&self) -> Result<Vec<ProcessInfo>> {
        #[cfg(test)]
        if let Some(reason) = self
            .process_inventory_failure
            .read()
            .map_err(|_| anyhow!("process inventory test seam lock poisoned"))?
            .clone()
        {
            return Err(ProcessInventoryUnavailable(anyhow!("{reason}")).into());
        }
        process_inventory()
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
        let mut managed = None;
        let native_launch;
        let launch = if launch.provider == Provider::Agy {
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
            .map_err(SpawnFailure::proven)?;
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
        let transcript =
            TranscriptSink::create(&self.transcripts_root, session_id, transcript_epoch)
                .map_err(SpawnFailure::proven)?;
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 32,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(SpawnFailure::proven)?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(SpawnFailure::proven)?;
        let writer = pair.master.take_writer().map_err(SpawnFailure::proven)?;
        let boot_identity = system_boot_identity().map_err(SpawnFailure::proven)?;
        let anchor_root = self.transcripts_root.join(".launch-anchors");
        std::fs::create_dir_all(&anchor_root).map_err(SpawnFailure::proven)?;
        let anchor_path = anchor_root.join(format!("{session_id}-{transcript_epoch}.json"));
        match remove_launch_anchor(&anchor_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(SpawnFailure::proven(error)),
        }
        self.store
            .mark_session_spawning_with_schedule_deadline(
                session_id,
                transcript_epoch,
                &boot_identity,
                monotonic_deadline,
                dispatch_enabled,
            )
            .context("persist native spawn intent")
            .map_err(SpawnFailure::proven)?;
        let spawn_baseline = self
            .process_inventory()
            .map_err(SpawnFailure::inventory_unavailable)?;
        if matches!(owner, SessionOwner::RoleGeneration(_)) {
            crate::providers::require_session_profile(
                &*self.store.lock().map_err(SpawnFailure::proven)?,
                &self.store.compatibility_bundles,
                session_id,
                transcript_epoch,
                launch.provider,
            )
            .map_err(SpawnFailure::proven)?;
        }
        let mut startup_capture = StartupCapture::new(
            pair.master.as_ref(),
            transcript.clone(),
            self.store.clone(),
            session_id,
            transcript_epoch,
            &anchor_path,
        )
        .map_err(SpawnFailure::proven)?;
        let mut child = pair
            .slave
            .spawn_command(launch.command(&anchor_path))
            .with_context(|| format!("launch {} in PTY", launch.executable.display()))
            .map_err(SpawnFailure::proven)?;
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
                    child.as_mut(),
                    child_pid,
                    None,
                    "launch wrapper has no observable process group",
                ));
            };
            if wrapper_group == unsafe { libc::getpgrp() } {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child.as_mut(),
                    child_pid,
                    None,
                    "launch wrapper shares the service process group",
                ));
            }
            let wrapper_start = match native_start_marker(wrapper_pid) {
                Ok(start) => start,
                Err(error) => {
                    return Err(self.classify_spawn_failure(
                        &mut startup_capture,
                        child.as_mut(),
                        child_pid,
                        Some(wrapper_group),
                        error,
                    ))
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
                    child.as_mut(),
                    child_pid,
                    Some(wrapper_group),
                    error.context("persist launch wrapper generation anchor"),
                ));
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let (leader_anchor, provider_anchor) =
            loop {
                startup_capture.drain_available();
                match std::fs::read(&anchor_path) {
                    Ok(bytes) => match serde_json::from_slice::<LaunchHandshake>(&bytes) {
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
                                child.as_mut(),
                                child_pid,
                                wrapper_group,
                                reason,
                            ));
                        }
                        Ok(LaunchHandshake::PreProviderSpawnFailed { reason }) => {
                            return Err(self.classify_acknowledged_nondelivery(
                                &mut startup_capture,
                                child.as_mut(),
                                child_pid,
                                wrapper_group,
                                reason,
                            ));
                        }
                        Ok(_) => return Err(self.classify_spawn_failure(
                            &mut startup_capture,
                            child.as_mut(),
                            child_pid,
                            wrapper_group,
                            "launch wrapper reported a different operating-system boot identity",
                        )),
                        Err(error) if std::time::Instant::now() < deadline => {
                            let _ = error;
                        }
                        Err(error) => {
                            return Err(self.classify_spawn_failure(
                                &mut startup_capture,
                                child.as_mut(),
                                child_pid,
                                wrapper_group,
                                format!("launch wrapper anchor is malformed: {error}"),
                            ))
                        }
                    },
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(self.classify_spawn_failure(
                            &mut startup_capture,
                            child.as_mut(),
                            child_pid,
                            wrapper_group,
                            format!("read launch wrapper anchor: {error}"),
                        ))
                    }
                }
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let reason = format!(
                            "launch wrapper exited before provider spawn handshake: {status:?}"
                        );
                        if let Ok(bytes) = std::fs::read(&anchor_path) {
                            if let Ok(LaunchHandshake::PreProviderSpawnFailed { reason }) =
                                serde_json::from_slice::<LaunchHandshake>(&bytes)
                            {
                                return Err(self.classify_acknowledged_nondelivery(
                                    &mut startup_capture,
                                    child.as_mut(),
                                    child_pid,
                                    wrapper_group,
                                    reason,
                                ));
                            }
                        }
                        return Err(if child_pid.is_some() {
                            self.classify_spawn_failure(
                                &mut startup_capture,
                                child.as_mut(),
                                child_pid,
                                wrapper_group,
                                reason,
                            )
                        } else {
                            self.classify_pidless_spawn_failure(
                                &mut startup_capture,
                                child.as_mut(),
                                &spawn_baseline,
                                reason,
                            )
                        });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        return Err(self.classify_spawn_failure(
                            &mut startup_capture,
                            child.as_mut(),
                            child_pid,
                            wrapper_group,
                            format!("inspect launch wrapper before provider exec: {error}"),
                        ))
                    }
                }
                if std::time::Instant::now() >= deadline {
                    if child_pid.is_none() {
                        return Err(self.classify_pidless_spawn_failure(
                            &mut startup_capture,
                            child.as_mut(),
                            &spawn_baseline,
                            "launch wrapper exposed neither its durable anchor nor a portable PID",
                        ));
                    }
                    return Err(self.classify_spawn_failure(
                        &mut startup_capture,
                        child.as_mut(),
                        child_pid,
                        wrapper_group,
                        "launch wrapper did not publish its durable anchor before timeout",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
        let leader_pid = leader_anchor.pid;
        let pid = provider_anchor.pid;
        startup_capture.provider = Some(provider_anchor.clone());
        if leader_anchor.process_group_id <= 0
            || leader_anchor.process_group_id == unsafe { libc::getpgrp() }
            || leader_anchor.pid as i32 != leader_anchor.process_group_id
            || provider_anchor.process_group_id != leader_anchor.process_group_id
            || child_pid.is_some_and(|wrapper| wrapper != leader_anchor.pid)
        {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child.as_mut(),
                Some(leader_pid),
                Some(leader_anchor.process_group_id),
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
                child.as_mut(),
                Some(leader_pid),
                Some(leader_anchor.process_group_id),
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
        if let Err(error) =
            self.store
                .record_session_anchor(session_id, transcript_epoch, &leader_anchor)
        {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child.as_mut(),
                Some(leader_pid),
                Some(process_group_id),
                error.context("persist process-group leader generation anchor"),
            ));
        }
        let inventory = match process_inventory() {
            Ok(inventory) => inventory,
            Err(error) => {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child.as_mut(),
                    Some(leader_pid),
                    Some(process_group_id),
                    format!("{error:#}"),
                ))
            }
        };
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
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child.as_mut(),
                Some(leader_pid),
                Some(process_group_id),
                reason,
            ));
        }
        let leader_start = match native_start_marker(leader_anchor.pid) {
            Ok(marker) => marker,
            Err(error) => {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child.as_mut(),
                    Some(leader_pid),
                    Some(process_group_id),
                    error,
                ));
            }
        };
        if !same_process_start(&leader_start, &leader_anchor.native_start_marker) {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child.as_mut(),
                Some(leader_pid),
                Some(process_group_id),
                "process-group leader no longer matches the launch handshake generation",
            ));
        }
        let native_start_marker = match native_start_marker(pid) {
            Ok(marker) => marker,
            Err(error) => {
                if unsafe { libc::getpgid(pid as libc::pid_t) } <= 0 {
                    startup_capture.drain_until_wrapper_exit(child.as_mut(), deadline);
                }
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child.as_mut(),
                    Some(leader_pid),
                    Some(process_group_id),
                    error,
                ));
            }
        };
        if !same_process_start(&native_start_marker, &provider_anchor.native_start_marker) {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child.as_mut(),
                Some(leader_pid),
                Some(process_group_id),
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
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    child.as_mut(),
                    Some(leader_pid),
                    Some(process_group_id),
                    error,
                ));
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
            None,
        ) {
            return Err(self.classify_spawn_failure(
                &mut startup_capture,
                child.as_mut(),
                Some(leader_pid),
                Some(process_group_id),
                error.context("persist provider process identity"),
            ));
        }
        let mut known_members = HashMap::new();
        known_members.insert(leader_pid, leader_anchor.native_start_marker.clone());
        known_members.insert(pid, native_start_marker);
        let handle = Arc::new(SessionHandle {
            session_id: session_id.to_owned(),
            owner,
            transcript_epoch: transcript_epoch.to_owned(),
            process: process.clone(),
            group_leader: leader_anchor.clone(),
            child: Mutex::new(child),
            input: Mutex::new(writer),
            conversation_input: Mutex::new(None),
            io_boundary: Mutex::new(()),
            known_members: Mutex::new(known_members),
            first_stop_requested_at: Mutex::new(None),
            codex_helper_image,
            codex_helper_identity: Mutex::new(None),
            role_mcp_helper: Mutex::new(None),
            manager_notice: tokio::sync::Notify::new(),
            agy_turn: Mutex::new(managed.map(|m| m.session)),
            reader_pending: Arc::new(AtomicBool::new(true)),
            launch_anchor_cleanup_pending: AtomicBool::new(false),
            _master: Mutex::new(Some(pair.master)),
        });
        match self.sessions.write() {
            Ok(mut sessions) => {
                sessions.insert(session_id.to_owned(), handle.clone());
            }
            Err(_) => {
                let failure = handle.child.lock().map_or_else(
                    |_| SpawnFailure::DeliveryUnknown {
                        reason: "supervisor session and child maps are poisoned".to_owned(),
                        root_pid: Some(leader_pid),
                        process_group_id: Some(process_group_id),
                        members: vec![
                            ObservedProcessIdentity {
                                pid: leader_pid,
                                parent_pid: std::process::id(),
                                process_group_id,
                                native_start_marker: leader_anchor.native_start_marker.clone(),
                            },
                            ObservedProcessIdentity {
                                pid,
                                parent_pid: leader_pid,
                                process_group_id,
                                native_start_marker: process.native_start_marker.clone(),
                            },
                        ],
                    },
                    |mut child| {
                        self.classify_spawn_failure(
                            &mut startup_capture,
                            &mut **child,
                            Some(leader_pid),
                            Some(process_group_id),
                            "supervisor session map poisoned",
                        )
                    },
                );
                return Err(failure);
            }
        }
        let store = self.store.clone();
        let tracked_session = session_id.to_owned();
        let tracked_epoch = transcript_epoch.to_owned();
        let tracked_process = process_json.clone();
        let transcript_root = self.transcripts_root.clone();
        let capture_handle = Arc::clone(&handle);
        startup_capture.drain_available();
        if let Err(error) = std::thread::Builder::new().name(format!("pty-{session_id}")).spawn(move || {
            let _pending = ReaderPending(Arc::clone(&capture_handle.reader_pending));
            let mut buffer = vec![0_u8; 16 * 1024];
            let mut sink_failed = false;
            let mut capture_complete = false;
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => {
                        capture_complete = true;
                        break;
                    }
                    Ok(count) if !sink_failed => match transcript.append(&buffer[..count]) {
                        Ok(Some(frame)) => {
                            if let Err(error) = store.set_transcript_sequence(&tracked_session, &tracked_epoch, frame.sequence) {
                                tracing::warn!(session_id = %tracked_session, error = %error, "transcript cursor persistence failed");
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            sink_failed = true;
                            if let Err(store_error) = store.record_capture_failure(&tracked_session, &tracked_epoch, &format!("transcript sink failure: {error:#}")) {
                                tracing::error!(session_id = %tracked_session, error = %store_error, "capture failure persistence also failed");
                            }
                        }
                    },
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        if let Err(store_error) = store.record_capture_failure(&tracked_session, &tracked_epoch, &format!("PTY read failure: {error}")) {
                            tracing::error!(session_id = %tracked_session, error = %store_error, "capture failure persistence also failed");
                        }
                        break;
                    }
                }
            }
            drop(reader);
            drop(transcript);
            let Ok(_boundary) = capture_handle.io_boundary.lock() else {
                tracing::error!(session_id = %tracked_session, "PTY capture boundary unavailable");
                return;
            };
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
                    Ok(false) => tracing::warn!(session_id = %tracked_session, "PTY capture completion no longer matches the active session binding"),
                    Err(error) => tracing::error!(session_id = %tracked_session, error = %error, "capture completion persistence failed"),
                }
            }
        }) {
            if let Ok(mut sessions) = self.sessions.write() {
                sessions.remove(session_id);
            }
            if let Ok(mut child) = handle.child.lock() {
                return Err(self.classify_spawn_failure(
                    &mut startup_capture,
                    &mut **child,
                    Some(leader_pid),
                    Some(process_group_id),
                    error,
                ));
            }
            return Err(SpawnFailure::DeliveryUnknown {
                reason: format!("PTY reader thread failed and child lock is poisoned: {error}"),
                root_pid: Some(leader_pid),
                process_group_id: Some(process_group_id),
                members: vec![
                    ObservedProcessIdentity {
                        pid: leader_pid,
                        parent_pid: std::process::id(),
                        process_group_id,
                        native_start_marker: leader_anchor.native_start_marker.clone(),
                    },
                    ObservedProcessIdentity {
                        pid,
                        parent_pid: leader_pid,
                        process_group_id,
                        native_start_marker: process.native_start_marker.clone(),
                    },
                ],
            });
        }
        // The accepted reader is now the sole consumer of this PTY stream.
        drop(startup_capture.reader.take());
        let _ = remove_launch_anchor(&anchor_path);
        Ok(process)
    }

    fn classify_spawn_failure(
        &self,
        capture: &mut StartupCapture,
        child: &mut dyn portable_pty::Child,
        root_pid: Option<u32>,
        process_group_id: Option<i32>,
        error: impl std::fmt::Display,
    ) -> SpawnFailure {
        capture.drain_available();
        let diagnostic = capture.exit_diagnostic();
        let mut reason = error.to_string();
        let owned_process_state = self.cleanup_owned_processes(child, root_pid, process_group_id);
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

    fn cleanup_owned_processes(
        &self,
        child: &mut dyn portable_pty::Child,
        root_pid: Option<u32>,
        process_group_id: Option<i32>,
    ) -> OwnedProcessState {
        let safe_group =
            process_group_id.filter(|group| *group > 0 && *group != unsafe { libc::getpgrp() });
        let before = process_inventory();
        if let Ok(inventory) = &before {
            for process in discover_processes(root_pid, safe_group, inventory, &[]) {
                if native_start_marker(process.pid)
                    .is_ok_and(|start| same_process_start(&start, &process.start))
                    && process.pgid != unsafe { libc::getpgrp() }
                {
                    let _ = unsafe { libc::kill(process.pid as libc::pid_t, libc::SIGKILL) };
                }
            }
        }
        if let Some(group) = safe_group {
            let _ = unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        let _ = child.kill();
        let _ = child.wait();
        if root_pid.is_none() && safe_group.is_none() {
            return OwnedProcessState::Uncertain {
                root_pid,
                process_group_id: safe_group,
                members: Vec::new(),
            };
        }
        let known = before
            .as_ref()
            .map(|inventory| discover_processes(root_pid, safe_group, inventory, &[]))
            .unwrap_or_default();
        let after = process_inventory();
        let surviving = after
            .as_ref()
            .map(|inventory| discover_processes(root_pid, safe_group, inventory, &known))
            .unwrap_or_default();
        let mut members = known;
        for process in &surviving {
            if !members
                .iter()
                .any(|member| member.pid == process.pid && member.start == process.start)
            {
                members.push(process.clone());
            }
        }
        let evidence = members
            .into_iter()
            .map(ObservedProcessIdentity::from)
            .collect();
        if before.is_ok() && after.is_ok() && surviving.is_empty() {
            OwnedProcessState::Quiescent {
                root_pid,
                process_group_id: safe_group,
                members: evidence,
            }
        } else {
            OwnedProcessState::Uncertain {
                root_pid,
                process_group_id: safe_group,
                members: evidence,
            }
        }
    }

    fn classify_acknowledged_nondelivery(
        &self,
        capture: &mut StartupCapture,
        child: &mut dyn portable_pty::Child,
        root_pid: Option<u32>,
        process_group_id: Option<i32>,
        reason: impl std::fmt::Display,
    ) -> SpawnFailure {
        let reason = reason.to_string();
        capture.drain_available();
        let owned_process_state = self.cleanup_owned_processes(child, root_pid, process_group_id);
        SpawnFailure::ProvenNondelivery {
            reason,
            owned_process_state,
            inventory_unavailable: None,
        }
    }

    fn classify_pidless_spawn_failure(
        &self,
        capture: &mut StartupCapture,
        child: &mut dyn portable_pty::Child,
        baseline: &[ProcessInfo],
        error: impl std::fmt::Display,
    ) -> SpawnFailure {
        let reason = error.to_string();
        capture.drain_available();
        let mut observed = match process_inventory() {
            Ok(inventory) => newly_spawned_service_descendants(baseline, &inventory),
            Err(_) => Vec::new(),
        };
        for process in &observed {
            if native_start_marker(process.pid)
                .is_ok_and(|start| same_process_start(&start, &process.start))
            {
                let _ = unsafe { libc::kill(process.pid as libc::pid_t, libc::SIGKILL) };
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        if let Ok(inventory) = process_inventory() {
            for process in discover_processes(None, None, &inventory, &observed) {
                if !observed
                    .iter()
                    .any(|member| member.pid == process.pid && member.start == process.start)
                {
                    observed.push(process);
                }
            }
        }
        let root_pid = observed
            .iter()
            .find(|process| process.ppid == std::process::id())
            .map(|process| process.pid);
        let groups = observed
            .iter()
            .map(|process| process.pgid)
            .collect::<HashSet<_>>();
        SpawnFailure::DeliveryUnknown {
            reason,
            root_pid,
            process_group_id: (groups.len() == 1).then(|| *groups.iter().next().unwrap()),
            members: observed
                .into_iter()
                .map(ObservedProcessIdentity::from)
                .collect(),
        }
    }

    pub fn reconcile(&self) -> Result<()> {
        match self.reconcile_attached()? {
            AttachedReconciliation::Complete { .. } => Ok(()),
            AttachedReconciliation::LiveRootUnverified(error) => Err(error),
        }
    }

    pub(crate) fn require_conversation_reader_settled(&self, conversation: &str) -> Result<()> {
        let sessions = self
            .sessions
            .read()
            .map_err(|_| anyhow!("Supervisor session map unavailable"))?;
        if sessions.values().any(|handle| {
            !handle.awaiting_anchor_cleanup()
                && matches!(&handle.owner, SessionOwner::Conversation(id) if id == conversation)
                && handle.conversation_reader_pending()
        }) {
            bail!("This conversation is still processing its final output. Refresh and try again after it settles.")
        }
        Ok(())
    }

    pub(crate) fn reconcile_conversation_quiescence(
        &self,
        operation: &str,
        request: &serde_json::Value,
        conversation: &str,
    ) -> Result<serde_json::Value> {
        let Some(handle) = self.attached_conversation_handle(conversation)? else {
            return self
                .store
                .conversation_reconcile_quiescence(operation, request, conversation);
        };
        let _boundary = conversation_io_boundary(&handle)?;
        let child_reaped = self.verify_attached_conversation_quiescence(&handle)?;
        let result =
            self.store
                .conversation_reconcile_quiescence(operation, request, conversation)?;
        if child_reaped && self.conversation_handle_settled(&handle)? {
            self.remove_settled_handle(&handle)?;
        }
        Ok(result)
    }

    pub(crate) fn reserve_conversation_resume(
        &self,
        operation: &str,
        request: &serde_json::Value,
        conversation: &str,
        identity: &crate::providers::codex_app_server::ConversationNativeIdentity,
    ) -> Result<(serde_json::Value, String)> {
        let handle = self.attached_conversation_handle(conversation)?;
        // Keep the old generation locked through replacement of its reservation.
        let _boundary = handle
            .as_ref()
            .map(|handle| {
                handle
                    .io_boundary
                    .lock()
                    .map_err(|_| anyhow!("session I/O boundary poisoned"))
            })
            .transpose()?;
        if let Some(handle) = &handle {
            self.verify_attached_conversation_quiescence(handle)?;
        }
        self.store
            .conversation_reserve_resume(operation, request, conversation, identity)
    }

    fn attached_conversation_handle(
        &self,
        conversation: &str,
    ) -> Result<Option<Arc<SessionHandle>>> {
        let (session, generation): (Option<String>, String) = self.store.lock()?.query_row(
            "SELECT r.session_id,c.generation FROM conversations c
             LEFT JOIN conversation_reservations r ON r.conversation_id=c.id WHERE c.id=?1",
            [conversation],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let Some(session) = session else {
            return Ok(None);
        };
        let Some(handle) = self.attached_handle(&session)? else {
            return Ok(None);
        };
        if !matches!(&handle.owner, SessionOwner::Conversation(id) if id == conversation)
            || handle.transcript_epoch != generation
        {
            bail!("The attached conversation generation changed before quiescence inspection");
        }
        Ok(Some(handle))
    }

    fn verify_attached_conversation_quiescence(&self, handle: &SessionHandle) -> Result<bool> {
        if handle.conversation_reader_pending() {
            bail!("This conversation is still processing its final output. Refresh and try again after it settles.");
        }
        let child_reaped = handle
            .child
            .lock()
            .map_err(|_| anyhow!("provider child lock poisoned"))?
            .try_wait()?
            .is_some();
        if !self.conversation_handle_settled(handle)? {
            self.sync_conversation_members(handle)?;
            if !child_reaped {
                bail!("The attached conversation child is still running");
            }
        }
        Ok(child_reaped)
    }

    fn sync_conversation_members(&self, handle: &SessionHandle) -> Result<()> {
        if handle.process.native_start_marker.is_empty() {
            bail!("The attached conversation process generation is unknown");
        }
        let inventory = self
            .process_inventory()
            .context("inspect attached conversation processes before settling quiescence")?;
        self.observe_members(handle, &inventory)?;
        if !self.remaining_members(handle, &inventory)?.is_empty() {
            bail!("The attached conversation still has live process members");
        }
        Ok(())
    }

    fn conversation_handle_settled(&self, handle: &SessionHandle) -> Result<bool> {
        let SessionOwner::Conversation(conversation) = &handle.owner else {
            return Ok(false);
        };
        Ok(self.store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions s
             WHERE s.id=?1 AND s.conversation_id=?2 AND s.transcript_epoch=?3
               AND s.recovery_anchor_json=?4
               AND (s.process_identity_json IS NULL OR s.process_identity_json=?5)
               AND s.status='exited' AND s.launch_state='finished'
               AND json_type(s.exit_json,'$.process_group_quiescent')='true'
               AND NOT EXISTS(SELECT 1 FROM conversation_reservations r
                 WHERE r.conversation_id=s.conversation_id AND r.session_id=s.id
                   AND r.state!='released'))",
            rusqlite::params![
                handle.session_id,
                conversation,
                handle.transcript_epoch,
                serde_json::to_string(&handle.group_leader)?,
                serde_json::to_string(&handle.process)?
            ],
            |row| row.get(0),
        )?)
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
            } => match self.process_inventory() {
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
            Ok(mut active) => {
                for session in self.store.conversation_active_sessions()? {
                    if !active.contains(&session) {
                        active.push(session);
                    }
                }
                SessionInventory::Observed(active)
            }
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
        let inventory = match self.process_inventory() {
            Ok(inventory) => inventory,
            Err(error) => return Ok(Err(error)),
        };
        let mut active = Vec::new();
        for handle in self.handles()? {
            let _boundary = conversation_io_boundary(&handle)?;
            if handle.awaiting_anchor_cleanup() || self.conversation_handle_settled(&handle)? {
                continue;
            }
            if handle.process.native_start_marker.is_empty() {
                active.push(handle.session_id.clone());
                continue;
            }
            self.observe_members(&handle, &inventory)?;
            if !self.remaining_members(&handle, &inventory)?.is_empty() {
                active.push(handle.session_id.clone());
            }
        }
        Ok(Ok(active))
    }

    /// A session without a handle in this boot is absent here, which is unknown, not exited.
    pub(crate) fn process_snapshot(&self) -> Result<ProcessSnapshot> {
        let Ok(inventory) = self.process_inventory() else {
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
            .handles()?
            .iter()
            .map(|handle| handle.session_id.clone())
            .collect::<Vec<_>>();
        sessions.sort();
        Ok(sessions)
    }

    fn reconcile_attached(&self) -> Result<AttachedReconciliation> {
        self.store.reconcile_exited_runtime_probes()?;
        let mut unavailable = None;
        let mut inventory_observed = false;
        let mut observed = Vec::new();
        for handle in self.handles_including_anchor_cleanup()? {
            let boundary = if matches!(&handle.owner, SessionOwner::Conversation(_)) {
                match handle.io_boundary.try_lock() {
                    Ok(boundary) => Some(boundary),
                    Err(std::sync::TryLockError::WouldBlock) => continue,
                    Err(std::sync::TryLockError::Poisoned(_)) => {
                        bail!("session I/O boundary poisoned")
                    }
                }
            } else {
                None
            };
            let exit = if handle.awaiting_anchor_cleanup() {
                None
            } else {
                Some(
                    handle
                        .child
                        .lock()
                        .map_err(|_| anyhow!("provider child lock poisoned"))?
                        .try_wait(),
                )
            };
            drop(boundary);
            observed.push((handle, exit));
        }
        let mut pass_inventory = None;
        for (handle, observed_exit) in observed {
            let conversation = matches!(&handle.owner, SessionOwner::Conversation(_));
            let _conversation_boundary = if conversation {
                match handle.io_boundary.try_lock() {
                    Ok(boundary) => Some(boundary),
                    Err(std::sync::TryLockError::WouldBlock) => continue,
                    Err(std::sync::TryLockError::Poisoned(_)) => {
                        bail!("session I/O boundary poisoned")
                    }
                }
            } else {
                None
            };
            if handle.awaiting_anchor_cleanup() {
                self.remove_settled_handle(&handle)?;
                continue;
            }
            let Some(child_exit) = observed_exit else {
                continue;
            };
            if handle.process.native_start_marker.is_empty() {
                // Reaping the owned child cannot prove descendant absence without its generation.
                if let Err(error) = child_exit {
                    tracing::error!(session_id = %handle.session_id, %error, "Could not poll held startup child");
                }
                continue;
            }
            let child_exit = child_exit?;
            if self.conversation_handle_settled(&handle)? {
                if child_exit.is_some() && !handle.conversation_reader_pending() {
                    self.remove_settled_handle(&handle)?;
                }
                continue;
            }
            let inventory = match pass_inventory.get_or_insert_with(|| self.process_inventory()) {
                Ok(inventory) => inventory,
                Err(error) => {
                    let error: anyhow::Error =
                        ProcessInventoryUnavailable(anyhow!("{error:#}")).into();
                    let Some(status) = child_exit.as_ref() else {
                        return Ok(AttachedReconciliation::LiveRootUnverified(error));
                    };
                    if handle.conversation_reader_pending() {
                        unavailable = Some(error);
                        continue;
                    }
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
                // The last stdout frame can settle a request even after the wrapper exits.
                if handle.conversation_reader_pending() {
                    continue;
                }
                let remaining = self.remaining_members(&handle, inventory)?;
                if remaining.is_empty() {
                    let _boundary = if conversation {
                        None
                    } else {
                        Some(
                            handle
                                .io_boundary
                                .lock()
                                .map_err(|_| anyhow!("session I/O boundary poisoned"))?,
                        )
                    };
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
                    let exit = serde_json::json!({
                        "status": format!("{status:?}"), "observed_at": Utc::now().to_rfc3339(),
                        "success": status.success(), "code": status.exit_code(),
                        "output_tail": output_tail,
                        "structured_result_required": true, "process_group_quiescent": true
                    });
                    let recorded = self.store.update_session_observed_exit(
                        &handle.session_id,
                        &handle.transcript_epoch,
                        &process_json,
                        &exit.to_string(),
                    )?;
                    let failed_spawn_cleaned = match &handle.owner {
                        SessionOwner::Conversation(id) if !recorded => {
                            self.store.record_failed_conversation_cleanup(
                                id,
                                &handle.session_id,
                                &handle.transcript_epoch,
                                &handle.group_leader,
                                &exit,
                            )?
                        }
                        _ => false,
                    };
                    if (recorded && conversation)
                        || failed_spawn_cleaned
                        || (!handle.reader_pending.load(Ordering::Acquire)
                            && self.session_capture_settled(&handle, &process_json)?)
                    {
                        self.remove_settled_handle(&handle)?;
                    }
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

    fn mark_attached_exit_ambiguous(&self, handle: &SessionHandle, reason: &str) -> Result<()> {
        let session = self.store.session_json(&handle.session_id)?;
        if !matches!(
            session["status"].as_str(),
            Some("exited" | "recovery_required")
        ) && !self.conversation_handle_settled(handle)?
        {
            self.store
                .mark_session_delivery_ambiguous(&handle.session_id, reason)?;
        }
        Ok(())
    }

    fn remove_settled_handle(&self, handle: &Arc<SessionHandle>) -> Result<()> {
        let conversation = matches!(&handle.owner, SessionOwner::Conversation(_));
        let anchor = self.transcripts_root.join(".launch-anchors").join(format!(
            "{}-{}.json",
            handle.session_id, handle.transcript_epoch
        ));
        let directory_lock = if conversation {
            {
                let sessions = self
                    .sessions
                    .read()
                    .map_err(|_| anyhow!("Supervisor session map unavailable"))?;
                if !sessions
                    .get(&handle.session_id)
                    .is_some_and(|current| Arc::ptr_eq(current, handle))
                {
                    return Ok(());
                }
                handle
                    .launch_anchor_cleanup_pending
                    .store(true, Ordering::Release);
            }
            match crate::cli::try_lock_launch_anchor_directory(&anchor) {
                Ok(lock) => Some(lock),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) => {
                    tracing::warn!(session_id = %handle.session_id, path = %anchor.display(), %error,
                        "Could not lock settled conversation launch anchor; cleanup will retry");
                    return Ok(());
                }
            }
        } else {
            None
        };
        let mut sessions = self
            .sessions
            .write()
            .map_err(|_| anyhow!("Supervisor session map unavailable"))?;
        if !sessions
            .get(&handle.session_id)
            .is_some_and(|current| Arc::ptr_eq(current, handle))
        {
            return Ok(());
        }
        if let Some(_lock) = directory_lock {
            if let Err(error) = std::fs::remove_file(&anchor) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(session_id = %handle.session_id, path = %anchor.display(), %error,
                        "Could not remove settled conversation launch anchor; cleanup will retry");
                    return Ok(());
                }
            }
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
            let attached = self.attached_handle(&receipt.session_id)?;
            if let Some(handle) = attached {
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
                    continue;
                }
            }
            match crate::recovery::observe_session_processes(&self.store, &receipt.session_id)? {
                crate::recovery::SessionProcessObservation::Quiescent(observation) => {
                    self.store.update_session_exit(
                        &receipt.session_id,
                        &receipt.transcript_epoch,
                        &receipt.process_identity_json,
                        &serde_json::json!({
                            "success":true,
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
            let inventory = match self.process_inventory() {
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
                let remaining = self.remaining_members(&handle, &inventory)?;
                if remaining.is_empty() {
                    let observation = serde_json::json!({
                        "source":"attached_child_exit",
                        "status":format!("{status:?}"),
                        "success":status.success(),
                        "code":status.exit_code(),
                        "remaining_exact_members":0
                    });
                    return Ok(
                        if self
                            .store
                            .mark_setup_retained_first_turn_stop_quiescent(receipt, &observation)?
                        {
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
            if self.verify_process(&handle).is_ok() {
                let observation = serde_json::json!({
                    "source":"attached_child_exact_process_live",
                    "pid":handle.process.pid,
                    "process_group_id":handle.process.process_group_id,
                    "native_start_marker":handle.process.native_start_marker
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
            // The process may have exited between try_wait and identity
            // verification. Fall through to a fresh durable OS observation.
        }
        match crate::recovery::observe_session_processes(&self.store, &receipt.session_id)? {
            crate::recovery::SessionProcessObservation::Quiescent(observation) => Ok(
                if self
                    .store
                    .mark_setup_retained_first_turn_stop_quiescent(receipt, &observation)?
                {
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
        purpose: InputLeasePurpose,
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
        if purpose == crate::store::InputLeasePurpose::HumanControl {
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
        self.store.renew_input_lease(
            &binding.session_id,
            lease_secret,
            &serde_json::to_string(&binding.process)?,
            &binding.role_generation_id,
            &expires_at,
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
        let mut access = self.store.attachment_transcript_access(binding)?;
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
                for attempt in 0..5 {
                    self.reconcile_attachment_exit_locked(handle)?;
                    access = self.store.attachment_transcript_access(binding)?;
                    if !matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
                        break;
                    }
                    if attempt < 4 {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                if matches!(access, crate::store::AttachmentTranscriptAccess::Live) {
                    return Err(live_error);
                }
            }
        }
        match access {
            crate::store::AttachmentTranscriptAccess::Live => {}
            // The process is already dead in this state. Keep the immutable
            // binding check, but permit captured bytes to drain only.
            crate::store::AttachmentTranscriptAccess::CaptureDraining => {}
            crate::store::AttachmentTranscriptAccess::CaptureComplete { sequence }
                if after_sequence == sequence
                    && (after_epoch == Some(binding.transcript_epoch.as_str())
                        || (after_epoch.is_none() && sequence == 0)) =>
            {
                return Ok(crate::domain::TranscriptPage {
                    frames: Vec::new(),
                    next_epoch: Some(binding.transcript_epoch.clone()),
                    next_sequence: sequence,
                    has_more: false,
                });
            }
            crate::store::AttachmentTranscriptAccess::CaptureComplete { .. } => {}
        }
        transcript::read_attachment_frames(
            &self.transcripts_root,
            &binding.session_id,
            &binding.transcript_epoch,
            after_epoch,
            after_sequence,
            limit_bytes,
        )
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
            crate::store::require_current_report_reminder(&connection, guidance_id)?;
        }
        let binding = self.establish_attachment_for_guidance(session_id, Some(guidance_id))?;
        self.write_attachment_input_for_guidance(&binding, lease_secret, bytes, Some(guidance_id))
    }

    pub fn write_attachment_input(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        bytes: &[u8],
    ) -> Result<()> {
        self.write_attachment_input_for_guidance(binding, lease_secret, bytes, None)
    }

    fn write_attachment_input_for_guidance(
        &self,
        binding: &AttachmentBinding,
        lease_secret: &str,
        bytes: &[u8],
        guidance_id: Option<&str>,
    ) -> Result<()> {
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
        let handle = self.attachment_handle(binding, reminder.as_deref())?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, reminder.as_deref())?;
        let process_json = serde_json::to_string(&binding.process)?;
        if let Some(guidance) = reminder {
            if !self.native_idle_ready(&binding.session_id)? {
                return Err(crate::store::ReportReminderRefused(
                    "The reminder was cancelled because native work is still active.".into(),
                )
                .into());
            }
            let mut connection = self.store.lock()?;
            // Keep the I/O boundary and IMMEDIATE transaction through the write decision and bytes.
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            crate::store::require_current_report_reminder(&transaction, &guidance)?;
            let exact_lease: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM input_leases WHERE session_id=?1 AND lease_id_hash=?2)",
                rusqlite::params![binding.session_id, crate::auth::hash_secret(lease_secret)],
                |row| row.get(0),
            )?;
            if !exact_lease {
                return Err(crate::store::ReportReminderRefused(
                    "The reminder was cancelled because its input lease was replaced.".into(),
                )
                .into());
            }
            crate::store::verify_input_lease_in(
                &transaction,
                &binding.session_id,
                lease_secret,
                &process_json,
                &binding.role_generation_id,
            )?;
            let mut input = handle
                .input
                .lock()
                .map_err(|_| anyhow!("PTY input lock poisoned"))?;
            input.write_all(bytes)?;
            input.flush()?;
            transaction.commit()?;
            return Ok(());
        }
        self.store.verify_input_lease(
            &binding.session_id,
            lease_secret,
            &process_json,
            &binding.role_generation_id,
        )?;
        let mut input = handle
            .input
            .lock()
            .map_err(|_| anyhow!("PTY input lock poisoned"))?;
        input.write_all(bytes)?;
        input.flush()?;
        Ok(())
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
        if !(10..=300).contains(&rows) || !(20..=500).contains(&cols) {
            bail!("terminal size must be 10..300 rows and 20..500 columns")
        }
        let handle = self.attachment_handle(binding, None)?;
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        self.verify_attachment_binding_locked(&handle, binding, None)?;
        self.store.verify_input_lease(
            &binding.session_id,
            lease_secret,
            &serde_json::to_string(&binding.process)?,
            &binding.role_generation_id,
        )?;
        handle
            ._master
            .lock()
            .map_err(|_| anyhow!("PTY master lock poisoned"))?
            .as_ref()
            .context("This conversation has no terminal to resize")?
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })?;
        Ok(())
    }

    pub fn native_idle_ready(&self, session_id: &str) -> Result<bool> {
        let handle = self.handle(session_id)?;
        self.verify_process(&handle)?;
        let inventory = process_inventory()?;
        self.observe_members(&handle, &inventory)?;
        let members = self.remaining_members(&handle, &inventory)?;
        let inspect = |pid| -> Result<_> {
            Ok((
                native_start_marker(pid)?,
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
        self.verify_process(&handle)?;
        if !reserve(&self.store)? {
            return Ok(false);
        }
        // Reservation is one-shot even if signal delivery becomes uncertain.
        *first_stop = Some(std::time::Instant::now());
        if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGINT) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("stop verified completed provider turn");
        }
        Ok(true)
    }

    pub fn interrupt_once(&self, session_id: &str) -> Result<InterruptOutcome> {
        // An intentional disconnect has its own durable one-delivery boundary,
        // including a failed signal. Transport cleanup must never retry it.
        if self.store.conversation_disconnect_owns_stop(session_id)? {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        let handle = self.handle(session_id)?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        self.verify_process(&handle)?;
        self.store.mark_interrupt_requested(session_id)?;
        if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGINT) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("signal verified provider process group");
        }
        // A failed kernel delivery is not an interrupt receipt. Leave the
        // marker clear so the setup-manager retry path can re-verify this
        // exact handle before it makes one explicit new signal attempt.
        *first_stop = Some(std::time::Instant::now());
        Ok(InterruptOutcome::Requested)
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
        self.verify_process(&handle)?;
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
            let delivered = self.verify_process(&handle).and_then(|()| {
                if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGINT) } != 0 {
                    return Err(std::io::Error::last_os_error()).context("signal failed session");
                }
                Ok(())
            });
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

    pub(crate) fn retry_graceful_stop_exact(&self, session_id: &str) -> Result<()> {
        self.store.mark_interrupt_requested(session_id)?;
        if let Ok(handle) = self.handle(session_id) {
            self.verify_process(&handle)?;
            if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGINT) } == 0 {
                return Ok(());
            }
            let error = std::io::Error::last_os_error();
            self.store.mark_session_delivery_ambiguous(
                session_id,
                &format!("user-authorized graceful-stop retry delivery failed: {error}"),
            )?;
            return Err(error).context("retry signal verified provider process group");
        }
        self.signal_recorded_exact_process(session_id, libc::SIGINT)
    }

    pub(crate) fn signal_schedule_stop(
        &self,
        binding: &crate::domain::ScheduleStopBinding,
        force: bool,
    ) -> Result<()> {
        if binding.process.is_none() {
            let mut connection = self.store.lock()?;
            let tx =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if !crate::recipes::schedule_stop_is_current_in(&tx, binding)? {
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
            return Ok(());
        }
        // Keep registry replacement and turn I/O outside the identity-check/signal interval.
        let sessions = self
            .sessions
            .read()
            .map_err(|_| anyhow!("session registry poisoned"))?;
        let Some(handle) = sessions
            .get(&binding.session_id)
            .filter(|handle| !handle.awaiting_anchor_cleanup())
        else {
            let process = binding
                .process
                .as_ref()
                .ok_or_else(|| anyhow!("Scheduled process identity is unknown"))?;
            {
                let mut connection = self.store.lock()?;
                let tx = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                if !crate::recipes::schedule_stop_is_current_in(&tx, binding)? {
                    bail!("Recorded scheduled stop target changed")
                }
                if !force {
                    let changed = tx.execute(
                        "UPDATE sessions SET interrupt_requested_at=?1
                        WHERE id=?2 AND transcript_epoch=?3 AND interrupt_requested_at IS NULL",
                        rusqlite::params![
                            Utc::now().to_rfc3339(),
                            binding.session_id,
                            binding.transcript_epoch
                        ],
                    )?;
                    if changed == 0 {
                        return Ok(());
                    }
                }
                tx.commit()?;
            }
            let connection = self.store.lock()?;
            if !crate::recipes::schedule_stop_is_current_in(&connection, binding)? {
                bail!("Recorded scheduled target changed immediately before signal")
            }
            if !same_process_start(
                &native_start_marker(process.pid)?,
                &process.native_start_marker,
            ) || unsafe { libc::getpgid(process.pid as libc::pid_t) } != process.process_group_id
            {
                bail!("Recorded scheduled process start identity or group changed")
            }
            let signal = if force { libc::SIGKILL } else { libc::SIGINT };
            if unsafe { libc::kill(-process.process_group_id, signal) } != 0 {
                return Err(std::io::Error::last_os_error())
                    .context("signal recorded exact scheduled invocation");
            }
            return Ok(());
        };
        let _boundary = handle
            .io_boundary
            .lock()
            .map_err(|_| anyhow!("session I/O boundary poisoned"))?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop state poisoned"))?;
        let connection = self.store.lock()?;
        let current = crate::recipes::schedule_stop_is_current_in(&connection, binding)?;
        if !binding.matches_process(&handle.owner, &handle.transcript_epoch, &handle.process)
            || !current
        {
            bail!("Scheduled stop binding no longer matches the exact attached invocation")
        }
        if !force && first_stop.is_some() {
            return Ok(());
        }
        self.verify_process(handle)?;
        if !force {
            *first_stop = Some(std::time::Instant::now());
        }
        let signal = if force { libc::SIGKILL } else { libc::SIGINT };
        if unsafe { libc::kill(-handle.process.process_group_id, signal) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("signal exact scheduled invocation");
        }
        Ok(())
    }

    pub(crate) fn force_stop_exact_managed_process(&self, session_id: &str) -> Result<()> {
        if let Ok(handle) = self.handle(session_id) {
            self.verify_process(&handle)?;
            if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGKILL) } == 0 {
                return Ok(());
            }
            return Err(std::io::Error::last_os_error())
                .context("force stop verified provider process group");
        }
        self.signal_recorded_exact_process(session_id, libc::SIGKILL)
    }

    fn signal_recorded_exact_process(&self, session_id: &str, signal: libc::c_int) -> Result<()> {
        let record = self.store.session_json(session_id)?;
        let process: ProcessIdentity = serde_json::from_value(
            record
                .get("process_identity")
                .cloned()
                .ok_or_else(|| anyhow!("session has no durable managed process identity"))?,
        )
        .context("parse durable managed process identity")?;
        let observed = native_start_marker(process.pid)?;
        if !same_process_start(&observed, &process.native_start_marker) {
            bail!(
                "PID {} no longer matches the durable managed process start identity",
                process.pid
            )
        }
        let group = unsafe { libc::getpgid(process.pid as libc::pid_t) };
        if group != process.process_group_id {
            bail!(
                "PID {} no longer belongs to the durable managed process group",
                process.pid
            )
        }
        if unsafe { libc::kill(-process.process_group_id, signal) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("signal durable exact managed process group");
        }
        Ok(())
    }

    pub(crate) fn retry_setup_manager_interrupt_once(
        &self,
        session_id: &str,
    ) -> Result<InterruptOutcome> {
        let handle = self.handle(session_id)?;
        let mut first_stop = handle
            .first_stop_requested_at
            .lock()
            .map_err(|_| anyhow!("session stop-state lock poisoned"))?;
        if first_stop.is_some() {
            return Ok(InterruptOutcome::AlreadyRequested);
        }
        // This verifies the immutable session PID, process group, and native
        // start marker after the durable failed-delivery hold matched the
        // same stored identity. It is intentionally not a generic retry API.
        self.verify_process(&handle)?;
        // Record that this particular human-authorized retry is being
        // delivered before signalling.  finish_setup_manager_stop restores a
        // truthful recovery_required state if the kernel delivery fails.
        self.store.mark_interrupt_requested(session_id)?;
        if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGINT) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("retry signal verified setup manager process group");
        }
        *first_stop = Some(std::time::Instant::now());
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
        self.verify_process(&handle)?;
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
                if unsafe { libc::kill(-handle.process.process_group_id, libc::SIGINT) } != 0 {
                    return Err(std::io::Error::last_os_error())
                        .context("signal verified provider process group");
                }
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
        self.verify_process(&handle)?;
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
                    handle.process.process_group_id,
                    |process_group_id| {
                        if unsafe { libc::kill(-process_group_id, libc::SIGINT) } == 0 {
                            Ok(())
                        } else {
                            Err(std::io::Error::last_os_error())
                        }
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
        let inventory = process_inventory()?;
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
        peer_matches_managed_identity_or_descendant(peer, &inventory, &managed_members)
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
        let peer_start = native_start_marker(peer_pid)?;
        let inventory = process_inventory()?;
        role_peer.revalidate()?;
        let by_pid = inventory
            .iter()
            .map(|process| (process.pid, process))
            .collect::<HashMap<_, _>>();
        let peer = by_pid
            .get(&peer_pid)
            .copied()
            .ok_or_else(|| anyhow!("role peer PID {peer_pid} is absent from process inventory"))?;
        if !same_process_start(&peer.start, &peer_start) {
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
        self.verify_process(&handle)?;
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
                &native_start_marker(peer.peer_pid)?,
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
                && native_start_marker(helper.identity.pid).is_ok_and(|start| {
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
        let inventory = process_inventory()?;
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
        let Some(helper) = listed.as_mut() else {
            return self.store.release_input_lease(&binding.session_id, lease);
        };
        self.store.verify_input_lease(
            &binding.session_id,
            lease,
            &serde_json::to_string(&binding.process)?,
            &binding.role_generation_id,
        )?;
        self.store.release_input_lease(&binding.session_id, lease)?;
        if !native_start_marker(helper.identity.pid)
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
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND conversation_id IS NULL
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
        let inventory = process_inventory()?;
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
        let mut handles = self.handles_including_anchor_cleanup()?;
        handles.retain(|handle| !handle.awaiting_anchor_cleanup());
        Ok(handles)
    }

    fn handles_including_anchor_cleanup(&self) -> Result<Vec<Arc<SessionHandle>>> {
        Ok(self
            .sessions
            .read()
            .map_err(|_| anyhow!("supervisor session map poisoned"))?
            .values()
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
            .filter(|handle| !handle.awaiting_anchor_cleanup())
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
        let inventory = process_inventory()
            .context("cannot verify attachment process-group quiescence after provider exit")?;
        self.observe_members(handle, &inventory)?;
        if !self.remaining_members(handle, &inventory)?.is_empty() {
            return Ok(());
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
        self.store.update_session_observed_exit(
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
                "source": "attachment_transcript_reconciliation"
            })
            .to_string(),
        )?;
        Ok(())
    }

    fn attachment_generation_matches(
        &self,
        session_id: &str,
        role_generation_id: &str,
    ) -> Result<Option<bool>> {
        Ok(self
            .attached_handle(session_id)?
            .map(|handle| handle.owner.is_role_generation(role_generation_id)))
    }

    fn verify_process(&self, handle: &SessionHandle) -> Result<()> {
        if handle.awaiting_anchor_cleanup() {
            bail!("session {} has already settled", handle.session_id);
        }
        let observed = native_start_marker(handle.process.pid)?;
        if !same_process_start(&observed, &handle.process.native_start_marker) {
            bail!(
                "PID {} no longer matches recorded process start identity",
                handle.process.pid
            )
        }
        let pgid = unsafe { libc::getpgid(handle.process.pid as libc::pid_t) };
        if pgid != handle.process.process_group_id {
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
        if handle.awaiting_anchor_cleanup() {
            return Ok(());
        }
        let mut known = handle
            .known_members
            .lock()
            .map_err(|_| anyhow!("known process member lock poisoned"))?;
        let by_pid = inventory
            .iter()
            .map(|process| (process.pid, process))
            .collect::<HashMap<_, _>>();
        let is_known = |known: &HashMap<u32, String>, process: &ProcessInfo| {
            known
                .get(&process.pid)
                .is_some_and(|start| same_process_start(start, &process.start))
        };
        let mut changed = true;
        while changed {
            changed = false;
            for process in inventory {
                let in_group = process.pgid == handle.process.process_group_id;
                let parent_known = by_pid
                    .get(&process.ppid)
                    .is_some_and(|parent| is_known(&known, parent));
                if (in_group || parent_known) && !is_known(&known, process) {
                    known.insert(process.pid, process.start.clone());
                    changed = true;
                }
            }
        }
        let observed = inventory
            .iter()
            .filter(|process| is_known(&known, process))
            .cloned()
            .collect::<Vec<_>>();
        drop(known);
        let invocation_process_json = serde_json::to_string(&handle.process)?;
        let recovery_anchor_json = matches!(&handle.owner, SessionOwner::Conversation(_))
            .then(|| serde_json::to_string(&handle.group_leader))
            .transpose()?;
        for process in observed {
            self.store.record_session_process(
                &handle.session_id,
                &handle.transcript_epoch,
                &invocation_process_json,
                process.pid,
                &process.start,
                process.pgid,
                process.ppid,
                recovery_anchor_json.as_deref(),
            )?;
        }
        Ok(())
    }

    fn remaining_members(
        &self,
        handle: &SessionHandle,
        inventory: &[ProcessInfo],
    ) -> Result<Vec<ProcessInfo>> {
        if handle.awaiting_anchor_cleanup() {
            return Ok(Vec::new());
        }
        let known = handle
            .known_members
            .lock()
            .map_err(|_| anyhow!("known process member lock poisoned"))?;
        Ok(inventory
            .iter()
            .filter(|process| {
                process.pgid == handle.process.process_group_id
                    || known
                        .get(&process.pid)
                        .is_some_and(|start| same_process_start(start, &process.start))
            })
            .cloned()
            .collect())
    }
}

fn conversation_io_boundary(
    handle: &SessionHandle,
) -> Result<Option<std::sync::MutexGuard<'_, ()>>> {
    matches!(&handle.owner, SessionOwner::Conversation(_))
        .then(|| {
            handle
                .io_boundary
                .lock()
                .map_err(|_| anyhow!("session I/O boundary poisoned"))
        })
        .transpose()
}

fn attachment_matches_handle(binding: &AttachmentBinding, handle: &SessionHandle) -> bool {
    handle.owner.is_role_generation(&binding.role_generation_id)
        && handle.transcript_epoch == binding.transcript_epoch
        && handle.process == binding.process
}

fn deliver_setup_retained_first_turn_signal<F>(
    store: &Store,
    session_id: &str,
    process_group_id: i32,
    signal: F,
) -> Result<()>
where
    F: FnOnce(i32) -> std::io::Result<()>,
{
    if let Err(signal_error) = signal(process_group_id) {
        store.mark_session_delivery_ambiguous(
            session_id,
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
fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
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
fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .with_context(|| format!("inspect executable path for PID {pid}"))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_executable_path(pid: u32) -> Result<std::path::PathBuf> {
    bail!("executable-path inspection is unsupported for PID {pid} on this platform")
}

fn remove_launch_anchor(path: &std::path::Path) -> std::io::Result<()> {
    let _lock = crate::cli::lock_launch_anchor_directory(path)?;
    std::fs::remove_file(path)
}

pub(crate) fn native_start_marker(pid: u32) -> Result<String> {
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

fn process_inventory() -> Result<Vec<ProcessInfo>> {
    read_process_inventory().map_err(|error| ProcessInventoryUnavailable(error).into())
}

fn read_process_inventory() -> Result<Vec<ProcessInfo>> {
    let bytes = bounded_ps_output(
        Command::new("/bin/ps").args(["-axo", "pid=,ppid=,pgid=,lstart=,comm="]),
        StdDuration::from_secs(2),
        4 * 1024 * 1024,
    )?;
    parse_supervisor_process_inventory(&bytes)
}

fn bounded_ps_output(command: &mut Command, timeout: StdDuration, limit: usize) -> Result<Vec<u8>> {
    use std::process::Stdio;
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start process inspection")?;
    let result = (|| -> Result<Vec<u8>> {
        let mut stdout = child
            .stdout
            .take()
            .context("missing process inspection pipe")?;
        set_nonblocking(&stdout)?;
        let mut output = Vec::new();
        let mut buffer = [0_u8; 8192];
        let mut eof = false;
        loop {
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
                    return Ok(output);
                }
            }
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(StdDuration::from_millis(5)),
            );
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn parse_supervisor_process_inventory(bytes: &[u8]) -> Result<Vec<ProcessInfo>> {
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

fn discover_processes(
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

fn newly_spawned_service_descendants(
    baseline: &[ProcessInfo],
    inventory: &[ProcessInfo],
) -> Vec<ProcessInfo> {
    let baseline = baseline
        .iter()
        .map(|process| (process.pid, process.start.clone()))
        .collect::<HashMap<_, _>>();
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let mut observed = inventory
        .iter()
        .filter(|process| {
            process.ppid == std::process::id() && baseline.get(&process.pid) != Some(&process.start)
        })
        .map(|process| (process.pid, process.start.clone()))
        .collect::<HashMap<_, _>>();
    let mut changed = true;
    while changed {
        changed = false;
        for process in inventory {
            let parent_observed = by_pid
                .get(&process.ppid)
                .and_then(|parent| {
                    observed
                        .get(&parent.pid)
                        .map(|start| start == &parent.start)
                })
                .unwrap_or(false);
            if parent_observed && observed.get(&process.pid) != Some(&process.start) {
                observed.insert(process.pid, process.start.clone());
                changed = true;
            }
        }
    }
    inventory
        .iter()
        .filter(|process| observed.get(&process.pid) == Some(&process.start))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_turn_deadline_cannot_expire_partially_written_follow_up() -> Result<()> {
        let store = Store::open(std::path::Path::new(":memory:"))?;
        store.lock()?.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','p','/fixture','repo','base','now','now');
             INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
               VALUES('e','p',1,'{}','config','now','now');
             INSERT INTO conversation_profiles(id,project_id,execution_config_revision_id,profile_json,profile_hash,created_at)
               VALUES('pr','p','e','{}','profile','now');
             INSERT INTO conversation_admissions(id,profile_revision_id,identity_json,identity_hash,state,created_at,updated_at)
               VALUES('a','pr','{}','identity','active','now','now');
             INSERT INTO conversations(id,project_id,admission_id,identity_json,identity_hash,generation,native_thread_id,state,created_at,updated_at)
               VALUES('c','p','a','{}','identity','g','thread','starting','now','now');
             INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,
                 generation,native_thread_id,state,input_json,created_at,updated_at)
               VALUES('first','human_control','first','start','c','g','thread','sending','{}','now','now');",
        )?;
        let frame = |id: &str| {
            let (delivered, receipt) = mpsc::channel();
            let frame = PendingConversationWrite {
                bytes: b"x\n".to_vec(),
                written: 0,
                deadline: Instant::now() + CONVERSATION_WRITE_TIMEOUT,
                method: Some("turn/start".into()),
                id: Some(id.into()),
                delivered,
            };
            (frame, receipt)
        };
        let mut deadlines = ConversationTurnDeadlines::default();
        let now = Instant::now();
        let (mut first, _) = frame("first");
        assert!(first.write_available(&mut std::io::sink())?);
        first.confirm_delivery(&mut deadlines, now)?;
        let old_deadline = deadlines.next().context("first turn deadline missing")?;
        store.conversation_response(
            "c",
            "g",
            "first",
            &serde_json::json!({"turn":{"id":"t1"}}),
            false,
        )?;
        deadlines.acknowledge(&store, "c", "g", "first")?;
        let terminal = serde_json::json!({"status":"completed"});
        store.conversation_event("c", "g", "thread", Some("t1"), "turn_completed", &terminal)?;
        deadlines.complete("t1");
        assert!(deadlines.next().is_none());

        let before_old_deadline = old_deadline - StdDuration::from_millis(1);
        deadlines.check_elapsed(&store, "c", "g", before_old_deadline)?;
        store.lock()?.execute(
            "INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,
                 generation,native_thread_id,state,input_json,created_at,updated_at)
               VALUES('second','human_control','second','submit','c','g','thread','sending','{}','now','now')",
            [],
        )?;
        let (mut second, receipt) = frame("second");
        let mut first_byte = [0_u8; 1];
        let mut partial_output = &mut first_byte[..];
        assert!(!second.write_available(&mut partial_output)?);
        assert_eq!(receipt.try_recv(), Err(mpsc::TryRecvError::Empty));
        let after_old_deadline = old_deadline + StdDuration::from_millis(1);
        deadlines.check_elapsed(&store, "c", "g", after_old_deadline)?;
        deadlines.0.insert(
            "first".into(),
            ConversationTurnDeadline {
                at: old_deadline,
                turn: None,
            },
        );
        deadlines.check_elapsed(&store, "c", "g", after_old_deadline)?;
        assert!(deadlines.next().is_none());
        assert_eq!(receipt.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert!(second.write_available(&mut std::io::sink())?);
        second.confirm_delivery(&mut deadlines, after_old_deadline)?;
        assert_eq!(receipt.try_recv(), Ok(()));
        assert_eq!(
            deadlines.next(),
            Some(after_old_deadline + CONVERSATION_OPERATION_TIMEOUT)
        );

        store.conversation_response(
            "c",
            "g",
            "second",
            &serde_json::json!({"turn":{"id":"t2"}}),
            false,
        )?;
        deadlines.acknowledge(&store, "c", "g", "second")?;
        store.conversation_event("c", "g", "thread", Some("t2"), "turn_completed", &terminal)?;
        deadlines.complete("t2");
        assert!(deadlines.next().is_none());
        let connection = store.lock()?;
        assert_eq!(
            connection.query_row(
                "SELECT state FROM conversation_operations WHERE operation_id='second'",
                [],
                |row| row.get::<_, String>(0),
            )?,
            "completed"
        );
        assert_eq!(
            connection.query_row("SELECT state FROM conversations WHERE id='c'", [], |row| {
                row.get::<_, String>(0)
            },)?,
            "idle"
        );
        Ok(())
    }

    #[test]
    fn conversation_sandbox_requires_read_only_and_boolean_false_or_absent_network() {
        use serde_json::json;
        for sandbox in [
            json!({"type":"readOnly"}),
            json!({"type":"readOnly","networkAccess":false}),
        ] {
            assert!(conversation_network_disabled(&sandbox));
        }
        for sandbox in [
            json!({"type":"readOnly","networkAccess":true}),
            json!({"type":"readOnly","networkAccess":"false"}),
            json!({"type":"readOnly","networkAccess":0}),
            json!({"type":"readOnly","networkAccess":null}),
            json!({"type":"workspaceWrite","networkAccess":false}),
        ] {
            assert!(!conversation_network_disabled(&sandbox), "{sandbox}");
        }
    }

    #[test]
    fn conversation_backpressure_keeps_stdout_readable_and_partial_delivery_ambiguous() -> Result<()>
    {
        use std::fs::File;
        use std::os::fd::FromRawFd;

        fn pipe() -> Result<(File, File)> {
            let mut descriptors = [-1; 2];
            if unsafe { libc::pipe(descriptors.as_mut_ptr()) } < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(unsafe {
                (
                    File::from_raw_fd(descriptors[0]),
                    File::from_raw_fd(descriptors[1]),
                )
            })
        }

        let (_native_stdin, mut input) = pipe()?;
        let (mut output, mut native_stdout) = pipe()?;
        set_nonblocking(&input)?;
        let (delivered, receipt) = mpsc::channel();
        let mut pending = PendingConversationWrite {
            bytes: vec![b'x'; 2 * 1024 * 1024],
            written: 0,
            deadline: Instant::now() + StdDuration::from_secs(2),
            method: None,
            id: None,
            delivered,
        };
        assert!(!pending.write_available(&mut input)?);
        assert!(pending.written > 0);
        assert!(!pending.write_available(&mut input)?);
        assert_eq!(receipt.try_recv(), Err(mpsc::TryRecvError::Empty));

        native_stdout.write_all(b"progress")?;
        let deadline = Instant::now() + StdDuration::from_millis(50);
        pending.deadline = deadline;
        let readiness =
            poll_conversation_pipes(output.as_raw_fd(), Some(input.as_raw_fd()), Some(deadline))?;
        assert_ne!(readiness[0] & libc::POLLIN, 0);
        assert_eq!(readiness[1], 0);
        let mut bytes = [0; 8];
        output.read_exact(&mut bytes)?;
        assert_eq!(&bytes, b"progress");
        while Instant::now() < deadline {
            let readiness = poll_conversation_pipes(
                output.as_raw_fd(),
                Some(input.as_raw_fd()),
                Some(deadline),
            )?;
            assert_eq!(readiness, [0, 0]);
        }
        assert!(pending
            .write_available(&mut input)
            .unwrap_err()
            .to_string()
            .contains("deadline"));
        drop(pending);
        assert_eq!(receipt.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        Ok(())
    }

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
    fn spawn_refuses_an_owner_other_than_the_reserved_row_before_any_effect() {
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
        assert!(!transcripts.exists());
        assert!(supervisor.handles().unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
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
    fn fast_startup_exit_retains_output_without_accepting_or_replaying_launch() {
        use base64::Engine;
        use std::os::unix::fs::PermissionsExt;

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
            conversation_input: Mutex::new(None),
            io_boundary: Mutex::new(()),
            known_members: Mutex::new(HashMap::new()),
            first_stop_requested_at: Mutex::new(None),
            codex_helper_image: None,
            codex_helper_identity: Mutex::new(None),
            role_mcp_helper: Mutex::new(None),
            manager_notice: tokio::sync::Notify::new(),
            agy_turn: Mutex::new(None),
            reader_pending: Arc::new(AtomicBool::new(false)),
            launch_anchor_cleanup_pending: AtomicBool::new(false),
            _master: Mutex::new(None),
        })
    }

    #[test]
    fn manager_notice_wait_is_bound_to_one_invocation() -> Result<()> {
        use futures_util::FutureExt;

        let store = Store::open(std::path::Path::new(":memory:"))?;
        let supervisor = Supervisor::new(store, Default::default());
        let attach = || {
            let handle = make_handle("session", SessionOwner::RoleGeneration("g".into()));
            let mut sessions = supervisor.sessions.write().unwrap();
            sessions.insert("session".into(), handle);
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

    #[test]
    fn contended_launch_anchor_cleanup_leaves_sibling_lookup_available() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "agentpane-anchor-contention-{}",
            uuid::Uuid::new_v4()
        ));
        let anchors = root.join(".launch-anchors");
        std::fs::create_dir_all(&anchors)?;
        let anchor = anchors.join("settled-epoch.json");
        std::fs::write(&anchor, b"anchor")?;
        let supervisor =
            Supervisor::new(Store::open(std::path::Path::new(":memory:"))?, root.clone());
        let settled = make_handle("settled", SessionOwner::Conversation("c".into()));
        let sibling = make_handle("sibling", SessionOwner::RoleGeneration("g".into()));
        {
            let mut sessions = supervisor.sessions.write().unwrap();
            sessions.insert("settled".into(), Arc::clone(&settled));
            sessions.insert("sibling".into(), sibling);
        }
        let lock = crate::cli::lock_launch_anchor_directory(&anchor)?;
        let (send, receive) = mpsc::channel();
        let worker = supervisor.clone();
        let owned = Arc::clone(&settled);
        let cleanup = std::thread::spawn(move || {
            send.send((|| -> Result<_> {
                worker.remove_settled_handle(&owned)?;
                Ok((
                    owned.awaiting_anchor_cleanup(),
                    worker.attached_handle("sibling")?.is_some(),
                ))
            })())
            .unwrap();
        });
        let observed = receive.recv_timeout(StdDuration::from_secs(1));
        let anchor_present = anchor.is_file();
        drop(lock);
        cleanup.join().unwrap();
        assert_eq!(observed??, (true, true));
        assert!(anchor_present);
        supervisor.remove_settled_handle(&settled)?;
        assert!(!anchor.exists());
        let sessions = supervisor.sessions.read().unwrap();
        assert!(!sessions.contains_key("settled"));
        assert!(sessions.contains_key("sibling"));
        drop(sessions);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn failed_conversation_startup_reconciles_without_blocking_siblings() {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;

        for (marker_known, operator_launch_state, obstruct_anchor, reservation_replaced) in [
            (false, None, false, false),
            (true, None, false, false),
            (true, Some("spawning"), false, false),
            (true, Some("spawning"), false, true),
            (true, Some("started"), false, false),
            (true, None, true, false),
        ] {
            let operator_first = operator_launch_state.is_some();
            let started = operator_launch_state == Some("started");
            let root = std::env::temp_dir().join(format!(
                "agentpane-failed-conversation-{}",
                uuid::Uuid::new_v4()
            ));
            let paths = crate::config::InstancePaths::resolve(Some(root.clone())).unwrap();
            paths.create().unwrap();
            let anchors = paths.transcripts.join(".launch-anchors");
            std::fs::create_dir_all(&anchors).unwrap();
            let store = Store::open(&paths.database).unwrap();
            store.lock().unwrap().execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','p','/fixture','repo','base','now','now');
                 INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
                   VALUES('e','p',1,'{}','config','now','now');
                 INSERT INTO conversation_profiles(id,project_id,execution_config_revision_id,profile_json,profile_hash,created_at)
                   VALUES('pr','p','e','{}','profile','now');
                 INSERT INTO conversation_admissions(id,profile_revision_id,identity_json,identity_hash,state,created_at,updated_at)
                   VALUES('admission','pr','{}','identity','active','now','now');
                 INSERT INTO conversations(id,project_id,admission_id,identity_json,identity_hash,generation,state,created_at,updated_at)
                   VALUES('c','p','admission','{}','identity','epoch','recovery_required','now','now');
                 INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                   VALUES('t','p','t','in_progress','now','now');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                   VALUES('a','t','context','implementation','base',1,'running','now','now');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                   VALUES('sibling-g','a','manager','codex',1,1,'running','authority','now','now'),
                         ('overdue-g','a','implementer','codex',1,1,'running','authority','now','now');
                 INSERT INTO sessions(id,conversation_id,role_generation_id,provider,status,launch_config_json,
                     executable_version,transcript_epoch,launch_state,interrupt_requested_at,created_at,updated_at)
                   VALUES('failed','c',NULL,'codex','recovery_required','{}','fixture','epoch','spawning',NULL,'now','now'),
                         ('sibling',NULL,'sibling-g','codex','running','{}','fixture','epoch','started',NULL,'now','now'),
                         ('overdue',NULL,'overdue-g','codex','interrupt_requested','{}','fixture','epoch','started',
                           '2000-01-01T00:00:00Z','now','now');
                 INSERT INTO conversation_reservations(conversation_id,session_id,repository_identity,state,created_at,updated_at)
                   VALUES('c','failed','repo','unknown','now','now');",
            ).unwrap();

            if operator_first || obstruct_anchor {
                store.lock().unwrap().execute_batch(
                    "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
                         max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
                     VALUES('c','c','request','preview','[]',1,1,'running','now','now'),
                           ('unrelated','unrelated','request','preview','[]',1,1,'running','now','now');
                     INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,
                         evidence_key,state,created_at,updated_at)
                     VALUES('c','c',0,'codex','fixture','none','key','reserved','now','now');
                     UPDATE conversation_admissions SET state='probing',probe_invocation_id='c'
                     WHERE id='admission';",
                ).unwrap();
            }

            let app = crate::operations::Application::new(
                paths,
                store.clone(),
                std::env::current_exe().unwrap(),
            )
            .unwrap();
            let supervisor = &app.supervisor;
            let attach = |session: &str, owner, start_known, wait_before_reconcile| {
                let mut child = Command::new("/bin/cat")
                    .process_group(0)
                    .stdin(Stdio::piped())
                    .spawn()
                    .unwrap();
                let pid = child.id();
                let start = if start_known {
                    native_start_marker(pid).unwrap()
                } else {
                    String::new()
                };
                let process = ProcessIdentity {
                    pid,
                    process_group_id: pid as i32,
                    native_start_marker: start.clone(),
                    observed_started_at: Utc::now().to_rfc3339(),
                };
                let anchor = ProcessGenerationAnchor {
                    pid,
                    process_group_id: pid as i32,
                    native_start_marker: start.clone(),
                    boot_identity: system_boot_identity().unwrap(),
                };
                drop(child.stdin.take());
                if wait_before_reconcile {
                    child.wait().unwrap();
                }
                if session == "failed" {
                    store
                        .lock()
                        .unwrap()
                        .execute(
                            "UPDATE sessions SET recovery_anchor_json=?1 WHERE id=?2",
                            rusqlite::params![serde_json::to_string(&anchor).unwrap(), session],
                        )
                        .unwrap();
                    if started {
                        let connection = store.lock().unwrap();
                        connection
                            .execute(
                                "UPDATE sessions SET launch_state='started',process_identity_json=?1
                             WHERE id=?2",
                                rusqlite::params![serde_json::to_string(&process).unwrap(), session],
                            )
                            .unwrap();
                        connection
                            .execute(
                                "UPDATE provider_validation_invocations SET state='running' WHERE id='c'",
                                [],
                            )
                            .unwrap();
                    }
                } else {
                    store
                        .lock()
                        .unwrap()
                        .execute(
                            "UPDATE sessions SET process_identity_json=?1 WHERE id=?2",
                            rusqlite::params![serde_json::to_string(&process).unwrap(), session],
                        )
                        .unwrap();
                }
                supervisor.sessions.write().unwrap().insert(
                    session.into(),
                    Arc::new(SessionHandle {
                        session_id: session.into(),
                        owner,
                        transcript_epoch: "epoch".into(),
                        process,
                        group_leader: anchor,
                        child: Mutex::new(Box::new(child)),
                        input: Mutex::new(Box::new(std::io::sink())),
                        conversation_input: Mutex::new(None),
                        io_boundary: Mutex::new(()),
                        known_members: Mutex::new(HashMap::from([(pid, start)])),
                        first_stop_requested_at: Mutex::new(None),
                        codex_helper_image: None,
                        codex_helper_identity: Mutex::new(None),
                        role_mcp_helper: Mutex::new(None),
                        manager_notice: tokio::sync::Notify::new(),
                        agy_turn: Mutex::new(None),
                        reader_pending: Arc::new(AtomicBool::new(false)),
                        launch_anchor_cleanup_pending: AtomicBool::new(false),
                        _master: Mutex::new(None),
                    }),
                );
                pid
            };
            let failed = attach(
                "failed",
                SessionOwner::Conversation("c".into()),
                marker_known,
                operator_first,
            );
            attach(
                "sibling",
                SessionOwner::RoleGeneration("sibling-g".into()),
                true,
                true,
            );
            let overdue_identity = ProcessIdentity {
                pid: 429496729,
                process_group_id: 429496729,
                native_start_marker: "unverified".into(),
                observed_started_at: "2000-01-01T00:00:00Z".into(),
            };
            store
                .lock()
                .unwrap()
                .execute(
                    "UPDATE sessions SET process_identity_json=?1 WHERE id='overdue'",
                    [serde_json::to_string(&overdue_identity).unwrap()],
                )
                .unwrap();
            let anchor_file = anchors.join("failed-epoch.json");
            if obstruct_anchor {
                std::fs::create_dir(&anchor_file).unwrap();
                std::fs::write(anchor_file.join("obstruction"), "fixture").unwrap();
            } else {
                std::fs::write(&anchor_file, "{}").unwrap();
            }
            if marker_known && !operator_first && !obstruct_anchor {
                let busy = supervisor.attached_handle("failed").unwrap().unwrap();
                busy.child.lock().unwrap().wait().unwrap();
                let held_state = || -> String {
                    store.lock().unwrap().query_row(
                        "SELECT json_array(s.status,s.updated_at,s.exit_json,r.state,r.updated_at)
                         FROM sessions s JOIN conversation_reservations r ON r.session_id=s.id
                         WHERE s.id='failed'",
                        [],
                        |row| row.get(0),
                    ).unwrap()
                };
                let before = held_state();
                std::thread::scope(|scope| {
                    let (send, receive) = std::sync::mpsc::channel();
                    let boundary = busy.io_boundary.lock().unwrap();
                    scope.spawn(move || {
                        let _ = send.send(supervisor.reconcile_attached());
                    });
                    let completed = receive.recv_timeout(std::time::Duration::from_secs(10));
                    drop(boundary);
                    assert!(matches!(
                        completed
                            .expect("reconciliation blocked on conversation I/O")
                            .unwrap(),
                        AttachedReconciliation::Complete {
                            unavailable: None,
                            ..
                        }
                    ));
                });
                assert!(Arc::ptr_eq(
                    &supervisor.attached_handle("failed").unwrap().unwrap(),
                    &busy,
                ));
                assert_eq!(held_state(), before);
                assert!(anchor_file.is_file());
                assert_eq!(store.session_json("sibling").unwrap()["status"], "exited");
                assert_eq!(
                    store.session_json("overdue").unwrap()["status"],
                    "recovery_required"
                );
            }
            let assert_probe_outcome = || {
                let probe_outcome: (String, String, String, bool, bool, i64) = store
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT a.state,i.state,b.state,b.finished_at IS NOT NULL,
                            (SELECT state='running' AND updated_at='now' AND finished_at IS NULL
                             FROM provider_validation_batches WHERE id='unrelated'),
                            (SELECT COUNT(*) FROM provider_observations)
                         FROM conversation_admissions a
                         JOIN provider_validation_invocations i ON i.id=a.probe_invocation_id
                         JOIN provider_validation_batches b ON b.id=i.batch_id
                         WHERE a.id='admission' AND a.evidence_hash IS NULL",
                        [],
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                            ))
                        },
                    )
                    .unwrap();
                assert_eq!(
                    probe_outcome,
                    (
                        "unknown".to_owned(),
                        "delivery_unknown".to_owned(),
                        "finished".to_owned(),
                        true,
                        true,
                        0,
                    ),
                );
            };
            let operator_exit = operator_launch_state.map(|launch_state| {
                let (stored_launch_state, has_identity, invocation_state): (String, bool, String) =
                    store
                        .lock()
                        .unwrap()
                        .query_row(
                            "SELECT s.launch_state,s.process_identity_json IS NOT NULL,i.state
                         FROM sessions s JOIN conversations c ON c.id=s.conversation_id
                         JOIN conversation_admissions a ON a.id=c.admission_id
                         JOIN provider_validation_invocations i ON i.id=a.probe_invocation_id
                         WHERE s.id='failed' AND a.state='probing'",
                            [],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                        )
                        .unwrap();
                assert_eq!(stored_launch_state, launch_state);
                assert_eq!(has_identity, started);
                assert_eq!(
                    invocation_state,
                    if started { "running" } else { "reserved" }
                );
                if !started {
                    let mut descendant = Command::new("/bin/cat")
                        .process_group(0)
                        .stdin(Stdio::piped())
                        .spawn()
                        .unwrap();
                    let pid = descendant.id();
                    let marker = native_start_marker(pid).unwrap();
                    let handle = supervisor.attached_handle("failed").unwrap().unwrap();
                    assert_ne!(pid as i32, handle.process.process_group_id);
                    handle
                        .known_members
                        .lock()
                        .unwrap()
                        .insert(pid, marker.clone());
                    let error = app
                        .conversation_operation(
                            crate::providers::codex_app_server::ConversationOperation::Reconcile {
                                operation_id: "operator-live-descendant".into(),
                                conversation_id: "c".into(),
                            },
                        )
                        .unwrap_err();
                    assert!(
                        error.to_string().contains("still has live process members"),
                        "{error:#}"
                    );
                    let recorded_start: String = store.lock().unwrap().query_row(
                        "SELECT native_start_marker FROM session_processes WHERE session_id='failed'
                           AND pid=?1 AND process_group_id=?1",
                        [pid],
                        |row| row.get(0),
                    ).unwrap();
                    assert!(same_process_start(&recorded_start, &marker));
                    let error = store
                        .conversation_reconcile_quiescence(
                            "store-live-descendant",
                            &serde_json::json!({"conversation_id":"c"}),
                            "c",
                        )
                        .unwrap_err();
                    assert!(
                        format!("{error:#}").contains("process identities remain live"),
                        "{error:#}"
                    );
                    assert!(store
                        .lock()
                        .unwrap()
                        .query_row(
                            "SELECT s.status='recovery_required' AND s.exit_json IS NULL
                             AND r.state='unknown' AND a.state='probing' AND i.state='reserved'
                             AND b.state='running'
                         FROM sessions s JOIN conversation_reservations r ON r.session_id=s.id
                         JOIN conversations c ON c.id=r.conversation_id
                         JOIN conversation_admissions a ON a.id=c.admission_id
                         JOIN provider_validation_invocations i ON i.id=a.probe_invocation_id
                         JOIN provider_validation_batches b ON b.id=i.batch_id
                         WHERE s.id='failed'",
                            [],
                            |row| row.get::<_, bool>(0),
                        )
                        .unwrap());
                    drop(descendant.stdin.take());
                    assert!(descendant.wait().unwrap().success());
                }
                let result = store
                    .conversation_reconcile_quiescence(
                        "operator-reconcile",
                        &serde_json::json!({"conversation_id":"c"}),
                        "c",
                    )
                    .unwrap();
                assert_eq!(result["reservation"], "released");
                assert_probe_outcome();
                assert!(supervisor.attached_handle("failed").unwrap().is_some());
                assert!(anchor_file.is_file());
                store.session_json("failed").unwrap()["exit"].clone()
            });
            if reservation_replaced {
                store.lock().unwrap().execute_batch(
                    "INSERT INTO sessions(id,conversation_id,provider,status,launch_config_json,
                         executable_version,transcript_epoch,created_at,updated_at)
                     VALUES('resumed','c','codex','launch_reserved','{}','fixture','new-epoch','now','now');
                     UPDATE conversations SET generation='new-epoch',state='reserved' WHERE id='c';
                     UPDATE conversation_reservations SET session_id='resumed',state='reserved'
                     WHERE conversation_id='c' AND session_id='failed' AND state='released';",
                ).unwrap();
            }
            let reuse = (operator_first && !started).then(|| {
                let inventory = supervisor.process_inventory().unwrap();
                let unrelated = inventory
                    .into_iter()
                    .find(|process| process.pid == std::process::id())
                    .unwrap();
                let mut sessions = supervisor.sessions.write().unwrap();
                let handle = sessions.get_mut("failed").unwrap();
                assert!(!handle.awaiting_anchor_cleanup());
                Arc::get_mut(handle).unwrap().process.process_group_id = unrelated.pgid;
                (Arc::clone(handle), unrelated.pid)
            });

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                assert!(matches!(
                    supervisor.reconcile_attached().unwrap(),
                    AttachedReconciliation::Complete {
                        unavailable: None,
                        ..
                    }
                ));
                if unsafe { libc::getpgid(failed as i32) } == -1 {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "failed child was never reaped"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(store.session_json("sibling").unwrap()["status"], "exited");
            assert_eq!(
                store.session_json("overdue").unwrap()["status"],
                "recovery_required"
            );
            if obstruct_anchor {
                assert!(anchor_file.is_dir());
                assert_eq!(store.session_json("failed").unwrap()["status"], "exited");
                assert_probe_outcome();
                let inventory = supervisor.process_inventory().unwrap();
                let unrelated = inventory
                    .iter()
                    .find(|process| process.pid == std::process::id())
                    .unwrap();
                {
                    let mut sessions = supervisor.sessions.write().unwrap();
                    let handle = Arc::get_mut(sessions.get_mut("failed").unwrap()).unwrap();
                    // Model numeric PGID reuse without waiting for the OS to recycle one.
                    handle.process.process_group_id = unrelated.pgid;
                }
                assert!(supervisor.attached_handle("failed").unwrap().is_none());
                assert!(supervisor
                    .handles()
                    .unwrap()
                    .iter()
                    .all(|handle| handle.session_id != "failed"));
                assert!(supervisor
                    .attached_session_ids()
                    .unwrap()
                    .iter()
                    .all(|id| id != "failed"));
                assert!(supervisor.active_session_ids().unwrap().is_empty());
                let drain = app.drain_status().unwrap();
                assert_eq!(drain["active"], serde_json::json!([]));
                assert_eq!(drain["quiescent"], true);
                {
                    let sessions = supervisor.sessions.read().unwrap();
                    let handle = sessions.get("failed").unwrap();
                    assert!(handle.awaiting_anchor_cleanup());
                    assert!(!handle
                        .known_members
                        .lock()
                        .unwrap()
                        .contains_key(&unrelated.pid));
                }
                assert!(anchor_file.is_dir());
                std::fs::remove_dir_all(&anchor_file).unwrap();
                std::fs::write(&anchor_file, "{}").unwrap();
                assert!(matches!(
                    supervisor.reconcile_attached().unwrap(),
                    AttachedReconciliation::Complete {
                        unavailable: None,
                        ..
                    }
                ));
            }
            if let Some(exit) = operator_exit {
                assert_probe_outcome();
                assert_eq!(store.session_json("failed").unwrap()["exit"], exit);
            }
            if let Some((handle, unrelated_pid)) = reuse {
                assert!(!supervisor.sessions.read().unwrap().contains_key("failed"));
                assert!(!anchor_file.exists());
                assert!(!handle
                    .known_members
                    .lock()
                    .unwrap()
                    .contains_key(&unrelated_pid));
                assert!(!store.lock().unwrap().query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_processes WHERE session_id='failed' AND pid=?1)",
                    [unrelated_pid],
                    |row| row.get::<_, bool>(0),
                ).unwrap());
                if reservation_replaced {
                    let drain = app.drain_status().unwrap();
                    assert_eq!(drain["active"], serde_json::json!(["resumed"]));
                    assert_eq!(drain["quiescent"], false);
                    store.lock().unwrap().execute_batch(
                        "UPDATE sessions SET status='exited',launch_state='finished',
                             exit_json=json_object('process_group_quiescent',json('true')) WHERE id='resumed';
                         UPDATE conversation_reservations SET state='released' WHERE session_id='resumed';
                         UPDATE conversations SET state='idle' WHERE id='c';",
                    ).unwrap();
                }
                assert_eq!(app.drain_status().unwrap()["quiescent"], true);
            }
            let removed = !supervisor.sessions.read().unwrap().contains_key("failed");
            assert_eq!(removed, marker_known);
            assert_eq!(anchor_file.exists(), !marker_known);
            let connection = store.lock().unwrap();
            let outcome: (String, String, String, Option<bool>) = connection.query_row(
                "SELECT c.state,r.state,s.status,json_extract(s.exit_json,'$.failed_spawn_cleanup')
                 FROM conversations c JOIN conversation_reservations r ON r.conversation_id=c.id
                 JOIN sessions s ON s.conversation_id=c.id WHERE c.id='c' AND s.id='failed'",
                [],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
            ).unwrap();
            assert_eq!(
                outcome.0,
                if operator_first {
                    "idle"
                } else {
                    "recovery_required"
                }
            );
            if marker_known {
                assert_eq!(
                    (outcome.1.as_str(), outcome.2.as_str(), outcome.3),
                    ("released", "exited", (!operator_first).then_some(true))
                );
                assert!(connection.query_row(
                    "SELECT json_extract(exit_json,'$.process_group_quiescent') FROM sessions WHERE id='failed'",
                    [], |row| row.get::<_, bool>(0),
                ).unwrap());
            } else {
                assert_eq!(
                    (outcome.1.as_str(), outcome.2.as_str(), outcome.3),
                    ("unknown", "recovery_required", None)
                );
            }
            drop(connection);
            drop(app);
            drop(store);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn conversation_reader_distinguishes_complete_and_truncated_eof() {
        use crate::providers::codex_app_server::{
            ConversationNativeIdentity, ConversationOperation, ConversationProfileRevision,
            PreparedConversation,
        };
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;

        for (mode, delivery, terminal, operator_first, resume_first) in [
            ("complete", "completed", true, false, false),
            ("partial", "unknown", false, false, false),
            ("partial-tail", "completed", true, false, false),
            ("partial", "unknown", false, true, false),
            ("complete", "completed", true, false, true),
        ] {
            let root =
                std::env::temp_dir().join(format!("agentpane-transport-{}", uuid::Uuid::new_v4()));
            let paths = crate::config::InstancePaths::resolve(Some(root.clone())).unwrap();
            paths.create().unwrap();
            let store = Store::open(&paths.database).unwrap();
            let app = crate::operations::Application::new(
                paths,
                store.clone(),
                std::env::current_exe().unwrap(),
            )
            .unwrap();
            let supervisor = &app.supervisor;
            store.lock().unwrap().execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                   VALUES('p','p','/fixture','repo','base','now','now');
                 INSERT INTO execution_config_revisions(id,project_id,revision,config_json,content_hash,approved_at,created_at)
                   VALUES('e','p',1,'{}','config','now','now');
                 INSERT INTO conversation_profiles(id,project_id,execution_config_revision_id,profile_json,profile_hash,created_at)
                   VALUES('pr','p','e','{}','profile','now');
                 INSERT INTO conversation_admissions(id,profile_revision_id,identity_json,identity_hash,state,created_at,updated_at)
                   VALUES('a','pr','{}','identity','active','now','now');
                 INSERT INTO conversations(id,project_id,admission_id,identity_json,identity_hash,generation,state,created_at,updated_at)
                   VALUES('c','p','a','{}','identity','g','reserved','now','now');
                 INSERT INTO sessions(id,conversation_id,provider,status,launch_config_json,executable_version,transcript_epoch,launch_state,created_at,updated_at)
                   VALUES('s','c','codex','running','{}','fixture','g','started','now','now');
                 INSERT INTO conversation_reservations(conversation_id,session_id,repository_identity,state,created_at,updated_at)
                   VALUES('c','s','repo','running','now','now');
                 INSERT INTO conversation_operations(operation_id,actor_key,request_hash,kind,conversation_id,
                     generation,native_thread_id,native_turn_id,state,input_json,created_at,updated_at)
                   VALUES('old','human_control','old','start','c','old-g','thread','turn','completed','{}','earlier','earlier'),
                         ('input','human_control','input','start','c','g',NULL,NULL,'reserved','{\"message\":\"fixture\"}','now','now'),
                         ('other','human_control','other','interrupt','c','g','thread',NULL,'sending','{}','now','now');",
            ).unwrap();
            if operator_first {
                store.lock().unwrap().execute_batch(
                    "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
                         max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
                     VALUES('c','c','request','preview','[]',1,1,'running','now','now'),
                           ('unrelated','unrelated','request','preview','[]',1,1,'running','now','now');
                     INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,
                         evidence_key,state,created_at,updated_at)
                     VALUES('c','c',0,'codex','fixture','none','key','running','now','now');
                     UPDATE conversation_admissions SET state='probing',probe_invocation_id='c' WHERE id='a';",
                ).unwrap();
            }
            let prepared = PreparedConversation {
                identity: ConversationNativeIdentity {
                    executable: image("/bin/sh"),
                    executable_version: "fixture".into(),
                    schema_hash: "fixture".into(),
                    adapter_revision: "fixture".into(),
                    adapter_hash: "fixture".into(),
                    profile: ConversationProfileRevision {
                        id: "pr".into(),
                        project_id: "p".into(),
                        execution_config_revision_id: "e".into(),
                        model: "fixture".into(),
                        effort: "none".into(),
                        instructions: String::new(),
                        instructions_hash: "fixture".into(),
                        profile_hash: "profile".into(),
                    },
                    repository_identity: "repo".into(),
                    repository_root: root.clone(),
                    guidance_hash: "fixture".into(),
                    execution_config_hash: "config".into(),
                    policy_hash: "fixture".into(),
                    credential_contract: "fixture".into(),
                    configuration_hash: "fixture".into(),
                    release_binding: "fixture".into(),
                    instance_id: "fixture".into(),
                    restore_epoch: "fixture".into(),
                },
                arguments: Vec::new(),
                config: Default::default(),
                guidance: String::new(),
            };
            // The seeded independent reply exercises demultiplexing through
            // the production reader without a native provider.
            let mut child = Command::new("/bin/sh")
                .args(["-c", r#"
read_id() {
    IFS= read -r frame || exit 29
    reply_id=$(printf '%s\n' "$frame" | /usr/bin/sed -n 's/^{"id":"\([^"]*\)".*/\1/p')
}
read_id
printf '{"id":"%s","result":{}}\n' "$reply_id"
IFS= read -r initialized || exit 29
read_id
printf '{"id":"%s","result":{"model":"fixture","modelProvider":"openai","reasoningEffort":"none","cwd":%s,"approvalPolicy":"never","sandbox":{"type":"readOnly"},"thread":{"id":"thread"}}}\n' "$reply_id" "$2"
read_id
terminal='{"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":"completed"}}}'
if [ "$1" != partial ]; then printf '%s\n' "$terminal"; fi
printf '{"id":"other","result":{}}\n'
printf '{"id":"%s","result":{"turn":{"id":"turn"}}}\n' "$reply_id"
if [ "$1" = partial ]; then
    printf '%s' "$terminal"
elif [ "$1" = partial-tail ]; then
    printf '{"method":'
fi
exec 1>&-
exec /bin/sleep 5
"#, "fixture", mode])
                .arg(serde_json::to_string(&root).unwrap())
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let pid = child.id();
            let process = ProcessIdentity {
                pid,
                process_group_id: pid as i32,
                native_start_marker: native_start_marker(pid).unwrap(),
                observed_started_at: Utc::now().to_rfc3339(),
            };
            let group_leader = ProcessGenerationAnchor {
                pid,
                process_group_id: process.process_group_id,
                native_start_marker: process.native_start_marker.clone(),
                boot_identity: system_boot_identity().unwrap(),
            };
            store
                .lock()
                .unwrap()
                .execute(
                    "UPDATE sessions SET process_identity_json=?1,recovery_anchor_json=?2 WHERE id='s'",
                    [
                        serde_json::to_string(&process).unwrap(),
                        serde_json::to_string(&group_leader).unwrap(),
                    ],
                )
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let input = child.stdin.take().unwrap();
            let handle = Arc::new(SessionHandle {
                session_id: "s".into(),
                owner: SessionOwner::Conversation("c".into()),
                transcript_epoch: "g".into(),
                known_members: Mutex::new(HashMap::from([(
                    pid,
                    process.native_start_marker.clone(),
                )])),
                process,
                group_leader,
                child: Mutex::new(Box::new(child)),
                input: Mutex::new(Box::new(std::io::sink())),
                conversation_input: Mutex::new(Some(VecDeque::new())),
                io_boundary: Mutex::new(()),
                first_stop_requested_at: Mutex::new(None),
                codex_helper_image: None,
                codex_helper_identity: Mutex::new(None),
                role_mcp_helper: Mutex::new(None),
                manager_notice: tokio::sync::Notify::new(),
                agy_turn: Mutex::new(None),
                reader_pending: Arc::new(AtomicBool::new(true)),
                launch_anchor_cleanup_pending: AtomicBool::new(false),
                _master: Mutex::new(None),
            });
            supervisor
                .sessions
                .write()
                .unwrap()
                .insert("s".into(), Arc::clone(&handle));
            let anchors = supervisor.transcripts_root.join(".launch-anchors");
            std::fs::create_dir_all(&anchors).unwrap();
            let anchor_file = anchors.join("s-g.json");
            std::fs::write(&anchor_file, "{}").unwrap();
            supervisor
                .run_conversation_reader(input, stdout, "s", "c", "g", "input", &prepared, None);
            assert!(
                handle.first_stop_requested_at.lock().unwrap().is_some(),
                "{mode}"
            );
            assert_eq!(
                supervisor.interrupt_once("s").unwrap(),
                InterruptOutcome::AlreadyRequested
            );
            handle.child.lock().unwrap().wait().unwrap();
            crate::recovery::verify_session_quiescent(&store, "s").unwrap();
            if resume_first {
                handle.reader_pending.store(false, Ordering::Release);
                *handle.first_stop_requested_at.lock().unwrap() = None;
                let identity = &prepared.identity;
                let identity_hash =
                    crate::store::json_hash(&serde_json::to_value(identity).unwrap()).unwrap();
                {
                    let connection = store.lock().unwrap();
                    connection.execute(
                        "UPDATE conversations SET identity_hash=?1,state='idle',native_thread_id='thread'
                         WHERE id='c'",
                        [&identity_hash],
                    ).unwrap();
                    connection
                        .execute(
                            "UPDATE conversation_admissions SET identity_hash=?1 WHERE id='a'",
                            [&identity_hash],
                        )
                        .unwrap();
                }
                let reservation =
                    || -> (String, String, String) {
                        store.lock().unwrap().query_row(
                        "SELECT r.session_id,r.state,s.status FROM conversation_reservations r
                         JOIN sessions s ON s.id=r.session_id WHERE r.conversation_id='c'",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    ).unwrap()
                    };
                let before = reservation();
                let request = serde_json::to_value(ConversationOperation::Resume {
                    operation_id: "resume-before-reconciliation".into(),
                    conversation_id: "c".into(),
                })
                .unwrap();
                let (resumed, thread) = std::thread::scope(|scope| {
                    let boundary = handle.io_boundary.lock().unwrap();
                    let (started, ready) = std::sync::mpsc::channel();
                    let (send, receive) = std::sync::mpsc::channel();
                    scope.spawn(move || {
                        started.send(()).unwrap();
                        let _ = send.send(supervisor.reserve_conversation_resume(
                            "resume-before-reconciliation",
                            &request,
                            "c",
                            identity,
                        ));
                    });
                    ready
                        .recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap();
                    assert!(matches!(
                        receive.recv_timeout(std::time::Duration::from_millis(250)),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    ));
                    assert_eq!(reservation(), before);
                    drop(boundary);
                    receive
                        .recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap()
                        .unwrap()
                });
                assert_eq!(thread, "thread");
                assert!(handle.io_boundary.try_lock().is_ok());
                let new_reservation = reservation();
                assert_eq!(resumed["session_id"], new_reservation.0);
                assert_ne!(new_reservation.0, before.0);
                assert_eq!(new_reservation.1, "reserved");
                assert_eq!(new_reservation.2, "launch_reserved");
                let old_exit = store.session_json("s").unwrap()["exit"].to_string();
                assert!(supervisor.conversation_handle_settled(&handle).unwrap());

                supervisor
                    .fail_process_inventory_for_tests(Some("inventory unavailable after resume"));
                // Reach the inventory-failure branch with an exited session lacking boolean proof.
                store.lock().unwrap().execute(
                    "UPDATE sessions SET exit_json=json_set(exit_json,'$.process_group_quiescent',1)
                     WHERE id='s'",
                    [],
                ).unwrap();
                assert!(!supervisor.conversation_handle_settled(&handle).unwrap());
                assert!(matches!(
                    supervisor.reconcile_attached().unwrap(),
                    AttachedReconciliation::Complete {
                        unavailable: Some(_),
                        ..
                    }
                ));
                assert_eq!(store.session_json("s").unwrap()["status"], "exited");
                assert_eq!(reservation(), new_reservation);
                assert!(anchor_file.is_file());

                store
                    .lock()
                    .unwrap()
                    .execute("UPDATE sessions SET exit_json=?1 WHERE id='s'", [&old_exit])
                    .unwrap();
                assert!(matches!(
                    supervisor.reconcile_attached().unwrap(),
                    AttachedReconciliation::Complete {
                        unavailable: None,
                        ..
                    }
                ));
                assert!(!supervisor.sessions.read().unwrap().contains_key("s"));
                assert!(!anchor_file.exists());
                assert_eq!(reservation(), new_reservation);
                std::fs::remove_dir_all(&root).unwrap();
                continue;
            }
            let manual_recovery = || {
                [
                    ConversationOperation::Reconcile {
                        operation_id: "reconcile-pending".into(),
                        conversation_id: "c".into(),
                    },
                    ConversationOperation::Resume {
                        operation_id: "resume-pending".into(),
                        conversation_id: "c".into(),
                    },
                ]
            };
            for operation in manual_recovery() {
                let error = app.conversation_operation(operation).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("still processing its final output"),
                    "{mode}: {error}"
                );
            }
            if operator_first {
                let truncation_reason: String = store
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT i.failure_reason FROM provider_validation_invocations i
                         JOIN provider_validation_batches b ON b.id=i.batch_id
                         JOIN conversation_admissions a ON a.probe_invocation_id=i.id
                         WHERE i.id='c' AND i.state='delivery_unknown' AND i.finished_at IS NULL
                           AND b.state='running' AND a.state='probing'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(truncation_reason.contains("middle of a frame"));
                handle.reader_pending.store(false, Ordering::Release);
                let reconciled = store
                    .conversation_reconcile_quiescence(
                        "reconcile-truncated-probe",
                        &serde_json::json!({"conversation_id":"c"}),
                        "c",
                    )
                    .unwrap();
                assert_eq!(reconciled["reservation"], "released");
                assert!(store.lock().unwrap().query_row(
                    "SELECT a.state='unknown' AND a.evidence_hash IS NULL
                         AND i.state='delivery_unknown' AND i.finished_at IS NOT NULL
                         AND i.failure_reason=?1 AND b.state='finished' AND b.finished_at IS NOT NULL
                         AND EXISTS(SELECT 1 FROM provider_validation_batches
                                    WHERE id='unrelated' AND state='running'
                                      AND updated_at='now' AND finished_at IS NULL)
                         AND NOT EXISTS(SELECT 1 FROM provider_observations)
                     FROM conversation_admissions a
                     JOIN provider_validation_invocations i ON i.id=a.probe_invocation_id
                     JOIN provider_validation_batches b ON b.id=i.batch_id
                     WHERE a.id='a' AND i.id='c' AND b.id='c'",
                    [&truncation_reason],
                    |row| row.get::<_, bool>(0),
                ).unwrap());
                assert!(supervisor.attached_handle("s").unwrap().is_some());
                assert!(anchor_file.is_file());
                supervisor.reconcile().unwrap();
                assert!(!supervisor.sessions.read().unwrap().contains_key("s"));
                assert!(!anchor_file.exists());
                std::fs::remove_dir_all(&root).unwrap();
                continue;
            }
            supervisor.reconcile().unwrap();
            assert_eq!(
                store.session_json("s").unwrap()["status"],
                "interrupt_requested"
            );
            assert_eq!(
                store.conversation_active_sessions().unwrap(),
                vec!["s".to_owned()]
            );
            assert!(anchor_file.exists());
            handle.reader_pending.store(false, Ordering::Release);
            supervisor.reconcile().unwrap();
            assert!(supervisor.handles().unwrap().is_empty());
            assert!(!anchor_file.exists());
            let session = store.session_json("s").unwrap();
            assert_eq!(session["status"], "exited");
            assert_eq!(session["exit"]["app_stop_requested"], true);
            assert_eq!(session["exit"]["process_group_quiescent"], true);
            {
                let connection = store.lock().unwrap();
                let (state, bound, reservation, input, other): (String, bool, String, String, String) =
                    connection.query_row(
                        "SELECT c.state,c.binding_valid,r.state,i.state,o.state
                         FROM conversations c JOIN conversation_reservations r ON r.conversation_id=c.id
                         JOIN conversation_operations i ON i.operation_id='input'
                         JOIN conversation_operations o ON o.operation_id='other' WHERE c.id='c'",
                        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                    ).unwrap();
                assert_eq!(input, delivery, "{mode}");
                assert_eq!(other, "completed", "{mode}");
                assert_eq!(reservation, "released", "{mode}");
                assert_eq!(bound, mode == "complete", "{mode}");
                assert_eq!(
                    state,
                    if bound { "idle" } else { "recovery_required" },
                    "{mode}"
                );
                let projected: Vec<(String, String, String)> = connection
                    .prepare("SELECT generation,native_turn_id,operation_id FROM conversation_events WHERE kind='turn_completed'")
                    .unwrap()
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                    .unwrap().collect::<rusqlite::Result<_>>().unwrap();
                let expected: Vec<(String, String, String)> = if terminal {
                    vec![("g".into(), "turn".into(), "input".into())]
                } else {
                    vec![]
                };
                assert_eq!(projected, expected, "{mode}");
            }
            if mode != "complete" {
                assert!(session["launch_error"]
                    .as_str()
                    .unwrap()
                    .contains("middle of a frame"));
            }
            for operation in manual_recovery() {
                let error = app.conversation_operation(operation).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("still processing its final output"),
                    "{mode}: {error}"
                );
            }
            let reconcile = ConversationOperation::Reconcile {
                operation_id: "reconcile-settled".into(),
                conversation_id: "c".into(),
            };
            let reconciled = app.conversation_operation(reconcile.clone()).unwrap();
            assert_eq!(reconciled["reservation"], "released");
            assert_eq!(reconciled["unknown_delivery_preserved"], mode == "partial");
            assert_eq!(
                app.conversation_operation(reconcile).unwrap()["delivery_state"],
                "completed"
            );

            app.request_drain();
            let error = app
                .conversation_operation(ConversationOperation::Resume {
                    operation_id: "resume-settled".into(),
                    conversation_id: "c".into(),
                })
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("dispatch is stopped, draining, or synthetic"));
            std::fs::remove_dir_all(&root).unwrap();
        }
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
        let error = deliver_setup_retained_first_turn_signal(&store, "s", 42, |_| {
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
            Arc::new(SessionHandle {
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
                conversation_input: Mutex::new(None),
                io_boundary: Mutex::new(()),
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
                launch_anchor_cleanup_pending: AtomicBool::new(false),
                _master: Mutex::new(Some(pty.master)),
            }),
        );
        let unrelated_pty = native_pty_system().openpty(PtySize::default()).unwrap();
        supervisor.sessions.write().unwrap().insert(
            "unrelated".into(),
            Arc::new(SessionHandle {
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
                conversation_input: Mutex::new(None),
                io_boundary: Mutex::new(()),
                known_members: Mutex::new(HashMap::from([(43, "unrelated-start".into())])),
                first_stop_requested_at: Mutex::new(None),
                codex_helper_image: None,
                codex_helper_identity: Mutex::new(None),
                role_mcp_helper: Mutex::new(None),
                manager_notice: tokio::sync::Notify::new(),
                agy_turn: Mutex::new(None),
                reader_pending: Arc::new(AtomicBool::new(false)),
                launch_anchor_cleanup_pending: AtomicBool::new(false),
                _master: Mutex::new(Some(unrelated_pty.master)),
            }),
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
                   VALUES('refused-credential','g-launch','refused-token-hash','[]','2026-01-01T00:00:00Z');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_state,launch_config_json,executable_version,
                   transcript_epoch,created_at,updated_at)
                   VALUES('s-launch','g-launch','codex','launch_reserved','reserved','{}','fixture','launch-epoch',
                   '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
            )
            .unwrap();
        let refused = app
            .supervisor
            .spawn(
                "s-launch",
                &SessionOwner::RoleGeneration("g-launch".into()),
                "launch-epoch",
                &fixture_launch(&root),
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
            conversation_input: Mutex::new(None),
            io_boundary: Mutex::new(()),
            known_members: Mutex::new(HashMap::from([(42, "fixture-start".into())])),
            first_stop_requested_at: Mutex::new(None),
            codex_helper_image: None,
            codex_helper_identity: Mutex::new(None),
            role_mcp_helper: Mutex::new(None),
            manager_notice: tokio::sync::Notify::new(),
            agy_turn: Mutex::new(None),
            reader_pending: Arc::new(AtomicBool::new(false)),
            launch_anchor_cleanup_pending: AtomicBool::new(false),
            _master: Mutex::new(Some(pty.master)),
        });
        app.supervisor
            .sessions
            .write()
            .unwrap()
            .insert("s".into(), handle.clone());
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
                    Arc::new(SessionHandle {
                        session_id: session.into(),
                        owner: SessionOwner::RoleGeneration(generation.into()),
                        transcript_epoch: "epoch".into(),
                        process: process.clone(),
                        group_leader: anchor,
                        child: Mutex::new(child),
                        input: Mutex::new(pty.master.take_writer().unwrap()),
                        conversation_input: Mutex::new(None),
                        io_boundary: Mutex::new(()),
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
                        launch_anchor_cleanup_pending: AtomicBool::new(false),
                        _master: Mutex::new(Some(pty.master)),
                    }),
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
                store.lock().unwrap().execute_batch("CREATE TEMP TRIGGER refuse_continuation BEFORE UPDATE OF status ON attempts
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
        {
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
        let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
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
        supervisor.retry_graceful_stop_exact("s").unwrap();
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
        supervisor.force_stop_exact_managed_process("s").unwrap();
        child.wait().unwrap();
        supervisor.reconcile().unwrap();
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
                Arc::new(SessionHandle {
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
                    conversation_input: Mutex::new(None),
                    io_boundary: Mutex::new(()),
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
                    launch_anchor_cleanup_pending: AtomicBool::new(false),
                    _master: Mutex::new(Some(pty.master)),
                }),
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
                            .write_attachment_input_for_guidance(
                                &binding,
                                &lease,
                                paste.as_bytes(),
                                Some(first_id),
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
            store.lock().unwrap().execute_batch(&format!(
            "CREATE TEMP TRIGGER change_before_reminder_paste AFTER UPDATE OF readiness_state ON sessions
             WHEN NEW.readiness_state='idle_verified'
             BEGIN {mutation} END;",
        )).unwrap();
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
                store.lock().unwrap().execute_batch("CREATE TEMP TRIGGER edit_before_guidance_reservation AFTER UPDATE ON input_leases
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
                let current = roles.retry_ready_guidance().unwrap();
                assert_eq!(current[0]["state"], "written_awaiting_submit");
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
                store
                    .lock()
                    .unwrap()
                    .execute_batch("UPDATE role_generations SET role='implementer';")
                    .unwrap();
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
            "CREATE TEMP TRIGGER disable_before_reminder_enter AFTER UPDATE OF state ON guidance_messages
             WHEN NEW.state='written_awaiting_submit'
             BEGIN UPDATE projects SET settings_json=json_set(settings_json,'$.role_report_reminders',json('false')); END;",
        ).unwrap();
                let uncertain = roles
                    .deliver_guidance(second["guidance_id"].as_str().unwrap())
                    .unwrap_err();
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
        let (session, generation, epoch) = (
            "7a2d3c0f-4b5e-4f60-9b8c-2d3e4f5a6b70",
            "7a2d3c0f-4b5e-4f60-9b8c-2d3e4f5a6b71",
            "7a2d3c0f-4b5e-4f60-9b8c-2d3e4f5a6b72",
        );
        {
            let connection = store.lock().unwrap();
            // The idle check's process record lands the hold between selection and acquisition.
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
                   'managed_process_group_untrusted_payload','2026-01-01T00:00:00Z');
                 CREATE TRIGGER provider_hold_after_selection AFTER INSERT ON session_processes
                 BEGIN
                   INSERT OR IGNORE INTO provider_failure_holds(id,attempt_id,role_generation_id,session_id,
                     transcript_epoch,failure_hook_event_id,failure_kind,attribution,created_at,state)
                   VALUES('hold','a','{generation}','{session}','{epoch}','failure','billing_error',
                     'arrival_order','2026-01-01T00:00:00Z','active');
                 END;"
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
            Arc::new(SessionHandle {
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
                conversation_input: Mutex::new(None),
                io_boundary: Mutex::new(()),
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
                launch_anchor_cleanup_pending: AtomicBool::new(false),
                _master: Mutex::new(Some(pty.master)),
            }),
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
        supervisor.acquire_input(session, "human", 30).unwrap();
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
