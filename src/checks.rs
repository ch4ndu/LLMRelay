use crate::{
    domain::same_process_start,
    operations::CheckedOperationRefused,
    scheduler::run_controls::{checks_held, ChecksHeld},
    snapshot::SnapshotManifest,
    store::{
        browser_launch_receipt_in, reserve_browser_launch_receipt_in, BrowserLaunchReceipt,
        BrowserLaunchReservation, Store,
    },
    supervisor::Supervisor,
    workflow::task_access,
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::{
    collections::{HashMap, VecDeque},
    io::Read,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, ChildStderr, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const PROCESS_INSPECTION_TIMEOUT: Duration = Duration::from_secs(2);
const PROCESS_INSPECTION_LIMIT: usize = 4 * 1024 * 1024;
const INSPECTION_REAP_GRACE: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct InterruptGeneration {
    check_id: String,
    pid: u32,
    start: String,
    group: i32,
    launch_boot: Option<String>,
    anchor: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum CheckInterruptOutcome {
    Issued,
    Pending { reason: String },
    PositivelyStale,
}

#[derive(Default)]
pub(crate) struct CheckInterruptProgress {
    targets: HashMap<InterruptGeneration, CheckInterruptOutcome>,
}

impl CheckInterruptProgress {
    fn attempt(
        &mut self,
        target: InterruptGeneration,
        inspect_and_signal: impl FnOnce() -> CheckInterruptOutcome,
    ) -> bool {
        if matches!(
            self.targets.get(&target),
            Some(CheckInterruptOutcome::Issued | CheckInterruptOutcome::PositivelyStale)
        ) {
            return false;
        }
        let outcome = inspect_and_signal();
        let issued = matches!(outcome, CheckInterruptOutcome::Issued);
        self.targets.insert(target, outcome);
        issued
    }

    pub(crate) fn pending(&self) -> bool {
        self.targets
            .values()
            .any(|value| matches!(value, CheckInterruptOutcome::Pending { .. }))
    }

    pub(crate) fn snapshot(&self) -> Vec<serde_json::Value> {
        self.targets
            .iter()
            .map(|(target, outcome)| {
                serde_json::json!({
                    "check_id":target.check_id,"pid":target.pid,"start_marker":target.start,
                    "process_group":target.group,"outcome":outcome
                })
            })
            .collect()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckSpec {
    pub executable: PathBuf,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_version")]
    pub suite_version: i64,
    #[serde(default = "default_cwd")]
    pub cwd: PathBuf,
}
fn default_timeout() -> u64 {
    900
}
fn default_version() -> i64 {
    1
}
fn default_cwd() -> PathBuf {
    PathBuf::from(".")
}

fn browser_check_run_result(result: BrowserCheckRun) -> Result<serde_json::Value> {
    match result {
        BrowserCheckRun::Started(result) | BrowserCheckRun::Existing(result) => Ok(result),
    }
}

fn running_check_result(id: &str, attempt: &str, candidate: &str) -> serde_json::Value {
    serde_json::json!({
        "check_id":id,"attempt_id":attempt,"candidate_hash":candidate,
        "state":"running","browser_wait":"reservation_and_spawn_only",
    })
}

#[derive(Clone)]
struct ScheduledCheckLimit {
    occurrence: String,
    grant: String,
    task: String,
    attempt: String,
    wall_deadline: chrono::DateTime<Utc>,
    monotonic_deadline: Instant,
    command_deadline: Instant,
}

impl ScheduledCheckLimit {
    fn require_runtime(&self) -> Result<()> {
        if Utc::now() >= self.wall_deadline || Instant::now() >= self.monotonic_deadline {
            bail!("The original scheduled runtime allowance has ended")
        }
        Ok(())
    }
}

struct SelectedCheckBinding {
    schedule_limit: Option<ScheduledCheckLimit>,
    check_id: String,
    selected_revision: i64,
    inputs_hash: String,
    acceptance_coverage: String,
    authority: SelectedCheckAuthority,
    exact_command_hash: String,
    scope_hash: String,
}

#[derive(Clone)]
enum SelectedCheckAuthority {
    Exact(String),
    TaskAccess {
        grant_id: String,
        single_agent: bool,
    },
    Family {
        id: String,
        revision: i64,
        origin_authorization_id: Option<String>,
    },
    /// A `workflow_check_authorizations` row of a Single agent run.
    SingleAgent(String),
}

impl SelectedCheckBinding {
    /// Resolve the exact command again so a later denial, a replaced selection
    /// or a revoked task grant wins even during candidate verification.
    fn require_task_access(
        &self,
        connection: &rusqlite::Connection,
        attempt: &str,
        grant_id: &str,
        single_agent: bool,
    ) -> Result<()> {
        let current = if single_agent {
            let identity = single_agent_check_identity(connection, attempt, &self.check_id)?
                .ok_or_else(|| anyhow!("The task's check selection changed before launch"))?;
            identity.command_hash == self.exact_command_hash
                && identity.scope_hash == self.scope_hash
                && matches!(
                    single_agent_check_authorization(connection, attempt, &self.check_id, &identity)?,
                    SingleAgentCheckAuthorization::TaskAccess(id) if id == grant_id
                )
        } else {
            matches!(
                trip_selected_authority_on(connection, attempt, &self.check_id, Some(self))?,
                Some(SelectedCheckAuthority::TaskAccess { grant_id: id, .. }) if id == grant_id
            )
        };
        if !current {
            bail!("Task access or the selected check changed. Review the task before continuing.")
        }
        Ok(())
    }
}

/// End fences all checks. Grant withdrawal stops only checks that relied on it.
fn task_check_stopped(connection: &rusqlite::Connection, attempt: &str, run: &str) -> Result<bool> {
    if crate::workflow::end::blocks_attempt(connection, attempt)? {
        return Ok(true);
    }
    let grant: Option<String> = connection.query_row(
        "SELECT json_extract(evidence_json,'$.task_access_grant_id') FROM check_runs
         WHERE id=?1 AND attempt_id=?2 AND json_type(evidence_json,'$.task_access_grant_id') IS NOT NULL",
        params![run,attempt], |row| row.get(0),
    ).optional()?;
    let Some(grant) = grant else { return Ok(false) };
    Ok(task_access::grant_id_in(connection, attempt)?.as_ref() != Some(&grant))
}

const TASK_CHECK_STOP: &str =
    "Full access paused, ended or changed. Review the task before running this check again.";

pub(crate) struct SelectedCommand<'a> {
    pub(crate) workspace: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) executable: Option<String>,
    pub(crate) arguments: Option<&'a str>,
    pub(crate) shell: Option<String>,
    pub(crate) cwd: &'a str,
    pub(crate) timeout_seconds: i64,
    pub(crate) revision: i64,
    pub(crate) relevant_inputs: &'a str,
}

fn escapes_root(path: &Path) -> bool {
    path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
}

/// The contained spec of an exact selected command and the hash of its
/// relevant inputs as they are now in the worktree.
pub(crate) fn selected_check_spec(command: &SelectedCommand<'_>) -> Result<(CheckSpec, String)> {
    let cwd_path = PathBuf::from(command.cwd);
    if escapes_root(&cwd_path) {
        bail!("selected check cwd must remain inside the worktree")
    }
    let workspace_path = PathBuf::from(command.workspace);
    let resolved_cwd = crate::trip::contained_path(&workspace_path, command.cwd, true)?;
    if !resolved_cwd.is_dir() {
        bail!("selected check working directory must be a contained directory")
    }
    let inputs: Vec<String> = serde_json::from_str(command.relevant_inputs)?;
    let mut input_hashes = Vec::new();
    let mut input_bytes = 0u64;
    for relative in inputs {
        if escapes_root(Path::new(&relative)) {
            bail!("check relevant input escapes the worktree")
        }
        let path = crate::trip::contained_path(&workspace_path, &relative, true)?;
        let metadata = std::fs::symlink_metadata(&path)
            .with_context(|| format!("inspect check input {relative}"))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            bail!("check relevant input must be a regular non-symlink file: {relative}")
        }
        input_bytes = input_bytes
            .checked_add(metadata.len())
            .context("Check inputs size overflow")?;
        if input_bytes > crate::snapshot::SNAPSHOT_LIMIT {
            bail!("Check inputs exceed 100 MiB")
        }
        let data = crate::snapshot::read_snapshot_file(&path)
            .context("Cannot verify a selected check input within the 10 MiB file limit")?;
        if data.len() as u64 != metadata.len() {
            bail!("Check input changed while reading it")
        }
        input_hashes.push(
            serde_json::json!({"path":relative,"sha256":hex::encode(sha2::Sha256::digest(data))}),
        );
    }
    let inputs_hash = crate::store::json_hash(&input_hashes)?;
    let spec = match command.kind {
        "structured_argv" | "exact_argv" => CheckSpec {
            executable: command
                .executable
                .clone()
                .ok_or_else(|| anyhow!("structured check executable is missing"))?
                .into(),
            arguments: serde_json::from_str(command.arguments.unwrap_or("[]"))?,
            timeout_seconds: command.timeout_seconds as u64,
            suite_version: command.revision,
            cwd: cwd_path,
        },
        "exact_shell" => CheckSpec {
            executable: PathBuf::from("/bin/sh"),
            arguments: vec![
                "-lc".into(),
                command
                    .shell
                    .clone()
                    .ok_or_else(|| anyhow!("exact shell command is missing"))?,
            ],
            timeout_seconds: command.timeout_seconds as u64,
            suite_version: command.revision,
            cwd: cwd_path,
        },
        _ => bail!("unsupported selected check command kind"),
    };
    Ok((spec, inputs_hash))
}

/// One selected check of a Single agent run bound to the run's current
/// frozen candidate, while the result awaits checks or a person.
/// Authorization, reservation and acceptance all derive the hashes here, so a
/// changed command, configuration or candidate never matches an earlier
/// decision.
pub(crate) struct SingleAgentCheckIdentity {
    pub workspace: String,
    pub candidate_hash: String,
    pub selected_revision: i64,
    pub command_kind: String,
    pub executable: Option<String>,
    pub arguments: Option<String>,
    pub shell: Option<String>,
    pub cwd: String,
    pub timeout_seconds: i64,
    pub acceptance: String,
    pub relevant_inputs: String,
    pub command_hash: String,
    pub scope_hash: String,
}

pub(crate) fn single_agent_check_identity(
    connection: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
) -> Result<Option<SingleAgentCheckIdentity>> {
    let row = connection
        .query_row(
            "SELECT w.path,a.candidate_hash,r.selected_check_revision,c.command_kind,c.executable,
                    c.arguments_json,c.shell_command,c.cwd,c.timeout_seconds,c.acceptance_rows_json,
                    c.relevant_inputs_json,b.execution_config_hash
             FROM attempts a JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
               AND b.definition_state='available'
             JOIN workflow_result_bindings r ON r.attempt_id=a.id AND r.state IN ('awaiting_checks','awaiting_review','review_running','review_changes_requested','awaiting_human')
               AND r.candidate_hash=a.candidate_hash
             JOIN workflow_check_selections s ON s.attempt_id=a.id AND s.revision=r.selected_check_revision
               AND s.check_id=?2
             JOIN execution_verification_checks c ON c.id=s.check_id
               AND c.execution_config_revision_id=b.execution_config_revision_id
             WHERE a.id=?1 AND a.phase IN ('awaiting_checks','awaiting_review','review_running','review_changes_requested','awaiting_human')",
            params![attempt, check_id],
            |row| {
                Ok((
                    (row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?),
                    (
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                    ),
                    (row.get::<_, String>(9)?, row.get::<_, String>(10)?, row.get::<_, Option<String>>(11)?),
                ))
            },
        )
        .optional()?;
    let Some((
        (workspace, candidate_hash, selected_revision),
        (command_kind, executable, arguments, shell, cwd, timeout_seconds),
        (acceptance, relevant_inputs, configuration_hash),
    )) = row
    else {
        return Ok(None);
    };
    let command_hash = crate::store::json_hash(&serde_json::json!({
        "kind": command_kind, "executable": executable, "arguments": arguments,
        "shell": shell, "cwd": cwd, "timeout_seconds": timeout_seconds,
    }))?;
    let scope_hash = crate::store::json_hash(&serde_json::json!({
        "family": "single_agent", "attempt_id": attempt, "candidate_hash": candidate_hash,
        "check_id": check_id, "selected_revision": selected_revision, "cwd": cwd,
        "execution_config_hash": configuration_hash,
    }))?;
    Ok(Some(SingleAgentCheckIdentity {
        workspace,
        candidate_hash,
        selected_revision,
        command_kind,
        executable,
        arguments,
        shell,
        cwd,
        timeout_seconds,
        acceptance,
        relevant_inputs,
        command_hash,
        scope_hash,
    }))
}

pub(crate) enum SingleAgentCheckAuthorization {
    Authorized(String),
    TaskAccess(String),
    Denied,
    Missing,
}

pub(crate) fn require_local_check(
    executable: Option<&str>,
    arguments: Option<&str>,
    shell: Option<&str>,
) -> Result<()> {
    let arguments: Vec<String> = serde_json::from_str(arguments.unwrap_or("[]"))?;
    crate::permissions::validate_check_command(executable, &arguments, shell)
}

impl SingleAgentCheckIdentity {
    pub(crate) fn require_local(&self) -> Result<()> {
        require_local_check(
            self.executable.as_deref(),
            self.arguments.as_deref(),
            self.shell.as_deref(),
        )
    }
}

/// The latest human decision for this exact check identity. A later denial
/// replaces an earlier authorization; a consumed one-time authorization no
/// longer authorizes another run.
pub(crate) fn single_agent_check_authorization(
    connection: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
    identity: &SingleAgentCheckIdentity,
) -> Result<SingleAgentCheckAuthorization> {
    if identity.require_local().is_err() {
        return Ok(SingleAgentCheckAuthorization::Denied);
    }
    let latest: Option<(String, String, String, Option<String>)> = connection
        .query_row(
            "SELECT id,decision,lifetime,consumed_at FROM workflow_check_authorizations
             WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3
               AND exact_command_hash=?4 AND scope_hash=?5
             ORDER BY created_at DESC,rowid DESC LIMIT 1",
            params![
                attempt,
                check_id,
                identity.selected_revision,
                identity.command_hash,
                identity.scope_hash
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    Ok(match latest {
        Some((_, decision, _, _)) if decision == "denied" => SingleAgentCheckAuthorization::Denied,
        Some((id, _, lifetime, consumed)) if lifetime == "run" || consumed.is_none() => {
            SingleAgentCheckAuthorization::Authorized(id)
        }
        Some(_) => SingleAgentCheckAuthorization::Missing,
        None => task_access::grant_id_in(connection, attempt)?.map_or(
            SingleAgentCheckAuthorization::Missing,
            SingleAgentCheckAuthorization::TaskAccess,
        ),
    })
}

#[derive(Clone)]
pub struct CheckService {
    store: Store,
    supervisor: Supervisor,
    root: PathBuf,
    pending_children: Arc<Mutex<Vec<Child>>>,
    pending_captures: Arc<Mutex<VecDeque<PendingCapture>>>,
}

struct PendingCapture {
    check_id: String,
    stdout: Option<PipeCapture<ChildStdout>>,
    stderr: Option<PipeCapture<ChildStderr>>,
    completion_error: Option<String>,
    unpersisted_processes: Vec<ProcessInfo>,
}
#[derive(Clone, Debug)]
struct ProcessInfo {
    pid: u32,
    ppid: u32,
    pgid: i32,
    start: String,
}
#[derive(Debug, thiserror::Error)]
#[error("persist check process observations")]
struct CheckObservationWriteFailed {
    #[source]
    source: anyhow::Error,
    processes: Vec<ProcessInfo>,
}

struct Captured {
    text: String,
    truncated: bool,
}

enum BrowserCheckRun {
    Started(serde_json::Value),
    Existing(serde_json::Value),
}

#[derive(Clone, Copy)]
struct CheckLaunchReceipt<'a> {
    launch: BrowserLaunchReceipt<'a>,
    attempt_id: &'a str,
    expected_candidate_hash: Option<&'a str>,
}

impl CheckLaunchReceipt<'_> {
    fn finalize_started(
        self,
        store: &Store,
        result: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let result = self.bind_success(store, result)?;
        store.finalize_browser_launch_receipt(
            self.launch.operation_id,
            self.launch.operation_kind,
            self.launch.input_hash,
            Some(result.clone()),
            None,
        )?;
        Ok(result)
    }

    fn bind_success(
        self,
        store: &Store,
        mut result: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let Some(candidate) = self.expected_candidate_hash else {
            return Ok(result);
        };
        let run_id = result["check_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| anyhow!("The check receipt has no run ID"))?;
        let receipt = self.launch;
        // Older native results lack operation and selection IDs. The reservation binds both.
        let bound: bool = store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_events
             WHERE operation_id=?1 AND event_code='browser.launch.reserved'
               AND json_extract(detail_json,'$.operation_kind')='check_run'
               AND json_extract(detail_json,'$.input_hash')=?2
               AND json_extract(detail_json,'$.authority.check_run_id')=?3
               AND json_extract(detail_json,'$.authority.check_id')=?4
               AND json_extract(detail_json,'$.authority.attempt_id')=?5
               AND json_extract(detail_json,'$.authority.candidate_hash')=?6)",
            params![
                receipt.operation_id,
                receipt.input_hash,
                run_id,
                receipt.entity_id,
                self.attempt_id,
                candidate,
            ],
            |row| row.get(0),
        )?;
        if !bound
            || result["attempt_id"] != self.attempt_id
            || result["candidate_hash"] != candidate
            || result
                .get("operation_id")
                .is_some_and(|id| id.as_str() != Some(receipt.operation_id))
            || result
                .get("selected_check_id")
                .is_some_and(|id| id.as_str() != Some(receipt.entity_id))
        {
            bail!("The check result does not match its reservation")
        }
        result["operation_id"] = receipt.operation_id.into();
        result["selected_check_id"] = receipt.entity_id.into();
        Ok(result)
    }

    fn require_candidate(self, connection: &rusqlite::Connection, attempt: &str) -> Result<()> {
        if let Some(expected) = self.expected_candidate_hash {
            let current: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND candidate_hash=?2)",
                params![attempt, expected],
                |row| row.get(0),
            )?;
            if !current {
                bail!("The check candidate changed. Refresh and review the candidate again.")
            }
        }
        Ok(())
    }
}

enum CheckReservation {
    Reserved {
        workspace: String,
        candidate: String,
        snapshot: String,
    },
    Existing(serde_json::Value),
}

impl CheckService {
    pub fn new(store: Store, supervisor: Supervisor, artifacts: PathBuf) -> Self {
        Self {
            store,
            supervisor,
            root: artifacts.join("checks"),
            pending_children: Arc::new(Mutex::new(Vec::new())),
            pending_captures: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn run_configured(&self, _attempt: &str, _suite: &str) -> Result<serde_json::Value> {
        bail!("legacy check suites are history and migration inputs only; current TRIP execution requires an authorized selected check_id")
    }

    pub fn run_selected(&self, attempt: &str, check_id: &str) -> Result<serde_json::Value> {
        self.run_selected_inner(attempt, check_id, false, None)
            .and_then(browser_check_run_result)
    }

    pub fn run_selected_browser(
        &self,
        operation_id: &str,
        attempt: &str,
        check_id: &str,
    ) -> Result<serde_json::Value> {
        self.run_selected_with_receipt(operation_id, attempt, check_id, None)
    }

    pub(crate) fn run_selected_with_receipt(
        &self,
        operation_id: &str,
        attempt: &str,
        check_id: &str,
        expected_candidate_hash: Option<&str>,
    ) -> Result<serde_json::Value> {
        let mut input = serde_json::json!({
            "attempt_id":attempt,"check_id":check_id,
        });
        if let Some(hash) = expected_candidate_hash {
            if hash.trim().is_empty() {
                bail!("expected_candidate_hash is required")
            }
            input["expected_candidate_hash"] = hash.into();
        }
        let request_hash = crate::store::json_hash(&input)?;
        if operation_id.trim().is_empty() {
            bail!("operation_id is required")
        }
        let receipt = BrowserLaunchReceipt {
            operation_id,
            operation_kind: "check_run",
            input_hash: &request_hash,
            entity_id: check_id,
        };
        let request = CheckLaunchReceipt {
            launch: receipt,
            attempt_id: attempt,
            expected_candidate_hash,
        };
        if let Some(existing) =
            self.store
                .browser_launch_receipt(operation_id, "check_run", &request_hash)?
        {
            return self.replay_browser_check_receipt(request, existing);
        }
        match self.run_selected_inner(attempt, check_id, true, Some(request)) {
            Ok(BrowserCheckRun::Started(result)) => request.finalize_started(&self.store, result),
            Ok(BrowserCheckRun::Existing(existing)) => {
                self.replay_browser_check_receipt(request, existing)
            }
            Err(error) => {
                match self.store.browser_launch_receipt(
                    receipt.operation_id,
                    receipt.operation_kind,
                    receipt.input_hash,
                )? {
                    Some(existing)
                        if existing.get("state").and_then(serde_json::Value::as_str)
                            == Some("reserved") =>
                    {
                        if expected_candidate_hash.is_some() {
                            return Err(error);
                        }
                        self.store.finalize_browser_launch_receipt(
                            receipt.operation_id,
                            receipt.operation_kind,
                            receipt.input_hash,
                            None,
                            Some(format!("{error:#}")),
                        )?;
                        Err(error)
                    }
                    Some(existing) => self.replay_browser_check_receipt(request, existing),
                    None => {
                        self.store.reject_browser_launch_without_reservation(
                            receipt.operation_id,
                            receipt.operation_kind,
                            receipt.input_hash,
                            receipt.entity_id,
                            &format!("{error:#}"),
                        )?;
                        if expected_candidate_hash.is_some() {
                            return self.desktop_preflight_result(request, error);
                        }
                        Err(error)
                    }
                }
            }
        }
    }

    fn desktop_preflight_result(
        &self,
        request: CheckLaunchReceipt<'_>,
        error: anyhow::Error,
    ) -> Result<serde_json::Value> {
        // A concurrent reservation can win the ID before the rejection write.
        let receipt = request.launch;
        let existing = self
            .store
            .browser_launch_receipt(
                receipt.operation_id,
                receipt.operation_kind,
                receipt.input_hash,
            )?
            .ok_or_else(|| anyhow!("check receipt is missing"))?;
        let result = self.replay_browser_check_receipt(request, existing)?;
        if result["state"] == "rejected" && result["proven_nondelivery"] == true {
            return Err(CheckedOperationRefused::from_terminal_receipt(
                receipt.operation_id,
                error,
            )
            .into());
        }
        Ok(result)
    }

    fn replay_browser_check_receipt(
        &self,
        request: CheckLaunchReceipt<'_>,
        mut existing: serde_json::Value,
    ) -> Result<serde_json::Value> {
        if existing["state"].as_str() == Some("rejected") {
            let receipt = request.launch;
            let proven_nondelivery = existing["proven_nondelivery"].as_bool() == Some(true)
                || self.store.lock()?.query_row(
                    "SELECT COALESCE(json_extract(detail_json,'$.authority.preflight_rejected'),0)
                     FROM audit_events WHERE operation_id=?1 AND event_code='browser.launch.reserved'
                       AND json_extract(detail_json,'$.operation_kind')=?2
                       AND json_extract(detail_json,'$.input_hash')=?3
                     ORDER BY rowid DESC LIMIT 1",
                    params![receipt.operation_id, receipt.operation_kind, receipt.input_hash],
                    |row| row.get::<_, bool>(0),
                ).optional()?.unwrap_or(false);
            existing["operation_id"] = receipt.operation_id.into();
            existing["proven_nondelivery"] = proven_nondelivery.into();
        } else if existing["state"] != "reserved" {
            return request.bind_success(&self.store, existing);
        }
        Ok(existing)
    }

    fn run_selected_inner(
        &self,
        attempt: &str,
        check_id: &str,
        background: bool,
        browser_receipt: Option<CheckLaunchReceipt<'_>>,
    ) -> Result<BrowserCheckRun> {
        self.store
            .require_execution_unheld("selected check execution")?;
        crate::delivery::round::live(&self.store, attempt)?;
        let (
            workspace,
            candidate,
            revision,
            kind,
            executable,
            arguments,
            shell,
            cwd,
            timeout,
            acceptance,
            relevant,
        ) = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            if let Some(receipt) = browser_receipt {
                receipt.require_candidate(&connection, attempt)?;
            }
            crate::trip::require_attempt_ready(&connection, attempt, None)?;
            connection.query_row(
                "SELECT w.path,a.candidate_hash,a.selected_checks_revision,c.command_kind,c.executable,c.arguments_json,c.shell_command,c.cwd,c.timeout_seconds,c.acceptance_rows_json,c.relevant_inputs_json
                 FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
                 JOIN trip_selected_checks s ON s.attempt_id=a.id AND s.revision=a.selected_checks_revision AND s.check_id=?2 AND s.required=1
                 JOIN trip_verification_checks c ON c.id=s.check_id AND c.enabled=1
                 WHERE a.id=?1 AND a.phase='checks'",
                params![attempt,check_id],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,i64>(2)?,row.get::<_,String>(3)?,row.get::<_,Option<String>>(4)?,row.get::<_,Option<String>>(5)?,row.get::<_,Option<String>>(6)?,row.get::<_,String>(7)?,row.get::<_,i64>(8)?,row.get::<_,String>(9)?,row.get::<_,String>(10)?))
            ).optional()?.ok_or_else(||anyhow!("selected check is unavailable for the current selection revision"))?
        };
        require_local_check(
            executable.as_deref(),
            arguments.as_deref(),
            shell.as_deref(),
        )?;
        let command_identity = serde_json::json!({"kind":&kind,"executable":&executable,"arguments":&arguments,"shell":&shell,"cwd":&cwd});
        let command_hash = crate::store::json_hash(&command_identity)?;
        let scope_hash = crate::store::json_hash(
            &serde_json::json!({"attempt_id":attempt,"candidate_hash":&candidate,"check_id":check_id,"selected_revision":revision,"cwd":&cwd}),
        )?;
        let authority = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            selected_check_authority(
                &connection,
                attempt,
                check_id,
                revision,
                &command_hash,
                &scope_hash,
                &kind,
                executable.as_deref(),
                &cwd,
            )?
            .ok_or_else(|| {
                anyhow!("selected check is denied or awaiting a service-check permission decision")
            })?
        };
        let schedule_limit = self.capture_schedule_limit(attempt, timeout as u64)?;
        let (spec, inputs_hash) = selected_check_spec(&SelectedCommand {
            workspace: &workspace,
            kind: &kind,
            executable,
            arguments: arguments.as_deref(),
            shell,
            cwd: &cwd,
            timeout_seconds: timeout,
            revision,
            relevant_inputs: &relevant,
        })?;
        self.run(
            attempt,
            check_id,
            &spec,
            Some(SelectedCheckBinding {
                schedule_limit,
                check_id: check_id.to_owned(),
                selected_revision: revision,
                inputs_hash,
                acceptance_coverage: acceptance,
                authority,
                exact_command_hash: command_hash,
                scope_hash,
            }),
            background,
            browser_receipt,
        )
    }

    /// Runs one selected check of a Single agent run against its frozen
    /// candidate under the run's own exact human authorization.
    pub fn run_single_agent_check(
        &self,
        attempt: &str,
        check_id: &str,
    ) -> Result<serde_json::Value> {
        self.store
            .require_execution_unheld("selected check execution")?;
        crate::delivery::round::live(&self.store, attempt)?;
        let (identity, authorization) = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            let identity = single_agent_check_identity(&connection, attempt, check_id)?
                .ok_or_else(|| {
                    anyhow!("the selected check is not current for this run's frozen candidate")
                })?;
            let authorization =
                single_agent_check_authorization(&connection, attempt, check_id, &identity)?;
            (identity, authorization)
        };
        let authority = match authorization {
            SingleAgentCheckAuthorization::Authorized(id) => {
                SelectedCheckAuthority::SingleAgent(id)
            }
            SingleAgentCheckAuthorization::TaskAccess(grant_id) => {
                SelectedCheckAuthority::TaskAccess {
                    grant_id,
                    single_agent: true,
                }
            }
            SingleAgentCheckAuthorization::Missing | SingleAgentCheckAuthorization::Denied => {
                bail!("the selected check is not authorized for this exact command and candidate")
            }
        };
        let schedule_limit =
            self.capture_schedule_limit(attempt, identity.timeout_seconds as u64)?;
        let (spec, inputs_hash) = selected_check_spec(&SelectedCommand {
            workspace: &identity.workspace,
            kind: &identity.command_kind,
            executable: identity.executable.clone(),
            arguments: identity.arguments.as_deref(),
            shell: identity.shell.clone(),
            cwd: &identity.cwd,
            timeout_seconds: identity.timeout_seconds,
            revision: identity.selected_revision,
            relevant_inputs: &identity.relevant_inputs,
        })?;
        self.run(
            attempt,
            check_id,
            &spec,
            Some(SelectedCheckBinding {
                schedule_limit,
                check_id: check_id.to_owned(),
                selected_revision: identity.selected_revision,
                inputs_hash,
                acceptance_coverage: identity.acceptance,
                authority,
                exact_command_hash: identity.command_hash,
                scope_hash: identity.scope_hash,
            }),
            false,
            None,
        )
        .and_then(browser_check_run_result)
    }

    fn capture_schedule_limit(
        &self,
        attempt: &str,
        timeout: u64,
    ) -> Result<Option<ScheduledCheckLimit>> {
        let connection = self.store.lock()?;
        let scheduled: Option<(String, String, String, String)> = connection
            .query_row(
                "SELECT f.id,f.authorization_id,f.task_id,f.runtime_deadline_utc
             FROM attempts run JOIN recipe_schedule_fires f ON f.task_id=run.task_id
             WHERE run.id=?1 AND f.authorization_id IS NOT NULL",
                [attempt],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((occurrence, grant, task, wall)) = scheduled else {
            return Ok(None);
        };
        let limit = ScheduledCheckLimit {
            monotonic_deadline: self.store.original_schedule_deadline(&occurrence)?,
            wall_deadline: chrono::DateTime::parse_from_rfc3339(&wall)?.with_timezone(&Utc),
            command_deadline: Instant::now()
                .checked_add(Duration::from_secs(timeout))
                .ok_or_else(|| anyhow!("Invalid configured check timeout"))?,
            occurrence,
            grant,
            task,
            attempt: attempt.into(),
        };
        self.require_schedule_check_in(&connection, &limit, true)?;
        Ok(Some(limit))
    }

    fn require_schedule_check_in(
        &self,
        connection: &rusqlite::Connection,
        limit: &ScheduledCheckLimit,
        validate_pins: bool,
    ) -> Result<()> {
        let restore_hold: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold'
             AND state='attention_required')",
            [],
            |row| row.get(0),
        )?;
        if restore_hold {
            bail!("Scheduled check execution is disabled by the database restore hold")
        }
        limit.require_runtime()?;
        let current: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM recipe_schedule_fires f
             JOIN recipe_schedules s ON s.id=f.schedule_id
             JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
             JOIN tasks t ON t.id=f.task_id JOIN projects p ON p.id=t.project_id
             JOIN attempts run ON run.id=?4 AND run.task_id=t.id
             JOIN task_recipe_bindings b ON b.task_id=t.id
             WHERE f.id=?1 AND a.id=?2 AND t.id=?3 AND f.allowance_reserved=1
               AND f.invocations_spent>0 AND julianday(f.runtime_deadline_utc)=julianday(?5)
               AND julianday(?6)>=julianday(f.last_observed_wall_utc)
               AND f.stop_requested_at IS NULL AND f.outcome IN ('running','review_ready','reserved')
               AND s.active_authorization_id=a.id AND s.archived_at IS NULL
               AND ((s.mode='run_authorized_research' AND json_extract(a.scope_json,'$.schema')=1)
                 OR (s.mode='run_authorized_recipe' AND json_extract(a.scope_json,'$.schema')=2))
               AND a.revoked_at IS NULL AND a.restore_invalidated_at IS NULL
               AND b.schedule_id=s.id AND b.scheduled_for_utc=f.scheduled_for_utc
               AND b.recipe_revision_id=f.recipe_revision_id AND s.recipe_revision_id=f.recipe_revision_id
               AND (?7=0 OR (s.paused=0 AND p.queue_paused=0)) AND t.archived_at IS NULL AND t.lifecycle NOT IN ('cancelled','done')
               AND run.status='running'
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id IN (
                 SELECT ?4 UNION SELECT parent_attempt_id FROM attempts WHERE id=?4
                 UNION SELECT attempt_id FROM recipe_schedule_fires WHERE id=?1)
                 AND (((c.kind IN ('pause_now','cancel') OR (?7 AND c.kind='pause_after_role')) AND c.state IN ('requested','draining'))
                   OR (c.kind IN ('manager_stop','manager_change') AND c.state NOT IN ('finished','cancelled','superseded','rejected')))))",
            params![limit.occurrence,limit.grant,limit.task,limit.attempt,
                limit.wall_deadline.to_rfc3339(),Utc::now().to_rfc3339(),validate_pins], |row| row.get(0),
        )?;
        if !current
            || !crate::recipes::schedule_attempt_member_in(
                connection,
                &limit.occurrence,
                &limit.attempt,
            )?
        {
            bail!("Scheduled check authority stopped or changed; reconcile this occurrence")
        }
        if validate_pins {
            if self.store.original_schedule_deadline(&limit.occurrence)? != limit.monotonic_deadline
            {
                bail!("The original scheduled runtime clock changed; reconcile without replay")
            }
            if Instant::now() >= limit.command_deadline {
                bail!("The configured check timeout ended during preparation")
            }
            let binding = crate::recipes::schedule_authority_in(
                connection,
                &self.store.compatibility_bundles,
                &limit.occurrence,
                &limit.task,
                Some(&limit.attempt),
                false,
                Utc::now(),
            )?;
            if binding.authorization_id != limit.grant {
                bail!("Scheduled check grant changed")
            }
        }
        limit.require_runtime()
    }

    #[allow(clippy::too_many_arguments)]
    fn signal_owned_scheduled_check(
        &self,
        id: &str,
        limit: &ScheduledCheckLimit,
        root: u32,
        start: &str,
        pgid: i32,
        live: &[ProcessInfo],
        inspection_deadline: Instant,
    ) -> Result<()> {
        let boot = crate::supervisor::system_boot_identity()?;
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let held: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM recovery_records
            WHERE id='database-restore-hold' AND state='attention_required')",
            [],
            |row| row.get(0),
        )?;
        if held {
            bail!("Restored check bindings cannot authorize signals")
        }
        let anchor_text: String = tx.query_row(
            "SELECT c.recovery_anchor_json FROM check_runs c
             JOIN attempts run ON run.id=c.attempt_id
             JOIN recipe_schedule_fires f ON f.task_id=run.task_id
             JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
             WHERE c.id=?1 AND c.attempt_id=?2 AND c.status='running'
               AND f.id=?3 AND a.id=?4 AND a.restore_invalidated_at IS NULL
               AND c.launch_boot_identity=?5",
            params![id, limit.attempt, limit.occurrence, limit.grant, boot],
            |row| row.get(0),
        )?;
        let anchor: crate::domain::ProcessGenerationAnchor = serde_json::from_str(&anchor_text)?;
        if anchor.pid != root
            || anchor.process_group_id != pgid
            || anchor.boot_identity != boot
            || !same_process_start(&anchor.native_start_marker, start)
            || !crate::recipes::schedule_attempt_member_in(&tx, &limit.occurrence, &limit.attempt)?
        {
            bail!("Scheduled check process ownership changed before signalling")
        }
        let targets: Vec<_> = live
            .iter()
            .map(|process| {
                serde_json::json!({
                    "pid":process.pid,"start_marker":process.start,"process_group":process.pgid
                })
            })
            .collect();
        tx.execute("UPDATE check_runs SET evidence_json=json_set(evidence_json,
            '$.schedule_stop_target',COALESCE(json_extract(evidence_json,'$.schedule_stop_target'),json(?2))) WHERE id=?1", params![id,serde_json::json!({
                "occurrence_id":limit.occurrence,"authorization_id":limit.grant,
                "attempt_id":limit.attempt,"check_run_id":id,"anchor":anchor,"targets":targets
            }).to_string()])?;
        tx.commit()?;
        // Keep Store serialization through adjacent PID checks and signals; restore cannot replace this binding.
        let mut signal_error = None;
        for process in live {
            if Instant::now() >= inspection_deadline {
                bail!("scheduled check process signalling inspection deadline elapsed")
            }
            let current: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM check_runs c JOIN attempts run ON run.id=c.attempt_id
                 JOIN recipe_schedule_fires f ON f.task_id=run.task_id
                 JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
                 WHERE c.id=?1 AND c.attempt_id=?2 AND c.status='running' AND c.recovery_anchor_json=?3
                   AND f.id=?4 AND a.id=?5 AND a.restore_invalidated_at IS NULL
                   AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required'))",
                params![id,limit.attempt,anchor_text,limit.occurrence,limit.grant], |row| row.get(0),
            )?;
            if !current {
                bail!("Scheduled check binding changed before signalling")
            }
            if let Err(error) = self.signal_processes(
                std::slice::from_ref(process),
                libc::SIGKILL,
                inspection_deadline,
            ) {
                signal_error.get_or_insert(error);
            }
        }
        signal_error.map_or(Ok(()), Err)
    }

    pub fn selected_authorized(&self, attempt: &str, check_id: &str) -> Result<bool> {
        if crate::database::hold_active(&self.store)? {
            return Ok(false);
        }
        let reader = self.store.independent_reader()?;
        let connection = reader.lock()?;
        selected_authorized_on(&connection, attempt, check_id)
    }

    fn run(
        &self,
        attempt: &str,
        suite: &str,
        spec: &CheckSpec,
        selected: Option<SelectedCheckBinding>,
        background: bool,
        browser_receipt: Option<CheckLaunchReceipt<'_>>,
    ) -> Result<BrowserCheckRun> {
        let schedule_limit = selected
            .as_ref()
            .and_then(|value| value.schedule_limit.clone());
        validate_spec(spec)?;
        if let crate::supervisor::ProcessInventory::Unavailable(error) =
            self.supervisor.reconcile_inventory()?
        {
            return Err(error.context("no check was started"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let reservation = self.reserve(
            attempt,
            suite,
            spec,
            &id,
            selected.as_ref(),
            browser_receipt,
        )?;
        let (workspace, candidate, snapshot) = match reservation {
            CheckReservation::Reserved {
                workspace,
                candidate,
                snapshot,
            } => (workspace, candidate, snapshot),
            CheckReservation::Existing(existing) => return Ok(BrowserCheckRun::Existing(existing)),
        };
        if let Err(error) = self.verify_candidate(&snapshot, &workspace, &candidate) {
            self.finish_unspawned(&id, "precondition_failed", &format!("{error:#}"))?;
            return Err(error);
        }
        let check_root = self.root.join(&id);
        if let Err(error) = std::fs::create_dir_all(&check_root) {
            self.finish_unspawned(&id, "launch_failed", &format!("{error:#}"))?;
            return Err(error.into());
        }
        let execution_cwd = match crate::trip::contained_path(
            Path::new(&workspace),
            spec.cwd.to_string_lossy().as_ref(),
            true,
        ) {
            Ok(path) => path,
            Err(error) => {
                self.finish_unspawned(&id, "precondition_failed", &format!("{error:#}"))?;
                return Err(error);
            }
        };
        if !execution_cwd.is_dir() {
            self.finish_unspawned(
                &id,
                "precondition_failed",
                "selected check working directory is no longer a contained directory",
            )?;
            bail!("selected check working directory is no longer a contained directory")
        }
        let mut command =
            match self.check_command(attempt, &workspace, &spec.executable, &check_root) {
                Ok(command) => command,
                Err(error) => {
                    self.finish_unspawned(&id, "precondition_failed", &error.to_string())?;
                    return Err(error);
                }
            };
        command
            .args(&spec.arguments)
            .current_dir(execution_cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid, boot_identity) = match self.spawn_reserved_check(
            &id,
            suite,
            &mut command,
            schedule_limit.as_ref(),
            selected.as_ref(),
        ) {
            Ok(spawned) => spawned,
            Err(error) => {
                self.finish_unspawned(&id, "launch_failed", &format!("{error:#}"))?;
                return Err(error);
            }
        };
        let root = child.id();
        let start = match self.start_marker(root, Instant::now() + PROCESS_INSPECTION_TIMEOUT) {
            Ok(start) => start,
            Err(error) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        None,
                        error,
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
        };
        let anchor = crate::domain::ProcessGenerationAnchor {
            pid: root,
            process_group_id: pgid,
            native_start_marker: start.clone(),
            boot_identity: boot_identity.clone(),
        };
        let anchor_recorded = (|| -> Result<usize> {
            let connection = self.store.lock()?;
            Ok(connection.execute(
                "UPDATE check_runs SET recovery_root_pid=?1,recovery_process_group_id=?2,recovery_anchor_json=?3 WHERE id=?4",
                params![i64::from(root),pgid,serde_json::to_string(&anchor)?,id],
            )?)
        })();
        match anchor_recorded {
            Ok(1) => {}
            Ok(_) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        anyhow!("check disappeared before its generation anchor was durable"),
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
            Err(error) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        error,
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
        }
        if let Err(error) = self.record_process(&id, root, &start, pgid, std::process::id()) {
            return self
                .fail_spawned(
                    &id,
                    attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    error,
                    schedule_limit.as_ref(),
                )
                .map(BrowserCheckRun::Started);
        }
        let running_recorded = match (|| -> Result<usize> {
            let connection = self.store.lock()?;
            Ok(connection.execute("UPDATE check_runs SET status='running',launch_state='started' WHERE id=?1 AND status='launch_reserved'",params![id])?)
        })() {
            Ok(changed) => changed,
            Err(error) => {
                return self
                    .fail_spawned(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        error,
                        schedule_limit.as_ref(),
                    )
                    .map(BrowserCheckRun::Started)
            }
        };
        if running_recorded != 1 {
            return self
                .fail_spawned(
                    &id,
                    attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    anyhow!("check launch reservation became stale after spawn"),
                    schedule_limit.as_ref(),
                )
                .map(BrowserCheckRun::Started);
        }
        if child.stdout.is_none() || child.stderr.is_none() {
            return self
                .fail_spawned(
                    &id,
                    attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    anyhow!("check output pipe missing"),
                    schedule_limit.as_ref(),
                )
                .map(BrowserCheckRun::Started);
        }
        // Both pipes remain owned by Child until every fallible launch step has
        // completed, so failure cleanup can retain them together.
        let stdout = child.stdout.take().context("check stdout pipe missing")?;
        let stderr = child.stderr.take().context("check stderr pipe missing")?;
        if background {
            let service = self.clone();
            let worker_id = id.clone();
            let worker_attempt = attempt.to_owned();
            let worker_suite = suite.to_owned();
            let worker_spec = spec.clone();
            let worker_workspace = workspace.clone();
            let worker_candidate = candidate.clone();
            let worker_snapshot = snapshot.clone();
            let worker_root = check_root.clone();
            let worker_start = start.clone();
            let cleanup_limit = schedule_limit.clone();
            let (transfer, owned_child) = std::sync::mpsc::channel();
            let worker = std::thread::Builder::new()
                .name(format!("check-{id}"))
                .spawn(move || {
                    let Ok((child, stdout, stderr)) = owned_child.recv() else {
                        return;
                    };
                    if let Err(error) = service.complete_running_check(
                        worker_id.clone(),
                        worker_attempt,
                        worker_suite,
                        worker_spec,
                        schedule_limit,
                        worker_workspace,
                        worker_candidate,
                        worker_snapshot,
                        worker_root,
                        root,
                        worker_start,
                        pgid,
                        child,
                        stdout,
                        stderr,
                        || service.process_inventory(),
                    ) {
                        tracing::error!(check_id = %worker_id, %error, "check completion failed");
                    }
                });
            let failed = match worker {
                Ok(_) => transfer.send((child, stdout, stderr)).err().map(|error| {
                    (
                        error.0,
                        anyhow!("check completion worker ended before taking ownership"),
                    )
                }),
                Err(error) => Some((
                    (child, stdout, stderr),
                    anyhow!(error).context("start check completion worker"),
                )),
            };
            if let Some(((child, stdout, stderr), error)) = failed {
                return self
                    .fail_spawned_retaining(
                        &id,
                        attempt,
                        child,
                        root,
                        pgid,
                        Some(&start),
                        error,
                        PendingCapture {
                            check_id: id.clone(),
                            stdout: Some(PipeCapture::new(stdout, 0)),
                            stderr: Some(PipeCapture::new(stderr, 0)),
                            completion_error: None,
                            unpersisted_processes: Vec::new(),
                        },
                        cleanup_limit.as_ref(),
                        &HashMap::new(),
                        || self.process_inventory(),
                    )
                    .map(BrowserCheckRun::Started);
            }
            return Ok(BrowserCheckRun::Started(running_check_result(
                &id, attempt, &candidate,
            )));
        }
        self.complete_running_check(
            id,
            attempt.to_owned(),
            suite.to_owned(),
            spec.clone(),
            schedule_limit,
            workspace,
            candidate,
            snapshot,
            check_root,
            root,
            start,
            pgid,
            child,
            stdout,
            stderr,
            || self.process_inventory(),
        )
        .map(BrowserCheckRun::Started)
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_running_check(
        &self,
        id: String,
        attempt: String,
        suite: String,
        spec: CheckSpec,
        schedule_limit: Option<ScheduledCheckLimit>,
        workspace: String,
        candidate: String,
        snapshot: String,
        check_root: PathBuf,
        root: u32,
        start: String,
        pgid: i32,
        child: Child,
        stdout: ChildStdout,
        stderr: ChildStderr,
        inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
    ) -> Result<serde_json::Value> {
        self.complete_running_check_with_cleanup_inventory(
            id,
            attempt,
            suite,
            spec,
            schedule_limit,
            workspace,
            candidate,
            snapshot,
            check_root,
            root,
            start,
            pgid,
            child,
            stdout,
            stderr,
            inventory,
            || self.process_inventory(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn complete_running_check_with_cleanup_inventory(
        &self,
        id: String,
        attempt: String,
        suite: String,
        spec: CheckSpec,
        schedule_limit: Option<ScheduledCheckLimit>,
        workspace: String,
        candidate: String,
        snapshot: String,
        check_root: PathBuf,
        root: u32,
        start: String,
        pgid: i32,
        mut child: Child,
        stdout: ChildStdout,
        stderr: ChildStderr,
        mut inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
        mut cleanup_inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
    ) -> Result<serde_json::Value> {
        let execution_started = Instant::now();
        let mut stdout = PipeCapture::new(stdout, 512 * 1024);
        let mut stderr = PipeCapture::new(stderr, 512 * 1024);
        let mut known = HashMap::from([(root, start.clone())]);
        let deadline = schedule_limit.as_ref().map_or(
            execution_started + Duration::from_secs(spec.timeout_seconds),
            |limit| limit.command_deadline.min(limit.monotonic_deadline),
        );
        let mut stopped_reason = None;
        let mut task_stopped = false;
        let mut next_inventory = execution_started;
        let mut recorded = HashMap::new();
        let execution = (|| -> Result<_> {
            let reader = self.store.independent_reader()?;
            loop {
                stdout.read_available()?;
                stderr.read_available()?;
                if Instant::now() >= next_inventory {
                    let observed = inventory()?;
                    observe_descendants(pgid, &mut known, &observed);
                    self.record_new_members(&id, &known, &observed, &mut recorded)?;
                    if task_check_stopped(&*reader.lock()?, &attempt, &id)? {
                        task_stopped = true;
                        break Ok((child.try_wait()?, false));
                    }
                    next_inventory = Instant::now() + Duration::from_millis(100);
                }
                if let Some(limit) = &schedule_limit {
                    let connection = self.store.lock()?;
                    if let Err(error) = self.require_schedule_check_in(&connection, limit, false) {
                        stopped_reason = Some(format!("{error:#}"));
                        break Ok((child.try_wait()?, false));
                    }
                }
                if schedule_limit.is_none() {
                    if let Some(status) = child.try_wait()? {
                        break Ok((Some(status), false));
                    }
                }
                if Instant::now() >= deadline {
                    break Ok((child.try_wait()?, true));
                }
                if let Some(status) = child.try_wait()? {
                    break Ok((Some(status), false));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        let (mut status, timed_out) = match execution {
            Ok(value) => value,
            Err(error) => {
                return self.fail_spawned_retaining(
                    &id,
                    &attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    error,
                    PendingCapture {
                        check_id: id.clone(),
                        stdout: Some(stdout),
                        stderr: Some(stderr),
                        completion_error: None,
                        unpersisted_processes: Vec::new(),
                    },
                    schedule_limit.as_ref(),
                    &known,
                    &mut cleanup_inventory,
                )
            }
        };
        let cleanup = (|| -> Result<_> {
            // This observation window grants no execution grace; live owned processes are killed immediately.
            let cleanup_deadline = Instant::now() + Duration::from_secs(3);
            let mut next_inventory = Instant::now();
            let mut unsettled = true;
            loop {
                stdout.read_available()?;
                stderr.read_available()?;
                if status.is_none() {
                    status = child.try_wait()?;
                }
                if Instant::now() < next_inventory {
                    if !unsettled && stdout.eof && stderr.eof {
                        break Ok((false, false));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                let observed = inventory()?;
                next_inventory = Instant::now() + Duration::from_millis(100);
                observe_descendants(pgid, &mut known, &observed);
                self.record_new_members(&id, &known, &observed, &mut recorded)?;
                let live = live_known(&known, &observed);
                unsettled = status.is_none() || !live.is_empty();
                if !unsettled && stdout.eof && stderr.eof {
                    break Ok((false, false));
                }
                if let Some(limit) = &schedule_limit {
                    self.signal_owned_scheduled_check(
                        &id,
                        limit,
                        root,
                        &start,
                        pgid,
                        &live,
                        cleanup_deadline,
                    )?;
                } else {
                    self.signal_processes(&live, libc::SIGKILL, cleanup_deadline)?;
                }
                if Instant::now() >= cleanup_deadline {
                    break Ok((unsettled, !stdout.eof || !stderr.eof));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        let (descendants_remain, capture_incomplete) = match cleanup {
            Ok(value) => value,
            Err(error) => {
                return self.fail_spawned_retaining(
                    &id,
                    &attempt,
                    child,
                    root,
                    pgid,
                    Some(&start),
                    error,
                    PendingCapture {
                        check_id: id.clone(),
                        stdout: Some(stdout),
                        stderr: Some(stderr),
                        completion_error: None,
                        unpersisted_processes: Vec::new(),
                    },
                    schedule_limit.as_ref(),
                    &known,
                    &mut cleanup_inventory,
                )
            }
        };
        if status.is_none() {
            self.retain_child(child);
        }
        if crate::workspace::setup::has_private_files(&*self.store.lock()?, &attempt)? {
            stdout.discard_output();
            stderr.discard_output();
        }
        let stdout_output = stdout.captured();
        let stderr_output = stderr.captured();
        let mut capture = PendingCapture {
            check_id: id.clone(),
            stdout: Some(stdout),
            stderr: Some(stderr),
            completion_error: None,
            unpersisted_processes: Vec::new(),
        };
        let completion = (|| -> Result<serde_json::Value> {
            if !capture_incomplete {
                self.persist_capture_settlement(&id)?;
            }
            let recovery_required = descendants_remain || capture_incomplete;
            let capture_write = crate::config::atomic_write(
                &check_root.join("stdout.log"),
                stdout_output.text.as_bytes(),
            )
            .and_then(|_| {
                crate::config::atomic_write(
                    &check_root.join("stderr.log"),
                    stderr_output.text.as_bytes(),
                )
            });
            let capture_write_error = capture_write.err().map(|error| format!("{error:#}"));
            if !recovery_required {
                if let Some(error) = &capture_write_error {
                    return self.finish_capture_failed(&id, anyhow!(error.clone()));
                }
            }
            if let Some(limit) = &schedule_limit {
                let connection = self.store.lock()?;
                if let Err(error) = self.require_schedule_check_in(&connection, limit, false) {
                    stopped_reason.get_or_insert_with(|| format!("{error:#}"));
                }
            }
            let candidate_validation = if recovery_required {
                Err(anyhow!("check cleanup has not established quiescence"))
            } else if task_stopped {
                Err(anyhow!(TASK_CHECK_STOP))
            } else if stopped_reason.is_some() {
                Err(anyhow!(
                    "Scheduled check stopped before candidate freshness could be established"
                ))
            } else {
                self.verify_candidate(&snapshot, &workspace, &candidate)
            };
            let candidate_unchanged = candidate_validation.is_ok();
            let mut evidence = serde_json::json!({
                "suite":suite,"timed_out":timed_out,"schedule_stop_reason":stopped_reason,"process_group_id":pgid,
                "tracked_processes":known.len(),"descendants_remained_after_kill":descendants_remain,
                "observed_stop":{"check_id":id,"pid":root,"native_start_marker":start,
                    "reaped":status.is_some(),"members_quiet":!descendants_remain},
                "capture_incomplete":capture_incomplete,"capture_write_error":capture_write_error,
                "candidate_unchanged":candidate_unchanged,
                "candidate_validation_error":candidate_validation.err().map(|error| format!("{error:#}")),
                "stdout":stdout_output.text,"stderr":stderr_output.text,
                "output_truncated":stdout_output.truncated||stderr_output.truncated,
            });
            let exit_code = status.and_then(|status| status.code());
            if task_stopped {
                evidence["task_access_stop_reason"] = TASK_CHECK_STOP.into();
            }
            let persisted = if timed_out
                || stopped_reason.is_some()
                || recovery_required
                || !candidate_unchanged
            {
                None
            } else {
                exit_code
            };
            let persisted = self.persist_completion(
                &id,
                &attempt,
                persisted,
                recovery_required,
                &mut evidence,
                execution_started.elapsed(),
                schedule_limit.as_ref(),
            )?;
            Ok(serde_json::json!({
                "check_id":id,"attempt_id":attempt,"candidate_hash":candidate,
                "exit_code":exit_code,"timed_out":evidence["timed_out"],
                "passed":persisted==Some(0),"recovery_required":recovery_required,
                "evidence":evidence,
            }))
        })();
        if capture_incomplete || completion.is_err() {
            capture.completion_error = completion.as_ref().err().map(|error| format!("{error:#}"));
            self.retain_capture(capture);
        }
        completion
    }

    fn persist_completion(
        &self,
        id: &str,
        attempt: &str,
        exit_code: Option<i32>,
        recovery_required: bool,
        evidence: &mut serde_json::Value,
        elapsed: Duration,
        schedule_limit: Option<&ScheduledCheckLimit>,
    ) -> Result<Option<i32>> {
        let mut connection = self.store.admission_connection()?;
        let tx = connection.transaction()?;
        let mut exit_code = if recovery_required { None } else { exit_code };
        if task_check_stopped(&tx, attempt, id)? {
            evidence["task_access_stop_reason"] = TASK_CHECK_STOP.into();
            exit_code = None;
        }
        if let Some(limit) = schedule_limit {
            if let Err(error) = self.require_schedule_check_in(&tx, limit, false) {
                evidence["schedule_stop_reason"] = format!("{error:#}").into();
                exit_code = None;
            }
            if Instant::now() >= limit.command_deadline {
                evidence["timed_out"] = true.into();
                exit_code = None;
            }
        }
        let now = Utc::now().to_rfc3339();
        let changed = tx.execute(
            "UPDATE check_runs SET status=CASE WHEN ?1 THEN 'recovery_required' ELSE 'finished' END,
                launch_state=CASE WHEN ?1 THEN 'cleanup_unknown' ELSE 'finished' END,
                exit_code=?2,evidence_json=json_patch(evidence_json,?3),finished_at=CASE WHEN ?1 THEN NULL ELSE ?4 END,
                elapsed_millis=?5,freshness_state=CASE WHEN ?2=0 THEN 'current' ELSE 'failed' END
             WHERE id=?6 AND status='running'",
            params![recovery_required, if recovery_required { None } else { exit_code }, evidence.to_string(), now, elapsed.as_millis() as i64, id],
        )?;
        if changed != 1 {
            bail!("check completion lost its running reservation")
        }
        if recovery_required {
            record_check_recovery(
                &tx,
                attempt,
                &now,
                serde_json::json!({
                    "kind":"configured_check_cleanup_unknown", "check_id":id,
                    "reason":"Check cleanup could not confirm that its processes and output writers stopped",
                    "evidence":evidence,
                }),
            )?;
        }
        crate::scheduler::run_controls::settle_places(&tx)?;
        tx.commit()?;
        Ok(exit_code)
    }

    fn reserve(
        &self,
        attempt: &str,
        suite: &str,
        spec: &CheckSpec,
        id: &str,
        selected: Option<&SelectedCheckBinding>,
        browser_receipt: Option<CheckLaunchReceipt<'_>>,
    ) -> Result<CheckReservation> {
        let mut connection = self.store.admission_connection()?;
        let tx = connection.transaction()?;
        if let Some(request) = browser_receipt {
            let receipt = request.launch;
            if let Some(existing) = browser_launch_receipt_in(
                &tx,
                receipt.operation_id,
                receipt.operation_kind,
                receipt.input_hash,
            )? {
                return Ok(CheckReservation::Existing(existing));
            }
            request.require_candidate(&tx, attempt)?;
        }
        if checks_held(&tx, attempt)? {
            return Err(ChecksHeld.into());
        }
        if let Some(limit) = selected.and_then(|value| value.schedule_limit.as_ref()) {
            self.require_schedule_check_in(&tx, limit, true)?;
        } else {
            let scheduled: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts run
                JOIN recipe_schedule_fires f ON f.task_id=run.task_id WHERE run.id=?1
                AND f.authorization_id IS NOT NULL)",
                [attempt],
                |row| row.get(0),
            )?;
            if scheduled {
                bail!("Scheduled check has no captured original execution bound")
            }
        }
        if !task_access::can_advance_in(&tx, attempt)? {
            bail!(TASK_CHECK_STOP)
        }
        let single_agent = selected.is_some_and(|value| {
            matches!(
                value.authority,
                SelectedCheckAuthority::SingleAgent(_)
                    | SelectedCheckAuthority::TaskAccess {
                        single_agent: true,
                        ..
                    }
            )
        });
        let phase = if single_agent {
            "awaiting_checks"
        } else {
            "checks"
        };
        let row:(String,String,String,bool,bool)=tx.query_row(
            "SELECT w.path,a.candidate_hash,s.id,EXISTS(SELECT 1 FROM sessions x JOIN role_generations rg ON rg.id=x.role_generation_id WHERE rg.attempt_id=a.id AND rg.role!='manager' AND x.status NOT IN ('exited','launch_failed')),EXISTS(SELECT 1 FROM check_runs cr WHERE cr.attempt_id=a.id AND cr.status IN ('launch_reserved','running','recovery_required')) FROM attempts a JOIN workspaces w ON w.attempt_id=a.id JOIN snapshots s ON s.attempt_id=a.id AND s.kind='candidate' AND s.manifest_hash=a.candidate_hash WHERE a.id=?1 AND a.phase=?2 AND a.status='running' AND w.state='ready' ORDER BY s.created_at DESC LIMIT 1",
            params![attempt,phase],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?))
        ).optional()?.ok_or_else(||anyhow!("running checks phase, workspace, or exact frozen candidate is unavailable"))?;
        if row.3 || row.4 {
            bail!("check ownership conflicts with an active role or check")
        }
        if !single_agent {
            crate::trip::require_attempt_ready(&tx, attempt, None)?;
        }
        let cwd = crate::trip::contained_path(
            Path::new(&row.0),
            spec.cwd.to_string_lossy().as_ref(),
            true,
        )?;
        if !cwd.is_dir() {
            bail!("selected check working directory does not exist")
        }
        if let Some(selected) = selected.filter(|_| single_agent) {
            let current = single_agent_check_identity(&tx, attempt, &selected.check_id)?
                .ok_or_else(|| anyhow!("selected check changed before reservation"))?;
            if current.selected_revision != selected.selected_revision
                || current.command_hash != selected.exact_command_hash
                || current.scope_hash != selected.scope_hash
                || current.candidate_hash != row.1
            {
                bail!("selected check command, selection, configuration or candidate changed before reservation")
            }
        } else if let Some(selected) = selected {
            let (revision,kind,executable,arguments,shell,current_cwd):(i64,String,Option<String>,Option<String>,Option<String>,String)=tx.query_row(
                "SELECT a.selected_checks_revision,c.command_kind,c.executable,c.arguments_json,c.shell_command,c.cwd
                 FROM attempts a JOIN trip_selected_checks s ON s.attempt_id=a.id AND s.revision=a.selected_checks_revision
                 JOIN trip_verification_checks c ON c.id=s.check_id AND c.enabled=1
                 WHERE a.id=?1 AND s.check_id=?2 AND s.required=1",
                params![attempt,selected.check_id],|entry|Ok((entry.get(0)?,entry.get(1)?,entry.get(2)?,entry.get(3)?,entry.get(4)?,entry.get(5)?))
            ).optional()?.ok_or_else(||anyhow!("selected check changed before reservation"))?;
            let current_command = crate::store::json_hash(&serde_json::json!({
                "kind":kind,"executable":executable,"arguments":arguments,"shell":shell,"cwd":current_cwd
            }))?;
            if revision != selected.selected_revision
                || current_command != selected.exact_command_hash
            {
                bail!("selected check command or selection revision changed before reservation")
            }
        }
        if let Some(binding) = selected {
            if let SelectedCheckAuthority::TaskAccess {
                grant_id,
                single_agent,
            } = &binding.authority
            {
                binding.require_task_access(&tx, attempt, grant_id, *single_agent)?;
            }
        }
        tx.execute("INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,evidence_json,created_at,suite_name,check_suite_version,launch_state,check_id,selected_check_revision,inputs_hash,acceptance_coverage_json,freshness_state) VALUES(?1,?2,?3,?4,?5,?6,'launch_reserved',?7,?8,?9,?10,'reserved',?11,?12,?13,?14,'reserved')",params![id,attempt,row.1,spec.executable.to_string_lossy(),serde_json::to_string(&spec.arguments)?,cwd.to_string_lossy(),serde_json::json!({"suite":suite,"ownership":"reserved"}).to_string(),Utc::now().to_rfc3339(),suite,spec.suite_version,selected.map(|value|value.check_id.as_str()),selected.map(|value|value.selected_revision),selected.map(|value|value.inputs_hash.as_str()),selected.map(|value|value.acceptance_coverage.as_str()).unwrap_or("[]")])?;
        if let Some(selected) = selected {
            if !single_agent {
                let current_scope = crate::store::json_hash(&serde_json::json!({
                    "attempt_id":attempt,"candidate_hash":row.1,"check_id":selected.check_id,
                    "selected_revision":selected.selected_revision,"cwd":spec.cwd.to_string_lossy()
                }))?;
                if current_scope != selected.scope_hash {
                    bail!("selected check candidate or working-directory scope changed before reservation")
                }
            }
            match &selected.authority {
                SelectedCheckAuthority::TaskAccess { grant_id, .. } => {
                    tx.execute(
                        "UPDATE check_runs SET evidence_json=json_set(evidence_json,'$.task_access_grant_id',?1) WHERE id=?2",
                        params![grant_id, id],
                    )?;
                    tx.execute(
                        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                         VALUES(?1,?2,'service','task_access.check_reserved','attempt',?3,?4,?5)",
                        params![uuid::Uuid::new_v4().to_string(),id,attempt,serde_json::json!({
                            "grant_id":grant_id,"check_run_id":id,"check_id":selected.check_id,
                            "candidate_hash":row.1,"selected_revision":selected.selected_revision,
                            "exact_command_hash":selected.exact_command_hash,"scope_hash":selected.scope_hash
                        }).to_string(),Utc::now().to_rfc3339()],
                    )?;
                }
                SelectedCheckAuthority::SingleAgent(authorization_id) => {
                    let changed = tx.execute(
                        "UPDATE workflow_check_authorizations SET consumed_at=CASE WHEN lifetime='once' THEN ?1 ELSE consumed_at END
                         WHERE id=?2 AND attempt_id=?3 AND check_id=?4 AND selected_revision=?5
                           AND exact_command_hash=?6 AND scope_hash=?7 AND decision='authorized'
                           AND (lifetime='run' OR consumed_at IS NULL)
                           AND id=(SELECT latest.id FROM workflow_check_authorizations latest
                             WHERE latest.attempt_id=?3 AND latest.check_id=?4 AND latest.selected_revision=?5
                               AND latest.exact_command_hash=?6 AND latest.scope_hash=?7
                             ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
                        params![Utc::now().to_rfc3339(),authorization_id,attempt,selected.check_id,
                            selected.selected_revision,selected.exact_command_hash,selected.scope_hash],
                    )?;
                    if changed != 1 {
                        bail!("the selected check's authorization changed or was used before reservation")
                    }
                }
                SelectedCheckAuthority::Exact(authorization_id) => {
                    let changed=tx.execute(
                        "UPDATE trip_check_authorizations SET consumed_at=CASE WHEN lifetime='once' THEN ?1 ELSE consumed_at END
                         WHERE id=?2 AND attempt_id=?3 AND check_id=?4 AND selected_revision=?5
                           AND exact_command_hash=?6 AND scope_hash=?7 AND decision='approved'
                           AND (lifetime='reusable' OR (lifetime='once' AND consumed_at IS NULL))
                           AND id=(SELECT latest.id FROM trip_check_authorizations latest
                             WHERE latest.attempt_id=trip_check_authorizations.attempt_id
                               AND latest.check_id=trip_check_authorizations.check_id
                               AND latest.selected_revision=trip_check_authorizations.selected_revision
                               AND latest.exact_command_hash=trip_check_authorizations.exact_command_hash
                               AND latest.scope_hash=trip_check_authorizations.scope_hash
                             ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1)",
                        params![Utc::now().to_rfc3339(),authorization_id,attempt,selected.check_id,
                            selected.selected_revision,selected.exact_command_hash,selected.scope_hash],
                    )?;
                    if changed != 1 {
                        bail!("selected check authorization was consumed concurrently")
                    }
                }
                SelectedCheckAuthority::Family {
                    id,
                    revision,
                    origin_authorization_id,
                } => {
                    if let Some(authorization_id) = origin_authorization_id {
                        let origin_current: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM trip_check_authorizations authorization
                             WHERE authorization.id=?1 AND authorization.attempt_id=?2
                               AND authorization.check_id=?3 AND authorization.selected_revision=?4
                               AND authorization.exact_command_hash=?5 AND authorization.scope_hash=?6
                               AND authorization.decision='approved' AND authorization.lifetime='family'
                               AND authorization.matching_rule_id=?7
                               AND authorization.id=(SELECT latest.id FROM trip_check_authorizations latest
                                 WHERE latest.attempt_id=authorization.attempt_id
                                   AND latest.check_id=authorization.check_id
                                   AND latest.selected_revision=authorization.selected_revision
                                   AND latest.exact_command_hash=authorization.exact_command_hash
                                   AND latest.scope_hash=authorization.scope_hash
                                 ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1))",
                            params![authorization_id,attempt,selected.check_id,selected.selected_revision,
                                selected.exact_command_hash,selected.scope_hash,id],
                            |row| row.get(0),
                        )?;
                        if !origin_current {
                            bail!("family-origin selected check authorization changed before reservation")
                        }
                    }
                    let denied: bool = tx.query_row(
                        "SELECT COALESCE((SELECT decision='denied' FROM trip_check_authorizations
                         WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3
                           AND exact_command_hash=?4 AND scope_hash=?5
                         ORDER BY created_at DESC,rowid DESC LIMIT 1),0)",
                        params![
                            attempt,
                            selected.check_id,
                            selected.selected_revision,
                            selected.exact_command_hash,
                            selected.scope_hash
                        ],
                        |row| row.get(0),
                    )?;
                    if denied {
                        bail!("selected check was denied before reservation")
                    }
                    let (kind,executable,cwd):(String,Option<String>,String)=tx.query_row(
                        "SELECT c.command_kind,c.executable,c.cwd FROM trip_selected_checks s
                         JOIN trip_verification_checks c ON c.id=s.check_id JOIN attempts a ON a.id=s.attempt_id
                         WHERE s.attempt_id=?1 AND s.check_id=?2 AND s.revision=a.selected_checks_revision",
                        params![attempt,selected.check_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
                    let family = crate::permissions::service_check_family(
                        &tx,
                        attempt,
                        &kind,
                        executable.as_deref(),
                        &cwd,
                    )?;
                    if crate::permissions::matching_service_check_rule(&tx, attempt, &family)?
                        != Some((id.clone(), *revision))
                    {
                        bail!("service-check permission rule changed before reservation")
                    }
                    if tx.execute("UPDATE trip_check_permission_rules SET use_count=use_count+1,last_used_at=?1
                        WHERE id=?2 AND revision=?3 AND revoked_at IS NULL",params![Utc::now().to_rfc3339(),id,revision])? != 1 {
                        bail!("service-check permission rule was revoked before reservation")
                    }
                }
            }
        }
        if let Some(request) = browser_receipt {
            let selected_authority = selected.map(|selected| match &selected.authority {
                SelectedCheckAuthority::TaskAccess { grant_id, .. } => serde_json::json!({
                    "kind":"task_access", "grant_id":grant_id,
                }),
                SelectedCheckAuthority::Exact(id) => serde_json::json!({
                    "kind":"exact",
                    "authorization_id":id,
                }),
                SelectedCheckAuthority::SingleAgent(id) => serde_json::json!({
                    "kind":"single_agent",
                    "authorization_id":id,
                }),
                SelectedCheckAuthority::Family {
                    id,
                    revision,
                    origin_authorization_id,
                } => serde_json::json!({
                    "kind":"family",
                    "rule_id":id,
                    "rule_revision":revision,
                    "origin_authorization_id":origin_authorization_id,
                }),
            });
            let authority = serde_json::json!({
                "attempt_id":attempt,
                "check_run_id":id,
                "check_id":selected.map(|selected| selected.check_id.as_str()),
                "candidate_hash":&row.1,
                "snapshot_id":&row.2,
                "workspace":&row.0,
                "suite":suite,
                "selected_revision":selected.map(|selected| selected.selected_revision),
                "inputs_hash":selected.map(|selected| selected.inputs_hash.as_str()),
                "command_hash":selected.map(|selected| selected.exact_command_hash.as_str()),
                "scope_hash":selected.map(|selected| selected.scope_hash.as_str()),
                "selected_authority":selected_authority,
                "spec":spec,
            });
            match reserve_browser_launch_receipt_in(
                &tx,
                request.launch,
                authority,
                &Utc::now().to_rfc3339(),
            )? {
                BrowserLaunchReservation::Reserved => {}
                BrowserLaunchReservation::Existing(existing) => {
                    return Ok(CheckReservation::Existing(existing));
                }
            }
        }
        tx.commit()?;
        Ok(CheckReservation::Reserved {
            workspace: row.0,
            candidate: row.1,
            snapshot: row.2,
        })
    }

    fn verify_candidate(&self, snapshot: &str, workspace: &str, hash: &str) -> Result<()> {
        let (manifest, attempt) = {
            let connection = self.store.lock()?;
            connection.query_row(
                "SELECT manifest_json,attempt_id FROM snapshots WHERE id=?1 AND manifest_hash=?2",
                params![snapshot, hash],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )?
        };
        let expected: SnapshotManifest = serde_json::from_str(&manifest)?;
        let temp = self.root.join(format!("verify-{}", uuid::Uuid::new_v4()));
        let (mut observed, _) =
            crate::snapshot::capture_task(&self.store, &attempt, Path::new(workspace), &temp)?;
        let binding = crate::review::bind_checkout_delta(&self.store, &attempt, &mut observed);
        std::fs::remove_dir_all(&temp)?;
        let observed_hash = binding?;
        if observed_hash != hash || serde_json::to_vec(&observed)? != serde_json::to_vec(&expected)?
        {
            bail!("workspace bytes drifted from exact frozen candidate")
        }
        Ok(())
    }
    fn check_command(
        &self,
        attempt: &str,
        workspace: &str,
        executable: &Path,
        check_root: &Path,
    ) -> Result<Command> {
        let (isolated, identity): (bool, String) = self
            .store
            .lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM workspace_setup_runs s WHERE s.workspace_id=w.id),
                    w.repository_identity
             FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
             JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             WHERE w.attempt_id=?1 AND w.path=?2 AND w.state='ready'
               AND w.repository_identity=p.repository_identity",
                params![attempt, workspace],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .context("Check workspace or repository changed before launch")?;
        let managed = crate::workspace::branch::managed(&*self.store.lock()?, attempt)?;
        let mut command = if isolated {
            let mut command =
                crate::workspace::setup::check_command(Path::new(workspace), executable)?;
            configure_check_environment(&mut command, true);
            command
        } else {
            local_check_command(
                Path::new(workspace),
                executable,
                &identity,
                managed.then_some(check_root),
            )?
        };
        if managed || isolated {
            crate::delivery::close_inherited_descriptors(&mut command)?;
        }
        Ok(command)
    }

    fn spawn_reserved_check(
        &self,
        id: &str,
        suite: &str,
        command: &mut Command,
        schedule_limit: Option<&ScheduledCheckLimit>,
        selected: Option<&SelectedCheckBinding>,
    ) -> Result<(Child, i32, String)> {
        let boot_identity = crate::supervisor::system_boot_identity()?;
        let mut admission = self.store.admission_connection()?;
        if let Some(limit) = schedule_limit {
            limit.require_runtime()?;
        }
        let tx = admission.transaction()?;
        let attempt: String = tx.query_row(
            "SELECT attempt_id FROM check_runs WHERE id=?1 AND (?2 IS NULL OR check_id=?2)",
            params![id, selected.map(|binding| &binding.check_id)],
            |row| row.get(0),
        )?;
        if crate::workflow::end::blocks_attempt(&tx, &attempt)? {
            bail!("End prevents launching a check for this task")
        }
        crate::workspace::setup::require_ready(&tx, &attempt)?;
        if checks_held(&tx, &attempt)? {
            return Err(ChecksHeld.into());
        }
        if let Some(binding) = selected {
            if !task_access::can_advance_in(&tx, &attempt)? {
                bail!(TASK_CHECK_STOP)
            }
            if let SelectedCheckAuthority::TaskAccess {
                grant_id,
                single_agent,
            } = &binding.authority
            {
                binding.require_task_access(&tx, &attempt, grant_id, *single_agent)?;
            }
        }
        // Keep the original spawn gate across the marker commit and process handoff.
        let connection = self.store.lock()?;
        if let Some(binding) = selected.filter(|binding| {
            matches!(
                &binding.authority,
                SelectedCheckAuthority::TaskAccess {
                    single_agent: true,
                    ..
                }
            )
        }) {
            // Single agent acceptance and history both verify the exact
            // authorization at reservation. Bind it to this run only.
            tx.execute(
                        "INSERT INTO workflow_check_authorizations(id,attempt_id,check_id,selected_revision,
                           exact_command_hash,scope_hash,decision,lifetime,created_at,consumed_at)
                         SELECT id,attempt_id,check_id,selected_check_revision,?1,?2,'authorized','once',created_at,?3
                         FROM check_runs WHERE id=?4",
                        params![binding.exact_command_hash,binding.scope_hash,Utc::now().to_rfc3339(),id],
                    )?;
        }
        let changed = tx.execute(
            "UPDATE check_runs SET launch_state='spawning',launch_boot_identity=?1,
                evidence_json=json_set(evidence_json,'$.capture_incomplete',json('true'))
             WHERE id=?2 AND status='launch_reserved' AND launch_state='reserved'",
            params![boot_identity, id],
        )?;
        if changed != 1 {
            bail!("check lost its pre-spawn reservation")
        }
        tx.commit()?;
        // A crash or write failure after spawn must leave output ownership
        // unresolved until positive EOF evidence has been saved.
        let check_schedule = |limit: &ScheduledCheckLimit| -> Result<()> {
            self.require_schedule_check_in(&connection, limit, true)?;
            let selected = selected
                .ok_or_else(|| anyhow!("Scheduled checks require exact selected authority"))?;
            let SelectedCheckAuthority::SingleAgent(authorization) = &selected.authority else {
                bail!("Scheduled checks require your approval for this specific run")
            };
            let current =
                single_agent_check_identity(&connection, &limit.attempt, &selected.check_id)?
                    .ok_or_else(|| anyhow!("Scheduled check selection changed before spawn"))?;
            let authorized: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM workflow_check_authorizations auth
                 WHERE auth.id=?1 AND auth.attempt_id=?2 AND auth.check_id=?3 AND auth.decision='authorized'
                   AND auth.selected_revision=?4 AND auth.exact_command_hash=?5 AND auth.scope_hash=?6
                   AND auth.id=(SELECT latest.id FROM workflow_check_authorizations latest
                     WHERE latest.attempt_id=auth.attempt_id AND latest.check_id=auth.check_id
                       AND latest.selected_revision=auth.selected_revision
                       AND latest.exact_command_hash=auth.exact_command_hash AND latest.scope_hash=auth.scope_hash
                     ORDER BY latest.created_at DESC,latest.rowid DESC LIMIT 1))",
                params![authorization,limit.attempt,selected.check_id,selected.selected_revision,
                    selected.exact_command_hash,selected.scope_hash], |row| row.get(0),
            )?;
            if !authorized
                || current.selected_revision != selected.selected_revision
                || current.command_hash != selected.exact_command_hash
                || current.scope_hash != selected.scope_hash
            {
                bail!("The scheduled check command, candidate, or your authorization changed before launch")
            }
            limit.require_runtime()?;
            if Instant::now() >= limit.command_deadline {
                bail!("The configured check timeout ended before spawn")
            }
            Ok(())
        };
        if let Some(limit) = schedule_limit {
            if let Err(error) = check_schedule(limit) {
                // This caller still owns the marker and has not called spawn.
                let message = format!("{error:#}");
                connection.execute(
                    "UPDATE check_runs SET status='launch_failed',launch_state='proven_nondelivery',
                       launch_boot_identity=NULL,launch_error=?3,finished_at=?4,
                       evidence_json=json_object('delivery','proven_nondelivery','error',?3)
                     WHERE id=?1 AND status='launch_reserved' AND launch_state='spawning'
                       AND launch_boot_identity=?2 AND recovery_root_pid IS NULL
                       AND recovery_process_group_id IS NULL AND recovery_anchor_json IS NULL
                       AND NOT EXISTS(SELECT 1 FROM check_processes WHERE check_id=?1)",
                    params![id, boot_identity, message, Utc::now().to_rfc3339()],
                )?;
                return Err(error);
            }
        }
        let spawned = spawn_check_process(command)
            .with_context(|| format!("launch configured check {suite}"));
        match spawned {
            Ok((child, pgid)) => Ok((child, pgid, boot_identity)),
            Err(error) => {
                let message = format!("{error:#}");
                connection.execute(
                    "UPDATE check_runs SET status='launch_failed',launch_state='failed',
                        launch_error=?1,evidence_json=json_object('error',?1),finished_at=?2
                     WHERE id=?3 AND status='launch_reserved' AND launch_state='spawning'
                       AND launch_boot_identity=?4",
                    params![message, Utc::now().to_rfc3339(), id, boot_identity],
                )?;
                Err(error)
            }
        }
    }

    fn finish_unspawned(&self, id: &str, status: &str, error: &str) -> Result<()> {
        let connection = self.store.lock()?;
        connection.execute(
            &format!(
                "UPDATE check_runs AS c SET status=?1,launch_state='proven_nondelivery',
                    launch_error=?2,evidence_json=json_object('error',?2,'delivery','proven_nondelivery'),
                    finished_at=?3 WHERE c.id=?4 AND c.status='launch_reserved' AND ({})",
                crate::recovery::CHECK_UNSPAWNED
            ),
            params![status, error, Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }
    fn fail_spawned(
        &self,
        id: &str,
        attempt: &str,
        mut child: Child,
        root_pid: u32,
        pgid: i32,
        start: Option<&str>,
        error: anyhow::Error,
        schedule_limit: Option<&ScheduledCheckLimit>,
    ) -> Result<serde_json::Value> {
        let capture = PendingCapture {
            check_id: id.to_owned(),
            stdout: child
                .stdout
                .take()
                .map(|reader| PipeCapture::new(reader, 0)),
            stderr: child
                .stderr
                .take()
                .map(|reader| PipeCapture::new(reader, 0)),
            completion_error: None,
            unpersisted_processes: Vec::new(),
        };
        self.fail_spawned_retaining(
            id,
            attempt,
            child,
            root_pid,
            pgid,
            start,
            error,
            capture,
            schedule_limit,
            &HashMap::new(),
            || self.process_inventory(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn fail_spawned_retaining(
        &self,
        id: &str,
        attempt: &str,
        mut child: Child,
        root_pid: u32,
        pgid: i32,
        start: Option<&str>,
        error: anyhow::Error,
        mut capture: PendingCapture,
        schedule_limit: Option<&ScheduledCheckLimit>,
        known: &HashMap<u32, String>,
        mut inventory: impl FnMut() -> Result<Vec<ProcessInfo>>,
    ) -> Result<serde_json::Value> {
        if let Some(failed) = error.downcast_ref::<CheckObservationWriteFailed>() {
            capture.unpersisted_processes = failed.processes.clone();
        }
        if let Some(limit) = schedule_limit {
            if let Some(start) = start.filter(|_| known.keys().any(|&pid| pid != root_pid)) {
                let cleanup = (|| -> Result<()> {
                    let inventory = inventory()?;
                    let live = live_known(known, &inventory);
                    self.signal_owned_scheduled_check(
                        id,
                        limit,
                        root_pid,
                        start,
                        pgid,
                        &live,
                        Instant::now() + PROCESS_INSPECTION_TIMEOUT,
                    )
                })();
                if let Err(cleanup_error) = cleanup {
                    tracing::warn!(check_id = %id, %cleanup_error, "Could not stop observed scheduled check processes");
                }
            }
            let detail = format!("{error:#}");
            // Lost inspection or durable identity never falls back to an unbound group kill.
            self.retain_child(child);
            capture.completion_error = Some(detail.clone());
            let processes = capture.unpersisted_processes.clone();
            self.retain_capture(capture);
            let mut connection = self.store.lock()?;
            let mut tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = Utc::now().to_rfc3339();
            let persisted = persist_failed_observations(&mut tx, id, &processes, &now);
            tx.execute("UPDATE check_runs SET status='recovery_required',launch_state='cleanup_unknown',
                launch_error=?2,exit_code=NULL,freshness_state='failed',finished_at=NULL,
                evidence_json=CASE WHEN ?3 THEN json_set(evidence_json,'$.capture_incomplete',json('true'))
                                  ELSE evidence_json END WHERE id=?1",
                params![id, detail, persisted.is_err()])?;
            record_check_recovery(
                &tx,
                attempt,
                &now,
                serde_json::json!({
                    "kind":"configured_check_cleanup_unknown","check_id":id,"reason":detail
                }),
            )?;
            tx.commit()?;
            persisted?;
            return Err(error);
        }
        let result = self.fail_spawned_with_inventory(
            id,
            attempt,
            &mut child,
            root_pid,
            pgid,
            start,
            error,
            known,
            &mut capture.unpersisted_processes,
            inventory,
        );
        if !child.try_wait().is_ok_and(|status| status.is_some()) {
            self.retain_child(child);
        }
        capture.completion_error = result.as_ref().err().map(|error| format!("{error:#}"));
        self.retain_capture(capture);
        result
    }

    fn retain_capture(&self, mut capture: PendingCapture) {
        if let Some(stdout) = &mut capture.stdout {
            stdout.discard_output();
        }
        if let Some(stderr) = &mut capture.stderr {
            stderr.discard_output();
        }
        self.pending_captures
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push_back(capture);
    }

    fn retain_child(&self, child: Child) {
        // Durable check ownership is retained separately; this handle lets the
        // service reap a child that exits after the bounded cleanup interval.
        self.pending_children
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(child);
    }

    pub(crate) fn reap_pending_children(&self) -> Result<()> {
        let reaped = {
            let mut children = self
                .pending_children
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            reap_children_with(&mut children, Child::try_wait)
        };
        let settled = self.settle_pending_captures();
        reaped.and(settled)
    }

    fn settle_pending_captures(&self) -> Result<()> {
        let mut captures = self
            .pending_captures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut first_error = None;
        // Round-robin ownership with bounded nonblocking reads; no drain thread
        // can wait indefinitely for an escaped or idle output writer.
        for _ in 0..captures.len().min(8) {
            let Some(mut capture) = captures.pop_front() else {
                break;
            };
            let observed = (|| -> Result<bool> {
                if let Some(stdout) = &mut capture.stdout {
                    stdout.read_available()?;
                }
                if let Some(stderr) = &mut capture.stderr {
                    stderr.read_available()?;
                }
                Ok(capture.stdout.as_ref().is_some_and(|stdout| stdout.eof)
                    && capture.stderr.as_ref().is_some_and(|stderr| stderr.eof))
            })();
            // A retained reader also owns an abandoned completion. Repair that
            // reservation even when reading fails, but publish EOF only after
            // both readers positively observed it.
            let settled = self
                .persist_retained_capture(&capture, observed.as_ref().is_ok_and(|eof| *eof))
                .and_then(|settled| observed.map(|_| settled));
            match settled {
                Ok(true) => {}
                Ok(false) => captures.push_back(capture),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    captures.push_back(capture);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn persist_capture_settlement(&self, check_id: &str) -> Result<()> {
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        record_capture_settlement(&tx, check_id)?;
        tx.commit()?;
        Ok(())
    }

    fn persist_retained_capture(&self, capture: &PendingCapture, eof: bool) -> Result<bool> {
        let mut connection = self.store.lock()?;
        let mut tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (status, attempt): (String, String) = tx.query_row(
            "SELECT status,attempt_id FROM check_runs WHERE id=?1",
            params![capture.check_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let recovery_pending = match status.as_str() {
            "launch_reserved" | "running" | "launch_ambiguous" => {
                let now = Utc::now().to_rfc3339();
                let evidence = serde_json::json!({
                    "capture_incomplete":true,
                    "completion_error":capture.completion_error,
                });
                tx.execute(
                    "UPDATE check_runs SET status='recovery_required',launch_state='cleanup_unknown',
                        exit_code=NULL,finished_at=NULL,freshness_state='failed',
                        evidence_json=json_patch(evidence_json,?1) WHERE id=?2",
                    params![evidence.to_string(),capture.check_id],
                )?;
                record_check_recovery(
                    &tx,
                    &attempt,
                    &now,
                    serde_json::json!({
                        "kind":"configured_check_completion_unknown", "check_id":capture.check_id,
                        "reason":"The check stopped being monitored before its result could be saved. Resolve recovery before continuing.",
                        "evidence":evidence,
                    }),
                )?;
                true
            }
            "recovery_required" => true,
            // Retry can supersede a capture-write failure before these readers
            // are reaped. Terminal status never substitutes for observed EOF.
            "finished" | "retry_superseded" | "reconciled_interrupted" | "reconciled_cancelled" => {
                if capture.unpersisted_processes.is_empty() {
                    return Ok(eof);
                }
                false
            }
            _ => bail!("retained check output has unexpected check state {status}"),
        };
        let persisted = persist_failed_observations(
            &mut tx,
            &capture.check_id,
            &capture.unpersisted_processes,
            &Utc::now().to_rfc3339(),
        );
        if recovery_pending && eof && persisted.is_ok() {
            // EOF cannot release recovery until every observed identity is durable.
            record_capture_settlement(&tx, &capture.check_id)?;
        }
        tx.commit()?;
        persisted?;
        Ok(eof)
    }

    fn process_inventory(&self) -> Result<Vec<ProcessInfo>> {
        let mut command = Command::new("/bin/ps");
        command.args(["-axo", "pid=,ppid=,pgid=,lstart="]);
        let bytes =
            self.inspect_process_output(&mut command, Instant::now() + PROCESS_INSPECTION_TIMEOUT)?;
        parse_process_inventory(bytes)
    }

    fn start_marker(&self, pid: u32, deadline: Instant) -> Result<String> {
        let mut command = Command::new("/bin/ps");
        command.args(["-o", "lstart=", "-p", &pid.to_string()]);
        let bytes = self.inspect_process_output(&mut command, deadline)?;
        let marker = canonical_start_marker(&String::from_utf8(bytes)?);
        if marker.is_empty() {
            bail!("cannot observe check PID start identity");
        }
        Ok(marker)
    }

    fn signal_processes(
        &self,
        processes: &[ProcessInfo],
        signal: i32,
        deadline: Instant,
    ) -> Result<()> {
        let mut signal_error = None;
        for process in processes {
            if Instant::now() >= deadline {
                bail!("check process signalling inspection deadline elapsed");
            }
            let current_start = match self.start_marker(process.pid, deadline) {
                Ok(start) => start,
                Err(error) => {
                    signal_error.get_or_insert(error);
                    continue;
                }
            };
            if same_process_start(&current_start, &process.start) {
                let result = unsafe { libc::kill(process.pid as libc::pid_t, signal) };
                if result != 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::ESRCH) {
                        signal_error.get_or_insert(error.into());
                    }
                }
            }
        }
        signal_error.map_or(Ok(()), Err)
    }

    fn inspect_process_output(&self, command: &mut Command, deadline: Instant) -> Result<Vec<u8>> {
        if Instant::now() >= deadline {
            bail!("check process inspection deadline elapsed");
        }
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("launch check process inspection")?;
        let result = (|| -> Result<Vec<u8>> {
            let stdout = child
                .stdout
                .take()
                .context("process inspection stdout missing")?;
            let mut capture = PipeCapture::new(stdout, PROCESS_INSPECTION_LIMIT);
            let mut status = None;
            loop {
                capture.read_available()?;
                if capture.total > PROCESS_INSPECTION_LIMIT {
                    bail!("check process inspection output exceeded its limit");
                }
                if status.is_none() {
                    status = child.try_wait()?;
                }
                if let Some(status) = status {
                    if !status.success() {
                        bail!("check process inspection failed");
                    }
                    if capture.eof {
                        return Ok(capture.tail.into_iter().collect());
                    }
                }
                if Instant::now() >= deadline {
                    bail!("check process inspection deadline elapsed");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            if !reap_until(&mut child, Instant::now() + INSPECTION_REAP_GRACE).unwrap_or(false) {
                self.retain_child(child);
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn fail_spawned_with_inventory<F>(
        &self,
        id: &str,
        attempt: &str,
        child: &mut Child,
        root_pid: u32,
        pgid: i32,
        start: Option<&str>,
        error: anyhow::Error,
        observed: &HashMap<u32, String>,
        unpersisted: &mut Vec<ProcessInfo>,
        mut inventory: F,
    ) -> Result<serde_json::Value>
    where
        F: FnMut() -> Result<Vec<ProcessInfo>>,
    {
        let recorded = (|| -> Result<(HashMap<u32, String>, bool)> {
            let connection = self.store.lock()?;
            let capture_incomplete = connection.query_row(
                "SELECT COALESCE(json_extract(evidence_json,'$.capture_incomplete'),0)=1
                 FROM check_runs WHERE id=?1",
                params![id],
                |row| row.get(0),
            )?;
            let mut statement = connection
                .prepare("SELECT pid,native_start_marker FROM check_processes WHERE check_id=?1")?;
            let rows = statement
                .query_map(params![id], |row| {
                    Ok((row.get::<_, i64>(0)? as u32, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            Ok((rows, capture_incomplete))
        })();
        let recorded_unknown = recorded.is_err();
        let (mut known, capture_incomplete) = recorded.unwrap_or_default();
        known.extend(observed.iter().map(|(&pid, start)| (pid, start.clone())));
        if let Some(start) = start {
            known.insert(root_pid, start.to_owned());
            let parent = std::process::id();
            if self
                .record_process(id, root_pid, start, pgid, parent)
                .is_err()
            {
                unpersisted.push(ProcessInfo {
                    pid: root_pid,
                    start: start.to_owned(),
                    pgid,
                    ppid: parent,
                });
            }
        }
        let failed_batch = error
            .downcast_ref::<CheckObservationWriteFailed>()
            .is_some();
        let before = inventory();
        let mut observations_persisted = false;
        if let Ok(inventory) = &before {
            observe_descendants(pgid, &mut known, inventory);
            let live = live_known(&known, inventory);
            observations_persisted = self.record_known(id, &known, &live).is_ok();
            let _ = self.signal_processes(
                &live,
                libc::SIGKILL,
                Instant::now() + PROCESS_INSPECTION_TIMEOUT,
            );
            if !observations_persisted {
                unpersisted.extend(live);
            }
        }
        // A rolled-back batch is recovery evidence, not authority to signal the group.
        if !failed_batch {
            let _ = unsafe { libc::killpg(pgid, libc::SIGKILL) };
            let _ = child.kill();
        }
        let reaped = if failed_batch && before.is_err() {
            child.try_wait().is_ok_and(|status| status.is_some())
        } else {
            reap_until(child, Instant::now() + Duration::from_secs(3)).unwrap_or(false)
        };
        let detail = format!("{error:#}");
        let after = inventory();
        let (inventory_state, members) = match after {
            Ok(inventory) => {
                observe_descendants(pgid, &mut known, &inventory);
                let members = inventory
                    .into_iter()
                    .filter(|process| process.pgid == pgid || is_known(&known, process))
                    .collect::<Vec<_>>();
                ("observed", members)
            }
            Err(_) => ("unknown", Vec::new()),
        };
        unpersisted.extend(members.iter().cloned());
        let mut recovery_required = recorded_unknown
            || capture_incomplete
            || !observations_persisted
            || inventory_state == "unknown"
            || !members.is_empty()
            || !reaped;
        let mut connection = self.store.lock()?;
        let mut tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let launch_boot_identity: Option<String> = tx.query_row(
            "SELECT launch_boot_identity FROM check_runs WHERE id=?1",
            params![id],
            |row| row.get(0),
        )?;
        let recovery_anchor = match (start, launch_boot_identity.as_deref()) {
            (Some(start), Some(boot_identity)) => Some(serde_json::to_string(
                &crate::domain::ProcessGenerationAnchor {
                    pid: root_pid,
                    process_group_id: pgid,
                    native_start_marker: canonical_start_marker(start),
                    boot_identity: boot_identity.to_owned(),
                },
            )?),
            _ => None,
        };
        let persisted = (|| -> Result<()> {
            if !members.is_empty() {
                let fresh = tx.savepoint()?;
                for process in &members {
                    persist_check_process(
                        &fresh,
                        id,
                        process.pid,
                        &process.start,
                        process.pgid,
                        process.ppid,
                        &now,
                    )?;
                }
                fresh.commit()?;
            }
            persist_failed_observations(&mut tx, id, unpersisted, &now)
        })();
        let capture_incomplete = capture_incomplete || persisted.is_err();
        recovery_required |= capture_incomplete;
        let mut evidence = serde_json::json!({
            "error":detail,"root_pid":root_pid,"process_group_id":pgid,
            "pre_cleanup_inventory":if before.is_ok(){"observed"}else{"unknown"},
            "post_cleanup_inventory":inventory_state,"known_members":members.len(),
            "quiescence_verified":!recovery_required,"delivery":"unknown"
        });
        if persisted.is_err() {
            evidence["capture_incomplete"] = true.into();
        }
        tx.execute(
            "UPDATE check_runs SET status=?1,launch_state='delivery_unknown',launch_error=?2,evidence_json=json_patch(evidence_json,?3),
             recovery_root_pid=?4,recovery_process_group_id=?5,recovery_anchor_json=COALESCE(?6,recovery_anchor_json),finished_at=CASE WHEN ?7 THEN NULL ELSE ?8 END WHERE id=?9",
            params![
                if recovery_required { "recovery_required" } else { "launch_ambiguous" },
                &detail,
                evidence.to_string(),
                i64::from(root_pid),
                pgid,
                recovery_anchor,
                recovery_required,
                now,
                id,
            ],
        )?;
        if recovery_required {
            record_check_recovery(
                &tx,
                attempt,
                &now,
                serde_json::json!({"kind":"configured_check_delivery_unknown","check_id":id,"root_pid":root_pid,"process_group_id":pgid,"pre_cleanup_inventory":if before.is_ok(){"observed"}else{"unknown"},"post_cleanup_inventory":inventory_state,"known_members":members.len(),"root_reaped":reaped,"evidence":{"capture_incomplete":capture_incomplete}}),
            )?;
        }
        tx.commit()?;
        persisted?;
        unpersisted.clear();
        Err(error)
    }
    fn finish_capture_failed(&self, id: &str, error: anyhow::Error) -> Result<serde_json::Value> {
        let detail = format!("{error:#}");
        let connection = self.store.lock()?;
        connection.execute(
            "UPDATE check_runs SET status='finished',launch_state='capture_failed',launch_error=?1,
             evidence_json=json_patch(evidence_json,?2),exit_code=NULL,finished_at=?3 WHERE id=?4 AND status='running'",
            params![
                &detail,
                serde_json::json!({"capture_failure":detail,"provider_output_in_database":false})
                    .to_string(),
                Utc::now().to_rfc3339(),
                id
            ],
        )?;
        Err(error.context("check process ended but output capture failed"))
    }
    fn record_process(&self, id: &str, pid: u32, start: &str, pgid: i32, ppid: u32) -> Result<()> {
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        persist_check_process(&tx, id, pid, start, pgid, ppid, &Utc::now().to_rfc3339())?;
        tx.commit()?;
        Ok(())
    }
    fn record_known(
        &self,
        id: &str,
        known: &HashMap<u32, String>,
        inventory: &[ProcessInfo],
    ) -> Result<()> {
        let mut known = inventory
            .iter()
            .filter(|process| is_known(known, process))
            .peekable();
        if known.peek().is_none() {
            return Ok(());
        }
        let mut connection = self.store.lock()?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        for process in known {
            persist_check_process(
                &tx,
                id,
                process.pid,
                &process.start,
                process.pgid,
                process.ppid,
                &now,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn record_new_members(
        &self,
        id: &str,
        known: &HashMap<u32, String>,
        inventory: &[ProcessInfo],
        recorded: &mut HashMap<u32, (String, i32, u32)>,
    ) -> Result<()> {
        let new = inventory
            .iter()
            .filter(|process| {
                is_known(known, process)
                    && !recorded
                        .get(&process.pid)
                        .is_some_and(|(start, group, parent)| {
                            same_process_start(start, &process.start)
                                && *group == process.pgid
                                && *parent == process.ppid
                        })
            })
            .cloned()
            .collect::<Vec<_>>();
        if let Err(source) = self.record_known(id, known, &new) {
            return Err(CheckObservationWriteFailed {
                source,
                processes: new,
            }
            .into());
        }
        for process in new {
            recorded.insert(process.pid, (process.start, process.pgid, process.ppid));
        }
        Ok(())
    }

    pub fn active_status(&self) -> Result<Vec<serde_json::Value>> {
        self.reap_pending_children()?;
        let running = {
            let connection = self.store.lock()?;
            let mut statement = connection.prepare(
                "SELECT id FROM check_runs WHERE status IN ('launch_reserved','running','recovery_required')",
            )?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        if running.is_empty() {
            return Ok(Vec::new());
        }
        let inventory = match self.process_inventory() {
            Ok(inventory) => inventory,
            // Recorded runs stay listed so no caller can read this as quiescence.
            Err(error) => {
                let reason = format!("running check process inventory is unknown: {error:#}");
                return Ok(running
                    .into_iter()
                    .map(|id| {
                        serde_json::json!({"check_id":id,"state":"process_inventory_unknown","reason":reason})
                    })
                    .collect());
            }
        };
        let connection = self.store.lock()?;
        let mut result = Vec::new();
        for id in running {
            let mut statement = connection
                .prepare("SELECT pid,native_start_marker FROM check_processes WHERE check_id=?1")?;
            let known = statement
                .query_map(params![id], |row| {
                    Ok((row.get::<_, i64>(0)? as u32, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            let live = live_known(&known, &inventory);
            result.push(serde_json::json!({"check_id":id,"state":if live.is_empty(){"running_process_unknown_or_finishing"}else{"running"},"live_pids":live.iter().map(|p|p.pid).collect::<Vec<_>>() }));
        }
        Ok(result)
    }
    pub(crate) fn interrupt_pending(
        &self,
        progress: &mut CheckInterruptProgress,
    ) -> Result<Vec<String>> {
        let inventory = self.process_inventory()?;
        let connection = self.store.lock()?;
        let mut statement=connection.prepare("SELECT DISTINCT cp.check_id,cp.pid,cp.native_start_marker,cp.process_group_id,cr.launch_boot_identity,cr.recovery_anchor_json FROM check_processes cp JOIN check_runs cr ON cr.id=cp.check_id WHERE cr.status IN ('launch_reserved','running','recovery_required') ORDER BY cp.check_id,cp.pid")?;
        let rows = statement
            .query_map([], |row| {
                Ok(InterruptGeneration {
                    check_id: row.get(0)?,
                    pid: row.get::<_, i64>(1)? as u32,
                    start: row.get(2)?,
                    group: row.get(3)?,
                    launch_boot: row.get(4)?,
                    anchor: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        drop(connection);
        let mut ids = Vec::new();
        let signal_deadline = Instant::now() + PROCESS_INSPECTION_TIMEOUT;
        let mut targets = rows;
        targets.extend(
            progress
                .targets
                .iter()
                .filter(|(target, outcome)| {
                    matches!(outcome, CheckInterruptOutcome::Pending { .. })
                        && !inventory.iter().any(|process| {
                            process.pid == target.pid
                                && same_process_start(&process.start, &target.start)
                        })
                })
                .map(|(target, _)| target.clone())
                .collect::<Vec<_>>(),
        );
        for target in targets {
            let issued = progress.attempt(target.clone(), || {
                match inventory.iter().find(|process| process.pid == target.pid) {
                    None => CheckInterruptOutcome::PositivelyStale,
                    Some(process) if !same_process_start(&process.start, &target.start) => {
                        CheckInterruptOutcome::PositivelyStale
                    }
                    Some(process) if process.pgid != target.group => {
                        CheckInterruptOutcome::Pending {
                            reason: "check process group changed; recovery must verify ownership"
                                .into(),
                        }
                    }
                    Some(_) => match self.start_marker(target.pid, signal_deadline) {
                        Err(error) => CheckInterruptOutcome::Pending {
                            reason: format!("{error:#}"),
                        },
                        Ok(start) if !same_process_start(&start, &target.start) => {
                            CheckInterruptOutcome::PositivelyStale
                        }
                        Ok(_) => {
                            if unsafe { libc::kill(target.pid as libc::pid_t, libc::SIGINT) } == 0 {
                                CheckInterruptOutcome::Issued
                            } else {
                                let error = std::io::Error::last_os_error();
                                if error.raw_os_error() == Some(libc::ESRCH) {
                                    CheckInterruptOutcome::PositivelyStale
                                } else {
                                    CheckInterruptOutcome::Pending {
                                        reason: error.to_string(),
                                    }
                                }
                            }
                        }
                    },
                }
            });
            if issued && !ids.contains(&target.check_id) {
                ids.push(target.check_id.clone());
            }
        }
        Ok(ids)
    }
}

#[cfg(test)]
pub(crate) fn assert_partial_drain_interrupt_progress() {
    use std::cell::Cell;
    let mut progress = CheckInterruptProgress::default();
    let target = |id: &str, pid| InterruptGeneration {
        check_id: id.into(),
        pid,
        start: "generation-one".into(),
        group: pid as i32,
        launch_boot: Some("boot-one".into()),
        anchor: Some("exact-anchor".into()),
    };
    let a = target("a", 41);
    let b = target("b", 42);
    let a_signals = Cell::new(0);
    let b_inspections = Cell::new(0);
    let b_signals = Cell::new(0);
    assert!(progress.attempt(a.clone(), || {
        a_signals.set(1);
        CheckInterruptOutcome::Issued
    }));
    assert!(!progress.attempt(b.clone(), || {
        b_inspections.set(b_inspections.get() + 1);
        CheckInterruptOutcome::Pending {
            reason: "start-marker inspection unavailable".into(),
        }
    }));
    assert!(progress.pending());
    assert!(!progress.attempt(a.clone(), || {
        a_signals.set(2);
        CheckInterruptOutcome::Issued
    }));
    assert!(progress.attempt(b.clone(), || {
        b_inspections.set(b_inspections.get() + 1);
        b_signals.set(b_signals.get() + 1);
        CheckInterruptOutcome::Issued
    }));
    assert!(!progress.pending());
    assert!(!progress.attempt(b, || {
        b_signals.set(2);
        CheckInterruptOutcome::Issued
    }));
    assert_eq!(
        (a_signals.get(), b_inspections.get(), b_signals.get()),
        (1, 2, 1)
    );
    let mut replaced = a;
    replaced.start = "generation-two".into();
    assert!(progress.attempt(replaced, || CheckInterruptOutcome::Issued));
}

#[cfg(test)]
pub(crate) use tests::{run_interruptible_drain_check, seeded_service as seeded_drain_service};

pub(crate) fn selected_authorized_on(
    connection: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
) -> Result<bool> {
    Ok(trip_selected_authority_on(connection, attempt, check_id, None)?.is_some())
}

fn trip_selected_authority_on(
    connection: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
    expected: Option<&SelectedCheckBinding>,
) -> Result<Option<SelectedCheckAuthority>> {
    let row: Option<(i64,String,Option<String>,Option<String>,Option<String>,String)> = connection.query_row(
            "SELECT a.selected_checks_revision,c.command_kind,c.executable,c.arguments_json,c.shell_command,c.cwd
             FROM attempts a JOIN trip_selected_checks s ON s.attempt_id=a.id AND s.revision=a.selected_checks_revision
             JOIN trip_verification_checks c ON c.id=s.check_id AND c.enabled=1
             WHERE a.id=?1 AND s.check_id=?2 AND s.required=1 AND a.phase='checks' AND a.candidate_hash IS NOT NULL",
            params![attempt,check_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))
        ).optional()?;
    let Some((revision, kind, executable, arguments, shell, cwd)) = row else {
        return Ok(None);
    };
    if require_local_check(
        executable.as_deref(),
        arguments.as_deref(),
        shell.as_deref(),
    )
    .is_err()
    {
        return Ok(None);
    }
    let candidate: String = connection.query_row(
        "SELECT candidate_hash FROM attempts WHERE id=?1",
        params![attempt],
        |row| row.get(0),
    )?;
    let command_hash = crate::store::json_hash(
        &serde_json::json!({"kind":kind,"executable":executable,"arguments":arguments,"shell":shell,"cwd":cwd}),
    )?;
    let scope_hash = crate::store::json_hash(
        &serde_json::json!({"attempt_id":attempt,"candidate_hash":candidate,"check_id":check_id,"selected_revision":revision,"cwd":cwd}),
    )?;
    if expected.is_some_and(|binding| {
        binding.exact_command_hash != command_hash || binding.scope_hash != scope_hash
    }) {
        return Ok(None);
    }
    selected_check_authority(
        connection,
        attempt,
        check_id,
        revision,
        &command_hash,
        &scope_hash,
        &kind,
        executable.as_deref(),
        &cwd,
    )
}

fn selected_check_authority(
    connection: &rusqlite::Connection,
    attempt: &str,
    check_id: &str,
    revision: i64,
    command_hash: &str,
    scope_hash: &str,
    kind: &str,
    executable: Option<&str>,
    cwd: &str,
) -> Result<Option<SelectedCheckAuthority>> {
    let exact: Option<(String, String, String, Option<String>, Option<String>)> = connection
        .query_row(
            "SELECT id,decision,lifetime,consumed_at,matching_rule_id FROM trip_check_authorizations
             WHERE attempt_id=?1 AND check_id=?2 AND selected_revision=?3
               AND exact_command_hash=?4 AND scope_hash=?5
             ORDER BY created_at DESC,rowid DESC LIMIT 1",
            params![attempt, check_id, revision, command_hash, scope_hash],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    if let Some((id, decision, lifetime, consumed, _)) = exact.as_ref() {
        if decision == "denied" {
            return Ok(None);
        }
        if decision == "approved"
            && (lifetime == "reusable" || (lifetime == "once" && consumed.is_none()))
        {
            return Ok(Some(SelectedCheckAuthority::Exact(id.clone())));
        }
    } else if let Some(grant_id) = task_access::grant_id_in(connection, attempt)? {
        return Ok(Some(SelectedCheckAuthority::TaskAccess {
            grant_id,
            single_agent: false,
        }));
    }
    let family = match crate::permissions::service_check_family(
        connection, attempt, kind, executable, cwd,
    ) {
        Ok(family) => family,
        Err(_) => return Ok(None),
    };
    Ok(
        crate::permissions::matching_service_check_rule(connection, attempt, &family)?.map(
            |(id, revision)| {
                let origin_authorization_id = exact.and_then(
                    |(authorization_id, decision, lifetime, _, matching_rule_id)| {
                        (decision == "approved"
                            && lifetime == "family"
                            && matching_rule_id.as_deref() == Some(id.as_str()))
                        .then_some(authorization_id)
                    },
                );
                SelectedCheckAuthority::Family {
                    id,
                    revision,
                    origin_authorization_id,
                }
            },
        ),
    )
}

// Ordinary builds retain network access. Protect the linked worktree pointer
// and the shared refs even in descendants that replace their environment.
fn local_check_command(
    root: &Path,
    executable: &Path,
    identity: &str,
    managed_root: Option<&Path>,
) -> Result<Command> {
    let repository = crate::workspace::inspect(root)?;
    if repository.root != root.canonicalize()? || repository.identity != identity {
        bail!("Cannot protect Git administration for this check. Review the workspace.")
    }
    let mut command = Command::new("/usr/bin/sandbox-exec");
    configure_check_environment(&mut command, managed_root.is_some());
    let mut policy = if let Some(check_root) = managed_root {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        if !cfg!(target_os = "macos")
            || repository.root != root
            || !Path::new("/usr/bin/sandbox-exec").is_file()
        {
            bail!("Cannot isolate this check. Review the workspace.")
        }
        let scratch = check_root.canonicalize()?.join("tmp");
        std::fs::DirBuilder::new().mode(0o700).create(&scratch)?;
        let mut bins = Vec::new();
        for bin in [
            "/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin",
            "/Applications/Xcode.app/Contents/Developer/usr/bin",
            "/Library/Developer/CommandLineTools/usr/bin",
        ] {
            let path = Path::new(bin);
            if path.try_exists()? && path.canonicalize()? == path {
                let metadata = path.metadata()?;
                if metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0 {
                    bins.push(path);
                }
            }
        }
        let mut ancestors = std::collections::BTreeSet::new();
        for path in bins.iter().copied().chain([
            root,
            repository.common_directory.as_path(),
            scratch.as_path(),
        ]) {
            ancestors.extend(path.ancestors().skip(1));
        }
        let mut metadata = String::new();
        for path in ancestors {
            metadata.push_str(&format!(" (literal {})", serde_json::to_string(path)?));
        }
        bins.extend([Path::new("/usr/bin"), Path::new("/bin")]);
        command
            .env("PATH", std::env::join_paths(bins)?)
            .env("TMPDIR", &scratch)
            .env("XDG_CACHE_HOME", &scratch)
            .env("CLANG_MODULE_CACHE_PATH", scratch.join("modules"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        format!(
            r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow process-fork process-exec sysctl-read)
(allow file-read* (literal "/private/var/select/sh") (literal "/var") (subpath {scratch}))
(allow file-read-metadata (literal "/Applications") (literal "/Library")
    (literal "/opt") (literal "/opt/homebrew") {metadata})
(allow file-read* (subpath "/usr") (subpath "/bin") (subpath "/sbin")
    (subpath "/System/Library") (subpath "/Library/Developer")
    (subpath "/Applications/Xcode.app") (subpath "/opt/homebrew/Cellar")
    (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom")
    (literal "/private/etc/hosts") (literal "/private/etc/resolv.conf")
    (subpath "/private/etc/ssl") (subpath {root}) (subpath {common}))
(deny file-read* (regex #"/([.]ssh|[.]aws|[.]gnupg|[.]config/gh|[.]git-credentials|[.]netrc|Library/Keychains)(/|$)"))
(allow file-write* (subpath {root}) (subpath {scratch}) (literal "/dev/null"))
(allow network-outbound (remote ip "*:*"))
(allow mach-lookup (global-name "com.apple.SystemConfiguration.DNSConfiguration"))
"#,
            root = serde_json::to_string(root)?,
            scratch = serde_json::to_string(&scratch)?,
            common = serde_json::to_string(&repository.common_directory)?,
        )
    } else {
        "(version 1)\n(allow default)\n".to_owned()
    };
    policy.push_str(&crate::workspace::git_write_denials(&repository)?);
    command.args(["-p", &policy]).arg(executable);
    Ok(command)
}

fn configure_check_environment(command: &mut Command, isolated_setup: bool) {
    command.env_clear();
    if isolated_setup {
        command.env("PATH", "/usr/bin:/bin");
    } else {
        for (key, value) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if matches!(
                name.as_ref(),
                "HOME"
                    | "PATH"
                    | "SHELL"
                    | "TMPDIR"
                    | "USER"
                    | "LOGNAME"
                    | "LANG"
                    | "TERM"
                    | "SSL_CERT_FILE"
                    | "SSL_CERT_DIR"
            ) || name.starts_with("LC_")
            {
                command.env(key, value);
            }
        }
    }
    // An empty Git protocol list also refuses file transports in child scripts.
    // Ordinary package downloads and loopback do not use this Git policy.
    command
        .envs(crate::providers::SUPERVISED_GIT_ENV)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null");
}

fn spawn_check_process(command: &mut Command) -> std::io::Result<(Child, i32)> {
    unsafe {
        command.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let child = command.spawn()?;
    // Successful spawn proves the original group was created before exec. A
    // short check can exit before identity inspection finishes, so a later
    // getpgid lookup cannot be required to rediscover this group.
    let pgid = child.id() as i32;
    Ok((child, pgid))
}

fn record_check_recovery(
    tx: &rusqlite::Transaction<'_>,
    attempt: &str,
    now: &str,
    detail: serde_json::Value,
) -> Result<()> {
    tx.execute(
        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
        params![now, attempt],
    )?;
    tx.execute(
        "UPDATE tasks SET attention='needs_recovery',version=version+1,updated_at=?1
        WHERE id=(SELECT task_id FROM attempts WHERE id=?2)
          AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=?2)",
        params![now, attempt],
    )?;
    tx.execute(
        "UPDATE claims SET state='unknown',updated_at=?1 WHERE attempt_id=?2",
        params![now, attempt],
    )?;
    tx.execute("INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at) VALUES(?1,NULL,?2,'attention_required',?3,?4,?4)",params![uuid::Uuid::new_v4().to_string(),attempt,detail.to_string(),now])?;
    Ok(())
}

fn record_capture_settlement(tx: &rusqlite::Transaction<'_>, check_id: &str) -> Result<()> {
    let launch_boot: Option<String> = tx.query_row(
        "SELECT launch_boot_identity FROM check_runs WHERE id=?1",
        params![check_id],
        |row| row.get(0),
    )?;
    let settlement = serde_json::json!({
        "source":"retained_output_eof", "check_id":check_id,
        "launch_boot_identity":launch_boot,
        "stdout_eof":true, "stderr_eof":true, "observed_at":Utc::now().to_rfc3339(),
    });
    let changed = tx.execute(
        "UPDATE check_runs SET evidence_json=json_set(evidence_json,'$.capture_settlement',json(?1))
         WHERE id=?2 AND json_extract(evidence_json,'$.capture_incomplete')=1",
        params![settlement.to_string(),check_id],
    )?;
    if changed != 1 {
        bail!("retained check output lost its durable capture marker")
    }
    tx.execute(
        "UPDATE recovery_records SET detail_json=json_set(detail_json,'$.evidence.capture_settlement',json(?1)),updated_at=?2
         WHERE state='attention_required' AND json_extract(detail_json,'$.check_id')=?3",
        params![settlement.to_string(),Utc::now().to_rfc3339(),check_id],
    )?;
    Ok(())
}

fn reap_children_with(
    children: &mut Vec<Child>,
    mut observe: impl FnMut(&mut Child) -> std::io::Result<Option<std::process::ExitStatus>>,
) -> Result<()> {
    let mut index = 0;
    let mut first_error = None;
    while index < children.len() {
        match observe(&mut children[index]) {
            Ok(Some(_)) => {
                children.swap_remove(index);
            }
            Ok(None) => index += 1,
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(anyhow!(error).context(format!(
                        "could not reap retained check child {}",
                        children[index].id()
                    )));
                }
                index += 1;
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn reap_until(child: &mut Child, deadline: Instant) -> Result<bool> {
    loop {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct PipeCapture<R> {
    reader: R,
    tail: VecDeque<u8>,
    limit: usize,
    total: usize,
    eof: bool,
    nonblocking: bool,
}

impl<R: Read + AsRawFd> PipeCapture<R> {
    fn new(reader: R, limit: usize) -> Self {
        Self {
            reader,
            tail: VecDeque::new(),
            limit,
            total: 0,
            eof: false,
            nonblocking: false,
        }
    }

    fn read_available(&mut self) -> Result<()> {
        if !self.nonblocking {
            let fd = self.reader.as_raw_fd();
            // Retain the owned reader if configuring it fails, and never read
            // it in blocking mode. A later settlement pass can retry.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            self.nonblocking = true;
        }
        let mut buffer = [0_u8; 16384];
        // A continuously writing child cannot monopolize timeout/ownership checks.
        for _ in 0..64 {
            match self.reader.read(&mut buffer) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(count) => {
                    self.total = self.total.saturating_add(count);
                    if self.limit != 0 {
                        for byte in &buffer[..count] {
                            if self.tail.len() == self.limit {
                                self.tail.pop_front();
                            }
                            self.tail.push_back(*byte);
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn captured(&self) -> Captured {
        Captured {
            text: String::from_utf8_lossy(&self.tail.iter().copied().collect::<Vec<_>>())
                .into_owned(),
            truncated: self.total > self.limit,
        }
    }

    fn discard_output(&mut self) {
        self.tail = VecDeque::new();
        self.limit = 0;
    }
}

fn canonical_start_marker(start: &str) -> String {
    start.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn persist_failed_observations(
    tx: &mut rusqlite::Transaction<'_>,
    id: &str,
    processes: &[ProcessInfo],
    now: &str,
) -> Result<()> {
    if processes.is_empty() {
        return Ok(());
    }
    // Keep recovery held if this retry fails, and preserve any fresher observation.
    let savepoint = tx.savepoint()?;
    {
        let mut insert = savepoint.prepare_cached(
            "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
             SELECT ?1,?2,?3,?4,?5,?6 WHERE NOT EXISTS(
               SELECT 1 FROM check_processes WHERE check_id=?1 AND pid=?2 AND native_start_marker=?3)",
        )?;
        for process in processes.iter().rev() {
            insert
                .execute(params![
                    id,
                    process.pid,
                    canonical_start_marker(&process.start),
                    process.pgid,
                    process.ppid,
                    now,
                ])
                .context("preserve check process identity for recovery")?;
        }
    }
    savepoint
        .commit()
        .context("preserve check process observations for recovery")
}

fn persist_check_process(
    tx: &rusqlite::Connection,
    id: &str,
    pid: u32,
    start: &str,
    pgid: i32,
    ppid: u32,
    now: &str,
) -> Result<()> {
    let canonical = canonical_start_marker(start);
    let markers = {
        let mut statement = tx.prepare(
            "SELECT native_start_marker FROM check_processes WHERE check_id=?1 AND pid=?2",
        )?;
        let rows = statement
            .query_map(params![id, i64::from(pid)], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    // Reconcile only this observed generation; a reused PID can retain other starts.
    for marker in markers {
        if marker != canonical && canonical_start_marker(&marker) == canonical {
            tx.execute(
                "DELETE FROM check_processes WHERE check_id=?1 AND pid=?2 AND native_start_marker=?3",
                params![id, i64::from(pid), marker],
            )?;
        }
    }
    tx.execute(
        "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(check_id,pid,native_start_marker) DO UPDATE SET
           process_group_id=excluded.process_group_id,parent_pid=excluded.parent_pid,last_seen_at=excluded.last_seen_at",
        params![id, i64::from(pid), canonical, pgid, i64::from(ppid), now],
    )?;
    Ok(())
}

fn parse_process_inventory(bytes: Vec<u8>) -> Result<Vec<ProcessInfo>> {
    let mut values = Vec::new();
    for line in String::from_utf8(bytes)?
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 8 {
            bail!("check process inventory contained a malformed row")
        }
        let (Ok(pid), Ok(ppid), Ok(pgid)) =
            (fields[0].parse(), fields[1].parse(), fields[2].parse())
        else {
            bail!("check process inventory contained an unparseable identity row")
        };
        values.push(ProcessInfo {
            pid,
            ppid,
            pgid,
            start: fields[3..8].join(" "),
        })
    }
    if values.is_empty() {
        bail!("check process inventory was empty")
    }
    Ok(values)
}
fn is_known(known: &HashMap<u32, String>, process: &ProcessInfo) -> bool {
    known
        .get(&process.pid)
        .is_some_and(|start| same_process_start(start, &process.start))
}
fn observe_descendants(pgid: i32, known: &mut HashMap<u32, String>, inventory: &[ProcessInfo]) {
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let mut changed = true;
    while changed {
        changed = false;
        for process in inventory {
            let parent = by_pid
                .get(&process.ppid)
                .is_some_and(|value| is_known(known, value));
            if (process.pgid == pgid || parent) && !is_known(known, process) {
                known.insert(process.pid, process.start.clone());
                changed = true
            }
        }
    }
}
fn live_known(known: &HashMap<u32, String>, inventory: &[ProcessInfo]) -> Vec<ProcessInfo> {
    inventory
        .iter()
        .filter(|process| is_known(known, process))
        .cloned()
        .collect()
}
fn validate_spec(spec: &CheckSpec) -> Result<()> {
    if !spec.executable.is_absolute() || !spec.executable.is_file() {
        bail!("configured check executable must be an existing absolute file")
    }
    if !(1..=3600).contains(&spec.timeout_seconds) {
        bail!("check timeout must be between 1 and 3600 seconds")
    }
    crate::permissions::validate_check_command(spec.executable.to_str(), &spec.arguments, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp_root(name: &str) -> (PathBuf, Cleanup) {
        let root =
            std::env::temp_dir().join(format!("agentpane-check-{name}-{}", uuid::Uuid::new_v4()));
        (root.clone(), Cleanup(root))
    }

    #[test]
    fn managed_check_child_cannot_push_a_local_ref() -> Result<()> {
        let (root, _cleanup) = temp_root("local-transport");
        std::fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let mut inherited = Command::new("/bin/sh");
        inherited
            .env("SSH_AUTH_SOCK", "fixture")
            .env("AGENTPANE_ROLE_TOKEN", "fixture")
            .env("GIT_ALLOW_PROTOCOL", "file");
        configure_check_environment(&mut inherited, true);
        assert!(inherited.get_envs().all(|(key, value)| match key.to_str() {
            Some("SSH_AUTH_SOCK" | "AGENTPANE_ROLE_TOKEN") => value.is_none(),
            Some("GIT_ALLOW_PROTOCOL") => value.is_some_and(|v| v.is_empty()),
            _ => true,
        }));
        let git = |args: &[&str]| {
            let mut command = Command::new("git");
            configure_check_environment(&mut command, false);
            command.current_dir(&root).args(args).output()
        };
        assert!(git(&["init", "-q", "--template=", "-b", "main", "source"])?
            .status
            .success());
        assert!(git(&["init", "-q", "--bare", "--template=", "target.git"])?
            .status
            .success());
        let message = "Create the local check input";
        assert!(!message.contains(['\n', '\r', ':']));
        assert!(git(&[
            "-C",
            "source",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-qm",
            message,
        ])?
        .status
        .success());
        let log = git(&["-C", "source", "log", "-1", "--format=%B"])?;
        assert!(log.status.success());
        assert_eq!(String::from_utf8(log.stdout)?.trim_end(), message);

        let repository = crate::workspace::inspect(&root.join("source"))?;
        let worktree = root.join("task");
        crate::workspace::create_detached_worktree(&repository, &worktree, &repository.head)?;
        std::fs::write(root.join("account-fixture"), "synthetic")?;
        std::fs::write(
            worktree.join("check.sh"),
            "set -eu\n\
             test -z \"${SSH_AUTH_SOCK-}${AGENTPANE_ROLE_TOKEN-}\"\n\
             test -z \"$GIT_ALLOW_PROTOCOL\" && test \"$GIT_PROTOCOL_FROM_USER\" = 0 || exit 4\n\
             test \"$GIT_NO_LAZY_FETCH:$GIT_TERMINAL_PROMPT:$GIT_OPTIONAL_LOCKS\" = 1:0:0\n\
             git rev-parse --verify refs/heads/main > build.txt\n\
             test -s build.txt\n\
             if test \"$3\" = managed; then\n\
             test -z \"${HOME-}\" || exit 5\n\
             if HOME=.. /bin/cat ../account-fixture >/dev/null 2>&1; then exit 6; fi\n\
             if (exec 3>>.git) 2>/dev/null; then exit 2; fi\n\
             test -r ../source/.git/config\n\
             if (exec 3>>../source/.git/config) 2>/dev/null; then exit 7; fi\n\
             if git update-ref refs/heads/owned HEAD 2>/dev/null; then exit 3; fi\n\
             if test \"$1\" = build; then\n\
             printf 'int answer(void) { return 42; }\\n' | clang -x c -c -o \"$TMPDIR/answer.o\" -\n\
             test -s \"$TMPDIR/answer.o\"\n\
             fi\n\
             fi\n\
             if test \"$1\" = publish; then git push \"$2\" refs/heads/main:refs/heads/review; fi\n",
        )?;
        let remote = format!("file://{}", root.join("target.git").display());
        let pointer = std::fs::read(worktree.join(".git"))?;
        for (provider, action) in [
            (false, "build"),
            (false, "publish"),
            (true, "build"),
            (true, "publish"),
        ] {
            let mut command = if provider {
                let process = crate::providers::ProviderProcess {
                    executable_version: "local-child",
                    provider: crate::domain::Provider::Codex,
                    executable: Path::new("/bin/sh"),
                    arguments: &[],
                    environment: &[
                        ("GIT_ALLOW_PROTOCOL".into(), "file".into()),
                        ("GIT_PROTOCOL_FROM_USER".into(), "1".into()),
                        ("SSH_AUTH_SOCK".into(), "fixture".into()),
                    ],
                    cwd: &worktree,
                    supervision_executable: Path::new("/bin/false"),
                };
                let launch = process.supervised_command(&root.join("anchor"), &[])?;
                assert!(launch.get_env("SSH_AUTH_SOCK").is_none());
                // Only exercise the rebuilt environment here. Native tools check their own policy.
                let mut command = Command::new(process.executable);
                command.env_clear();
                for key in [
                    "PATH",
                    "GIT_ALLOW_PROTOCOL",
                    "GIT_PROTOCOL_FROM_USER",
                    "GIT_NO_LAZY_FETCH",
                    "GIT_TERMINAL_PROMPT",
                    "GIT_OPTIONAL_LOCKS",
                ] {
                    command.env(key, launch.get_env(key).unwrap());
                }
                command
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("LC_ALL", "C");
                command
            } else {
                let check_root = root.join(action);
                std::fs::create_dir(&check_root)?;
                let mut command = local_check_command(
                    &worktree,
                    Path::new("/bin/sh"),
                    &repository.identity,
                    Some(&check_root),
                )?;
                crate::delivery::close_inherited_descriptors(&mut command)?;
                command
            };
            command
                .current_dir(&worktree)
                .args(["check.sh", action, &remote])
                .arg(if provider { "provider" } else { "managed" })
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (child, _) = spawn_check_process(&mut command)?;
            let result = child.wait_with_output()?;
            if !provider && action == "build" {
                assert!(
                    result.status.success(),
                    "Managed build failed ({}) {}",
                    result.status,
                    String::from_utf8_lossy(&result.stderr[..result.stderr.len().min(320)])
                );
                assert!(root.join("build/tmp/answer.o").is_file());
            } else {
                assert_eq!(result.status.success(), action == "build");
            }
            assert_eq!(std::fs::read(worktree.join(".git"))?, pointer);
            assert_eq!(
                std::fs::read_to_string(worktree.join("build.txt"))?.trim(),
                repository.head
            );
            if action == "publish" {
                assert!(String::from_utf8(result.stderr)?.contains("transport 'file' not allowed"));
            }
        }
        assert_eq!(
            git(&[
                "-C",
                "source",
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/owned"
            ])?
            .status
            .code(),
            Some(1)
        );
        assert_eq!(
            git(&[
                "-C",
                "target.git",
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/review"
            ])?
            .status
            .code(),
            Some(1)
        );
        Ok(())
    }

    pub(crate) fn seeded_service(root: &Path, check_id: &str) -> (Store, CheckService) {
        std::fs::create_dir_all(root).unwrap();
        let store = Store::open(&root.join("state.sqlite3")).unwrap();
        {
            let connection = store.lock().unwrap();
            let now = "2026-01-01T00:00:00Z";
            let root_text = root.to_string_lossy().into_owned();
            let identity_text = root.join("identity").to_string_lossy().into_owned();
            connection.execute(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,queue_paused,created_at,updated_at)
                 VALUES('p','Project',?1,?2,'base',0,?3,?3)",
                params![root_text, identity_text, now],
            ).unwrap();
            connection.execute(
                "INSERT INTO tasks(id,project_id,title,description,acceptance_criteria_json,lifecycle,created_at,updated_at)
                 VALUES('t','p','Task','check recovery','[]','validation',?1,?1)",
                params![now],
            ).unwrap();
            connection.execute(
                "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,scope_hash,configuration_hash,created_at,updated_at)
                 VALUES('a','t','context','checks','base',1,'running','scope','configuration',?1,?1)",
                params![now],
            ).unwrap();
            connection.execute(
                "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                 VALUES('claim','t','a',?1,'running',?2,?2)",
                params![identity_text, now],
            ).unwrap();
            connection.execute(
                "INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,evidence_json,created_at,suite_name,check_suite_version,launch_state,launch_boot_identity)
                 VALUES(?1,'a','candidate','/bin/sh','[]',?2,'launch_reserved',json_object('capture_incomplete',json('true')),?3,'causal',1,'spawning','fixture-boot')",
                params![check_id, root_text, now],
            ).unwrap();
        }
        let supervisor = Supervisor::new(store.clone(), root.join("transcripts"));
        let service = CheckService::new(store.clone(), supervisor, root.join("artifacts"));
        (store, service)
    }

    pub(crate) fn run_interruptible_drain_check(
        service: CheckService,
        root: PathBuf,
        ready: std::sync::mpsc::Sender<()>,
    ) -> Result<serde_json::Value> {
        let mut command = Command::new("/bin/sleep");
        command
            .arg("30")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        service.store.lock()?.execute(
            "UPDATE check_runs SET launch_state='reserved' WHERE id='held-check'",
            [],
        )?;
        let (mut child, pgid, _) =
            service.spawn_reserved_check("held-check", "causal", &mut command, None, None)?;
        let pid = child.id();
        let start = service.start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)?;
        record_current_anchor(&service.store, "held-check", pid, pgid, &start);
        service.record_process("held-check", pid, &start, pgid, std::process::id())?;
        service.store.lock()?.execute(
            "UPDATE check_runs SET status='running',launch_state='started' WHERE id='held-check'",
            [],
        )?;
        let stdout = child.stdout.take().context("fixture stdout missing")?;
        let stderr = child.stderr.take().context("fixture stderr missing")?;
        // The caller owns the real coordinator mutex across this same completion
        // path used by run_selected, including retained output and process proof.
        ready.send(())?;
        service.complete_running_check(
            "held-check".into(),
            "a".into(),
            "causal".into(),
            CheckSpec {
                executable: "/bin/sleep".into(),
                arguments: vec!["30".into()],
                timeout_seconds: 8,
                suite_version: 1,
                cwd: ".".into(),
            },
            None,
            root.to_string_lossy().into_owned(),
            "candidate".into(),
            "unused-snapshot".into(),
            root,
            pid,
            start,
            pgid,
            child,
            stdout,
            stderr,
            || service.process_inventory(),
        )
    }

    fn spawned_owned_child() -> (Child, u32, i32, String) {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 30"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            command.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let child = command.spawn().unwrap();
        let root_pid = child.id();
        let start = crate::supervisor::native_start_marker(root_pid).unwrap();
        let pgid = unsafe { libc::getpgid(root_pid as libc::pid_t) };
        assert!(pgid > 0);
        (child, root_pid, pgid, start)
    }

    fn record_current_anchor(store: &Store, check_id: &str, pid: u32, pgid: i32, start: &str) {
        let boot = crate::supervisor::system_boot_identity().unwrap();
        let anchor = crate::domain::ProcessGenerationAnchor {
            pid,
            process_group_id: pgid,
            native_start_marker: start.to_owned(),
            boot_identity: boot.clone(),
        };
        store.lock().unwrap().execute(
            "UPDATE check_runs SET launch_boot_identity=?1,recovery_root_pid=?2,recovery_process_group_id=?3,recovery_anchor_json=?4 WHERE id=?5",
            params![boot,i64::from(pid),pgid,serde_json::to_string(&anchor).unwrap(),check_id],
        ).unwrap();
    }

    fn recovery_command(store: &Store, check_id: &str) -> crate::domain::HumanCommand {
        let (recovery_id, version) = store.lock().unwrap().query_row(
            "SELECT r.id,t.version FROM recovery_records r JOIN attempts a ON a.id=r.attempt_id
             JOIN tasks t ON t.id=a.task_id WHERE json_extract(r.detail_json,'$.check_id')=?1 AND r.state='attention_required'",
            params![check_id],
            |row| Ok((row.get(0)?,row.get(1)?)),
        ).unwrap();
        crate::domain::HumanCommand::ResolveRecovery {
            operation_id: uuid::Uuid::new_v4().to_string(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            recovery_id,
            session_id: None,
            expected_version: version,
            decision: "confirm_quiescent".into(),
            evidence: "Checked the stopped check".into(),
        }
    }

    fn durable_recovery_state(
        store: &Store,
        check_id: &str,
    ) -> (String, String, String, String, String, i64) {
        store
            .lock()
            .unwrap()
            .query_row(
                "SELECT cr.status,cr.launch_state,a.status,t.attention,c.state,
                    (SELECT COUNT(*) FROM recovery_records r
                     WHERE r.attempt_id=a.id AND r.state='attention_required')
             FROM check_runs cr JOIN attempts a ON a.id=cr.attempt_id
             JOIN tasks t ON t.id=a.task_id JOIN claims c ON c.attempt_id=a.id
             WHERE cr.id=?1",
                params![check_id],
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
            .unwrap()
    }

    #[test]
    fn scheduled_check_missing_or_contended_clock_never_recreates_deadline() {
        let (root, _cleanup) = temp_root("original-check-clock");
        let (mut store, _) = seeded_service(&root, "clock-check");
        assert!(store.original_schedule_deadline("occurrence").is_err());
        let clocks = Arc::new(Mutex::new(HashMap::new()));
        store.schedule_preparation_clocks = Some(clocks.clone());
        assert!(store.original_schedule_deadline("occurrence").is_err());
        let origin = Instant::now();
        clocks.lock().unwrap().insert(
            "occurrence".into(),
            crate::operations::ScheduleClock {
                origin,
                allowance: Duration::from_secs(30),
            },
        );
        let held = clocks.lock().unwrap();
        assert!(store
            .original_schedule_deadline("occurrence")
            .unwrap_err()
            .to_string()
            .contains("busy"));
        drop(held);
        assert_eq!(
            store.original_schedule_deadline("occurrence").unwrap(),
            origin + Duration::from_secs(30)
        );
    }

    #[test]
    fn run_controls_recheck_a_project_hold_before_check_spawn() -> Result<()> {
        let (root, _cleanup) = temp_root("project-check-hold");
        let (store, service) = seeded_service(&root, "prepared");
        store.lock()?.execute_batch(
            "UPDATE check_runs SET launch_state='reserved';
             INSERT INTO project_run_controls(project_id,started_at,paused,start_limit,
                    failure_limit,concurrency_limit,hold_checks) VALUES('p','now',0,5,2,1,1);",
        )?;
        let marker = root.join("spawned");
        let mut command = Command::new("/usr/bin/touch");
        command.arg(&marker);
        let error = service
            .spawn_reserved_check("prepared", "causal", &mut command, None, None)
            .unwrap_err();
        assert!(error.is::<ChecksHeld>(), "{error:#}");
        assert!(!marker.exists());
        Ok(())
    }

    #[test]
    fn task_access_cannot_spawn_a_check_after_selection_is_removed() {
        let (root, _cleanup) = temp_root("stale-task-check");
        let (store, service) = seeded_service(&root, "task-check");
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET launch_state='reserved',check_id='removed'",
                [],
            )
            .unwrap();
        let marker = root.join("spawned");
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "touch \"$1\"", "check"]).arg(&marker);
        for single_agent in [false, true] {
            let binding = SelectedCheckBinding {
                schedule_limit: None,
                check_id: "removed".into(),
                selected_revision: 1,
                inputs_hash: "inputs".into(),
                acceptance_coverage: "[]".into(),
                authority: SelectedCheckAuthority::TaskAccess {
                    grant_id: "grant".into(),
                    single_agent,
                },
                exact_command_hash: "command".into(),
                scope_hash: "scope".into(),
            };
            let error = service
                .spawn_reserved_check("task-check", "causal", &mut command, None, Some(&binding))
                .unwrap_err();
            assert!(error.to_string().contains("changed"), "{error:#}");
        }
        assert!(!marker.exists());
        let launch_state: String = store
            .lock()
            .unwrap()
            .query_row("SELECT launch_state FROM check_runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(launch_state, "reserved");
    }

    #[test]
    fn task_access_does_not_accept_a_late_success_after_revocation() {
        let (root, _cleanup) = temp_root("revoked-check");
        let (store, service) = seeded_service(&root, "revoked-check");
        store.lock().unwrap().execute_batch(
            "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,folder,scope_hash,state,created_at)
             VALUES('grant','t',1,'a','a','folder','scope','revoked','now');
             UPDATE check_runs SET status='running',launch_state='started',
                evidence_json=json_object('task_access_grant_id','grant');",
        ).unwrap();
        let mut evidence = serde_json::json!({});
        let result = service
            .persist_completion(
                "revoked-check",
                "a",
                Some(0),
                false,
                &mut evidence,
                Duration::from_secs(1),
                None,
            )
            .unwrap();
        assert_eq!(result, None);
        assert_eq!(evidence["task_access_stop_reason"], TASK_CHECK_STOP);
        let current: bool = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT freshness_state='current' OR exit_code IS NOT NULL FROM check_runs",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!current);
    }

    #[test]
    fn scheduled_check_expired_original_bound_refuses_actual_spawn() {
        let (root, _cleanup) = temp_root("expired-check-spawn");
        let (store, service) = seeded_service(&root, "expired-check");
        store
            .lock()
            .unwrap()
            .execute("UPDATE check_runs SET launch_state='reserved'", [])
            .unwrap();
        let limit = ScheduledCheckLimit {
            occurrence: "occurrence".into(),
            grant: "grant".into(),
            task: "t".into(),
            attempt: "a".into(),
            wall_deadline: Utc::now() + chrono::Duration::seconds(30),
            monotonic_deadline: Instant::now(),
            command_deadline: Instant::now() + Duration::from_secs(30),
        };
        let marker = root.join("spawned");
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "touch \"$1\"", "check"]).arg(&marker);
        let error = service
            .spawn_reserved_check("expired-check", "causal", &mut command, Some(&limit), None)
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("original scheduled runtime allowance has ended"));
        assert!(!marker.exists());
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row("SELECT launch_state FROM check_runs", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "reserved"
        );
    }

    #[test]
    fn scheduled_check_delayed_monitor_entry_cannot_reset_original_deadline() {
        let (root, _cleanup) = temp_root("delayed-check-monitor");
        let (store, service) = seeded_service(&root, "delayed-check");
        let origin = Instant::now();
        let limit = ScheduledCheckLimit {
            occurrence: "occurrence".into(),
            grant: "grant".into(),
            task: "t".into(),
            attempt: "a".into(),
            wall_deadline: Utc::now() + chrono::Duration::seconds(30),
            monotonic_deadline: origin + Duration::from_millis(50),
            command_deadline: origin + Duration::from_secs(30),
        };
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "exit 0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid) = spawn_check_process(&mut command).unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='delayed-check'",
                [],
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(75));
        let result = service
            .complete_running_check(
                "delayed-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec!["-c".into(), "exit 0".into()],
                    timeout_seconds: 30,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                Some(limit),
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                root,
                pid,
                "exited-check".into(),
                pgid,
                child,
                stdout,
                stderr,
                || Ok(vec![]),
            )
            .unwrap();
        assert_eq!(result["exit_code"], 0);
        assert_eq!(result["passed"], false);
        assert_eq!(result["timed_out"], false);
        assert!(result["evidence"]["schedule_stop_reason"]
            .as_str()
            .unwrap()
            .contains("original scheduled runtime allowance has ended"));
        assert!(origin.elapsed() < Duration::from_secs(5));
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row("SELECT freshness_state FROM check_runs", [], |row| row
                    .get::<_, String>(
                    0
                ))
                .unwrap(),
            "failed"
        );
    }

    #[test]
    fn workspace_switch_check_refusal_requires_an_unspawned_reservation() -> Result<()> {
        let (root, _cleanup) = temp_root("refused-before-spawn");
        let (store, service) = seeded_service(&root, "candidate-check");
        let births = || {
            let db = store.lock()?;
            crate::service::shutdown::verify_check_births(&db, "fixture-boot")
        };
        service.finish_unspawned("candidate-check", "precondition_failed", "late failure")?;
        assert_eq!(
            durable_recovery_state(&store, "candidate-check").1,
            "spawning"
        );
        assert!(births().is_err());
        store.lock()?.execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}'",
        )?;
        let error = service
            .verify_candidate("missing", "/fixture", "candidate")
            .unwrap_err();
        service.finish_unspawned("candidate-check", "precondition_failed", &error.to_string())?;
        let state = durable_recovery_state(&store, "candidate-check");
        assert_eq!(state.0, "precondition_failed");
        assert_eq!(state.1, "proven_nondelivery");
        births()?;
        crate::recovery::verify_installed_root_quiescent(&store)?;
        assert_eq!(
            store.lock()?.execute(
                "UPDATE check_runs SET status='retry_superseded'
                 WHERE id='candidate-check' AND status='precondition_failed'",
                [],
            )?,
            1
        );
        births()?;
        crate::recovery::verify_installed_root_quiescent(&store)?;
        store
            .lock()?
            .execute("UPDATE check_runs SET recovery_root_pid=123", [])?;
        assert!(births().is_err());
        assert!(crate::recovery::verify_installed_root_quiescent(&store).is_err());
        Ok(())
    }

    #[test]
    fn capture_marker_write_failure_prevents_spawn_and_restart_proves_nondelivery() {
        let (root, _cleanup) = temp_root("capture-before-spawn");
        let (store, service) = seeded_service(&root, "unspawned-check");
        store.lock().unwrap().execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}';
             CREATE TRIGGER reject_capture_marker BEFORE UPDATE OF evidence_json ON check_runs
             WHEN json_extract(NEW.evidence_json,'$.capture_incomplete')=1
             BEGIN SELECT RAISE(ABORT, 'injected capture marker failure'); END;",
        ).unwrap();
        let started = root.join("spawned");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "printf spawned > \"$1\"", "check"])
            .arg(&started);
        let error = service
            .spawn_reserved_check("unspawned-check", "causal", &mut command, None, None)
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected capture marker failure"));
        assert!(!started.exists());
        assert_eq!(
            durable_recovery_state(&store, "unspawned-check").1,
            "reserved"
        );
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_capture_marker")
            .unwrap();
        drop(service);
        crate::recovery::reconcile_prior_boot(&store).unwrap();
        let state = durable_recovery_state(&store, "unspawned-check");
        assert_eq!(state.0, "launch_failed");
        assert_eq!(state.1, "proven_nondelivery");
        assert_eq!(state.4, "running");
        assert_eq!(state.5, 0);
    }

    #[test]
    fn proven_spawn_refusal_clears_provisional_capture_ownership() {
        let (root, _cleanup) = temp_root("spawn-refused");
        let (store, service) = seeded_service(&root, "refused-check");
        store.lock().unwrap().execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}'",
        ).unwrap();
        let mut command = Command::new(root.join("missing-executable"));
        assert!(service
            .spawn_reserved_check("refused-check", "causal", &mut command, None, None)
            .is_err());
        let capture: Option<bool> = store.lock().unwrap().query_row(
            "SELECT json_extract(evidence_json,'$.capture_incomplete') FROM check_runs WHERE id='refused-check'",
            [], |row| row.get(0),
        ).unwrap();
        assert_ne!(capture, Some(true));
        drop(service);
        crate::recovery::reconcile_prior_boot(&store).unwrap();
        let state = durable_recovery_state(&store, "refused-check");
        assert_eq!(state.0, "launch_failed");
        assert_eq!(state.4, "running");
        assert_eq!(state.5, 0);
    }

    #[test]
    fn restart_before_completion_preserves_pre_spawn_capture_ownership() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let (root, _cleanup) = temp_root("restart-before-completion");
        let (store, service) = seeded_service(&root, "interrupted-check");
        store.lock().unwrap().execute_batch(
            "UPDATE check_runs SET launch_state='reserved',launch_boot_identity=NULL,evidence_json='{}'",
        ).unwrap();
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read -r release"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid, _) = service
            .spawn_reserved_check("interrupted-check", "causal", &mut command, None, None)
            .unwrap();
        let pid = child.id();
        let start = service
            .start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)
            .unwrap();
        record_current_anchor(&store, "interrupted-check", pid, pgid, &start);
        service
            .record_process("interrupted-check", pid, &start, pgid, std::process::id())
            .unwrap();
        store.lock().unwrap().execute("UPDATE check_runs SET status='running',launch_state='started' WHERE id='interrupted-check'", []).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let (reader, writer) = UnixStream::pair().unwrap();
        // Model the descriptor inherited by an escaped writer before any
        // completion/cleanup path has recorded an EOF observation.
        child.stdout = Some(ChildStdout::from(OwnedFd::from(reader)));
        drop(child);
        drop(service);
        crate::recovery::reconcile_prior_boot(&store).unwrap();
        let error =
            crate::workflow::execute(&store, &recovery_command(&store, "interrupted-check"))
                .unwrap_err();
        assert!(error.to_string().contains("Check output may still be open"));
        assert_eq!(
            durable_recovery_state(&store, "interrupted-check").4,
            "unknown"
        );
        drop(writer);
        assert!(crate::recovery::verify_check_quiescent(&store, "interrupted-check").is_err());
    }

    #[test]
    fn early_execution_and_cleanup_errors_retain_output_until_durable_eof() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        for fail_at in [0, 1] {
            let (root, _cleanup) = temp_root("early-capture-error");
            let (store, service) = seeded_service(&root, "early-check");
            let (mut child, pid, pgid, start) = spawned_owned_child();
            record_current_anchor(&store, "early-check", pid, pgid, &start);
            child.kill().unwrap();
            child.wait().unwrap();
            store
                .lock()
                .unwrap()
                .execute(
                    "UPDATE check_runs SET status='running' WHERE id='early-check'",
                    [],
                )
                .unwrap();
            let (stdout, writer) = UnixStream::pair().unwrap();
            let (stderr, stderr_writer) = UnixStream::pair().unwrap();
            drop(stderr_writer);
            let mut observations = 0;
            let error = service
                .complete_running_check(
                    "early-check".into(),
                    "a".into(),
                    "causal".into(),
                    CheckSpec {
                        executable: "/bin/sh".into(),
                        arguments: vec![],
                        timeout_seconds: 1,
                        suite_version: 1,
                        cwd: ".".into(),
                    },
                    None,
                    root.to_string_lossy().into_owned(),
                    "candidate".into(),
                    "unused-snapshot".into(),
                    root.clone(),
                    pid,
                    start,
                    pgid,
                    child,
                    ChildStdout::from(OwnedFd::from(stdout)),
                    ChildStderr::from(OwnedFd::from(stderr)),
                    || {
                        let current = observations;
                        observations += 1;
                        if current == fail_at {
                            bail!("injected check inventory failure")
                        }
                        service.process_inventory()
                    },
                )
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("injected check inventory failure"));
            assert_eq!(observations, fail_at + 1);
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            assert_eq!(
                durable_recovery_state(&store, "early-check").0,
                "recovery_required"
            );
            assert!(crate::recovery::verify_check_quiescent(&store, "early-check").is_err());
            let command = recovery_command(&store, "early-check");
            assert!(crate::workflow::execute(&store, &command).is_err());
            service.reap_pending_children().unwrap();
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            drop(writer);
            service.reap_pending_children().unwrap();
            assert!(service.pending_captures.lock().unwrap().is_empty());
            let verified = crate::recovery::verify_check_quiescent(&store, "early-check").unwrap();
            assert_eq!(
                verified["capture_settlement"]["source"],
                "retained_output_eof"
            );
            crate::workflow::execute(&store, &command).unwrap();
            assert_eq!(durable_recovery_state(&store, "early-check").4, "running");
        }
    }

    #[test]
    fn spawned_group_survives_root_exit_before_completion() {
        use std::io::Write;

        let (root, _cleanup) = temp_root("fast-exit");
        let (store, service) = seeded_service(&root, "fast-check");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read -r release; printf 'finished'; exit 7"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid) = spawn_check_process(&mut command).unwrap();
        let pid = child.id();
        let start = service
            .start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)
            .unwrap();
        assert_eq!(unsafe { libc::getpgid(pid as libc::pid_t) }, pgid);
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "finish").unwrap();
        drop(input);
        assert_eq!(child.wait().unwrap().code(), Some(7));
        assert!(unsafe { libc::getpgid(pid as libc::pid_t) } < 0);
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        service
            .record_process("fast-check", pid, &start, pgid, std::process::id())
            .unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='fast-check'",
                [],
            )
            .unwrap();

        let result = service
            .complete_running_check(
                "fast-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec![],
                    timeout_seconds: 1,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                root.clone(),
                pid,
                start,
                pgid,
                child,
                stdout,
                stderr,
                || service.process_inventory(),
            )
            .unwrap();
        assert_eq!(result["exit_code"], 7);
        assert_eq!(result["passed"], false);
        assert_eq!(result["recovery_required"], false);
        assert_eq!(result["evidence"]["stdout"], "finished");
        assert_eq!(result["evidence"]["process_group_id"], pgid);
        let settlement: String = store.lock().unwrap().query_row(
            "SELECT json_extract(evidence_json,'$.capture_settlement.source') FROM check_runs WHERE id='fast-check'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(settlement, "retained_output_eof");
        assert!(service.pending_captures.lock().unwrap().is_empty());
        // The minimal fixture has no valid candidate, which must still fail
        // validation without turning a fully reaped check into unknown ownership.
        assert_eq!(result["evidence"]["candidate_unchanged"], false);
        assert_eq!(
            durable_recovery_state(&store, "fast-check"),
            (
                "finished".into(),
                "finished".into(),
                "running".into(),
                "none".into(),
                "running".into(),
                0,
            )
        );
        assert!(service.active_status().unwrap().is_empty());
    }

    #[test]
    fn process_inspection_bounds_hanging_children_and_rejects_incomplete_inventory() {
        let (root, _cleanup) = temp_root("inspection-bounds");
        let (_, service) = seeded_service(&root, "inspection-check");
        let began = Instant::now();
        let error = service
            .inspect_process_output(
                Command::new("/bin/sh").args(["-c", "printf 'partial'; exec sleep 30"]),
                Instant::now() + Duration::from_millis(100),
            )
            .unwrap_err();
        assert!(error.to_string().contains("deadline elapsed"));
        assert!(began.elapsed() < Duration::from_secs(3));
        service.reap_pending_children().unwrap();
        assert!(service.pending_children.lock().unwrap().is_empty());
        let oversized = service
            .inspect_process_output(
                Command::new("/bin/sh").args(["-c", "exec /usr/bin/yes inventory-output"]),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap_err();
        assert!(oversized.to_string().contains("output exceeded its limit"));
        assert!(parse_process_inventory(b"123 1 malformed".to_vec()).is_err());
        assert!(parse_process_inventory(vec![0xff]).is_err());
        assert!(parse_process_inventory(Vec::new()).is_err());
    }

    #[test]
    fn shared_pending_child_registry_reaps_late_exits_after_another_observation_error() {
        let (root, _cleanup) = temp_root("pending-children");
        let (_, service) = seeded_service(&root, "pending-check");
        let clone = service.clone();
        let first = Command::new("/bin/sh")
            .args(["-c", "exec sleep 0.1"])
            .spawn()
            .unwrap();
        let first_pid = first.id();
        let mut second = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        second.wait().unwrap();
        service.retain_child(first);
        service.retain_child(second);
        {
            let mut children = clone.pending_children.lock().unwrap();
            let result = reap_children_with(&mut children, |child| {
                if child.id() == first_pid {
                    Err(std::io::Error::other("injected wait failure"))
                } else {
                    child.try_wait()
                }
            });
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("could not reap retained check child"));
            assert_eq!(children.len(), 1);
            assert_eq!(children[0].id(), first_pid);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            clone.reap_pending_children().unwrap();
            if service.pending_children.lock().unwrap().is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "late child was not reaped");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn retained_output_writer_finishes_capture_with_a_durable_recovery_hold() {
        use std::{
            io::Write,
            os::{fd::OwnedFd, unix::net::UnixStream},
        };
        let (root, _cleanup) = temp_root("retained-writer");
        let (store, service) = seeded_service(&root, "retained-check");
        let (mut child, pid, pgid, start) = spawned_owned_child();
        record_current_anchor(&store, "retained-check", pid, pgid, &start);
        child.kill().unwrap();
        child.wait().unwrap();
        let (stdout_reader, mut stdout_writer) = UnixStream::pair().unwrap();
        let (stderr_reader, stderr_writer) = UnixStream::pair().unwrap();
        stdout_writer
            .write_all(b"output before the retained pipe")
            .unwrap();
        drop(stderr_writer);
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='retained-check'",
                [],
            )
            .unwrap();
        let began = Instant::now();
        let result = service
            .complete_running_check(
                "retained-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec![],
                    timeout_seconds: 1,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                root.clone(),
                pid,
                start,
                pgid,
                child,
                ChildStdout::from(OwnedFd::from(stdout_reader)),
                ChildStderr::from(OwnedFd::from(stderr_reader)),
                || service.process_inventory(),
            )
            .unwrap();
        assert!(began.elapsed() < Duration::from_secs(10));
        assert_eq!(result["passed"], false);
        assert_eq!(result["recovery_required"], true);
        assert_eq!(result["evidence"]["capture_incomplete"], true);
        assert_eq!(
            result["evidence"]["stdout"],
            "output before the retained pipe"
        );
        assert_eq!(
            durable_recovery_state(&store, "retained-check"),
            (
                "recovery_required".into(),
                "cleanup_unknown".into(),
                "needs_recovery".into(),
                "needs_recovery".into(),
                "unknown".into(),
                1,
            )
        );
        assert_eq!(service.active_status().unwrap().len(), 1);
        let paths = crate::config::InstancePaths::resolve(Some(root.join("app"))).unwrap();
        paths.create().unwrap();
        let app = crate::operations::Application::new(
            paths,
            store.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        let coordinator_result = crate::coordinator::settle_selected_check_result(
            &app,
            "t",
            "a",
            "retained-check",
            result,
        )
        .unwrap();
        assert_eq!(coordinator_result["result"]["recovery_required"], true);
        assert_eq!(
            durable_recovery_state(&store, "retained-check").2,
            "needs_recovery"
        );
        assert_eq!(
            durable_recovery_state(&store, "retained-check").3,
            "needs_recovery"
        );
        let command = recovery_command(&store, "retained-check");
        assert!(crate::workflow::execute(&store, &command)
            .unwrap_err()
            .to_string()
            .contains("Check output may still be open"));
        assert_eq!(
            durable_recovery_state(&store, "retained-check").4,
            "unknown"
        );
        let clone = service.clone();
        clone.settle_pending_captures().unwrap();
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        assert!(crate::recovery::verify_check_quiescent(&store, "retained-check").is_err());
        drop(stdout_writer);
        store.lock().unwrap().execute_batch(
            "CREATE TRIGGER reject_capture_settlement BEFORE UPDATE OF detail_json ON recovery_records
             BEGIN SELECT RAISE(ABORT, 'injected settlement failure'); END;",
        ).unwrap();
        assert!(clone
            .settle_pending_captures()
            .unwrap_err()
            .to_string()
            .contains("injected settlement failure"));
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        assert!(crate::recovery::verify_check_quiescent(&store, "retained-check").is_err());
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_capture_settlement")
            .unwrap();
        clone.settle_pending_captures().unwrap();
        assert!(service.pending_captures.lock().unwrap().is_empty());
        let verified = crate::recovery::verify_check_quiescent(&store, "retained-check").unwrap();
        assert_eq!(
            verified["verification"]["source"],
            "generation_anchor_and_group_absent"
        );
        assert_eq!(
            verified["capture_settlement"]["source"],
            "retained_output_eof"
        );
        crate::workflow::execute(&store, &command).unwrap();
        assert_eq!(
            durable_recovery_state(&store, "retained-check").0,
            "reconciled_interrupted"
        );
        assert_eq!(
            durable_recovery_state(&store, "retained-check").4,
            "running"
        );
        assert_eq!(durable_recovery_state(&store, "retained-check").5, 0);
    }

    #[test]
    fn capture_write_failure_reaps_after_human_retry_supersedes_the_check() {
        use std::io::Write;

        let (root, _cleanup) = temp_root("capture-retry");
        let (store, service) = seeded_service(&root, "retry-check");
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "read -r release; printf completed"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, pgid) = spawn_check_process(&mut command).unwrap();
        let pid = child.id();
        let start = service
            .start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)
            .unwrap();
        record_current_anchor(&store, "retry-check", pid, pgid, &start);
        service
            .record_process("retry-check", pid, &start, pgid, std::process::id())
            .unwrap();
        store.lock().unwrap().execute_batch(
            "UPDATE check_runs SET status='running',launch_state='started' WHERE id='retry-check';
             UPDATE attempts SET candidate_hash='candidate' WHERE id='a';",
        ).unwrap();
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "finish").unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let check_root = root.join("capture");
        // Publishing a log over a directory fails without making SQLite unwritable.
        std::fs::create_dir_all(check_root.join("stdout.log")).unwrap();
        let error = service
            .complete_running_check(
                "retry-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec![],
                    timeout_seconds: 1,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                check_root,
                pid,
                start,
                pgid,
                child,
                stdout,
                stderr,
                || service.process_inventory(),
            )
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("check process ended but output capture failed"));
        let state = durable_recovery_state(&store, "retry-check");
        assert_eq!(state.0, "finished");
        assert_eq!(state.1, "capture_failed");
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);

        let paths = crate::config::InstancePaths::resolve(Some(root.join("app"))).unwrap();
        paths.create().unwrap();
        let mut app = crate::operations::Application::new(
            paths,
            store.clone(),
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        app.checks = service.clone();
        // Seed the failure attention normally recorded by check classification;
        // the Retry command and its supersession run through their public paths.
        store
            .lock()
            .unwrap()
            .execute_batch(
                "UPDATE tasks SET attention='needs_input' WHERE id='t';
             UPDATE attempts SET status='needs_input' WHERE id='a';",
            )
            .unwrap();
        let expected_version = store
            .lock()
            .unwrap()
            .query_row("SELECT version FROM tasks WHERE id='t'", [], |row| {
                row.get(0)
            })
            .unwrap();
        app.execute_human_command(&crate::domain::HumanCommand::Control {
            operation_id: uuid::Uuid::new_v4().to_string(),
            task_id: "t".into(),
            expected_version,
            action: "retry".into(),
            payload: serde_json::json!({}),
        })
        .unwrap();
        assert_eq!(app.coordinator_tick().unwrap()["action"], "retry_enabled");
        assert_eq!(
            durable_recovery_state(&store, "retry-check").0,
            "retry_superseded"
        );
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);

        service.reap_pending_children().unwrap();
        assert!(service.pending_captures.lock().unwrap().is_empty());
        assert!(app.checks.active_status().unwrap().is_empty());
        assert_eq!(app.drain_status().unwrap()["quiescent"], true);
    }

    #[test]
    fn superseded_check_retains_output_until_both_readers_observe_eof() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};

        let (root, _cleanup) = temp_root("superseded-open-output");
        let (store, service) = seeded_service(&root, "superseded-check");
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='retry_superseded' WHERE id='superseded-check'",
                [],
            )
            .unwrap();
        let (stdout, stdout_writer) = UnixStream::pair().unwrap();
        let (stderr, stderr_writer) = UnixStream::pair().unwrap();
        service.retain_capture(PendingCapture {
            check_id: "superseded-check".into(),
            stdout: Some(PipeCapture::new(
                ChildStdout::from(OwnedFd::from(stdout)),
                0,
            )),
            stderr: Some(PipeCapture::new(
                ChildStderr::from(OwnedFd::from(stderr)),
                0,
            )),
            completion_error: None,
            unpersisted_processes: Vec::new(),
        });
        service.reap_pending_children().unwrap();
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        stdout_writer.shutdown(std::net::Shutdown::Write).unwrap();
        service.reap_pending_children().unwrap();
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        stderr_writer.shutdown(std::net::Shutdown::Write).unwrap();
        service.reap_pending_children().unwrap();
        assert!(service.pending_captures.lock().unwrap().is_empty());
    }

    #[test]
    fn retained_completion_failure_becomes_actionable_recovery_without_restart() {
        use std::io::Write;

        for failure in ["initial_eof", "final_completion"] {
            let (root, _cleanup) = temp_root(failure);
            let (store, service) = seeded_service(&root, "unsaved-check");
            let marker = root.join("executions");
            let mut command = Command::new("/bin/sh");
            command
                .args([
                    "-c",
                    "printf 'ran\\n' >> \"$1\"; read -r release; printf completed; exit 0",
                    "check",
                ])
                .arg(&marker)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (mut child, pgid) = spawn_check_process(&mut command).unwrap();
            let pid = child.id();
            let start = service
                .start_marker(pid, Instant::now() + PROCESS_INSPECTION_TIMEOUT)
                .unwrap();
            record_current_anchor(&store, "unsaved-check", pid, pgid, &start);
            service
                .record_process("unsaved-check", pid, &start, pgid, std::process::id())
                .unwrap();
            store.lock().unwrap().execute(
                "UPDATE check_runs SET status='running',launch_state='started' WHERE id='unsaved-check'",
                [],
            ).unwrap();
            let mut input = child.stdin.take().unwrap();
            writeln!(input, "finish").unwrap();
            drop(input);
            assert_eq!(child.wait().unwrap().code(), Some(0));
            let stdout = child.stdout.take().unwrap();
            let stderr = child.stderr.take().unwrap();
            let trigger = if failure == "initial_eof" {
                "CREATE TRIGGER reject_completion BEFORE UPDATE OF evidence_json ON check_runs
                 WHEN json_extract(NEW.evidence_json,'$.capture_settlement.source')='retained_output_eof'
                 BEGIN SELECT RAISE(ABORT, 'injected completion persistence failure'); END;"
            } else {
                "CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON check_runs
                 WHEN NEW.status IN ('finished','recovery_required')
                 BEGIN SELECT RAISE(ABORT, 'injected completion persistence failure'); END;"
            };
            store.lock().unwrap().execute_batch(trigger).unwrap();
            let error = service
                .complete_running_check(
                    "unsaved-check".into(),
                    "a".into(),
                    "causal".into(),
                    CheckSpec {
                        executable: "/bin/sh".into(),
                        arguments: vec![],
                        timeout_seconds: 1,
                        suite_version: 1,
                        cwd: ".".into(),
                    },
                    None,
                    root.to_string_lossy().into_owned(),
                    "candidate".into(),
                    "unused-snapshot".into(),
                    root.clone(),
                    pid,
                    start,
                    pgid,
                    child,
                    stdout,
                    stderr,
                    || service.process_inventory(),
                )
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("injected completion persistence failure"));
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            let before_repair = durable_recovery_state(&store, "unsaved-check");
            assert_eq!(before_repair.0, "running");
            assert_eq!(before_repair.5, 0);

            // The completion caller performs no repair, as in the detached
            // browser worker. A failed reaper transaction must retain ownership.
            assert!(service
                .reap_pending_children()
                .unwrap_err()
                .to_string()
                .contains("injected completion persistence failure"));
            assert_eq!(
                durable_recovery_state(&store, "unsaved-check"),
                before_repair
            );
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            store
                .lock()
                .unwrap()
                .execute_batch("DROP TRIGGER reject_completion")
                .unwrap();
            service.reap_pending_children().unwrap();
            assert!(service.pending_captures.lock().unwrap().is_empty());
            assert_eq!(
                durable_recovery_state(&store, "unsaved-check"),
                (
                    "recovery_required".into(),
                    "cleanup_unknown".into(),
                    "needs_recovery".into(),
                    "needs_recovery".into(),
                    "unknown".into(),
                    1,
                )
            );
            let (exit, freshness): (Option<i32>, String) = store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT exit_code,freshness_state FROM check_runs WHERE id='unsaved-check'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert!(exit.is_none());
            assert_eq!(freshness, "failed");
            let verified =
                crate::recovery::verify_check_quiescent(&store, "unsaved-check").unwrap();
            assert_eq!(
                verified["capture_settlement"]["source"],
                "retained_output_eof"
            );
            assert_eq!(service.active_status().unwrap().len(), 1);
            crate::workflow::execute(&store, &recovery_command(&store, "unsaved-check")).unwrap();
            assert_eq!(
                durable_recovery_state(&store, "unsaved-check").0,
                "reconciled_interrupted"
            );
            assert_eq!(durable_recovery_state(&store, "unsaved-check").4, "running");
            service.reap_pending_children().unwrap();
            assert!(service.active_status().unwrap().is_empty());
            assert_eq!(std::fs::read_to_string(marker).unwrap(), "ran\n");
        }
    }

    #[test]
    fn restarted_service_cannot_settle_lost_output_readers_on_the_same_boot() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        for fail_hold in [false, true] {
            let (root, _cleanup) = temp_root("lost-capture-owner");
            let (store, service) = seeded_service(&root, "lost-check");
            let (mut child, pid, pgid, start) = spawned_owned_child();
            record_current_anchor(&store, "lost-check", pid, pgid, &start);
            child.kill().unwrap();
            child.wait().unwrap();
            let (stdout, writer) = UnixStream::pair().unwrap();
            let (stderr, stderr_writer) = UnixStream::pair().unwrap();
            drop(stderr_writer);
            store
                .lock()
                .unwrap()
                .execute(
                    "UPDATE check_runs SET status='running' WHERE id='lost-check'",
                    [],
                )
                .unwrap();
            if fail_hold {
                store
                    .lock()
                    .unwrap()
                    .execute_batch(
                        "CREATE TRIGGER reject_cleanup_hold BEFORE UPDATE OF attention ON tasks
                     BEGIN SELECT RAISE(ABORT, 'injected final hold failure'); END;",
                    )
                    .unwrap();
            }
            let completion = service.complete_running_check(
                "lost-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sh".into(),
                    arguments: vec![],
                    timeout_seconds: 1,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                root.clone(),
                pid,
                start,
                pgid,
                child,
                ChildStdout::from(OwnedFd::from(stdout)),
                ChildStderr::from(OwnedFd::from(stderr)),
                || service.process_inventory(),
            );
            if fail_hold {
                assert!(completion
                    .unwrap_err()
                    .to_string()
                    .contains("injected final hold failure"));
                assert_eq!(durable_recovery_state(&store, "lost-check").0, "running");
                store
                    .lock()
                    .unwrap()
                    .execute_batch("DROP TRIGGER reject_cleanup_hold")
                    .unwrap();
            } else {
                assert_eq!(completion.unwrap()["recovery_required"], true);
            }
            assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
            drop(service);
            crate::recovery::reconcile_prior_boot(&store).unwrap();
            let restarted = CheckService::new(
                store.clone(),
                Supervisor::new(store.clone(), root.join("transcripts")),
                root.join("artifacts"),
            );
            restarted.reap_pending_children().unwrap();
            let error = crate::workflow::execute(&store, &recovery_command(&store, "lost-check"))
                .unwrap_err();
            assert!(error.to_string().contains("Check output may still be open"));
            drop(writer);
            restarted.reap_pending_children().unwrap();
            assert!(crate::recovery::verify_check_quiescent(&store, "lost-check").is_err());
            assert_eq!(durable_recovery_state(&store, "lost-check").4, "unknown");
        }
    }

    #[test]
    fn surviving_check_completion_keeps_ownership_and_rolls_back_hold_failures() {
        let (root, _cleanup) = temp_root("survivor-completion");
        let (store, service) = seeded_service(&root, "survivor-check");
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE check_runs SET status='running' WHERE id='survivor-check'",
                [],
            )
            .unwrap();
        let (mut child, pid, pgid, start) = spawned_owned_child();
        record_current_anchor(&store, "survivor-check", pid, pgid, &start);
        service
            .record_process("survivor-check", pid, &start, pgid, std::process::id())
            .unwrap();
        let mut evidence =
            serde_json::json!({"descendants_remained_after_kill":true,"capture_incomplete":false});
        store.lock().unwrap().execute_batch("CREATE TRIGGER reject_cleanup_hold BEFORE UPDATE OF attention ON tasks BEGIN SELECT RAISE(ABORT, 'injected hold failure'); END;").unwrap();
        let failed = service.persist_completion(
            "survivor-check",
            "a",
            None,
            true,
            &mut evidence,
            Duration::from_secs(3),
            None,
        );
        assert!(format!("{:#}", failed.unwrap_err()).contains("injected hold failure"));
        assert_eq!(
            durable_recovery_state(&store, "survivor-check").0,
            "running"
        );
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_cleanup_hold")
            .unwrap();
        service
            .persist_completion(
                "survivor-check",
                "a",
                Some(0),
                true,
                &mut evidence,
                Duration::from_secs(3),
                None,
            )
            .unwrap();
        let active = service.active_status().unwrap();
        let live = active[0]["live_pids"].as_array().unwrap();
        assert!(live
            .iter()
            .any(|value| value.as_u64() == Some(u64::from(pid))));
        let (exit, finished): (Option<i32>, Option<String>) = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT exit_code,finished_at FROM check_runs WHERE id='survivor-check'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(exit.is_none() && finished.is_none());
        assert_eq!(
            durable_recovery_state(&store, "survivor-check").4,
            "unknown"
        );
        assert!(crate::recovery::verify_check_quiescent(&store, "survivor-check").is_err());
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
        child.wait().unwrap();
        assert!(crate::recovery::verify_check_quiescent(&store, "survivor-check").is_ok());
    }

    #[test]
    fn batch_rollback_cleanup_stops_observed_descendant_after_reparenting() -> Result<()> {
        use std::os::unix::process::ExitStatusExt;

        let (root, _cleanup) = temp_root("rollback-descendant");
        let (store, service) = seeded_service(&root, "rollback-check");
        let (mut child, group) = spawn_check_process(
            Command::new("/bin/sleep")
                .arg("10")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        let (mut descendant, new_group) =
            spawn_check_process(Command::new("/bin/sleep").arg("10"))?;
        let pid = child.id();
        let descendant_pid = descendant.id();
        assert_ne!(new_group, group);
        let start = crate::supervisor::native_start_marker(pid)?;
        let descendant_start = crate::supervisor::native_start_marker(descendant_pid)?;
        store.lock()?.execute_batch(&format!(
            "CREATE TEMP TRIGGER fail_process_batch BEFORE INSERT ON check_processes
             WHEN NEW.pid={descendant_pid} AND NEW.parent_pid={pid}
             BEGIN SELECT RAISE(ABORT,'batch rejected'); END;",
        ))?;
        let stdout = child.stdout.take().context("fixture stdout missing")?;
        let stderr = child.stderr.take().context("fixture stderr missing")?;
        let mut first_inventory = true;
        let completion = service.complete_running_check(
            "rollback-check".into(),
            "a".into(),
            "causal".into(),
            CheckSpec {
                executable: "/bin/sleep".into(),
                arguments: vec!["10".into()],
                timeout_seconds: 5,
                suite_version: 1,
                cwd: ".".into(),
            },
            None,
            root.to_string_lossy().into_owned(),
            "candidate".into(),
            "unused-snapshot".into(),
            root.clone(),
            pid,
            start.clone(),
            group,
            child,
            stdout,
            stderr,
            || {
                if !std::mem::take(&mut first_inventory) {
                    return service.process_inventory();
                }
                Ok(vec![
                    ProcessInfo {
                        pid,
                        start: start.clone(),
                        pgid: group,
                        ppid: std::process::id(),
                    },
                    // Only the first observation links this PID to the check. Cleanup uses real ps.
                    ProcessInfo {
                        pid: descendant_pid,
                        start: descendant_start.clone(),
                        pgid: group,
                        ppid: pid,
                    },
                ])
            },
        );
        let exit = reap_until(&mut descendant, Instant::now() + Duration::from_secs(1))?;
        if !exit {
            descendant.kill()?;
        }
        let status = descendant.wait()?;
        assert!(
            exit,
            "cleanup missed the observed PID outside the original group"
        );
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert!(format!("{:#}", completion.unwrap_err()).contains("batch rejected"));
        Ok(())
    }

    #[test]
    fn desktop_check_reservation_rechecks_the_reviewed_candidate() -> Result<()> {
        let (root, _cleanup) = temp_root("desktop-check-candidate");
        let (store, service) = seeded_service(&root, "seed-check");
        let request = CheckLaunchReceipt {
            launch: BrowserLaunchReceipt {
                operation_id: "reviewed-check",
                operation_kind: "check_run",
                input_hash: "input",
                entity_id: "selected",
            },
            attempt_id: "a",
            expected_candidate_hash: Some("reviewed"),
        };
        {
            let connection = store.lock()?;
            connection.execute(
                "UPDATE attempts SET candidate_hash='reviewed' WHERE id='a'",
                [],
            )?;
            request.require_candidate(&connection, "a")?;
            connection.execute(
                "UPDATE attempts SET candidate_hash='changed' WHERE id='a'",
                [],
            )?;
        }
        let spec = serde_json::from_value(serde_json::json!({"executable":"/usr/bin/true"}))?;
        let Err(error) = service.reserve("a", "selected", &spec, "new", None, Some(request)) else {
            bail!("a replacement candidate was accepted")
        };
        assert!(error.to_string().contains("candidate changed"));
        assert!(store
            .browser_launch_receipt("reviewed-check", "check_run", "input")?
            .is_none());
        assert_eq!(
            store.lock()?.query_row(
                "SELECT count(*) FROM check_runs WHERE id='new'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    }

    #[test]
    fn desktop_check_success_binds_selection_and_run_on_exact_replay() -> Result<()> {
        let (root, _cleanup) = temp_root("desktop-check-success");
        let (store, service) = seeded_service(&root, "seed-check");
        let mut previous = None;
        for (operation, selected, run) in [("one", "lint", "run-1"), ("two", "unit", "run-2")] {
            let hash = crate::store::json_hash(&serde_json::json!({
                "attempt_id":"a","check_id":selected,"expected_candidate_hash":"candidate"
            }))?;
            let request = CheckLaunchReceipt {
                launch: BrowserLaunchReceipt {
                    operation_id: operation,
                    operation_kind: "check_run",
                    input_hash: &hash,
                    entity_id: selected,
                },
                attempt_id: "a",
                expected_candidate_hash: Some("candidate"),
            };
            {
                let mut connection = store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                reserve_browser_launch_receipt_in(
                    &tx,
                    request.launch,
                    serde_json::json!({
                        "attempt_id":"a","candidate_hash":"candidate",
                        "check_id":selected,"check_run_id":run
                    }),
                    &Utc::now().to_rfc3339(),
                )?;
                tx.commit()?;
            }
            let raw = running_check_result(run, "a", "candidate");
            assert!(raw.get("operation_id").is_none());
            assert!(raw.get("selected_check_id").is_none());
            let fresh = request.finalize_started(&store, raw.clone())?;
            assert_eq!(fresh["operation_id"], operation);
            assert_eq!(fresh["selected_check_id"], selected);
            assert_eq!(fresh["check_id"], run);
            assert_eq!(fresh["attempt_id"], "a");
            assert_eq!(fresh["candidate_hash"], "candidate");
            assert_eq!(service.replay_browser_check_receipt(request, raw)?, fresh);
            let replay =
                service.run_selected_with_receipt(operation, "a", selected, Some("candidate"))?;
            assert_eq!(replay, fresh);
            if let Some(other) = previous {
                assert!(service
                    .replay_browser_check_receipt(request, other)
                    .is_err());
                let swapped_run = running_check_result("run-1", "a", "candidate");
                assert!(service
                    .replay_browser_check_receipt(request, swapped_run)
                    .is_err());
                let mut wrong_selection = replay;
                wrong_selection["selected_check_id"] = "lint".into();
                assert!(service
                    .replay_browser_check_receipt(request, wrong_selection)
                    .is_err());
            }
            previous = Some(fresh);
        }
        assert_eq!(
            store
                .lock()?
                .query_row("SELECT count(*) FROM check_runs", [], |row| {
                    row.get::<_, i64>(0)
                })?,
            1
        );
        Ok(())
    }

    #[test]
    fn browser_check_replay_reports_only_proven_preflight_nondelivery() -> Result<()> {
        let (root, _cleanup) = temp_root("browser-check-replay");
        let (store, service) = seeded_service(&root, "seed-check");
        let check = "unselected-check";
        let preflight = "preflight-check";
        assert!(service.run_selected_browser(preflight, "a", check).is_err());
        let refused = service.run_selected_browser(preflight, "a", check)?;
        assert_eq!(refused["state"], "rejected");
        assert_eq!(refused["operation_id"], preflight);
        assert_eq!(refused["proven_nondelivery"].as_bool(), Some(true));

        let after_reservation = "reserved-check";
        let request_hash = crate::store::json_hash(&serde_json::json!({
            "attempt_id":"a","check_id":check,
        }))?;
        {
            let mut connection = store.lock()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            assert!(matches!(
                reserve_browser_launch_receipt_in(
                    &tx,
                    BrowserLaunchReceipt {
                        operation_id: after_reservation,
                        operation_kind: "check_run",
                        input_hash: &request_hash,
                        entity_id: check,
                    },
                    serde_json::json!({"check_run_id":"seed-check"}),
                    &Utc::now().to_rfc3339(),
                )?,
                BrowserLaunchReservation::Reserved
            ));
            tx.commit()?;
        }
        store.finalize_browser_launch_receipt(
            after_reservation,
            "check_run",
            &request_hash,
            None,
            Some("failure after reservation".into()),
        )?;
        let uncertain = service.run_selected_browser(after_reservation, "a", check)?;
        assert_eq!(uncertain["state"], "rejected");
        assert_eq!(uncertain["reason"], "failure after reservation");
        assert_eq!(uncertain["operation_id"], after_reservation);
        assert_eq!(uncertain["proven_nondelivery"].as_bool(), Some(false));
        Ok(())
    }

    #[test]
    fn retained_capture_waits_for_descendant_discovered_in_second_cleanup_inventory() -> Result<()>
    {
        let (root, _cleanup) = temp_root("rollback-new-cleanup-descendant");
        let (store, service) = seeded_service(&root, "rollback-check");
        let (mut child, group) = spawn_check_process(
            Command::new("/bin/sleep")
                .arg("15")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        let (mut original, original_group) =
            spawn_check_process(Command::new("/bin/sleep").arg("15"))?;
        let (mut additional, escaped_group) =
            spawn_check_process(Command::new("/bin/sleep").arg("15"))?;
        let pid = child.id();
        let original_pid = original.id();
        let additional_pid = additional.id();
        assert_ne!(escaped_group, group);
        let start = crate::supervisor::native_start_marker(pid)?;
        let original_start = crate::supervisor::native_start_marker(original_pid)?;
        let additional_start = crate::supervisor::native_start_marker(additional_pid)?;
        store.lock()?.execute_batch(&format!(
            "CREATE TEMP TRIGGER fail_initial_batch BEFORE INSERT ON check_processes
             WHEN NEW.pid={original_pid} BEGIN SELECT RAISE(ABORT,'initial batch rejected'); END;",
        ))?;
        let stdout = child.stdout.take().context("fixture stdout missing")?;
        let stderr = child.stderr.take().context("fixture stderr missing")?;
        let mut cleanup_calls = 0;
        let completion = service.complete_running_check_with_cleanup_inventory(
            "rollback-check".into(), "a".into(), "causal".into(),
            CheckSpec {
                executable: "/bin/sleep".into(), arguments: vec!["15".into()],
                timeout_seconds: 5, suite_version: 1, cwd: ".".into(),
            },
            None, root.to_string_lossy().into_owned(), "candidate".into(),
            "unused-snapshot".into(), root.clone(), pid, start.clone(), group,
            child, stdout, stderr,
            || Ok(vec![ProcessInfo {
                pid: original_pid, start: original_start.clone(), pgid: group, ppid: pid,
            }]),
            || {
                cleanup_calls += 1;
                if cleanup_calls == 1 {
                    store.lock()?.execute_batch(&format!(
                        "DROP TRIGGER fail_initial_batch;
                         CREATE TEMP TRIGGER fail_additional_process BEFORE INSERT ON check_processes
                         WHEN NEW.pid={additional_pid}
                         BEGIN SELECT RAISE(ABORT,'additional process rejected'); END;
                         CREATE TEMP TRIGGER require_both_for_eof BEFORE UPDATE OF evidence_json ON check_runs
                         WHEN NEW.id='rollback-check'
                          AND json_extract(NEW.evidence_json,'$.capture_settlement') IS NOT NULL
                          AND (SELECT COUNT(*) FROM check_processes WHERE check_id=NEW.id
                               AND pid IN ({original_pid},{additional_pid})) != 2
                         BEGIN SELECT RAISE(ABORT,'EOF requires both process identities'); END;",
                    ))?;
                    bail!("first cleanup inventory unavailable")
                }
                Ok(vec![
                    ProcessInfo {
                        pid: original_pid, start: original_start.clone(),
                        pgid: original_group, ppid: std::process::id(),
                    },
                    ProcessInfo {
                        pid: additional_pid, start: additional_start.clone(),
                        pgid: escaped_group, ppid: original_pid,
                    },
                ])
            },
        );
        assert_eq!(cleanup_calls, 2);
        assert!(format!("{:#}", completion.unwrap_err()).contains("additional process rejected"));

        let mut owned_child = service
            .pending_children
            .lock()
            .unwrap()
            .pop()
            .context("retained check child missing")?;
        owned_child.kill()?;
        owned_child.wait()?;
        assert!(service.settle_pending_captures().is_err());
        assert_eq!(service.pending_captures.lock().unwrap().len(), 1);
        let capture_settled = || -> Result<bool> {
            Ok(store.lock()?.query_row(
                "SELECT json_extract(evidence_json,'$.capture_settlement') IS NOT NULL
                 FROM check_runs WHERE id='rollback-check'",
                [],
                |row| row.get(0),
            )?)
        };
        assert!(!capture_settled()?);
        assert_eq!(
            durable_recovery_state(&store, "rollback-check").0,
            "recovery_required"
        );
        store
            .lock()?
            .execute_batch("DROP TRIGGER fail_additional_process")?;
        service.settle_pending_captures()?;
        assert!(service.pending_captures.lock().unwrap().is_empty());
        assert!(capture_settled()?);
        {
            let connection = store.lock()?;
            for (member, marker, pgid) in [
                (original_pid, &original_start, original_group),
                (additional_pid, &additional_start, escaped_group),
            ] {
                let (recorded, recorded_group): (String, i32) = connection.query_row(
                    "SELECT native_start_marker,process_group_id FROM check_processes
                     WHERE check_id='rollback-check' AND pid=?1",
                    [member],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert!(same_process_start(&recorded, marker));
                assert_eq!(recorded_group, pgid);
            }
        }
        original.kill()?;
        original.wait()?;
        let recovery = crate::recovery::verify_check_quiescent(&store, "rollback-check");
        additional.kill()?;
        additional.wait()?;
        let detail = recovery.unwrap_err().to_string();
        assert!(detail.contains("recorded check process identities remain live"));
        assert!(detail.contains(&format!("[{additional_pid},")));
        Ok(())
    }

    #[test]
    fn batch_rollback_preserves_descendant_when_both_cleanup_inventories_fail() -> Result<()> {
        for deny_persistence_retry in [false, true] {
            let (root, _cleanup) = temp_root("rollback-no-inventory");
            let (store, service) = seeded_service(&root, "rollback-check");
            let (mut child, group) = spawn_check_process(
                Command::new("/bin/sleep")
                    .arg("15")
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )?;
            let (mut descendant, escaped_group) =
                spawn_check_process(Command::new("/bin/sleep").arg("15"))?;
            let pid = child.id();
            let descendant_pid = descendant.id();
            assert_ne!(escaped_group, group);
            let start = crate::supervisor::native_start_marker(pid)?;
            let descendant_start = crate::supervisor::native_start_marker(descendant_pid)?;
            store.lock()?.execute_batch(&format!(
                "CREATE TEMP TRIGGER fail_process_batch BEFORE INSERT ON check_processes
                 WHEN NEW.pid={descendant_pid} BEGIN SELECT RAISE(ABORT,'batch rejected'); END;",
            ))?;
            let stdout = child.stdout.take().context("fixture stdout missing")?;
            let stderr = child.stderr.take().context("fixture stderr missing")?;
            let mut cleanup_calls = 0;
            let completion = service.complete_running_check_with_cleanup_inventory(
                "rollback-check".into(),
                "a".into(),
                "causal".into(),
                CheckSpec {
                    executable: "/bin/sleep".into(),
                    arguments: vec!["15".into()],
                    timeout_seconds: 5,
                    suite_version: 1,
                    cwd: ".".into(),
                },
                None,
                root.to_string_lossy().into_owned(),
                "candidate".into(),
                "unused-snapshot".into(),
                root.clone(),
                pid,
                start.clone(),
                group,
                child,
                stdout,
                stderr,
                || {
                    Ok(vec![
                        ProcessInfo {
                            pid,
                            start: start.clone(),
                            pgid: group,
                            ppid: std::process::id(),
                        },
                        ProcessInfo {
                            pid: descendant_pid,
                            start: descendant_start.clone(),
                            pgid: group,
                            ppid: pid,
                        },
                    ])
                },
                || {
                    cleanup_calls += 1;
                    if cleanup_calls == 1 {
                        let connection = store.lock()?;
                        assert_eq!(
                            connection.query_row(
                                "SELECT COUNT(*) FROM check_processes WHERE pid=?1",
                                [descendant_pid],
                                |row| row.get::<_, i64>(0),
                            )?,
                            0
                        );
                        if !deny_persistence_retry {
                            connection.execute_batch("DROP TRIGGER fail_process_batch")?;
                        }
                    }
                    bail!("injected cleanup inventory failure")
                },
            );
            let descendant_alive = descendant.try_wait()?.is_none();
            let root_alive = {
                let mut pending = service.pending_children.lock().unwrap();
                let child = pending
                    .first_mut()
                    .context("unverified child was not retained")?;
                let alive = child.try_wait()?.is_none();
                if alive {
                    child.kill()?;
                }
                child.wait()?;
                alive
            };
            if deny_persistence_retry {
                assert_eq!(
                    durable_recovery_state(&store, "rollback-check").0,
                    "recovery_required"
                );
                assert!(service.settle_pending_captures().is_err());
                let connection = store.lock()?;
                assert!(connection.query_row(
                    "SELECT json_extract(evidence_json,'$.capture_incomplete')
                     FROM check_runs WHERE id='rollback-check'",
                    [],
                    |row| row.get::<_, bool>(0),
                )?);
                connection.execute_batch("DROP TRIGGER fail_process_batch")?;
                drop(connection);
                service.settle_pending_captures()?;
            }
            let recovery = crate::recovery::verify_check_quiescent(&store, "rollback-check");
            if descendant_alive {
                descendant.kill()?;
            }
            descendant.wait()?;
            assert!(
                root_alive && descendant_alive,
                "cleanup signalled a process without fresh identity"
            );
            assert_eq!(cleanup_calls, 2);
            assert!(format!("{:#}", completion.unwrap_err()).contains("batch rejected"));
            let recovery_error = format!("{:#}", recovery.unwrap_err());
            assert!(recovery_error.contains("recorded check process identities remain live"));
            assert!(recovery_error.contains(&descendant_pid.to_string()));
            assert_eq!(
                durable_recovery_state(&store, "rollback-check"),
                (
                    "recovery_required".into(),
                    "delivery_unknown".into(),
                    "needs_recovery".into(),
                    "needs_recovery".into(),
                    "unknown".into(),
                    1,
                )
            );
            let connection = store.lock()?;
            let persisted: (String, i32, u32) = connection.query_row(
                "SELECT native_start_marker,process_group_id,parent_pid FROM check_processes
                 WHERE check_id='rollback-check' AND pid=?1",
                [descendant_pid],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(
                persisted,
                (canonical_start_marker(&descendant_start), group, pid)
            );
            let inspection: (String, String, bool) = connection.query_row(
                "SELECT json_extract(evidence_json,'$.pre_cleanup_inventory'),
                        json_extract(evidence_json,'$.post_cleanup_inventory'),
                        json_extract(evidence_json,'$.quiescence_verified')
                 FROM check_runs WHERE id='rollback-check'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(inspection, ("unknown".into(), "unknown".into(), false));
        }
        Ok(())
    }

    #[test]
    fn record_known_commits_matching_members_as_one_batch() -> Result<()> {
        let (root, _cleanup) = temp_root("batched-processes");
        let (store, service) = seeded_service(&root, "batched-check");
        let observed = parse_process_inventory(
            b"123 1 123 Mon Jan  5 09:08:07 2026\n124 123 123 Mon Jan  5 09:08:08 2026\n125 1 125 Mon Jan  5 09:08:09 2026\n".to_vec(),
        )?;
        let known = observed[..2]
            .iter()
            .map(|process| (process.pid, process.start.clone()))
            .collect();
        store.lock()?.execute_batch(
            "CREATE TEMP TRIGGER fail_process_batch BEFORE INSERT ON check_processes
             WHEN NEW.pid=124 BEGIN SELECT RAISE(ABORT,'batch rejected'); END;",
        )?;
        assert!(service
            .record_known("batched-check", &known, &observed)
            .is_err());
        assert_eq!(
            store
                .lock()?
                .query_row("SELECT COUNT(*) FROM check_processes", [], |row| row
                    .get::<_, i64>(0))?,
            0
        );
        store
            .lock()?
            .execute_batch("DROP TRIGGER fail_process_batch")?;
        service.record_known("batched-check", &known, &observed)?;
        let connection = store.lock()?;
        assert_eq!(
            connection.query_row(
                "SELECT group_concat(pid,',') FROM (SELECT pid FROM check_processes ORDER BY pid)",
                [],
                |row| row.get::<_, String>(0),
            )?,
            "123,124"
        );
        Ok(())
    }

    #[test]
    fn recording_process_reconciles_whitespace_without_merging_generations() {
        let (root, _cleanup) = temp_root("canonical-process");
        let (store, service) = seeded_service(&root, "canonical-check");
        let padded = "Mon Jan  5 09:08:07 2026";
        let canonical = "Mon Jan 5 09:08:07 2026";
        let different = "Mon Jan 5 09:08:08 2026";
        let observed =
            parse_process_inventory(format!("123 1 123 {padded}\n").into_bytes()).unwrap();
        assert_eq!(observed[0].start, canonical);

        service
            .record_process("canonical-check", 123, padded, 123, 1)
            .unwrap();
        service
            .record_process("canonical-check", 123, &observed[0].start, 123, 1)
            .unwrap();
        let rows = || {
            let connection = store.lock().unwrap();
            let mut statement = connection.prepare(
                "SELECT pid,native_start_marker,process_group_id,parent_pid,last_seen_at
                 FROM check_processes WHERE check_id='canonical-check' ORDER BY pid,native_start_marker",
            ).unwrap();
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i32>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            rows
        };
        let initial = rows();
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].1, canonical);
        {
            let connection = store.lock().unwrap();
            for (pid, marker) in [(123, padded), (123, different), (456, padded)] {
                connection.execute(
                    "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
                     VALUES('canonical-check',?1,?2,10,2,'historic')",
                    params![pid, marker],
                ).unwrap();
            }
            connection
                .execute_batch(
                    "CREATE TRIGGER reject_process_insert BEFORE INSERT ON check_processes
                 BEGIN SELECT RAISE(ABORT, 'injected process insert failure'); END;",
                )
                .unwrap();
        }
        let historic = rows();
        let error = service
            .record_process("canonical-check", 123, canonical, 321, 3)
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected process insert failure"));
        assert_eq!(rows(), historic);
        store
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_process_insert;")
            .unwrap();

        service
            .record_process("canonical-check", 123, canonical, 321, 3)
            .unwrap();
        let reconciled = rows();
        assert_eq!(reconciled.len(), 3);
        assert_eq!(reconciled[0].0, 123);
        assert_eq!(reconciled[0].1, canonical);
        assert_eq!(reconciled[0].2, 321);
        assert_eq!(reconciled[0].3, 3);
        assert_ne!(reconciled[0].4, "historic");
        assert_eq!(
            reconciled[1],
            (123, different.into(), 10, 2, "historic".into())
        );
        assert_eq!(
            reconciled[2],
            (456, padded.into(), 10, 2, "historic".into())
        );
    }

    #[test]
    fn fail_spawned_reconciles_process_generations_with_recovery_transaction() {
        let padded = "Mon Jan  5 09:08:07 2026";
        let canonical = "Mon Jan 5 09:08:07 2026";
        let different = "Mon Jan 5 09:08:08 2026";
        for rollback in [false, true] {
            let (root, _cleanup) = temp_root("canonical-failure");
            let (store, service) = seeded_service(&root, "failure-check");
            let (mut child, root_pid, pgid, _) = spawned_owned_child();
            {
                let connection = store.lock().unwrap();
                for marker in [padded, canonical, different] {
                    connection.execute(
                        "INSERT INTO check_processes(check_id,pid,native_start_marker,process_group_id,parent_pid,last_seen_at)
                         VALUES('failure-check',?1,?2,10,2,'historic')",
                        params![i64::from(root_pid), marker],
                    ).unwrap();
                }
                if rollback {
                    connection.execute_batch(
                        "CREATE TRIGGER reject_check_attention BEFORE UPDATE OF attention ON tasks
                         BEGIN SELECT RAISE(ABORT, 'injected transaction failure'); END;",
                    ).unwrap();
                }
            }
            let observations = std::cell::Cell::new(0);
            let error = service
                .fail_spawned_with_inventory(
                    "failure-check",
                    "a",
                    &mut child,
                    root_pid,
                    pgid,
                    None,
                    anyhow!("injected post-spawn failure"),
                    &HashMap::new(),
                    &mut Vec::new(),
                    || {
                        let call = observations.get();
                        observations.set(call + 1);
                        // Only the post-cleanup observation reaches the recovery transaction.
                        Ok(if call == 0 {
                            Vec::new()
                        } else {
                            vec![ProcessInfo {
                                pid: root_pid,
                                ppid: 3,
                                pgid,
                                start: padded.into(),
                            }]
                        })
                    },
                )
                .unwrap_err();
            assert_eq!(observations.get(), 2);
            assert!(child.try_wait().unwrap().is_some());
            let processes = {
                let connection = store.lock().unwrap();
                let mut statement = connection.prepare(
                    "SELECT native_start_marker,process_group_id,parent_pid,last_seen_at
                     FROM check_processes WHERE check_id='failure-check' AND pid=?1 ORDER BY native_start_marker",
                ).unwrap();
                let rows = statement
                    .query_map(params![i64::from(root_pid)], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i32>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                rows
            };
            if rollback {
                assert!(format!("{error:#}").contains("injected transaction failure"));
                assert_eq!(
                    processes,
                    vec![
                        (padded.into(), 10, 2, "historic".into()),
                        (canonical.into(), 10, 2, "historic".into()),
                        (different.into(), 10, 2, "historic".into()),
                    ]
                );
                assert_eq!(
                    durable_recovery_state(&store, "failure-check"),
                    (
                        "launch_reserved".into(),
                        "spawning".into(),
                        "running".into(),
                        "none".into(),
                        "running".into(),
                        0,
                    )
                );
            } else {
                assert!(error.to_string().contains("injected post-spawn failure"));
                assert_eq!(processes.len(), 2);
                assert_eq!(processes[0].0, canonical);
                assert_eq!(processes[0].1, pgid);
                assert_eq!(processes[0].2, 3);
                assert_ne!(processes[0].3, "historic");
                assert_eq!(processes[1], (different.into(), 10, 2, "historic".into()));
                assert_eq!(
                    durable_recovery_state(&store, "failure-check"),
                    (
                        "recovery_required".into(),
                        "delivery_unknown".into(),
                        "needs_recovery".into(),
                        "needs_recovery".into(),
                        "unknown".into(),
                        1,
                    )
                );
            }
        }
    }

    #[test]
    fn fail_spawned_commits_recovery_hold_atomically_when_inventory_is_unknown() {
        let (committed_root, _committed_cleanup) = temp_root("recovery");
        let (committed_store, committed_service) =
            seeded_service(&committed_root, "committed-check");
        let (mut child, root_pid, pgid, start) = spawned_owned_child();
        let error = committed_service
            .fail_spawned_with_inventory(
                "committed-check",
                "a",
                &mut child,
                root_pid,
                pgid,
                Some(&start),
                anyhow!("injected post-spawn failure"),
                &HashMap::new(),
                &mut Vec::new(),
                || Err(anyhow!("injected inventory failure")),
            )
            .unwrap_err();
        assert!(error.to_string().contains("injected post-spawn failure"));
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(
            durable_recovery_state(&committed_store, "committed-check"),
            (
                "recovery_required".into(),
                "delivery_unknown".into(),
                "needs_recovery".into(),
                "needs_recovery".into(),
                "unknown".into(),
                1,
            )
        );
        let detail: serde_json::Value = serde_json::from_str(
            &committed_store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT detail_json FROM recovery_records WHERE attempt_id='a'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(detail["kind"], "configured_check_delivery_unknown");

        let (rolled_back_root, _rolled_back_cleanup) = temp_root("recovery-rollback");
        let (rolled_back_store, rolled_back_service) =
            seeded_service(&rolled_back_root, "rolled-back-check");
        {
            let connection = rolled_back_store.lock().unwrap();
            connection
                .execute_batch(
                    "CREATE TRIGGER reject_check_attention
                 BEFORE UPDATE OF attention ON tasks
                 BEGIN
                   SELECT RAISE(ABORT, 'injected transaction failure');
                 END;",
                )
                .unwrap();
        }
        let (mut child, root_pid, pgid, start) = spawned_owned_child();
        let error = rolled_back_service
            .fail_spawned_with_inventory(
                "rolled-back-check",
                "a",
                &mut child,
                root_pid,
                pgid,
                Some(&start),
                anyhow!("injected post-spawn failure"),
                &HashMap::new(),
                &mut Vec::new(),
                || Err(anyhow!("injected inventory failure")),
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected transaction failure"));
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(
            durable_recovery_state(&rolled_back_store, "rolled-back-check"),
            (
                "launch_reserved".into(),
                "spawning".into(),
                "running".into(),
                "none".into(),
                "running".into(),
                0,
            )
        );
    }
}
