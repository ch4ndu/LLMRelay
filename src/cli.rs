use crate::config::InstancePaths;
use crate::control::{self, ControlRequest};
use crate::domain::{
    AttachmentBinding, CapabilityProofInput, ChatPlanHead, ChatPlanLookup, ChatPlanQuery,
    ChatPlanThread, HookEnvelope, HumanCommand, LaunchHandshake, ProcessGenerationAnchor,
    ProcessIdentity, Provider, RoleKind, RoleResultReport, ValidationLaunchRequest,
};
use crate::task_cli::{self, RoleOperation, RoleRequest};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use clap::{Args, Parser, Subcommand};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::str::FromStr;
use std::time::{Duration, Instant};

#[derive(Debug, Parser)]
#[command(
    name = "agentpane",
    version,
    about = "{ • } Argus Prime local workflow host"
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the local Argus Prime service on its private sockets.
    Serve(ServeArgs),
    /// Review an unsigned catalog or validate a signed release offline.
    #[command(subcommand)]
    Compatibility(CompatibilityAction),
    /// Explicit per-user background installation and desktop controls.
    Service(ServiceArgs),
    #[command(hide = true)]
    ServiceRun(ServiceRunArgs),
    /// Show the running instance status.
    Status(InstanceArgs),
    /// Ask the local instance to stop.
    Stop(StopArgs),
    /// Watch a session or control its input.
    Attach(AttachArgs),
    /// Open a history view in a read-only pager.
    History(HistoryArgs),
    /// Manage provider sessions and keyboard access.
    Capability(CapabilityArgs),
    /// Submit a HumanCommand JSON object from a file or standard input.
    Apply(ApplyArgs),
    /// Inspect TRIP evidence and decide how a task should proceed.
    Progression(ProgressionArgs),
    /// Single agent setup, task selection and result decisions.
    Workflow(WorkflowArgs),
    /// Show workspace state or recovery details for one task.
    State(StateArgs),
    /// Run one scheduling pass.
    Scheduler(SchedulerArgs),
    /// Freeze or verify attempt snapshots.
    Snapshot(SnapshotArgs),
    /// Start a role with a prompt file.
    Dispatch(DispatchArgs),
    /// Start a setup role for an attempt.
    DispatchSetup(DispatchSetupArgs),
    /// Deliver a saved guidance item by ID.
    DeliverGuidance(GuidanceArgs),
    /// Manage a role change and resume a session.
    SwitchRole(SwitchRoleArgs),
    /// Show recent diagnostics or export a support archive.
    Diagnostics(DiagnosticsArgs),
    /// Inspect, back up or recover the instance database.
    Database(DatabaseArgs),
    /// Read recent offline logs.
    Logs(LogsArgs),
    /// Preview or apply a project import.
    Import(ImportArgs),
    /// Run a check or suite for an attempt.
    Check(CheckArgs),
    /// Use authenticated operations for the current role.
    Role(RoleArgs),
    /// Resume selected or eligible sessions after restart.
    ResumeWork(ResumeWorkArgs),
    /// Preview session recovery before resuming work.
    RestartPreview(InstanceArgs),
    #[command(hide = true)]
    Hook(HookArgs),
    #[command(hide = true)]
    InternalLaunch(InternalLaunchArgs),
    #[command(hide = true)]
    InternalCodexTrip {
        #[arg(last = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
    #[command(hide = true)]
    InternalCodexWriter {
        #[arg(last = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
    #[command(hide = true)]
    InternalAgyHook {
        #[arg(long)]
        connection: PathBuf,
    },
    #[command(hide = true)]
    UnixConnectProbe(UnixConnectProbeArgs),
}

#[derive(Debug, Subcommand)]
enum CompatibilityAction {
    /// Check structure and compiled profiles, without establishing trust.
    Review { path: PathBuf },
    /// Verify a signed catalog against the built-in trust roots.
    Validate {
        path: PathBuf,
        #[arg(long)]
        allow_expired: bool,
    },
}

#[derive(Debug, Args)]
struct ServiceArgs {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(long, global = true)]
    expected_instance_key: Option<String>,
    #[command(subcommand)]
    action: ServiceAction,
}

#[derive(Debug, Subcommand)]
enum ServiceAction {
    /// Show instance paths, key and bundled executable hash.
    Resolve,
    #[command(hide = true)]
    SwitchWorkspace {
        destination: PathBuf,
        #[arg(long)]
        create: bool,
        #[arg(long, value_enum, default_value = "default")]
        selection: crate::service::reset::Selection,
        #[arg(long, value_enum)]
        action: Option<crate::service::reset::Action>,
        #[arg(long)]
        operation_id: Option<uuid::Uuid>,
        #[arg(long, requires = "forms_sha256", value_parser = journal_digest)]
        pending_sha256: Option<String>,
        #[arg(long, requires = "pending_sha256", value_parser = journal_digest)]
        forms_sha256: Option<String>,
        #[arg(long, value_parser = sha256_digest)]
        confirm: Option<String>,
    },
    #[command(hide = true)]
    Quit,
    /// Install the background service for this user.
    Install,
    #[command(hide = true)]
    Installation {
        #[arg(long)]
        missing_endpoint: bool,
    },
    /// Start the background service.
    Start {
        #[arg(long, hide = true, requires = "expected_sha256")]
        expected_generation: Option<uuid::Uuid>,
        #[arg(long, hide = true, requires = "expected_generation", value_parser = start_digest)]
        expected_sha256: Option<String>,
        #[arg(
            long,
            hide = true,
            value_parser = ["enabled", "disabled"],
            requires_all = ["expected_workspace", "expected_generation", "expected_sha256"]
        )]
        expected_login: Option<String>,
        #[arg(long, hide = true, requires = "expected_login", value_parser = ["present", "absent"])]
        expected_workspace: Option<String>,
    },
    /// Stop the background service.
    Stop,
    /// Show the background service status.
    Status,
    /// Enable or disable service startup at login.
    Login {
        #[arg(value_parser = ["enable", "disable"])]
        mode: String,
    },
    /// Remove the background service registration.
    Uninstall,
    /// Show items that need attention.
    Attention,
    #[command(about = "Show private projects, tasks, attention and running sessions as JSON")]
    Workspace,
    #[command(about = "Read one private native desktop request from standard input")]
    Desktop,
    /// Request pairing with cmux.
    PairCmux,
}

#[derive(Debug, Args)]
struct ServiceRunArgs {
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long)]
    generation: String,
    #[arg(long, hide = true)]
    clean_environment: bool,
}

#[derive(Debug, Args)]
struct ServeArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=720), help = "Create a verified in-service backup every 1 to 720 hours; disabled by default")]
    backup_every_hours: Option<u16>,
    #[arg(
        long,
        requires = "backup_every_hours",
        help = "Absolute backup destination; defaults to a sibling of the instance directory"
    )]
    backup_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct InstanceArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct StateArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, help = "Read bounded recovery bindings for one exact task ID")]
    task: Option<String>,
}

#[derive(Debug, Args)]
struct StopArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    drain: bool,
}

#[derive(Debug, Args)]
struct AttachArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    session: String,
    #[arg(long, help = "Revoke the current keyboard lease and take control")]
    takeover: bool,
    #[arg(
        long,
        conflicts_with = "takeover",
        help = "Watch output without acquiring, renewing, or resizing an input lease"
    )]
    view_only: bool,
    #[arg(long)]
    expected_generation: Option<String>,
    #[arg(long)]
    expected_epoch: Option<String>,
    #[arg(long)]
    expected_pid: Option<u32>,
    #[arg(long)]
    expected_process_group: Option<i32>,
    #[arg(long)]
    expected_start_marker: Option<String>,
    #[arg(long)]
    expected_observed_at: Option<String>,
    #[arg(long)]
    cmux_route_id: Option<String>,
    /// Route ID from the persistent mode-neutral cmux table. It is never
    /// interchangeable with the migration-024 diagnostic route argument.
    #[arg(long, conflicts_with = "cmux_route_id")]
    cmux_surface_route_id: Option<String>,
    #[arg(long, requires = "cmux_surface_route_id")]
    cmux_binding_revision: Option<i64>,
}

/// Shows the generated output export of one Argus Prime history pane in
/// a read-only pager. It accepts a view ID only, never a file path.
#[derive(Debug, Args)]
struct HistoryArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    view_id: String,
}

#[derive(Debug, Args)]
struct ResumeWorkArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    operation_id: Option<String>,
    #[arg(long, conflicts_with = "session")]
    eligible: bool,
    #[arg(long = "session")]
    session: Vec<String>,
}

#[derive(Debug, Args)]
struct CapabilityArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: CapabilityCommand,
}

#[derive(Debug, Subcommand)]
enum CapabilityCommand {
    /// Start a provider session from a prompt file.
    Launch {
        #[arg(long)]
        cell: String,
        #[arg(long)]
        provider: String,
        #[arg(long, default_value = "plan-reviewer")]
        role: String,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        model: String,
        #[arg(long)]
        effort: String,
        #[arg(long)]
        prompt_file: PathBuf,
        #[arg(long)]
        operation_id: Option<String>,
    },
    /// Start a provider session for a task and role.
    WorkflowLaunch {
        #[arg(long)]
        cell: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        role: String,
        #[arg(long)]
        project: PathBuf,
        #[arg(long)]
        task: String,
        #[arg(long)]
        attempt: Option<String>,
        #[arg(long)]
        model: String,
        #[arg(long)]
        effort: String,
        #[arg(long)]
        prompt_file: PathBuf,
        #[arg(long)]
        operation_id: Option<String>,
    },
    /// List provider sessions.
    List,
    /// Show details for one session.
    Inspect {
        #[arg(long)]
        session: String,
    },
    /// Read a bounded page of session output.
    Transcript {
        #[arg(long)]
        session: String,
        #[arg(long)]
        after_epoch: Option<String>,
        #[arg(long, default_value_t = 0)]
        after_sequence: u64,
        #[arg(long, default_value_t = 262_144)]
        limit_bytes: usize,
        #[arg(long)]
        raw: bool,
    },
    /// Claim keyboard input for a limited time.
    AcquireInput {
        #[arg(long)]
        session: String,
        #[arg(long)]
        owner: String,
        #[arg(long, default_value_t = 30)]
        seconds: i64,
    },
    /// Extend an existing keyboard lease.
    RenewInput {
        #[arg(long)]
        session: String,
        #[arg(long)]
        lease: String,
        #[arg(long, default_value_t = 30)]
        seconds: i64,
    },
    /// Replace the current keyboard lease.
    TakeoverInput {
        #[arg(long)]
        session: String,
        #[arg(long)]
        owner: String,
        #[arg(long, default_value_t = 30)]
        seconds: i64,
    },
    /// Forward standard input using a keyboard lease.
    SendInput {
        #[arg(long)]
        session: String,
        #[arg(long)]
        lease: String,
    },
    /// Give up a keyboard lease.
    ReleaseInput {
        #[arg(long)]
        session: String,
        #[arg(long)]
        lease: String,
    },
    /// Return the keyboard from a second terminal after the AGY role tools are listed.
    ReturnKeyboard {
        #[arg(long)]
        session: String,
        /// Refuse to take control if the role has since restarted.
        #[arg(long)]
        expected_epoch: Option<String>,
    },
    /// Set the terminal size using a keyboard lease.
    Resize {
        #[arg(long)]
        session: String,
        #[arg(long)]
        lease: String,
        #[arg(long)]
        rows: u16,
        #[arg(long)]
        cols: u16,
    },
    /// Send an interrupt to a session.
    Interrupt {
        #[arg(long)]
        session: String,
    },
    /// Resume a session with a prompt file.
    Resume {
        #[arg(long)]
        session: String,
        #[arg(long)]
        prompt_file: PathBuf,
    },
    /// Record capability evidence from a file.
    RecordProof {
        #[arg(long)]
        file: PathBuf,
    },
}

#[derive(Debug, Args)]
struct ApplyArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    file: Option<PathBuf>,
}

#[derive(Debug, Args)]
#[command(
    after_help = "Inspect first. Check actions, potential_paid_work, evidence and remaining allowances.
Use only an offered action and gate together. Copy the attempt, version and revision exactly.
Use a new operation ID per decision. After a lost response inspect before retrying.
Replay only with the original ID and identical arguments.

Examples (replace IDs and revision with inspected values)
  agentpane progression inspect --task T
  agentpane progression decide --task T --attempt A --expected-version 12 --revision HASH --operation-id op1 --action grant --gate code_review --additional 2 --note 'Allow two more reviews'
  agentpane progression decide --task T --attempt A --expected-version 12 --revision HASH --operation-id op2 --action waive --gate checks --note 'Accept the listed check gaps'
  agentpane progression control --task T --expected-version 12 --operation-id op3 --action pause_now"
)]
struct ProgressionArgs {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: ProgressionCommand,
}

#[derive(Debug, Subcommand)]
enum ProgressionCommand {
    /// Print the saved evidence, allowances, decisions and currently offered choices as JSON.
    Inspect {
        #[arg(long)]
        task: String,
    },
    /// Confirm one decision against the exact inspected evidence.
    #[command(
        after_help = "Choose an action and gate listed together by progression inspect.
grant requires --additional. until_approved requires --delivery-cap. Both grant capacity only.
set_cap sets the task limit with --delivery-cap. revoke removes unused extra rounds.
review resumes a review. repair continues corrections and review. Both may incur charges.
waive skips only the selected gate and preserves verdicts. File changes need separate authority.
accept ends the task with any remaining exceptions and preserves missing evidence.
refresh saves changed Main files for inspection. retire resolves an outstanding request
and keeps any delivery charge. adopt opts into current policy under unchanged identity.
replan carries saved files and remaining allowances into linked planning and may incur charges.
fresh_plan returns to backlog without copying prior files. Queue separately to start."
    )]
    Decide(ProgressionDecision),
    /// Authorize one potentially paid fresh reviewer for an inspected technical failure.
    ReplaceReviewer {
        #[command(flatten)]
        target: ProgressionTarget,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        failed_request_id: String,
        #[arg(long, value_parser = ["reviewer_exited_without_result", "delivery_failed"])]
        reason: String,
        #[arg(long)]
        handoff_hash: String,
        #[arg(long)]
        consent_hash: String,
        #[arg(long)]
        note: String,
    },
    /// Request a task pause or cancellation at the inspected task version.
    Control {
        #[command(flatten)]
        target: ProgressionTarget,
        #[arg(long, value_parser = ["pause_now", "pause_after_role", "cancel"])]
        action: String,
    },
}

#[derive(Debug, Args)]
struct ProgressionTarget {
    #[arg(long)]
    task: String,
    #[arg(long)]
    expected_version: i64,
    /// Unique request ID. Reuse only for an identical retry.
    #[arg(long)]
    operation_id: String,
}

#[derive(Debug, Args)]
struct ProgressionDecision {
    #[command(flatten)]
    target: ProgressionTarget,
    #[arg(long)]
    attempt: String,
    /// Exact revision returned by inspect.
    #[arg(long)]
    revision: String,
    #[arg(long, value_parser = ["grant", "until_approved", "revoke", "set_cap", "review",
        "repair", "waive", "accept", "refresh", "retire", "replan", "fresh_plan", "adopt"])]
    action: String,
    #[arg(long, value_parser = ["exploration", "planning", "plan_review", "code_review",
        "checks", "final_review", "final_repair", "manager_handoff", "acceptance"])]
    gate: String,
    /// Extra paid rounds for grant, review, repair or replan (plan reviews for replan).
    #[arg(long, required_if_eq("action", "grant"), value_parser = clap::value_parser!(i64).range(1..))]
    additional: Option<i64>,
    /// Set the absolute task review delivery limit across attempts, including ambiguous deliveries,
    /// rechecks and final reviews. This does not limit writer calls or dollars.
    #[arg(long, required_if_eq_any([("action", "until_approved"), ("action", "set_cap")]),
        value_parser = clap::value_parser!(i64).range(1..))]
    delivery_cap: Option<i64>,
    /// Confirm accept or replan from saved bytes despite later isolated workspace edits.
    #[arg(long)]
    accept_saved_bytes: bool,
    /// Explain the authorization or exceptions (1 to 4096 bytes).
    #[arg(long)]
    note: String,
}

impl ProgressionDecision {
    fn into_command(self) -> HumanCommand {
        HumanCommand::Progression {
            operation_id: self.target.operation_id,
            task_id: self.target.task,
            expected_version: self.target.expected_version,
            attempt_id: self.attempt,
            revision: self.revision,
            action: self.action,
            gate: self.gate,
            additional: self.additional.unwrap_or(0),
            delivery_cap: self.delivery_cap,
            accept_saved_bytes: self.accept_saved_bytes,
            note: self.note,
        }
    }
}

#[derive(Debug, Args)]
struct WorkflowArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Required for Chat plan changes. Other changes generate one if omitted.
    #[arg(long)]
    operation_id: Option<String>,
    #[command(subcommand)]
    command: WorkflowCliCommand,
}

#[derive(Debug, Args)]
struct PlanReference {
    #[arg(long)]
    project: String,
    #[arg(long)]
    chat: String,
    #[arg(long)]
    epoch: String,
}

impl From<PlanReference> for ChatPlanThread {
    fn from(reference: PlanReference) -> Self {
        Self {
            project_id: reference.project,
            chat_id: reference.chat,
            epoch: reference.epoch,
        }
    }
}

#[derive(Debug, Args)]
struct ReviewedPlan {
    #[command(flatten)]
    reference: PlanReference,
    #[arg(long)]
    version: i64,
    #[arg(long)]
    digest: String,
}

#[derive(Debug, Subcommand)]
enum WorkflowCliCommand {
    /// Save a proposed plan from JSON on stdin (64 KiB). Requires --operation-id before this command.
    SaveChatPlan(PlanReference),
    /// Review one plan or source. With --operation-id, check the exact submitted command from stdin.
    ChatPlanStatus {
        #[command(flatten)]
        reference: PlanReference,
        #[arg(long, conflicts_with_all = ["idea", "task"])]
        version: Option<i64>,
        #[arg(long, conflicts_with = "task")]
        idea: Option<String>,
        #[arg(long)]
        task: Option<String>,
    },
    /// Approve the reviewed version without creating drafts. Requires --operation-id.
    ApproveChatPlan(ReviewedPlan),
    /// Save the approved selection in Ideas without starting work. Requires --operation-id.
    CreateChatDrafts(ReviewedPlan),
    /// Saves a reviewed execution configuration revision from a JSON file.
    SaveConfiguration {
        #[arg(long)]
        project: String,
        #[arg(long)]
        expected_revision: i64,
        #[arg(long)]
        file: PathBuf,
    },
    /// Creates or revises an agent profile from a JSON file.
    SaveProfile {
        #[arg(long)]
        project: String,
        #[arg(long, requires = "expected_version")]
        profile: Option<String>,
        #[arg(long)]
        expected_version: Option<i64>,
        #[arg(long)]
        file: PathBuf,
    },
    /// Prepare a profile and configuration for a probe.
    PrepareAdmission {
        #[arg(long)]
        project: String,
        #[arg(long)]
        profile_revision: String,
        #[arg(long)]
        configuration: String,
        /// Prepare a new probe for this activated admission, preserving it until activation.
        #[arg(long)]
        replace_admission_id: Option<String>,
    },
    /// Queues the disposable probe run that proves a pending admission.
    ProbeAdmission {
        #[arg(long)]
        project: String,
        #[arg(long)]
        admission: String,
    },
    /// Check an isolated writer locally without starting a model session.
    ActivateFirstUse {
        #[arg(long)]
        project: String,
        #[arg(long)]
        admission: String,
    },
    /// Activate the exact paid writer check reviewed in state.
    ActivateAdmission {
        #[arg(long)]
        project: String,
        #[arg(long)]
        admission: String,
        #[arg(long)]
        probe_task: String,
        #[arg(long)]
        attempt: String,
    },
    /// Continues a held writer's retained conversation exactly as the task shows it.
    Resume {
        #[arg(long)]
        task: String,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        expected_version: i64,
        #[arg(long)]
        session: String,
        #[arg(long)]
        transcript_epoch: String,
        #[arg(long)]
        message: Option<String>,
    },
    /// Sets the workflow new tasks in the project use; existing tasks keep theirs.
    SetDefault {
        #[arg(long)]
        project: String,
        #[arg(long)]
        expected_version: i64,
        #[arg(long)]
        family: String,
        #[arg(long)]
        preset: Option<String>,
    },
    /// Creates a draft with its workflow; without --family the project default applies.
    CreateTask {
        #[arg(long)]
        project: String,
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long = "criterion")]
        criteria: Vec<String>,
        #[arg(long, default_value_t = 0)]
        priority: i64,
        #[command(flatten)]
        selection: WorkflowSelectionArgs,
    },
    /// Replace a draft's workflow. Specify --workspace-mode and repeat any parallel opt-in.
    SetTaskWorkflow {
        #[arg(long)]
        task: String,
        #[arg(long)]
        expected_version: i64,
        #[command(flatten)]
        selection: WorkflowSelectionArgs,
    },
    /// Authorizes or denies one selected check exactly as the task shows it.
    AuthorizeCheck {
        #[arg(long)]
        task: String,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        check: String,
        #[arg(long)]
        command_hash: String,
        #[arg(long)]
        scope_hash: String,
        #[arg(long)]
        deny: bool,
        #[arg(long, default_value = "once", value_parser = ["once", "run"])]
        lifetime: String,
    },
    /// Accept a result and candidate for an attempt.
    Accept {
        #[arg(long)]
        task: String,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        expected_version: i64,
        #[arg(long)]
        result: String,
        #[arg(long)]
        candidate: String,
        /// Required when the result changes approved guidance files.
        #[arg(long)]
        guidance_change_hash: Option<String>,
    },
    /// Return a result for revision with feedback.
    RequestRework {
        #[arg(long)]
        task: String,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        expected_version: i64,
        #[arg(long)]
        result: String,
        #[arg(long)]
        candidate: String,
        #[arg(long)]
        feedback: String,
    },
}

#[derive(Debug, Args)]
struct WorkflowSelectionArgs {
    #[arg(long)]
    family: Option<String>,
    /// Choose isolated_worktree (the default for new tasks) or main_checkout.
    #[arg(long, requires = "family")]
    workspace_mode: Option<crate::domain::WorkspaceMode>,
    /// Let this task run alongside another task in a separate workspace.
    #[arg(long, requires = "family")]
    allow_parallel: bool,
    #[arg(long, requires = "family")]
    preset: Option<String>,
    #[arg(long, requires = "family")]
    reviewer_profile_revision: Option<String>,
    #[arg(long, requires = "family")]
    configuration: Option<String>,
    #[arg(long, requires = "family")]
    profile_revision: Option<String>,
    #[arg(long = "check", requires = "family")]
    checks: Vec<String>,
}

impl WorkflowSelectionArgs {
    fn selection(
        self,
        creating: bool,
    ) -> Result<Option<crate::domain::TaskWorkflowSelectionInput>> {
        let Some(family) = self.family else {
            return Ok(None);
        };
        let workspace_mode = match self.workspace_mode {
            Some(mode) => mode,
            None if creating => crate::domain::WorkspaceMode::IsolatedWorktree,
            None => bail!("Choose --workspace-mode main_checkout or isolated_worktree when changing a task's workflow."),
        };
        if self.allow_parallel && !workspace_mode.is_isolated_worktree() {
            bail!("Use --allow-parallel only with a separate workspace (isolated_worktree).")
        }
        Ok(Some(crate::domain::TaskWorkflowSelectionInput {
            family: family.parse().map_err(|error: String| anyhow!(error))?,
            trip_team: None,
            allow_parallel: self.allow_parallel,
            preset: self
                .preset
                .map(|value| value.parse())
                .transpose()
                .map_err(|error: String| anyhow!(error))?
                .unwrap_or_default(),
            reviewer_profile_revision_id: self.reviewer_profile_revision,
            workspace_mode,
            execution_config_revision_id: self.configuration,
            profile_revision_id: self.profile_revision,
            check_ids: self.checks,
        }))
    }
}

#[derive(Debug, Args)]
struct SchedulerArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct SnapshotArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: SnapshotCommand,
}

#[derive(Debug, Subcommand)]
enum SnapshotCommand {
    /// Capture a snapshot for an attempt.
    Freeze {
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        kind: String,
    },
    /// Verify a saved snapshot by ID.
    Verify {
        #[arg(long)]
        snapshot: String,
    },
}

#[derive(Debug, Args)]
struct DispatchArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    role: String,
    #[arg(long)]
    lane: Option<String>,
    #[arg(long)]
    prompt_file: PathBuf,
}

#[derive(Debug, Args)]
struct DispatchSetupArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    role: String,
}

#[derive(Debug, Args)]
struct GuidanceArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    guidance: String,
}

#[derive(Debug, Args)]
struct SwitchRoleArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: SwitchRoleCommand,
}

#[derive(Debug, Subcommand)]
enum SwitchRoleCommand {
    /// Request a role change with a snapshot and handoff.
    Request {
        #[arg(long)]
        operation_id: String,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        role: String,
        #[arg(long)]
        old_generation: String,
        #[arg(long)]
        settings_revision: i64,
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        handoff_file: PathBuf,
        #[arg(long)]
        expected_task_version: i64,
    },
    /// Complete a pending role change by intent ID.
    Finish {
        #[arg(long)]
        intent: String,
    },
    /// Continue a session with a prompt file after a role change.
    Resume {
        #[arg(long)]
        session: String,
        #[arg(long)]
        prompt_file: PathBuf,
    },
}

#[derive(Debug, Args)]
struct DiagnosticsArgs {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 200)]
    limit: usize,
    #[command(subcommand)]
    command: Option<DiagnosticsCommand>,
}

#[derive(Debug, Args)]
struct DatabaseArgs {
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: DatabaseCommand,
}

#[derive(Debug, Subcommand)]
enum DatabaseCommand {
    /// Show database information.
    Inspect,
    /// Check database integrity.
    Check,
    /// Create a database backup.
    Backup {
        #[arg(long)]
        backup_dir: Option<PathBuf>,
    },
    /// Verify a backup before restoring it.
    Verify { backup: PathBuf },
    /// Restore the database from a backup.
    Restore { backup: PathBuf },
    /// Release the database recovery hold.
    ReleaseHold,
    /// Settle a provider validation record by ID.
    SettleProviderValidation {
        #[arg(long)]
        record_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum DiagnosticsCommand {
    /// Write a diagnostics ZIP archive.
    Export {
        #[arg(long)]
        output: PathBuf,
    },
}

#[derive(Debug, Args)]
struct LogsArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, default_value_t = 200)]
    limit: usize,
}

#[derive(Debug, Args)]
struct CheckArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    attempt: String,
    #[arg(long, conflicts_with = "check")]
    suite: Option<String>,
    #[arg(long, conflicts_with = "suite")]
    check: Option<String>,
}

#[derive(Debug, Args)]
struct ImportArgs {
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: ImportCommand,
}

#[derive(Debug, Subcommand)]
enum ImportCommand {
    /// Inspect an import source before applying it.
    Preview {
        #[arg(long)]
        source: PathBuf,
    },
    /// Import the reviewed source at the expected project version.
    Apply {
        #[arg(long)]
        operation_id: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        expected_project_version: i64,
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        expected_source_hash: String,
    },
}

#[derive(Debug, Args)]
struct RoleArgs {
    #[command(subcommand)]
    command: RoleCommand,
}

#[derive(Debug, Subcommand)]
enum RoleCommand {
    /// Serve the authenticated role operations over local MCP stdio.
    #[command(hide = true)]
    Mcp {
        #[arg(long = "tool")]
        tools: Vec<String>,
        #[arg(long)]
        for_role: Option<String>,
    },
    /// Read the role context, index or selected page.
    Context {
        #[arg(long, conflicts_with = "page")]
        index: bool,
        #[arg(long, conflicts_with = "index")]
        page: Option<String>,
    },
    /// Submit a role result as JSON or a typed report.
    #[command(after_long_help = crate::domain::ROLE_RESULT_REPORT_CONTRACT,
        group(clap::ArgGroup::new("typed_report").args(["runtime_v1", "functional_v2"])))]
    Report {
        #[arg(long, conflicts_with = "file")]
        json: Option<String>,
        #[arg(long, conflicts_with = "json")]
        file: Option<PathBuf>,
        #[arg(long, conflicts_with_all = ["json", "file"])]
        runtime_v1: bool,
        #[arg(long, conflicts_with_all = ["json", "file", "runtime_v1"])]
        functional_v2: bool,
        #[arg(
            long,
            require_equals = true,
            requires = "functional_v2",
            conflicts_with_all = ["runtime_v1", "json", "file"]
        )]
        binding_hash: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "functional_v2",
            conflicts_with_all = ["runtime_v1", "json", "file"]
        )]
        challenge: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "typed_report",
            conflicts_with_all = ["json", "file"]
        )]
        operation_id: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "typed_report",
            conflicts_with_all = ["json", "file"]
        )]
        status: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        nonce: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        model_evidence: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        sandbox_identity: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "typed_report",
            conflicts_with_all = ["json", "file"]
        )]
        session_mode: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        target_data_accessed: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        fallback_observed: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        authentication_observed: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "typed_report",
            conflicts_with_all = ["json", "file"]
        )]
        failure_category: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        missing_observation: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        cmux_stderr_hex: Option<String>,
        #[arg(
            long,
            require_equals = true,
            requires = "runtime_v1",
            conflicts_with_all = ["functional_v2", "json", "file"]
        )]
        actual: Vec<String>,
    },
    /// Propose a workflow phase change with evidence.
    ProposeTransition {
        #[arg(long)]
        operation_id: String,
        #[arg(long)]
        phase: String,
        #[arg(long = "evidence", required = true)]
        evidence: Vec<String>,
    },
    /// Confirm receipt of a guidance item.
    AcknowledgeGuidance {
        #[arg(long)]
        guidance: String,
    },
    /// Read a relative path during project setup.
    SetupRead {
        #[arg(long)]
        relative_path: String,
    },
    /// Record the Explorer decision for this workflow.
    RecordExplorerDecision {
        #[arg(long, conflicts_with = "file")]
        json: Option<String>,
        #[arg(long, conflicts_with = "json")]
        file: Option<PathBuf>,
    },
    /// Configure parallel work lanes.
    ConfigureLanes {
        #[arg(long, conflicts_with = "file")]
        json: Option<String>,
        #[arg(long, conflicts_with = "json")]
        file: Option<PathBuf>,
    },
    /// Request integration of lane work.
    RequestIntegration {
        #[arg(long, conflicts_with = "file")]
        json: Option<String>,
        #[arg(long, conflicts_with = "json")]
        file: Option<PathBuf>,
    },
    /// Yield the current work lane.
    YieldLane {
        #[arg(long, conflicts_with = "file")]
        json: Option<String>,
        #[arg(long, conflicts_with = "json")]
        file: Option<PathBuf>,
    },
    /// Select checks for the workflow.
    SelectChecks {
        #[arg(long, conflicts_with = "file")]
        json: Option<String>,
        #[arg(long, conflicts_with = "json")]
        file: Option<PathBuf>,
    },
    /// Submit workflow conformance evidence.
    SubmitConformance {
        #[arg(long, conflicts_with = "file")]
        json: Option<String>,
        #[arg(long, conflicts_with = "json")]
        file: Option<PathBuf>,
    },
}

#[derive(Debug, Args)]
struct HookArgs {
    #[arg(long)]
    provider: String,
    #[arg(long)]
    event: String,
    #[arg(long, hide = true)]
    writer_root: Option<PathBuf>,
    #[arg(long, hide = true, requires = "writer_root")]
    main_policy: Option<String>,
}

#[derive(Debug, Args)]
struct InternalLaunchArgs {
    #[arg(long)]
    anchor: PathBuf,
    #[arg(long)]
    executable: PathBuf,
    #[arg(last = true, allow_hyphen_values = true)]
    arguments: Vec<String>,
}

#[derive(Debug, Args)]
struct UnixConnectProbeArgs {
    #[arg(long)]
    path: PathBuf,
}

fn sha256_digest(value: &str) -> Result<String, String> {
    if value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        Ok(value.to_owned())
    } else {
        Err("Expected a lowercase SHA-256 digest".into())
    }
}

fn start_digest(value: &str) -> Result<String, String> {
    sha256_digest(&value.to_ascii_lowercase())
}

fn journal_digest(value: &str) -> Result<String, String> {
    if value == "absent" {
        Ok(value.to_owned())
    } else {
        sha256_digest(value)
    }
}

async fn run_service(args: ServiceArgs) -> Result<()> {
    if matches!(
        args.action,
        ServiceAction::SwitchWorkspace { .. }
            | ServiceAction::Installation { .. }
            | ServiceAction::Quit
    ) && (args.data_dir.is_none() || args.expected_instance_key.is_none())
    {
        bail!("This action requires --data-dir and --expected-instance-key")
    }
    if matches!(args.action, ServiceAction::Desktop)
        && (args.data_dir.is_none() || args.expected_instance_key.is_none())
    {
        bail!("Desktop requests require --data-dir and --expected-instance-key")
    }
    let report_bundle = matches!(args.action, ServiceAction::Resolve);
    let reviewing = matches!(args.action, ServiceAction::SwitchWorkspace { .. });
    let (paths, bundled_hash) = tokio::task::spawn_blocking(move || -> Result<_> {
        let paths = if reviewing {
            InstancePaths::for_workspace_review(
                args.data_dir.as_deref().context("Missing --data-dir")?,
            )?
        } else {
            InstancePaths::resolve(args.data_dir)?
        };
        let hash = report_bundle
            .then(crate::service::bundled_executable_sha256)
            .transpose()?;
        Ok((paths, hash))
    })
    .await
    .context("resolve service data directory")??;
    if args
        .expected_instance_key
        .as_deref()
        .is_some_and(|expected| expected != paths.root_key())
    {
        bail!("The selected instance changed. No service command was dispatched.")
    }
    let result = match args.action {
        ServiceAction::SwitchWorkspace {
            destination,
            create,
            selection,
            action,
            operation_id,
            pending_sha256,
            forms_sha256,
            confirm,
        } => {
            let runtime = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                crate::service::switch_workspace(
                    &paths,
                    crate::service::reset::Switch {
                        destination: &destination,
                        create,
                        selection,
                        confirm: confirm.as_deref(),
                        journals: pending_sha256.as_deref().zip(forms_sha256.as_deref()),
                    },
                    action,
                    operation_id,
                    &runtime,
                )
            })
            .await??
        }
        ServiceAction::Quit => {
            crate::service::quit(&paths).await?;
            serde_json::json!({"instance_key": paths.root_key(), "stopped":true})
        }
        ServiceAction::Resolve => {
            serde_json::json!({"instance_key":paths.root_key(),"data_dir":paths.root,"diagnostics":paths.logs,"bundled_executable_sha256":bundled_hash})
        }
        ServiceAction::Installation { missing_endpoint } => {
            let installation = tokio::task::spawn_blocking(move || {
                crate::service::inspect_installation(&paths, missing_endpoint)
            })
            .await
            .context("inspect service installation")??;
            serde_json::to_value(installation)?
        }
        ServiceAction::Status => {
            let status = crate::service::status(&paths).await?;
            if args.expected_instance_key.is_some() && status.observed == "offline_or_unavailable" {
                control::check_desktop_offline(&paths.control_socket).await?;
            }
            serde_json::to_value(status)?
        }
        ServiceAction::Stop => {
            serde_json::json!({"instance_key":paths.root_key(),"status":crate::service::stop(&paths).await?})
        }
        ServiceAction::Uninstall => {
            crate::service::uninstall(&paths).await?;
            serde_json::json!({"instance_key":paths.root_key(),"uninstalled":true})
        }
        ServiceAction::Start {
            expected_generation,
            expected_sha256,
            expected_login,
            expected_workspace,
        } => {
            let status = match (
                expected_generation,
                expected_sha256,
                expected_login,
                expected_workspace,
            ) {
                (None, None, None, None) => crate::service::start(&paths).await?,
                (Some(generation), Some(digest), None, None) => {
                    crate::service::start_bound(&paths, Some((generation.to_string(), digest)))
                        .await?
                }
                (Some(generation), Some(digest), Some(login), Some(workspace)) => {
                    let review = crate::service::ReviewedStart {
                        login_enabled: login == "enabled",
                        has_workspace_data: workspace == "present",
                    };
                    crate::service::start_reviewed(&paths, (generation.to_string(), digest), review)
                        .await?
                }
                _ => bail!("The service start arguments are incomplete."),
            };
            serde_json::to_value(status)?
        }
        action @ (ServiceAction::Install | ServiceAction::Login { .. }) => {
            let owned = paths.clone();
            tokio::task::spawn_blocking(move || match action {
                ServiceAction::Install => crate::service::install(&owned),
                ServiceAction::Login { mode } => crate::service::login(&owned, mode == "enable"),
                _ => bail!("Invalid service lifecycle operation"),
            })
            .await??;
            serde_json::to_value(crate::service::status(&paths).await?)?
        }
        ServiceAction::Workspace => {
            native_service_request(&paths, ControlRequest::DesktopWorkspace).await?
        }
        ServiceAction::Desktop => {
            let request = tokio::task::spawn_blocking(|| desktop_input(std::io::stdin())).await??;
            let incarnation = request.incarnation.clone();
            let response = native_service_request(
                &paths,
                ControlRequest::Desktop {
                    instance_key: paths.root_key(),
                    request,
                },
            )
            .await?;
            if response["incarnation"].as_str() != Some(&incarnation) {
                bail!("The service changed. Refresh and check the outcome before retrying.")
            }
            response
        }
        ServiceAction::Attention => {
            native_service_request(&paths, ControlRequest::AttentionSnapshot).await?
        }
        ServiceAction::PairCmux => native_service_request(&paths, ControlRequest::PairCmux).await?,
    };
    tokio::task::spawn_blocking(move || {
        let mut line = serde_json::to_vec(&result)?;
        line.push(b'\n');
        std::io::stdout()
            .write_all(&line)
            .context("write service response")
    })
    .await
    .context("serialize service response")?
}

fn desktop_input(input: impl Read) -> Result<control::DesktopRequest> {
    let mut bytes = Vec::new();
    input
        .take(control::MAX_CONTROL_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("read desktop request")?;
    if bytes.len() > control::MAX_CONTROL_REQUEST_BYTES {
        bail!("Desktop request exceeds the 1 MiB message limit")
    }
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("Invalid desktop request"))
}

pub(crate) async fn native_service_request(
    paths: &InstancePaths,
    request: ControlRequest,
) -> Result<serde_json::Value> {
    let response = if let ControlRequest::Desktop {
        instance_key,
        request: desktop,
    } = &request
    {
        match control::ControlConnection::connect_desktop(
            &paths.control_socket,
            instance_key,
            &desktop.incarnation,
        )
        .await
        {
            Ok(mut connection) => connection.request(&request).await?,
            Err(error)
                if *instance_key == paths.root_key()
                    && (error.is::<control::MissingHello>()
                        || error.is::<std::io::Error>()
                        || error.is::<tokio::time::error::Elapsed>()) =>
            {
                desktop.unsent_close(instance_key).ok_or(error)?
            }
            Err(error) => return Err(error),
        }
    } else {
        control::request(&paths.control_socket, &request).await?
    };
    if !response.ok {
        bail!(
            "{}",
            response
                .error
                .unwrap_or_else(|| "Desktop request was refused".into())
        )
    }
    if response.result["instance_key"].as_str() != Some(&paths.root_key()) {
        bail!("Desktop response belongs to a different instance")
    }
    Ok(response.result)
}

impl Cli {
    pub fn dispatch_internal_launch(self) -> Result<Option<Self>> {
        match self.command {
            Command::InternalLaunch(args) => run_internal_launch(args).map(|()| None),
            _ => Ok(Some(self)),
        }
    }
}

pub async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Compatibility(CompatibilityAction::Review { path }) => {
            crate::catalog::inspect(&path, false, false)
        }
        Command::Compatibility(CompatibilityAction::Validate {
            path,
            allow_expired,
        }) => crate::catalog::inspect(&path, true, allow_expired),
        Command::Service(args) => run_service(args).await,
        Command::ServiceRun(args) => {
            tracing_subscriber::fmt().init();
            let paths = InstancePaths::resolve(Some(args.data_dir))?;
            crate::service::enter_clean_environment(
                &paths,
                &args.generation,
                args.clean_environment,
            )?;
            let startup = paths.clone();
            let generation = args.generation.clone();
            let lock = tokio::task::spawn_blocking(move || {
                crate::service::acquire_startup(&startup, &args.generation)
            })
            .await??;
            crate::server::serve_locked(
                paths,
                crate::database::BackupOptions {
                    every_hours: None,
                    directory: None,
                },
                lock,
                Some(generation),
            )
            .await
        }
        Command::Serve(args) => {
            tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
                .init();
            let paths = InstancePaths::resolve(args.data_dir)?;
            crate::diagnostics::baseline::enable_foreground();
            let result = crate::server::serve(
                paths,
                crate::database::BackupOptions {
                    every_hours: args.backup_every_hours,
                    directory: args.backup_dir,
                },
            )
            .await;
            crate::diagnostics::baseline::report(result.is_ok());
            result
        }
        Command::Status(args) => {
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::Status,
            )
            .await
        }
        Command::Stop(args) => {
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::Stop { drain: args.drain },
            )
            .await
        }
        Command::Attach(args) => run_attach(args).await,
        Command::History(args) => run_history(args).await,
        Command::Capability(args) => run_capability(args).await,
        Command::Apply(args) => run_apply(args).await,
        Command::Progression(args) => run_progression(args).await,
        Command::Workflow(args) => run_workflow(args).await,
        Command::State(args) => {
            let request = match args.task {
                Some(task_id) => ControlRequest::TaskRecoveryBindings { task_id },
                None => ControlRequest::State,
            };
            print_control(&InstancePaths::resolve(args.data_dir)?, request).await
        }
        Command::Scheduler(args) => {
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::SchedulerRunOnce,
            )
            .await
        }
        Command::Snapshot(args) => run_snapshot(args).await,
        Command::Dispatch(args) => run_dispatch(args).await,
        Command::DispatchSetup(args) => {
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::TripSetupDispatch {
                    attempt_id: args.attempt,
                    role: args.role.parse().map_err(|error: String| anyhow!(error))?,
                },
            )
            .await
        }
        Command::DeliverGuidance(args) => {
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::GuidanceDeliver {
                    guidance_id: args.guidance,
                },
            )
            .await
        }
        Command::SwitchRole(args) => run_switch_role(args).await,
        Command::Diagnostics(args) => {
            let paths = InstancePaths::resolve(args.data_dir)?;
            match args.command {
                Some(DiagnosticsCommand::Export { output }) => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&crate::export::export_sanitized(
                            &paths, &output,
                        )?)?
                    );
                    Ok(())
                }
                None => {
                    print_control(&paths, ControlRequest::Diagnostics { limit: args.limit }).await
                }
            }
        }
        Command::Database(args) => {
            let paths = InstancePaths::resolve(args.data_dir)?;
            let result = match args.command {
                DatabaseCommand::Inspect => crate::database::inspect(&paths),
                DatabaseCommand::Check => crate::database::check(&paths),
                DatabaseCommand::Backup { backup_dir } => {
                    crate::database::backup(&paths, backup_dir.as_deref())
                }
                DatabaseCommand::Verify { backup } => crate::database::verify(&backup),
                DatabaseCommand::Restore { backup } => crate::database::restore(&paths, &backup),
                DatabaseCommand::ReleaseHold => crate::database::release_hold(&paths),
                DatabaseCommand::SettleProviderValidation { record_id } => {
                    tokio::task::spawn_blocking(move || {
                        crate::database::settle_restored_provider_validation(&paths, &record_id)
                    })
                    .await?
                }
            }?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
        Command::Logs(args) => {
            let paths = InstancePaths::resolve(args.data_dir)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&crate::export::offline_logs(
                    &paths,
                    args.limit.min(2_000)
                )?)?
            );
            Ok(())
        }
        Command::Import(args) => run_import(args).await,
        Command::Check(args) => {
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::CheckRun {
                    attempt_id: args.attempt,
                    suite_name: args.suite,
                    check_id: args.check,
                },
            )
            .await
        }
        Command::Role(args) => run_role(args).await,
        Command::ResumeWork(args) => {
            if !args.eligible && args.session.is_empty() {
                bail!("resume-work requires --eligible or one or more --session values")
            }
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::RestartResume {
                    operation_id: args
                        .operation_id
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    session_ids: if args.eligible {
                        None
                    } else {
                        Some(args.session)
                    },
                },
            )
            .await
        }
        Command::RestartPreview(args) => {
            print_control(
                &InstancePaths::resolve(args.data_dir)?,
                ControlRequest::RestartPreview,
            )
            .await
        }
        Command::Hook(args) => run_hook(args).await,
        Command::InternalCodexTrip { arguments } => {
            crate::providers::codex::structured_writer::trip::run(arguments).await
        }
        Command::InternalCodexWriter { arguments } => {
            crate::providers::codex::structured_writer::run(arguments).await
        }
        Command::InternalAgyHook { connection } => {
            crate::providers::agy_launch::run_hook(&connection).await
        }
        Command::InternalLaunch(args) => run_internal_launch(args),
        Command::UnixConnectProbe(args) => run_unix_connect_probe(args).await,
    }
}

async fn run_history(args: HistoryArgs) -> Result<()> {
    use std::os::unix::process::CommandExt;
    uuid::Uuid::parse_str(&args.view_id).context("--view-id must be a UUID")?;
    let paths = InstancePaths::resolve(args.data_dir)?;
    let response = control::request(
        &paths.control_socket,
        &ControlRequest::HistoryExport {
            view_id: args.view_id,
        },
    )
    .await?;
    let (Some(path), Some(export_hash)) = (
        response
            .result
            .get("path")
            .and_then(serde_json::Value::as_str),
        response
            .result
            .get("export_hash")
            .and_then(serde_json::Value::as_str),
    ) else {
        bail!("the service did not return a complete history export binding")
    };
    let path = generated_history_export(&paths, std::path::Path::new(path))?;
    let export = crate::transcript::open_bound_history_export(&path, export_hash)?;
    let term = std::env::var("TERM").ok();
    let error = history_pager_command(export, term.as_deref()).exec();
    Err(error).with_context(|| {
        format!(
            "could not start the secure pager {}; read this output in Argus Prime instead",
            crate::cmux::HISTORY_PAGER
        )
    })
}

/// The service names the export, but the pager still opens only a regular
/// file directly inside this instance's history export directory.
fn generated_history_export(paths: &InstancePaths, path: &std::path::Path) -> Result<PathBuf> {
    let directory = paths.artifacts.join("history-exports");
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("history export name is not valid UTF-8"))?;
    let stem = name
        .strip_suffix(".txt")
        .ok_or_else(|| anyhow!("history export is not a generated text file"))?;
    let generated_name = stem.len() == 73
        && stem.as_bytes()[36] == b'-'
        && uuid::Uuid::parse_str(&stem[..36]).is_ok()
        && uuid::Uuid::parse_str(&stem[37..]).is_ok();
    if path.parent() != Some(directory.as_path()) || !generated_name {
        bail!("history export is outside this instance's generated history directory")
    }
    if !std::fs::symlink_metadata(path)
        .with_context(|| format!("history export {} is unavailable", path.display()))?
        .is_file()
    {
        bail!("history export is not a regular file")
    }
    Ok(path.to_path_buf())
}

/// Secure mode disables shell escapes, editing and log files; the cleared
/// environment removes user pager, preprocessor and key-binding settings.
/// Without -R, any control byte is shown inert instead of interpreted. The
/// pager reads the already verified handle on stdin, never the pathname.
fn history_pager_command(export: std::fs::File, term: Option<&str>) -> std::process::Command {
    let term = term
        .filter(|term| {
            !term.is_empty()
                && term.len() <= 64
                && term.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+')
                })
        })
        .unwrap_or("dumb");
    let mut command = std::process::Command::new(crate::cmux::HISTORY_PAGER);
    command
        .env_clear()
        .env("TERM", term)
        .env("LESSSECURE", "1")
        .env("LESSHISTFILE", "-")
        .env("LESSCHARSET", "utf-8")
        .stdin(std::process::Stdio::from(export));
    command
}

async fn run_unix_connect_probe(args: UnixConnectProbeArgs) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let path = args.path;
    let bytes = path.as_os_str().as_bytes();
    if !path.is_absolute() || bytes.is_empty() || bytes.len() > 4096 || bytes.contains(&0) {
        bail!("unix-connect path_error path must be a bounded absolute Unix socket path")
    }
    match tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::UnixStream::connect(&path),
    )
    .await
    {
        Ok(Ok(stream)) => {
            drop(stream);
            Ok(())
        }
        Ok(Err(error)) => {
            let errno = error.raw_os_error();
            let class = match errno {
                Some(libc::EPERM) => "EPERM",
                Some(libc::EACCES) => "EACCES",
                _ => "OTHER",
            };
            bail!(
                "unix-connect os_error errno={} class={class}",
                errno.map_or_else(|| "unknown".to_owned(), |value| value.to_string())
            )
        }
        Err(_) => bail!("unix-connect timeout after 2 seconds"),
    }
}

fn run_internal_launch(args: InternalLaunchArgs) -> Result<()> {
    let pid = std::process::id();
    if unsafe { libc::getpgrp() } != pid as i32 && unsafe { libc::setpgid(0, 0) } != 0 {
        let error = std::io::Error::last_os_error();
        publish_pre_provider_failure(
            &args.anchor,
            &format!("isolate provider launch process group: {error}"),
        );
        return Err(error).context("isolate provider launch process group");
    }
    let process_group_id = unsafe { libc::getpgrp() };
    let boot_identity = match crate::supervisor::system_boot_identity() {
        Ok(identity) => identity,
        Err(error) => {
            publish_pre_provider_failure(&args.anchor, &format!("{error:#}"));
            return Err(error);
        }
    };
    let leader_start = match crate::supervisor::native_start_marker(pid) {
        Ok(start) => start,
        Err(error) => {
            publish_pre_provider_failure(&args.anchor, &format!("{error:#}"));
            return Err(error);
        }
    };
    let leader = ProcessGenerationAnchor {
        pid,
        process_group_id,
        native_start_marker: leader_start,
        boot_identity: boot_identity.clone(),
    };
    if unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) } == libc::SIG_ERR {
        let error = std::io::Error::last_os_error();
        publish_pre_provider_failure(&args.anchor, &format!("ignore launcher SIGINT: {error}"));
        return Err(error).context("ignore launcher SIGINT");
    }
    let mut command = std::process::Command::new(&args.executable);
    command.args(&args.arguments);
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGINT, libc::SIG_DFL) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match command
        .spawn()
        .with_context(|| format!("spawn provider {}", args.executable.display()))
    {
        Ok(child) => child,
        Err(error) => {
            publish_pre_provider_failure(&args.anchor, &format!("{error:#}"));
            return Err(error);
        }
    };
    let child_pid = child.id();
    let provider_group = unsafe { libc::getpgid(child_pid as libc::pid_t) };
    if provider_group <= 0 || provider_group != process_group_id {
        let diagnostic = stop_failed_launch_child(&mut child);
        bail!("provider child did not inherit the supervised process group; {diagnostic}")
    }
    let publish = (|| -> Result<ProcessGenerationAnchor> {
        let provider = ProcessGenerationAnchor {
            pid: child_pid,
            process_group_id: provider_group,
            native_start_marker: crate::supervisor::native_start_marker(child_pid)?,
            boot_identity,
        };
        let handshake = LaunchHandshake::ProviderSpawned {
            leader: leader.clone(),
            provider: provider.clone(),
        };
        if let Some(parent) = args
            .anchor
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let _lock = lock_launch_anchor_directory(&args.anchor)?;
        crate::config::atomic_write_mode(
            &args.anchor,
            &serde_json::to_vec(&handshake)?,
            Some(0o600),
        )?;
        Ok(provider)
    })();
    let provider = match publish {
        Ok(provider) => provider,
        Err(error) => {
            let diagnostic = stop_failed_launch_child(&mut child);
            return Err(error).context(format!("publish provider generation anchor; {diagnostic}"));
        }
    };
    let status = child.wait().context("wait for supervised provider")?;
    if let Err(error) = publish_owned_provider_exit(&args.anchor, leader, provider, status) {
        eprintln!(
            "record supervised provider exit code={:?}, signal={:?}: {error:#}",
            status.code(),
            status.signal()
        );
    }
    std::process::exit(status.code().unwrap_or(128));
}

// Serialize anchor publication with service cleanup on the same directory inode.
pub(crate) fn lock_launch_anchor_directory(
    path: &std::path::Path,
) -> std::io::Result<std::fs::File> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let directory = std::fs::File::open(parent)?;
    loop {
        if unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(directory);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn publish_owned_provider_exit(
    path: &std::path::Path,
    leader: ProcessGenerationAnchor,
    provider: ProcessGenerationAnchor,
    status: std::process::ExitStatus,
) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let _lock = match lock_launch_anchor_directory(path) {
        Ok(lock) => lock,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("lock launch anchor"),
    };
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("open launch anchor"),
    };
    let opened = file.metadata()?;
    if !opened.is_file() || opened.len() > 8192 {
        return Ok(());
    }
    let mut bytes = Vec::new();
    (&mut file).take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Ok(());
    }
    if !matches!(
        serde_json::from_slice::<LaunchHandshake>(&bytes),
        Ok(LaunchHandshake::ProviderSpawned { leader: current_leader, provider: current_provider })
            if current_leader == leader && current_provider == provider
    ) {
        return Ok(());
    }
    let receipt = LaunchHandshake::ProviderExited {
        leader,
        provider,
        exit_code: status.code(),
        signal: status.signal(),
    };
    let bytes = serde_json::to_vec(&receipt)?;
    match std::fs::symlink_metadata(path) {
        Ok(current) if current.dev() == opened.dev() && current.ino() == opened.ino() => {
            crate::config::atomic_write_mode(path, &bytes, Some(0o600))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("verify launch anchor ownership"),
    }
}

fn stop_failed_launch_child(child: &mut std::process::Child) -> String {
    let observed = child.try_wait();
    if let Ok(Some(status)) = &observed {
        return format!(
            "provider already exited: code={:?}, signal={:?}",
            status.code(),
            status.signal()
        );
    }
    let kill = child.kill();
    let exit = child.wait();
    format!(
        "provider cleanup requested: prior_observation={observed:?}, kill={kill:?}, exit={exit:?}"
    )
}

fn publish_pre_provider_failure(path: &std::path::Path, reason: &str) {
    let acknowledgement = LaunchHandshake::PreProviderSpawnFailed {
        reason: reason.to_owned(),
    };
    let _ = (|| -> Result<()> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let _lock = lock_launch_anchor_directory(path)?;
        crate::config::atomic_write_mode(path, &serde_json::to_vec(&acknowledgement)?, Some(0o600))
    })();
}

async fn run_capability(args: CapabilityArgs) -> Result<()> {
    let paths = InstancePaths::resolve(args.data_dir)?;
    let request = match args.command {
        CapabilityCommand::Launch {
            cell,
            provider,
            role,
            project,
            model,
            effort,
            prompt_file,
            operation_id,
        } => {
            let prompt = std::fs::read_to_string(&prompt_file)
                .with_context(|| format!("read {}", prompt_file.display()))?;
            ControlRequest::CapabilityLaunch {
                request: ValidationLaunchRequest {
                    operation_id: operation_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                    cell,
                    provider: Provider::from_str(&provider).map_err(|error| anyhow!(error))?,
                    role: crate::domain::RoleKind::from_str(&role)
                        .map_err(|error| anyhow!(error))?,
                    project_path: project,
                    model,
                    effort,
                    prompt,
                },
            }
        }
        CapabilityCommand::WorkflowLaunch {
            cell,
            provider,
            role,
            project,
            task,
            attempt,
            model,
            effort,
            prompt_file,
            operation_id,
        } => {
            let prompt = std::fs::read_to_string(&prompt_file)
                .with_context(|| format!("read {}", prompt_file.display()))?;
            ControlRequest::CapabilityWorkflowLaunch {
                request: crate::domain::WorkflowValidationRequest {
                    launch: ValidationLaunchRequest {
                        operation_id: operation_id
                            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                        cell,
                        provider: Provider::from_str(&provider).map_err(|error| anyhow!(error))?,
                        role: crate::domain::RoleKind::from_str(&role)
                            .map_err(|error| anyhow!(error))?,
                        project_path: project,
                        model,
                        effort,
                        prompt,
                    },
                    task_id: task,
                    attempt_id: attempt,
                },
            }
        }
        CapabilityCommand::List => ControlRequest::CapabilityList,
        CapabilityCommand::Inspect { session } => ControlRequest::CapabilityInspect {
            session_id: session,
        },
        CapabilityCommand::Transcript {
            session,
            after_epoch,
            after_sequence,
            limit_bytes,
            raw,
        } => {
            let response = control::request(
                &paths.control_socket,
                &ControlRequest::CapabilityTranscript {
                    session_id: session,
                    after_epoch,
                    after_sequence,
                    limit_bytes,
                },
            )
            .await?;
            if raw {
                let page: crate::domain::TranscriptPage = serde_json::from_value(response.result)?;
                for frame in page.frames {
                    if frame.encoding == "base64" {
                        std::io::Write::write_all(
                            &mut std::io::stdout(),
                            &base64::engine::general_purpose::STANDARD.decode(frame.data)?,
                        )?;
                    } else {
                        println!("\n[AgentPane capture gap: {}]", frame.data);
                    }
                }
            } else {
                println!("{}", serde_json::to_string_pretty(&response.result)?);
            }
            return Ok(());
        }
        CapabilityCommand::AcquireInput {
            session,
            owner,
            seconds,
        } => ControlRequest::CapabilityAcquireInput {
            session_id: session,
            owner_id: owner,
            seconds,
        },
        CapabilityCommand::RenewInput {
            session,
            lease,
            seconds,
        } => ControlRequest::CapabilityRenewInput {
            session_id: session,
            lease,
            seconds,
        },
        CapabilityCommand::TakeoverInput {
            session,
            owner,
            seconds,
        } => ControlRequest::CapabilityTakeoverInput {
            session_id: session,
            owner_id: owner,
            seconds,
        },
        CapabilityCommand::SendInput { session, lease } => {
            let mut bytes = Vec::new();
            std::io::stdin().read_to_end(&mut bytes)?;
            ControlRequest::CapabilitySendInput {
                session_id: session,
                lease,
                data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            }
        }
        CapabilityCommand::ReleaseInput { session, lease } => {
            ControlRequest::CapabilityReleaseInput {
                session_id: session,
                lease,
            }
        }
        CapabilityCommand::ReturnKeyboard {
            session,
            expected_epoch,
        } => {
            return return_role_keyboard(&paths, &session, expected_epoch.as_deref()).await;
        }
        CapabilityCommand::Resize {
            session,
            lease,
            rows,
            cols,
        } => ControlRequest::CapabilityResize {
            session_id: session,
            lease,
            rows,
            cols,
        },
        CapabilityCommand::Interrupt { session } => ControlRequest::CapabilityInterrupt {
            session_id: session,
        },
        CapabilityCommand::Resume {
            session,
            prompt_file,
        } => ControlRequest::CapabilityResume {
            session_id: session,
            prompt: std::fs::read_to_string(&prompt_file)
                .with_context(|| format!("read {}", prompt_file.display()))?,
        },
        CapabilityCommand::RecordProof { file } => {
            let record: serde_json::Value = serde_json::from_slice(
                &std::fs::read(&file).with_context(|| format!("read {}", file.display()))?,
            )
            .context("capability proof file must be valid JSON")?;
            match crate::domain::QualificationContract::from_record(&record)
                .map_err(anyhow::Error::msg)?
            {
                crate::domain::QualificationContract::Legacy => {
                    let proof: CapabilityProofInput = serde_json::from_value(record)
                        .context("legacy capability proof file must match its diagnostic schema")?;
                    ControlRequest::CapabilityRecordProof { proof }
                }
                crate::domain::QualificationContract::FunctionalV2 => {
                    let proof = serde_json::from_value(record)
                        .context("functional capability proof file must match its typed schema")?;
                    ControlRequest::CapabilityRecordFunctionalProof { proof }
                }
            }
        }
    };
    print_control(&paths, request).await
}

struct RawTerminal {
    input: OwnedFd,
    original: libc::termios,
    original_flags: libc::c_int,
}

impl RawTerminal {
    fn open(require_display: bool) -> Result<OwnedFd> {
        if unsafe { libc::isatty(std::io::stdin().as_raw_fd()) } != 1 {
            bail!("agentpane attach requires a terminal on standard input")
        }
        // `dup` would retain stdin's open-file description, including its
        // status flags. Open the controlling terminal instead so making input
        // nonblocking cannot also make a shared stdout/stderr descriptor
        // nonblocking.
        // Darwin's kqueue cannot register the /dev/tty alias. Reopen the
        // actual stdin TTY to obtain independent flags and a pollable device.
        let mut tty_path = [0 as libc::c_char; 1024];
        let named = unsafe {
            libc::ttyname_r(
                std::io::stdin().as_raw_fd(),
                tty_path.as_mut_ptr(),
                tty_path.len(),
            )
        };
        if named != 0 {
            return Err(std::io::Error::from_raw_os_error(named))
                .context("resolve attach input terminal");
        }
        let opened = unsafe {
            libc::open(
                tty_path.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            )
        };
        if opened < 0 {
            return Err(std::io::Error::last_os_error())
                .context("open controlling terminal for attach input");
        }
        let input = unsafe { OwnedFd::from_raw_fd(opened) };
        let fd = input.as_raw_fd();
        if unsafe { libc::isatty(fd) } != 1 {
            bail!("controlling terminal for attach input is not a terminal")
        }
        if require_display {
            terminal_size(fd).context(PRESENTATION_REQUIRED)?;
        }
        Ok(input)
    }

    fn enter(input: OwnedFd) -> Result<Self> {
        let fd = input.as_raw_fd();
        let mut original = unsafe { std::mem::zeroed::<libc::termios>() };
        if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
            return Err(std::io::Error::last_os_error()).context("read terminal settings");
        }
        let original_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if original_flags < 0 {
            return Err(std::io::Error::last_os_error()).context("read terminal flags");
        }
        let mut raw = original;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(std::io::Error::last_os_error()).context("enter raw terminal mode");
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFL, original_flags | libc::O_NONBLOCK) } != 0 {
            let _ = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &original) };
            return Err(std::io::Error::last_os_error()).context("set nonblocking terminal input");
        }
        Ok(Self {
            input,
            original,
            original_flags,
        })
    }

    fn fd(&self) -> libc::c_int {
        self.input.as_raw_fd()
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        let fd = self.input.as_raw_fd();
        let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, self.original_flags) };
        let _ = unsafe { libc::tcsetattr(fd, libc::TCSANOW, &self.original) };
    }
}

struct TerminalInput(libc::c_int);

impl AsRawFd for TerminalInput {
    fn as_raw_fd(&self) -> libc::c_int {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttachmentInputAction {
    Detach,
    Forward,
    Ignore,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PersistentCmuxInputAuthority {
    ViewOnly,
    Control,
    Hold,
}

/// Persistent cmux authority is a connection-local capability, not a direct
/// reflection of durable `actual_input_state`. In particular, an
/// `unknown_live` sync deliberately preserves the durable actual state while
/// putting this client into Hold so it cannot renew, resize, write, or infer
/// input authority from an old durable control acknowledgement.
fn persistent_cmux_input_authority(result: &serde_json::Value) -> PersistentCmuxInputAuthority {
    match result["state"].as_str() {
        Some("unknown_live") => PersistentCmuxInputAuthority::Hold,
        Some("control") if result["actual_input_state"].as_str() == Some("control") => {
            PersistentCmuxInputAuthority::Control
        }
        _ => PersistentCmuxInputAuthority::ViewOnly,
    }
}

fn attachment_input_action(bytes: &[u8], owns_input: bool) -> AttachmentInputAction {
    if bytes.is_empty() || bytes.contains(&0x1d) {
        AttachmentInputAction::Detach
    } else if owns_input {
        AttachmentInputAction::Forward
    } else {
        // Read-only watches still receive terminal-generated replies and focus
        // sequences.  They are neither user commands nor provider input and
        // should not be echoed into the provider output surface.
        AttachmentInputAction::Ignore
    }
}

fn attachment_notice(message: &str) {
    let mut error = std::io::stderr().lock();
    let _ = write!(error, "\r\n{message}\r\n");
    let _ = error.flush();
}

async fn read_terminal_input(
    input: &tokio::io::unix::AsyncFd<TerminalInput>,
    bytes: &mut [u8],
) -> Result<usize> {
    loop {
        let mut ready = input.readable().await?;
        if let Ok(result) = ready.try_io(|fd| try_terminal_input(fd.get_ref(), bytes)) {
            return Ok(result?);
        }
    }
}

fn try_terminal_input(input: &TerminalInput, bytes: &mut [u8]) -> std::io::Result<usize> {
    // RawTerminal owns the nonblocking descriptor for the entire attachment.
    // SAFETY: read can fill at most the length of this writable slice.
    let count = unsafe { libc::read(input.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
    if count < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(count as usize)
}

const PRESENTATION_REQUIRED: &str =
    "Reconnect with input and output on the same terminal and a valid window size.";

fn terminal_size(input: libc::c_int) -> Option<(u16, u16)> {
    fn device(fd: libc::c_int) -> Option<(libc::dev_t, libc::ino_t, libc::dev_t)> {
        // SAFETY: fstat initializes the local stat on success. No descriptor is transferred.
        let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(fd, info.as_mut_ptr()) } != 0 || unsafe { libc::isatty(fd) } != 1 {
            return None;
        }
        let info = unsafe { info.assume_init() };
        Some((info.st_dev, info.st_ino, info.st_rdev))
    }

    let resolved = device(input)?;
    if device(libc::STDIN_FILENO)? != resolved || device(libc::STDOUT_FILENO)? != resolved {
        return None;
    }
    let mut size = unsafe { std::mem::zeroed::<libc::winsize>() };
    if unsafe { libc::ioctl(input, libc::TIOCGWINSZ, &mut size) } != 0
        || size.ws_row == 0
        || size.ws_col == 0
    {
        return None;
    }
    Some((size.ws_row, size.ws_col))
}

// Allow a slow transcript page or cmux sync to finish within the 10s renewal
// interval. A timeout still poisons the connection and never replays input.
const ATTACHMENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const ATTACHMENT_POLL_TIMEOUT: Duration = Duration::from_secs(5);

async fn return_role_keyboard(
    paths: &InstancePaths,
    session: &str,
    expected_epoch: Option<&str>,
) -> Result<()> {
    let record = control::request(
        &paths.control_socket,
        &ControlRequest::CapabilityInspect {
            session_id: session.to_owned(),
        },
    )
    .await?
    .result;
    if expected_epoch.is_some_and(|epoch| record["transcript_epoch"].as_str() != Some(epoch)) {
        bail!("This session changed. Check AGY session status before returning control.")
    }
    match record["role_tool_inventory"].as_str() {
        Some("keyboard_returned") => {
            println!("Argus Prime already has keyboard control.");
            return Ok(());
        }
        Some("listed") => {}
        _ => bail!(
            "Open /mcp in the running role terminal and wait for the agentpane server to list its tools."
        ),
    }
    let binding: AttachmentBinding = serde_json::from_value(serde_json::json!({
        "session_id":session, "role_generation_id":record["role_generation_id"],
        "transcript_epoch":record["transcript_epoch"], "process":record["process_identity"],
    }))?;
    let mut connection = control::ControlConnection::connect_for_kind(
        &paths.control_socket,
        crate::protocol::ClientKind::Attachment,
    )
    .await?;
    // Keep the lease on this connection. An interrupted handback must follow
    // the ordinary passive detach path and cannot release the role's task.
    attachment_request(
        &mut connection,
        &ControlRequest::Attach {
            session_id: session.to_owned(),
            owner_id: format!("return-keyboard-{}", uuid::Uuid::new_v4()),
            seconds: 30,
            takeover: true,
            view_only: false,
            expected_binding: Some(binding),
            cmux_route_id: None,
            cmux_surface_route_id: None,
            cmux_binding_revision: None,
        },
    )
    .await?;
    attachment_request(
        &mut connection,
        &ControlRequest::AttachmentDetach {
            return_keyboard: true,
        },
    )
    .await?;
    println!("Returned keyboard control to Argus Prime.");
    Ok(())
}

async fn attachment_request(
    connection: &mut control::ControlConnection,
    request: &ControlRequest,
) -> Result<control::ControlResponse> {
    let timeout = match request {
        ControlRequest::AttachmentTranscript { .. } | ControlRequest::AttachmentControlSync => {
            ATTACHMENT_POLL_TIMEOUT
        }
        _ => ATTACHMENT_REQUEST_TIMEOUT,
    };
    connection.request_with_timeout(request, timeout).await
}

// A rejected late operation can race a pending Release. Keep the authenticated
// socket for the next scheduled sync, without replaying input.
async fn attachment_input_request(
    connection: &mut control::ControlConnection,
    request: &ControlRequest,
    persistent: bool,
) -> Result<Option<serde_json::Value>> {
    match attachment_request(connection, request).await {
        Ok(response) => {
            if let ControlRequest::AttachmentResize { rows, cols } = request {
                if response.result["rows"] != *rows || response.result["cols"] != *cols {
                    bail!("Terminal size was not confirmed. Reconnect before typing.")
                }
            }
            Ok(Some(response.result))
        }
        Err(error) if error.is::<control::InputHeld>() => Err(error),
        Err(error) if persistent && !connection.is_poisoned() => {
            attachment_notice(&format!("Terminal operation failed ({error:#}). Input is paused until the next control sync."));
            if matches!(request, ControlRequest::AttachmentSendInput { .. }) {
                attachment_notice(
                    "Typing may have reached the agent. Check the prompt before typing again.",
                );
            }
            Ok(None)
        }
        Err(error) if matches!(request, ControlRequest::AttachmentSendInput { .. }) => Err(error
            .context("Typing may have reached the agent. Check the prompt before typing again.")),
        Err(error) => Err(error),
    }
}

#[derive(Default)]
struct AttachmentOutput {
    epoch: Option<String>,
    sequence: u64,
    recorded: bool,
    recovery: Option<crate::transcript::PlainTerminalText>,
    unpresented: bool,
    ready: bool,
    armed: bool,
    saw_gap: bool,
    idle_loss: Vec<(String, String)>,
    private_id: Option<uuid::Uuid>,
    revoked_id: Option<uuid::Uuid>,
    private_shown: bool,
    silent: bool,
    discarded: bool,
}

impl AttachmentOutput {
    fn display_size(
        &mut self,
        terminal: &RawTerminal,
        required: bool,
    ) -> Result<Option<(u16, u16)>> {
        let size = terminal_size(terminal.fd());
        // A routed viewer can become an owner later. A redirected replay
        // cannot establish the contents of that owner's terminal.
        self.unpresented |= size.is_none();
        if required && self.unpresented {
            bail!(PRESENTATION_REQUIRED)
        }
        Ok(size)
    }

    fn pause(&mut self) {
        self.revoked_id = self.private_id;
        self.invalidate_view();
    }

    fn invalidate_view(&mut self) {
        self.ready = false;
        self.armed = false;
        self.idle_loss.clear();
        self.private_shown = false;
        self.discarded = false;
    }

    fn discard_input(&mut self) {
        if !self.discarded {
            attachment_notice(
                "Input paused. These keys were discarded. Check the latest output before typing again.",
            );
            self.discarded = true;
        }
    }

    fn needs_notice(&self, id: uuid::Uuid) -> Result<bool> {
        if self.revoked_id == Some(id) {
            bail!("Stale private setup notice. Reconnect with a matching client and service.")
        }
        Ok(!self.private_shown || self.private_id != Some(id))
    }

    fn private_notice(
        &mut self,
        id: Option<uuid::Uuid>,
        page: &crate::domain::TranscriptPage,
        output: &mut std::io::StdoutLock<'_>,
    ) -> Result<()> {
        if self.saw_gap
            || self.sequence != 0
            || page.next_sequence != 0
            || page.has_more
            || !page.frames.is_empty()
        {
            bail!("Conflicting private terminal output. Reconnect to verify this session.")
        }
        if let Some(id) = id {
            if self.needs_notice(id)? {
                output.write_all(b"\r\nPrivate setup hides terminal output. What you type is still sent to this session.\r\n")?;
                output.flush()?;
            }
            if self.private_id != Some(id) {
                self.revoked_id = self.private_id.replace(id);
            }
        } else {
            self.revoked_id = self.private_id;
        }
        self.private_shown = id.is_some();
        Ok(())
    }

    fn present(
        &mut self,
        result: serde_json::Value,
        output: &mut std::io::StdoutLock<'_>,
    ) -> Result<bool> {
        let notice = result
            .get("withheld_notice_id")
            .map(|field| {
                field.as_str()
                    .filter(|id| id.len() == 36)
                    .and_then(|id| uuid::Uuid::parse_str(id).ok())
                    .filter(|id| !id.is_nil())
                    .context("Cannot verify private setup. Reconnect with a matching client and service.")
            })
            .transpose()?;
        let fields = result.as_object().context("Missing terminal page")?;
        let frames = result["frames"]
            .as_array()
            .context("Missing terminal frames")?;
        if fields.len() != 4 + usize::from(notice.is_some())
            || frames.len() > 512
            || frames
                .iter()
                .any(|frame| !frame.as_object().is_some_and(|fields| fields.len() == 6))
        {
            bail!("Unexpected terminal page. Reconnect to verify this session.")
        }
        let page: crate::domain::TranscriptPage = serde_json::from_value(result)
            .map_err(|_| anyhow!("Invalid terminal page. Reconnect to verify this session."))?;
        let epoch = page
            .next_epoch
            .as_deref()
            .context("Missing terminal epoch")?;
        if epoch.len() != 36
            || uuid::Uuid::parse_str(epoch).is_err()
            || self.epoch.as_deref().is_some_and(|bound| bound != epoch)
            || page.next_sequence < self.sequence
            || (page.has_more && page.next_sequence == self.sequence)
        {
            bail!("Invalid terminal cursor. Reconnect to verify this session.")
        }
        if notice.is_some() || self.private_id.is_some() {
            self.private_notice(notice, &page, output)?;
        }

        let only_gaps = !page.frames.is_empty() && page.frames.iter().all(|frame| frame.gap);
        let mut loss = Vec::new();
        let mut bytes = Vec::new();
        let mut last = self.sequence;
        let mut recorded = self.recorded;
        let mut recovery = self.recovery.clone();
        let mut after_gap = false;
        let mut gap = false;
        for frame in page.frames {
            if frame.captured_at.trim().is_empty() {
                bail!("Missing terminal capture time. Reconnect to watch.")
            }
            if frame.gap {
                let valid = if only_gaps {
                    !page.has_more && frame.epoch == epoch && frame.sequence == page.next_sequence
                } else if frame.epoch == epoch {
                    (last..=page.next_sequence).contains(&frame.sequence)
                } else if frame.epoch == "retention-recovery" {
                    frame.sequence == 0
                } else {
                    frame.sequence == 1
                        && ["transcript-recovery-", "retention-"]
                            .into_iter()
                            .any(|prefix| {
                                frame
                                    .epoch
                                    .strip_prefix(prefix)
                                    .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
                            })
                };
                if !valid || frame.encoding != "utf8" || frame.data.trim().is_empty() {
                    bail!("Invalid terminal gap. Reconnect to watch.")
                }
                // Cancel a partial escape and terminate OSC/DCS before the
                // warning or any resumed provider bytes reach the terminal.
                if std::io::IsTerminal::is_terminal(output) {
                    bytes.extend_from_slice(b"\x18\x1b\\\x1b[0m");
                    recovery = Some(crate::transcript::PlainTerminalText::default());
                }
                let message = frame.data.replace(char::is_control, " ");
                write!(bytes, "\r\n[AgentPane capture gap: {message}]\r\n")?;
                if only_gaps && page.next_sequence == self.sequence {
                    loss.push((frame.captured_at, frame.data));
                }
                recorded = false;
                gap = true;
                after_gap = true;
            } else {
                if frame.epoch != epoch
                    || frame.encoding != "base64"
                    || frame.sequence <= last
                    || (!after_gap && frame.sequence - last != 1)
                {
                    bail!("Terminal output lost continuity. Reconnect to watch.")
                }
                let data = base64::engine::general_purpose::STANDARD.decode(frame.data)?;
                if let Some(decoder) = &mut recovery {
                    decoder.observe_recovery(&data);
                }
                recorded |= !data.is_empty();
                bytes.extend(data);
                last = frame.sequence;
                after_gap = false;
            }
        }
        if (!only_gaps && last != page.next_sequence) || (page.has_more && after_gap) {
            bail!("Terminal page did not reach its cursor. Reconnect to watch.")
        }
        // A resumed redraw (including RIS) can erase the inline warning.
        // Never insert a reminder inside a split control or UTF-8 character.
        if let Some(decoder) = &mut recovery {
            decoder.take_pending_cr();
            if recorded && !page.has_more && decoder.at_text_boundary() {
                if !bytes.is_empty() {
                    bytes.extend_from_slice(
                        b"\x1b[0m\r\n[AgentPane: output resumed after a capture gap. Check the prompt before typing.]\r\n",
                    );
                }
                if !gap {
                    recovery = None;
                }
            }
        }
        if !bytes.is_empty() && (loss.is_empty() || loss != self.idle_loss) {
            output.write_all(&bytes)?;
            output.flush()?;
        }
        let silent = page.next_sequence == 0 && !gap && !self.private_shown;
        if silent && !self.silent {
            attachment_notice("No terminal output is available. Private typing requires matching client and service versions.");
        }
        self.silent = silent;
        self.epoch = page.next_epoch;
        self.sequence = page.next_sequence;
        self.saw_gap |= gap;
        self.idle_loss = loss;
        self.recorded = recorded;
        self.recovery = recovery;
        self.ready =
            self.private_shown || (recorded && self.recovery.is_none() && !gap && !page.has_more);
        self.armed &= self.ready;
        Ok(page.has_more)
    }
}

async fn catch_up_attachment(
    connection: &mut control::ControlConnection,
    cursor: &mut AttachmentOutput,
    output: &mut std::io::StdoutLock<'_>,
    terminal: &RawTerminal,
    owns_input: bool,
) -> Result<bool> {
    // One page per turn leaves room for Ctrl-], signals, renewals and control sync.
    let response = attachment_request(
        connection,
        &ControlRequest::AttachmentTranscript {
            after_epoch: cursor.epoch.clone(),
            after_sequence: cursor.sequence,
            limit_bytes: 256 * 1024,
        },
    )
    .await?;
    let required = owns_input || response.result.get("withheld_notice_id").is_some();
    cursor.display_size(terminal, required)?;
    cursor.present(response.result, output)
}

fn expected_attachment_binding(args: &AttachArgs) -> Result<Option<AttachmentBinding>> {
    uuid::Uuid::parse_str(&args.session).context("attach session must be a UUID")?;
    let values_present = [
        args.expected_generation.is_some(),
        args.expected_epoch.is_some(),
        args.expected_pid.is_some(),
        args.expected_process_group.is_some(),
        args.expected_start_marker.is_some(),
        args.expected_observed_at.is_some(),
    ];
    if values_present.iter().all(|present| !present) {
        if let Some(route_id) = args
            .cmux_route_id
            .as_deref()
            .or(args.cmux_surface_route_id.as_deref())
        {
            uuid::Uuid::parse_str(route_id).context("cmux attachment route must be a UUID")?;
            bail!("a cmux attachment route requires every expected binding field")
        }
        return Ok(None);
    }
    if values_present.iter().any(|present| !present) {
        bail!(
            "expected attachment binding requires generation, epoch, and complete process identity"
        )
    }
    if let Some(route_id) = args.cmux_route_id.as_deref() {
        uuid::Uuid::parse_str(route_id).context("cmux attachment route must be a UUID")?;
    }
    if let Some(surface_route_id) = args.cmux_surface_route_id.as_deref() {
        uuid::Uuid::parse_str(surface_route_id)
            .context("persistent cmux session surface route must be a UUID")?;
        if args.cmux_binding_revision.unwrap_or_default() <= 0 {
            bail!("persistent cmux session surface requires a positive binding revision")
        }
    }
    let binding = AttachmentBinding {
        session_id: args.session.clone(),
        role_generation_id: args.expected_generation.clone().expect("checked above"),
        transcript_epoch: args.expected_epoch.clone().expect("checked above"),
        process: ProcessIdentity {
            pid: args.expected_pid.expect("checked above"),
            process_group_id: args.expected_process_group.expect("checked above"),
            native_start_marker: args.expected_start_marker.clone().expect("checked above"),
            observed_started_at: args.expected_observed_at.clone().expect("checked above"),
        },
    };
    binding
        .validate_route_identifiers()
        .map_err(|error| anyhow!(error))?;
    Ok(Some(binding))
}

async fn run_attach(args: AttachArgs) -> Result<()> {
    use tokio::signal::unix::{signal, SignalKind};

    let expected_binding = expected_attachment_binding(&args)?;
    let persistent_cmux_surface = args.cmux_surface_route_id.is_some();
    if persistent_cmux_surface && (!args.view_only || args.takeover) {
        bail!("a persistent cmux attachment must begin with --view-only and cannot use --takeover")
    }
    let preflight = match RawTerminal::open(!args.view_only) {
        Err(error) if !persistent_cmux_surface && args.cmux_route_id.is_none() => {
            return Err(error)
        }
        result => result,
    };
    let connect = async {
        let paths = InstancePaths::resolve(args.data_dir)?;
        control::ControlConnection::connect_for_kind(
            &paths.control_socket,
            crate::protocol::ClientKind::Attachment,
        )
        .await
    };
    let mut connection = match connect.await {
        Ok(connection) => connection,
        Err(error) => return Err(preflight.err().unwrap_or(error)),
    };
    let attempt = match preflight {
        Ok(input) => {
            let attach_request = ControlRequest::Attach {
                session_id: args.session.clone(),
                owner_id: format!("terminal-{}", uuid::Uuid::new_v4()),
                seconds: 30,
                takeover: args.takeover,
                view_only: args.view_only,
                expected_binding: expected_binding.clone(),
                cmux_route_id: args.cmux_route_id.clone(),
                cmux_surface_route_id: args.cmux_surface_route_id.clone(),
                cmux_binding_revision: args.cmux_binding_revision,
            };
            attachment_request(&mut connection, &attach_request)
                .await
                .map(|response| (input, response))
        }
        Err(error) => Err(error),
    };
    let (raw_input, attached) = match attempt {
        Ok(pair) => pair,
        Err(error) => {
            // This is the only failure report a cmux-created client emits.
            // It records no provider action and lets a later retry in AgentPane
            // create a fresh owned surface instead of using this one.
            if let (Some(route_id), Some(binding), Some(binding_revision)) = (
                args.cmux_surface_route_id.as_deref(),
                expected_binding.as_ref(),
                args.cmux_binding_revision,
            ) {
                let _ = attachment_request(
                    &mut connection,
                    &ControlRequest::CmuxSessionSurfaceFailed {
                        surface_route_id: route_id.to_owned(),
                        binding: binding.clone(),
                        binding_revision,
                    },
                )
                .await;
            } else if let (Some(route_id), Some(binding)) =
                (args.cmux_route_id.as_deref(), expected_binding.as_ref())
            {
                let _ = attachment_request(
                    &mut connection,
                    &ControlRequest::CmuxAttachmentFailed {
                        route_id: route_id.to_owned(),
                        binding: binding.clone(),
                    },
                )
                .await;
            }
            return Err(error);
        }
    };
    let mut persistent_authority = if persistent_cmux_surface {
        persistent_cmux_input_authority(&attached.result)
    } else {
        PersistentCmuxInputAuthority::ViewOnly
    };
    let mut owns_input = if persistent_cmux_surface {
        persistent_authority == PersistentCmuxInputAuthority::Control
    } else {
        attached.result["mode"].as_str() == Some("owner")
    };
    if owns_input && persistent_authority != PersistentCmuxInputAuthority::Hold {
        attachment_notice(
            "attached with input ownership; Ctrl-] detaches without stopping the provider",
        );
    } else if attached.result["control_available"] == false {
        attachment_notice("This session is view only. Review permission requests in Argus Prime. Press Ctrl-] to detach without stopping the provider.");
    } else if persistent_cmux_surface {
        attachment_notice("attached view-only to the persistent cmux surface; Argus Prime Take or Release changes a revision on this same authenticated connection. Ctrl-] detaches without stopping the provider");
    } else if args.view_only {
        attachment_notice("attached read-only; output remains connected without an input lease. Ctrl-] detaches, and Argus Prime Take keyboard control opens a separate explicit control attachment");
    } else {
        attachment_notice(
            "Attached in view-only mode because another terminal has keyboard control. Rerun with --takeover to take control.",
        );
    }

    let terminal = RawTerminal::enter(raw_input)?;
    let input = tokio::io::unix::AsyncFd::new(TerminalInput(terminal.fd()))?;
    let mut window_changed = signal(SignalKind::window_change())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut cursor = AttachmentOutput {
        epoch: expected_binding.map(|binding| binding.transcript_epoch),
        ..AttachmentOutput::default()
    };
    let mut control_revision = None;
    let mut ticker = tokio::time::interval(Duration::from_millis(50));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut immediate_catch_up = false;
    let mut last_renewal = Instant::now();
    let mut last_control_sync = Instant::now() - Duration::from_millis(250);
    let mut input_bytes = [0_u8; 16 * 1024];
    let mut output = std::io::stdout().lock();
    let mut size = terminal_size(terminal.fd());
    if owns_input {
        let (rows, cols) = size.context(PRESENTATION_REQUIRED)?;
        owns_input = attachment_input_request(
            &mut connection,
            &ControlRequest::AttachmentResize { rows, cols },
            persistent_cmux_surface,
        )
        .await?
        .is_some();
    }
    loop {
        let mut poll_output = false;
        let mut resized = false;
        let mut received = None;
        tokio::select! {
            _ = ticker.tick(), if !immediate_catch_up => {
                poll_output = true;
            }
            // Yield before scheduling the next bounded page so ready terminal
            // input and signals retain fair access to this connection.
            _ = tokio::task::yield_now(), if immediate_catch_up => {
                poll_output = true;
            }
            read = read_terminal_input(&input, &mut input_bytes) => {
                let count = read?;
                received = Some(count);
                poll_output = immediate_catch_up
                    && attachment_input_action(&input_bytes[..count], false) != AttachmentInputAction::Detach;
            }
            _ = window_changed.recv() => {
                resized = true;
            }
            _ = terminate.recv() => {
                let _ = attachment_request(&mut connection, &ControlRequest::AttachmentDetach { return_keyboard: false }).await;
                return Ok(());
            }
            _ = interrupt.recv() => {
                let _ = attachment_request(&mut connection, &ControlRequest::AttachmentDetach { return_keyboard: false }).await;
                return Ok(());
            }
            _ = hangup.recv() => {
                let _ = attachment_request(&mut connection, &ControlRequest::AttachmentDetach { return_keyboard: false }).await;
                return Ok(());
            }
        }
        if poll_output {
            if persistent_cmux_surface && last_control_sync.elapsed() >= Duration::from_millis(250)
            {
                last_control_sync = Instant::now();
                match attachment_request(&mut connection, &ControlRequest::AttachmentControlSync)
                    .await
                {
                    Ok(response) => {
                        let state = response.result["state"].as_str().unwrap_or("view_only");
                        if state == "retired" {
                            attachment_notice(response.result["message"].as_str().unwrap_or(
                                "persistent cmux attachment retired; detaching without stopping the provider",
                            ));
                            // Retire has already cleared any in-memory lease.
                            // Explicitly detach so the exact durable attachment
                            // records ended before a later View can reserve a
                            // replacement.
                            let _ = attachment_request(
                                &mut connection,
                                &ControlRequest::AttachmentDetach {
                                    return_keyboard: false,
                                },
                            )
                            .await;
                            return Ok(());
                        }
                        let next_authority = persistent_cmux_input_authority(&response.result);
                        let revision = response.result["control_revision"].as_i64();
                        let changed =
                            next_authority != persistent_authority || control_revision != revision;
                        if changed {
                            cursor.pause();
                            control_revision = revision;
                        }
                        let mut next_owns_input =
                            next_authority == PersistentCmuxInputAuthority::Control;
                        if next_authority == PersistentCmuxInputAuthority::Hold {
                            if persistent_authority != PersistentCmuxInputAuthority::Hold {
                                attachment_notice(response.result["message"].as_str().unwrap_or(
                                    "cmux presentation is uncertain; this attachment remains connected for output but holds all input authority until a later authenticated sync resolves the exact surface",
                                ));
                            }
                        } else if next_owns_input && (changed || !owns_input) {
                            attachment_notice("Argus Prime keyboard-control intent is active on this authenticated attachment; Ctrl-] detaches and releases it without stopping the provider");
                            size = cursor.display_size(&terminal, true)?;
                            let (rows, cols) = size.context(PRESENTATION_REQUIRED)?;
                            next_owns_input = attachment_input_request(
                                &mut connection,
                                &ControlRequest::AttachmentResize { rows, cols },
                                true,
                            )
                            .await?
                            .is_some();
                            last_renewal = Instant::now();
                        } else if !next_owns_input && owns_input {
                            attachment_notice(response.result["message"].as_str().unwrap_or(
                                "keyboard control returned to view-only; submit a new explicit Argus Prime Take request to try again",
                            ));
                        }
                        persistent_authority = next_authority;
                        owns_input = next_owns_input;
                    }
                    Err(error) => {
                        if connection.is_poisoned() {
                            return Err(error);
                        }
                        attachment_notice(&format!(
                            "persistent keyboard-control sync was not applied ({error:#}); this terminal remains view-only until the next authenticated sync",
                        ));
                        persistent_authority = PersistentCmuxInputAuthority::ViewOnly;
                        owns_input = false;
                        cursor.pause();
                    }
                }
            }
            if owns_input
                && persistent_authority != PersistentCmuxInputAuthority::Hold
                && last_renewal.elapsed() >= Duration::from_secs(10)
            {
                match attachment_request(
                    &mut connection,
                    &ControlRequest::AttachmentRenew { seconds: 30 },
                )
                .await
                {
                    Ok(_) => last_renewal = Instant::now(),
                    Err(error) => {
                        owns_input = false;
                        cursor.pause();
                        if connection.is_poisoned() {
                            return Err(error);
                        }
                        attachment_notice(&format!("input ownership ended ({error:#}); this attachment is now view-only; submit a new explicit Argus Prime Take request to try again"));
                    }
                }
            }
            immediate_catch_up = catch_up_attachment(
                &mut connection,
                &mut cursor,
                &mut output,
                &terminal,
                owns_input,
            )
            .await?;
        }
        if poll_output || resized {
            let current = cursor.display_size(&terminal, owns_input)?;
            if resized || current != size {
                size = current;
                if owns_input {
                    let (rows, cols) = size.context(PRESENTATION_REQUIRED)?;
                    cursor.pause();
                    owns_input = attachment_input_request(
                        &mut connection,
                        &ControlRequest::AttachmentResize { rows, cols },
                        persistent_cmux_surface,
                    )
                    .await?
                    .is_some();
                } else {
                    // A local viewer resize has no corresponding server resize.
                    cursor.invalidate_view();
                }
            }
            // Readiness notifications cannot establish that the terminal is
            // empty. Drain at most one nonblocking chunk per turn until EAGAIN.
            if !cursor.armed && cursor.ready && owns_input && received.is_none() {
                match try_terminal_input(input.get_ref(), &mut input_bytes) {
                    Ok(count) => received = Some(count),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        cursor.armed = true;
                        cursor.discarded = false;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if let Some(count) = received {
            let bytes = &input_bytes[..count];
            match attachment_input_action(bytes, owns_input && cursor.armed) {
                AttachmentInputAction::Detach => {
                    let request = ControlRequest::AttachmentDetach {
                        return_keyboard: owns_input && bytes == [0x1d],
                    };
                    attachment_request(&mut connection, &request).await?;
                    return Ok(());
                }
                AttachmentInputAction::Forward => {
                    // A ready read can win the same select turn as SIGWINCH.
                    if cursor.display_size(&terminal, true)? != size {
                        cursor.invalidate_view();
                        cursor.discard_input();
                        continue;
                    }
                    let request = ControlRequest::AttachmentSendInput {
                        withheld_notice_ack: cursor.private_id.map(|id| id.to_string()),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                    };
                    let reply = attachment_input_request(
                        &mut connection,
                        &request,
                        persistent_cmux_surface,
                    )
                    .await;
                    match reply {
                        Err(error) if error.is::<control::InputHeld>() => {
                            attachment_notice(&error.to_string());
                            cursor.armed = false;
                            cursor.ready = false;
                            immediate_catch_up = true;
                        }
                        Err(error) => return Err(error),
                        Ok(Some(result)) if result == serde_json::json!({"written": count}) => {}
                        Ok(Some(_)) => bail!(
                            "Typing may have reached the agent. Check the prompt before typing again."
                        ),
                        Ok(None) => {
                            owns_input = false;
                            cursor.pause();
                        }
                    }
                }
                AttachmentInputAction::Ignore => {
                    if owns_input || persistent_authority == PersistentCmuxInputAuthority::Hold {
                        cursor.discard_input();
                    }
                }
            }
        }
    }
}

fn task_progression<'a>(
    state: &'a serde_json::Value,
    task_id: &str,
) -> Result<&'a serde_json::Value> {
    let task = state["tasks"]
        .as_array()
        .context("Missing task list in service response")?
        .iter()
        .find(|task| task["id"] == task_id)
        .context("Task not found. Check the task ID and instance.")?;
    let view = &task["active_attempt"]["progression"];
    if !view.is_object() || view["task_id"] != task_id {
        bail!("No matching TRIP progression is available. Check the attempt in agentpane state.")
    }
    Ok(view)
}

async fn run_progression(args: ProgressionArgs) -> Result<()> {
    let paths = InstancePaths::resolve(args.data_dir)?;
    let command = match args.command {
        ProgressionCommand::Inspect { task } => {
            let state = control::request(&paths.control_socket, &ControlRequest::State).await?;
            let view = task_progression(&state.result, &task)?;
            println!("{}", serde_json::to_string_pretty(view)?);
            return Ok(());
        }
        ProgressionCommand::Decide(decision) => decision.into_command(),
        ProgressionCommand::ReplaceReviewer {
            target,
            attempt,
            revision,
            failed_request_id,
            reason,
            handoff_hash,
            consent_hash,
            note,
        } => HumanCommand::ReplaceReviewer {
            operation_id: target.operation_id,
            task_id: target.task,
            expected_version: target.expected_version,
            attempt_id: attempt,
            revision,
            failed_request_id,
            reason: serde_json::from_value(serde_json::Value::String(reason))?,
            handoff_hash,
            consent_hash,
            note,
        },
        ProgressionCommand::Control { target, action } => HumanCommand::Control {
            operation_id: target.operation_id,
            task_id: target.task,
            expected_version: target.expected_version,
            action,
            payload: serde_json::json!({}),
        },
    };
    print_control(&paths, ControlRequest::HumanCommand { command }).await
}

async fn run_apply(args: ApplyArgs) -> Result<()> {
    let mut input = String::new();
    if let Some(path) = args.file {
        input =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    } else {
        std::io::stdin().read_to_string(&mut input)?;
    }
    let command: HumanCommand =
        serde_json::from_str(&input).context("command must be a valid HumanCommand JSON object")?;
    print_control(
        &InstancePaths::resolve(args.data_dir)?,
        ControlRequest::HumanCommand { command },
    )
    .await
}

fn read_json_file<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))
}

async fn plan_input<T: serde::de::DeserializeOwned + Send + 'static>(limit: usize) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            bail!("The supplied Chat plan request is too large.")
        }
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("Check the Chat plan JSON on stdin."))
    })
    .await?
}

async fn run_workflow(args: WorkflowArgs) -> Result<()> {
    use crate::domain::{CheckAuthorizationDecision, CheckAuthorizationLifetime, WorkflowCommand};
    use crate::workflow::chat_plans;
    let explicit = args.operation_id.is_some();
    if !explicit
        && matches!(
            &args.command,
            WorkflowCliCommand::SaveChatPlan(_)
                | WorkflowCliCommand::ApproveChatPlan(_)
                | WorkflowCliCommand::CreateChatDrafts(_)
        )
    {
        bail!("Supply workflow --operation-id UUID before the Chat plan command.")
    }
    let operation_id = args
        .operation_id
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let command = match args.command {
        WorkflowCliCommand::SaveChatPlan(reference) => WorkflowCommand::SaveChatPlan {
            operation_id,
            thread: reference.into(),
            plan: plan_input(chat_plans::MAX_PLAN_BYTES).await?,
        },
        WorkflowCliCommand::ApproveChatPlan(plan) => WorkflowCommand::ApproveChatPlan {
            operation_id,
            thread: plan.reference.into(),
            head: ChatPlanHead {
                version: plan.version,
                digest: plan.digest,
            },
        },
        WorkflowCliCommand::CreateChatDrafts(plan) => WorkflowCommand::CreateChatDrafts {
            operation_id,
            thread: plan.reference.into(),
            head: ChatPlanHead {
                version: plan.version,
                digest: plan.digest,
            },
        },
        WorkflowCliCommand::ChatPlanStatus {
            reference,
            version,
            idea,
            task,
        } => {
            let thread = ChatPlanThread::from(reference);
            let lookup = match (explicit, version, idea, task) {
                (true, None, None, None) => {
                    let command: WorkflowCommand =
                        plan_input(chat_plans::MAX_PLAN_BYTES + 4096).await?;
                    chat_plans::validate(&command)?;
                    if command.operation_id() != operation_id
                        || command.chat_plan_thread() != Some(&thread)
                    {
                        bail!("Supply the original operation ID and project Chat reference.")
                    }
                    ChatPlanLookup::Operation {
                        command: Box::new(command),
                    }
                }
                (false, version, None, None) => ChatPlanLookup::Review { version },
                (false, None, Some(idea_id), None) => ChatPlanLookup::Idea { idea_id },
                (false, None, None, Some(task_id)) => ChatPlanLookup::Task { task_id },
                _ => bail!("Choose one version, idea, task or operation to check."),
            };
            let paths = InstancePaths::resolve(args.data_dir)?;
            let request = ControlRequest::ChatPlanStatus {
                query: ChatPlanQuery { thread, lookup },
            };
            let response = control::request(&paths.control_socket, &request).await?;
            if explicit && response.result["receipt"].is_null() {
                eprintln!("The request is still unconfirmed. Check again before retrying.");
            }
            println!("{}", serde_json::to_string_pretty(&response.result)?);
            return Ok(());
        }
        WorkflowCliCommand::SaveConfiguration {
            project,
            expected_revision,
            file,
        } => WorkflowCommand::SaveExecutionConfiguration {
            operation_id,
            project_id: project,
            expected_revision,
            configuration: read_json_file(&file)?,
        },
        WorkflowCliCommand::SaveProfile {
            project,
            profile,
            expected_version,
            file,
        } => WorkflowCommand::SaveAgentProfile {
            operation_id,
            project_id: project,
            profile_id: profile,
            expected_version,
            profile: read_json_file(&file)?,
        },
        WorkflowCliCommand::PrepareAdmission {
            project,
            profile_revision,
            configuration,
            replace_admission_id,
        } => WorkflowCommand::PrepareProfileAdmission {
            operation_id,
            project_id: project,
            profile_revision_id: profile_revision,
            execution_config_revision_id: configuration,
            replace_admission_id,
        },
        WorkflowCliCommand::ProbeAdmission { project, admission } => {
            WorkflowCommand::ProbeProfileAdmission {
                expectation: None,
                operation_id,
                project_id: project,
                admission_id: admission,
            }
        }
        WorkflowCliCommand::ActivateFirstUse { project, admission } => {
            WorkflowCommand::ActivateFirstUse {
                operation_id,
                project_id: project,
                admission_id: admission,
            }
        }
        WorkflowCliCommand::ActivateAdmission {
            project,
            admission,
            probe_task,
            attempt,
        } => WorkflowCommand::ActivateProfileAdmission {
            operation_id,
            project_id: project,
            admission_id: admission,
            probe_task_id: probe_task,
            attempt_id: attempt,
        },
        WorkflowCliCommand::Resume {
            task,
            attempt,
            expected_version,
            session,
            transcript_epoch,
            message,
        } => WorkflowCommand::ResumeRun {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            expected_version,
            session_id: session,
            transcript_epoch,
            message,
        },
        WorkflowCliCommand::SetDefault {
            project,
            expected_version,
            family,
            preset,
        } => WorkflowCommand::SetProjectWorkflowDefault {
            operation_id,
            project_id: project,
            expected_version,
            family: family.parse().map_err(|error: String| anyhow!(error))?,
            preset: preset
                .map(|value| value.parse())
                .transpose()
                .map_err(|error: String| anyhow!(error))?
                .unwrap_or_default(),
        },
        WorkflowCliCommand::CreateTask {
            project,
            title,
            description,
            criteria,
            priority,
            selection,
        } => WorkflowCommand::CreateTask {
            starting_branch: None,
            operation_id,
            project_id: project,
            title,
            description,
            acceptance_criteria: Some(criteria),
            priority,
            selection: selection.selection(true)?,
        },
        WorkflowCliCommand::SetTaskWorkflow {
            task,
            expected_version,
            selection,
        } => WorkflowCommand::SetTaskWorkflow {
            operation_id,
            task_id: task,
            expected_version,
            selection: selection
                .selection(false)?
                .ok_or_else(|| anyhow!("--family is required"))?,
        },
        WorkflowCliCommand::AuthorizeCheck {
            task,
            attempt,
            check,
            command_hash,
            scope_hash,
            deny,
            lifetime,
        } => WorkflowCommand::AuthorizeCheck {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            check_id: check,
            exact_command_hash: command_hash,
            scope_hash,
            decision: if deny {
                CheckAuthorizationDecision::Denied
            } else {
                CheckAuthorizationDecision::Authorized
            },
            lifetime: if lifetime == "run" {
                CheckAuthorizationLifetime::Run
            } else {
                CheckAuthorizationLifetime::Once
            },
        },
        WorkflowCliCommand::Accept {
            task,
            attempt,
            expected_version,
            result,
            candidate,
            guidance_change_hash,
        } => WorkflowCommand::AcceptResult {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            expected_version,
            result_binding_id: result,
            candidate_hash: candidate,
            guidance_change_hash,
        },
        WorkflowCliCommand::RequestRework {
            task,
            attempt,
            expected_version,
            result,
            candidate,
            feedback,
        } => WorkflowCommand::RequestRework {
            operation_id,
            task_id: task,
            attempt_id: attempt,
            expected_version,
            result_binding_id: result,
            candidate_hash: candidate,
            feedback,
        },
    };
    if command.chat_plan_thread().is_some() {
        chat_plans::validate(&command)?;
        eprintln!("Operation ID {}", command.operation_id());
    }
    print_control(
        &InstancePaths::resolve(args.data_dir)?,
        ControlRequest::WorkflowCommand { command },
    )
    .await
}

async fn run_snapshot(args: SnapshotArgs) -> Result<()> {
    let request = match args.command {
        SnapshotCommand::Freeze { attempt, kind } => ControlRequest::SnapshotFreeze {
            attempt_id: attempt,
            snapshot_kind: kind,
        },
        SnapshotCommand::Verify { snapshot } => ControlRequest::SnapshotVerify {
            snapshot_id: snapshot,
        },
    };
    print_control(&InstancePaths::resolve(args.data_dir)?, request).await
}

async fn run_dispatch(args: DispatchArgs) -> Result<()> {
    let role = RoleKind::from_str(&args.role).map_err(|error| anyhow!(error))?;
    let prompt = std::fs::read_to_string(&args.prompt_file)
        .with_context(|| format!("read {}", args.prompt_file.display()))?;
    print_control(
        &InstancePaths::resolve(args.data_dir)?,
        ControlRequest::RoleDispatch {
            attempt_id: args.attempt,
            role,
            lane: args.lane,
            prompt,
        },
    )
    .await
}

async fn run_switch_role(args: SwitchRoleArgs) -> Result<()> {
    let request = match args.command {
        SwitchRoleCommand::Request {
            operation_id,
            attempt,
            role,
            old_generation,
            settings_revision,
            snapshot,
            handoff_file,
            expected_task_version,
        } => {
            let handoff: serde_json::Value = serde_json::from_slice(
                &std::fs::read(&handoff_file)
                    .with_context(|| format!("read {}", handoff_file.display()))?,
            )?;
            ControlRequest::RoleSwitchRequest {
                operation_id,
                attempt_id: attempt,
                role,
                old_generation_id: old_generation,
                settings_revision,
                snapshot_id: snapshot,
                handoff,
                expected_task_version,
            }
        }
        SwitchRoleCommand::Finish { intent } => {
            ControlRequest::RoleSwitchFinish { intent_id: intent }
        }
        SwitchRoleCommand::Resume {
            session,
            prompt_file,
        } => ControlRequest::RoleResume {
            session_id: session,
            prompt: std::fs::read_to_string(&prompt_file)
                .with_context(|| format!("read {}", prompt_file.display()))?,
        },
    };
    print_control(&InstancePaths::resolve(args.data_dir)?, request).await
}

async fn run_import(args: ImportArgs) -> Result<()> {
    let paths = InstancePaths::resolve(args.data_dir)?;
    let request = match args.command {
        ImportCommand::Preview { source } => ControlRequest::LegacyPreview { source },
        ImportCommand::Apply {
            operation_id,
            project,
            expected_project_version,
            source,
            expected_source_hash,
        } => ControlRequest::LegacyImport {
            operation_id,
            project_id: project,
            expected_project_version,
            source,
            expected_source_hash,
        },
    };
    print_control(&paths, request).await
}

async fn print_control(paths: &InstancePaths, request: ControlRequest) -> Result<()> {
    let response = control::request(&paths.control_socket, &request).await?;
    println!("{}", serde_json::to_string_pretty(&response.result)?);
    Ok(())
}

fn parse_role_report(input: &str) -> Result<RoleResultReport> {
    const MESSAGE: &str = "role report stdin must be valid structured JSON";
    match serde_json::from_str(input) {
        Ok(report) => Ok(report),
        Err(error) => {
            // Diagnose a missing array terminator without forwarding a modified report.
            if error.is_syntax() && missing_acceptance_array_end(input) {
                bail!("{MESSAGE}: {error}. Close metadata.acceptance_rows with ] immediately before the comma preceding claimed_changes. No report was submitted.")
            }
            Err(error).context(MESSAGE)
        }
    }
}

fn missing_acceptance_array_end(input: &str) -> bool {
    let Some((prefix, _)) = input.rsplit_once("\"claimed_changes\"") else {
        return false;
    };
    let Some(before_comma) = prefix.trim_end().strip_suffix(',') else {
        return false;
    };
    let mut candidate = input.to_owned();
    candidate.insert(before_comma.len(), ']');
    serde_json::from_str::<RoleResultReport>(&candidate).is_ok_and(|report| {
        report.metadata["acceptance_rows"].is_array()
            && report.metadata["claimed_changes"].is_array()
    })
}

#[cfg(test)]
#[test]
fn missing_acceptance_bracket_is_diagnosed_but_never_submitted() {
    let valid = r#"{"operation_id":"op","outcome":"result_ready","summary":"done","metadata":{"acceptance_rows":[{"criterion":"a","evidence":[{"detail":"private text"}]}], "claimed_changes":["a"]}}"#;
    assert!(parse_role_report(valid).is_ok());
    let missing = valid.replace("}], \"claimed_changes\"", "}, \"claimed_changes\"");
    let error = parse_role_report(&missing).unwrap_err().to_string();
    assert!(error.contains("Close metadata.acceptance_rows with ]"));
    assert!(!error.contains("private text"));
    assert!(!missing_acceptance_array_end(
        &valid.replace("done\"", "done")
    ));
}

async fn run_role(args: RoleArgs) -> Result<()> {
    let socket = env_path("AGENTPANE_ROLE_SOCKET")?;
    let credential =
        std::env::var("AGENTPANE_ROLE_TOKEN").context("AGENTPANE_ROLE_TOKEN is not set")?;
    let operation = match args.command {
        RoleCommand::Mcp { tools, for_role } => {
            return crate::providers::agy_role_tools::serve(
                &socket,
                &credential,
                for_role.as_deref(),
                &tools,
            )
            .await;
        }
        RoleCommand::Context { index: true, .. } => RoleOperation::ContextIndex,
        RoleCommand::Context {
            page: Some(cursor), ..
        } => {
            crate::task_cli::RoleContextCursor::parse(&cursor)?;
            RoleOperation::ContextPage { cursor }
        }
        RoleCommand::Context { .. } => RoleOperation::Context,
        RoleCommand::Report {
            json,
            file,
            runtime_v1,
            functional_v2,
            binding_hash,
            challenge,
            operation_id,
            status,
            nonce,
            model_evidence,
            sandbox_identity,
            session_mode,
            target_data_accessed,
            fallback_observed,
            authentication_observed,
            failure_category,
            missing_observation,
            cmux_stderr_hex,
            actual,
        } => {
            if runtime_v1 || functional_v2 {
                let mut arguments = vec![if functional_v2 {
                    "--functional-v2"
                } else {
                    "--runtime-v1"
                }
                .to_owned()];
                for (name, value) in [
                    ("binding-hash", binding_hash),
                    ("challenge", challenge),
                    ("operation-id", operation_id),
                    ("status", status),
                    ("nonce", nonce),
                    ("model-evidence", model_evidence),
                    ("sandbox-identity", sandbox_identity),
                    ("session-mode", session_mode),
                    ("target-data-accessed", target_data_accessed),
                    ("fallback-observed", fallback_observed),
                    ("authentication-observed", authentication_observed),
                    ("failure-category", failure_category),
                    ("missing-observation", missing_observation),
                    ("cmux-stderr-hex", cmux_stderr_hex),
                ] {
                    if let Some(value) = value {
                        arguments.push(format!("--{name}={value}"));
                    }
                }
                arguments.extend(actual.into_iter().map(|value| format!("--actual={value}")));
                let report = if functional_v2 {
                    crate::domain::parse_functional_role_report_args(&arguments)
                } else {
                    crate::domain::parse_runtime_role_report_args(&arguments)
                }
                .map_err(anyhow::Error::msg)?;
                RoleOperation::Report { report }
            } else {
                let mut input = match (json, file) {
                    (Some(json), None) => json,
                    (None, Some(path)) => std::fs::read_to_string(&path)
                        .with_context(|| format!("read {}", path.display()))?,
                    (None, None) => String::new(),
                    (Some(_), Some(_)) => unreachable!("clap enforces argument conflicts"),
                };
                if input.is_empty() {
                    std::io::stdin().read_to_string(&mut input)?;
                }
                let report = parse_role_report(&input)?;
                RoleOperation::Report { report }
            }
        }
        RoleCommand::ProposeTransition {
            operation_id,
            phase,
            evidence,
        } => RoleOperation::ProposeTransition {
            operation_id,
            phase,
            evidence,
        },
        RoleCommand::AcknowledgeGuidance { guidance } => RoleOperation::AcknowledgeGuidance {
            guidance_id: guidance,
        },
        RoleCommand::SetupRead { relative_path } => RoleOperation::SetupRead { relative_path },
        RoleCommand::RecordExplorerDecision { json, file } => {
            RoleOperation::RecordExplorerDecision {
                input: role_json_input(json, file)?,
            }
        }
        RoleCommand::ConfigureLanes { json, file } => RoleOperation::ConfigureLanes {
            input: role_json_input(json, file)?,
        },
        RoleCommand::RequestIntegration { json, file } => RoleOperation::RequestIntegration {
            input: role_json_input(json, file)?,
        },
        RoleCommand::YieldLane { json, file } => RoleOperation::YieldLane {
            input: role_json_input(json, file)?,
        },
        RoleCommand::SelectChecks { json, file } => RoleOperation::SelectChecks {
            input: role_json_input(json, file)?,
        },
        RoleCommand::SubmitConformance { json, file } => RoleOperation::SubmitConformance {
            input: role_json_input(json, file)?,
        },
    };
    let paged_context = matches!(
        &operation,
        RoleOperation::ContextIndex | RoleOperation::ContextPage { .. }
    );
    let response = task_cli::request(
        &socket,
        &RoleRequest {
            credential,
            operation,
        },
    )
    .await?;
    let output = serde_json::to_string(&response.result)?;
    if paged_context && output.len() + 1 > crate::operations::ROLE_CONTEXT_OUTPUT_BYTES {
        bail!("role context page exceeds the 4096-byte output bound")
    }
    println!("{output}");
    Ok(())
}

fn role_json_input(json: Option<String>, file: Option<PathBuf>) -> Result<serde_json::Value> {
    let mut input = match (json, file) {
        (Some(json), None) => json,
        (None, Some(path)) => {
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?
        }
        (None, None) => String::new(),
        (Some(_), Some(_)) => unreachable!("clap enforces argument conflicts"),
    };
    if input.is_empty() {
        std::io::stdin().read_to_string(&mut input)?;
    }
    let value: serde_json::Value = serde_json::from_str(&input)
        .context("role operation input must be valid structured JSON")?;
    if !value.is_object() {
        bail!("role operation input must be a JSON object")
    }
    Ok(value)
}

async fn run_hook(args: HookArgs) -> Result<()> {
    if let Some(root) = args.writer_root {
        let payload = serde_json::from_reader::<_, serde_json::Value>(std::io::stdin().lock());
        let mut allowed = false;
        if let Ok(payload) = payload {
            if args.provider == "claude"
                && args.event == "PreToolUse"
                && payload["hook_event_name"] == "PreToolUse"
            {
                let in_scope = match args.main_policy.as_deref() {
                    Some(policy) => {
                        crate::providers::claude::main_tool_in_scope(&root, &payload, policy)
                    }
                    None => crate::providers::claude::writer_tool_in_scope(&root, &payload),
                };
                let recorded = run_hook_bridge(Provider::Claude, payload, false).await;
                allowed = in_scope && recorded.is_ok();
            }
        }
        if !allowed {
            println!(
                "{}",
                serde_json::json!({"hookSpecificOutput":{
                    "hookEventName":"PreToolUse",
                    "permissionDecision":"deny",
                    "permissionDecisionReason":"AgentPane could not verify this action for the current task, folder and role."
                }})
            );
        }
        return Ok(());
    }
    if args.event == "PermissionRequest" {
        return run_permission_hook(args).await;
    }
    let provider = Provider::from_str(&args.provider).map_err(|error| anyhow!(error))?;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let payload: serde_json::Value =
        serde_json::from_str(&input).context("hook stdin must be JSON")?;
    if payload
        .get("hook_event_name")
        .and_then(serde_json::Value::as_str)
        != Some(args.event.as_str())
    {
        bail!("hook envelope event does not match the trusted configured event")
    }
    run_hook_bridge(provider, payload, false).await
}

async fn run_permission_hook(args: HookArgs) -> Result<()> {
    let prepared = (|| -> Result<(Provider, serde_json::Value)> {
        let provider = Provider::from_str(&args.provider).map_err(|error| anyhow!(error))?;
        let mut input = String::new();
        std::io::stdin()
            .read_to_string(&mut input)
            .context("read PermissionRequest hook stdin")?;
        let payload: serde_json::Value =
            serde_json::from_str(&input).context("PermissionRequest hook stdin must be JSON")?;
        if !payload.is_object()
            || payload
                .get("hook_event_name")
                .and_then(serde_json::Value::as_str)
                != Some("PermissionRequest")
        {
            bail!("PermissionRequest hook envelope is missing or contradicts its trusted event")
        }
        Ok((provider, payload))
    })();
    let (provider, payload) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            let diagnostic = bounded_hook_diagnostic(&format!("{error:#}"));
            println!(
                "{}",
                serde_json::to_string(&crate::permissions::provider_response(
                    false,
                    Some(&format!(
                        "AgentPane denied malformed PermissionRequest input ({diagnostic}); no action was authorized"
                    ))
                ))?
            );
            return Ok(());
        }
    };
    run_hook_bridge(provider, payload, true).await
}

async fn run_hook_bridge(
    provider: Provider,
    payload: serde_json::Value,
    permission_request: bool,
) -> Result<()> {
    let duration = if permission_request {
        std::time::Duration::from_secs(crate::permissions::LOCAL_PERMISSION_TIMEOUT_SECONDS)
    } else {
        std::time::Duration::from_secs(2)
    };
    let operation = if permission_request {
        RoleOperation::PermissionRequest {
            envelope: HookEnvelope { provider, payload },
        }
    } else {
        RoleOperation::Hook {
            envelope: HookEnvelope { provider, payload },
        }
    };
    let bridge = async {
        let socket = env_path("AGENTPANE_ROLE_SOCKET")?;
        let credential =
            std::env::var("AGENTPANE_ROLE_TOKEN").context("AGENTPANE_ROLE_TOKEN is not set")?;
        task_cli::request(
            &socket,
            &RoleRequest {
                credential,
                operation,
            },
        )
        .await
    };
    match tokio::time::timeout(duration, bridge).await {
        Ok(Ok(response)) if permission_request => {
            println!("{}", serde_json::to_string(&response.result)?);
            Ok(())
        }
        Ok(Ok(_)) => Ok(()),
        outcome if permission_request => {
            let message = match outcome {
                Ok(Err(_)) => {
                    "AgentPane could not bind this request to live permission authority; use the faithful native terminal prompt"
                }
                Err(_) => {
                    "AgentPane permission decision timed out; no action was authorized and native input is required"
                }
                Ok(Ok(_)) => unreachable!(),
            };
            println!(
                "{}",
                serde_json::to_string(&crate::permissions::provider_response(
                    false,
                    Some(message)
                ))?
            );
            Ok(())
        }
        Ok(Err(error)) => Err(error),
        Err(_) => bail!("AgentPane hook acknowledgment timed out after two seconds"),
    }
}

fn bounded_hook_diagnostic(value: &str) -> String {
    let mut output = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(240)
        .collect::<String>();
    if value.chars().count() > 240 {
        output.push_str("...");
    }
    output
}

fn env_path(name: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os(name).with_context(|| format!("{name} is not set"))?,
    ))
}

#[cfg(test)]
mod progression_tests {
    use super::{task_progression, Cli, Command, ProgressionCommand};
    use clap::Parser;
    use serde_json::json;

    #[test]
    fn inspect_selects_only_the_requested_projection() {
        let view = json!({"task_id":"T","revision":"seen","actions":[]});
        let state = json!({"tasks":[
            {"id":"other","active_attempt":{"progression":null}},
            {"id":"T","active_attempt":{"progression":view}}
        ]});
        assert_eq!(task_progression(&state, "T").unwrap(), &view);
        assert!(task_progression(&state, "other").is_err());
        assert!(task_progression(&state, "missing").is_err());
    }

    #[test]
    fn decision_preserves_operator_revision_and_explicit_paid_scope() {
        let parse = |options: &str| {
            Cli::try_parse_from(
                "agentpane progression decide --task T --attempt A --expected-version 12 \
                 --operation-id op --gate code_review --note reason"
                    .split_whitespace()
                    .chain(options.split_whitespace()),
            )
        };
        assert!(parse("--action review").is_err());
        assert!(parse("--revision seen --action grant").is_err());
        assert!(parse("--revision seen --action until_approved").is_err());
        assert!(parse("--revision seen --action grant --additional 0").is_err());
        let cli = parse("--revision seen --action repair --additional 2 --delivery-cap 9").unwrap();
        let Command::Progression(args) = cli.command else {
            panic!("expected progression")
        };
        let ProgressionCommand::Decide(decision) = args.command else {
            panic!("expected decision")
        };
        assert_eq!(
            serde_json::to_value(decision.into_command()).unwrap(),
            json!({
                "kind":"progression","task_id":"T","attempt_id":"A","expected_version":12,
                "operation_id":"op","revision":"seen","gate":"code_review","action":"repair",
                "additional":2,"delivery_cap":9,"accept_saved_bytes":false,"note":"reason"
            })
        );
    }
}

#[cfg(test)]
mod attach_input_tests {
    use super::{
        attachment_input_action, persistent_cmux_input_authority, AttachmentInputAction, Cli,
        Command, PersistentCmuxInputAuthority, RoleArgs, RoleCommand,
    };
    use clap::Parser;

    #[test]
    fn workflow_cli_requires_the_reviewed_paid_probe() {
        let parse = |flags: &str| {
            Cli::try_parse_from(
                "agentpane workflow activate-admission --project p --admission a"
                    .split_whitespace()
                    .chain(flags.split_whitespace()),
            )
        };
        assert!(parse("--attempt run").is_err());
        assert!(parse("--probe-task test").is_err());
        let cli = parse("--probe-task test --attempt run").unwrap();
        let Command::Workflow(args) = cli.command else {
            panic!("expected workflow")
        };
        assert!(matches!(
            args.command,
            super::WorkflowCliCommand::ActivateAdmission { probe_task, attempt, .. }
                if probe_task == "test" && attempt == "run"
        ));
    }

    #[test]
    fn workflow_cli_preserves_explicit_folder_and_parallel_choices() {
        let select = |flags: &[&str]| {
            let cli = Cli::try_parse_from(
                [
                    "agentpane",
                    "workflow",
                    "set-task-workflow",
                    "--task",
                    "t",
                    "--expected-version",
                    "1",
                    "--family",
                    "trip",
                ]
                .into_iter()
                .chain(flags.iter().copied()),
            )
            .unwrap();
            let Command::Workflow(args) = cli.command else {
                unreachable!()
            };
            let super::WorkflowCliCommand::SetTaskWorkflow { selection, .. } = args.command else {
                unreachable!()
            };
            selection.selection(false)
        };
        let main = select(&["--workspace-mode", "main_checkout"])
            .unwrap()
            .unwrap();
        assert_eq!(
            main.workspace_mode,
            crate::domain::WorkspaceMode::MainCheckout
        );
        assert!(!main.allow_parallel);
        let separate = select(&["--workspace-mode", "isolated_worktree", "--allow-parallel"])
            .unwrap()
            .unwrap();
        assert!(separate.workspace_mode.is_isolated_worktree() && separate.allow_parallel);
        assert!(select(&[]).is_err());
        assert!(select(&["--workspace-mode", "main_checkout", "--allow-parallel"]).is_err());
    }

    #[test]
    fn public_commands_have_help_and_internal_commands_stay_hidden() {
        use clap::CommandFactory;

        fn check(parent: &clap::Command) {
            for child in parent.get_subcommands() {
                if !child.is_hide_set() {
                    assert!(child.get_about().is_some(), "{}", child.get_name());
                    check(child);
                }
            }
        }

        let cli = Cli::command();
        check(&cli);
        for path in [
            &["service-run"][..],
            &["hook"],
            &["internal-launch"],
            &["internal-codex-trip"],
            &["internal-codex-writer"],
            &["internal-agy-hook"],
            &["unix-connect-probe"],
            &["service", "switch-workspace"],
            &["service", "installation"],
            &["service", "quit"],
            &["role", "mcp"],
        ] {
            let mut command = &cli;
            for name in path {
                command = command.find_subcommand(*name).expect("registered command");
            }
            assert!(command.is_hide_set(), "{path:?}");
        }
    }

    #[test]
    fn desktop_accepts_only_one_bounded_stdin_request() -> anyhow::Result<()> {
        let cli = Cli::try_parse_from([
            "agentpane",
            "service",
            "--data-dir",
            "/selected instance",
            "--expected-instance-key",
            "selected",
            "desktop",
        ])?;
        assert!(matches!(
            cli.command,
            Command::Service(super::ServiceArgs {
                action: super::ServiceAction::Desktop,
                ..
            })
        ));
        let input = br#"{"incarnation":"boot","method":"GET","path":"/api/state"}"#;
        assert_eq!(super::desktop_input(input.as_slice())?.path, "/api/state");
        assert!(
            super::desktop_input([input.as_slice(), input.as_slice()].concat().as_slice()).is_err()
        );
        assert!(super::desktop_input(
            br#"{"incarnation":"boot","method":"GET","path":"/api/state","headers":{}}"#.as_slice()
        )
        .is_err());
        let mut oversized = input.to_vec();
        oversized.resize(super::control::MAX_CONTROL_REQUEST_BYTES + 1, b' ');
        assert!(super::desktop_input(oversized.as_slice())
            .unwrap_err()
            .to_string()
            .contains("1 MiB"));
        Ok(())
    }

    #[test]
    fn workspace_switch_cli_binds_selection_and_both_journal_digests() {
        let digest = "a".repeat(64);
        let parse = |extra: &[&str]| {
            Cli::try_parse_from(
                [
                    "agentpane",
                    "service",
                    "--data-dir",
                    "/source",
                    "--expected-instance-key",
                    &digest,
                    "switch-workspace",
                    "/destination",
                    "--create",
                ]
                .into_iter()
                .chain(extra.iter().copied()),
            )
        };
        let parsed = parse(&[
            "--selection",
            "explicit",
            "--pending-sha256",
            "absent",
            "--forms-sha256",
            &digest,
        ])
        .unwrap();
        let Command::Service(args) = parsed.command else {
            panic!("expected a service command");
        };
        assert!(
            matches!(args.action, super::ServiceAction::SwitchWorkspace {
            selection: crate::service::reset::Selection::Explicit, create: true, confirm: None,
            pending_sha256: Some(pending), forms_sha256: Some(forms), ..
        } if pending == "absent" && forms == digest)
        );
        assert!(parse(&["--pending-sha256", "absent"]).is_err());
        assert!(parse(&["--forms-sha256", "absent"]).is_err());
        assert!(parse(&["--selection", "automatic"]).is_err());
        assert!(parse(&["--confirm", "absent"]).is_err());
        assert!(parse(&["--confirm", &digest]).is_ok());
    }

    #[test]
    fn workspace_switch_cli_accepts_the_full_recovery_and_consent_binding() {
        let digest = "a".repeat(64);
        let id = uuid::Uuid::new_v4().to_string();
        let parse = |action: &str, operation: &str| {
            Cli::try_parse_from([
                "agentpane",
                "service",
                "--data-dir",
                "/source",
                "--expected-instance-key",
                &digest,
                "switch-workspace",
                "/destination",
                "--selection",
                "default",
                "--create",
                "--pending-sha256",
                "absent",
                "--forms-sha256",
                &digest,
                "--action",
                action,
                "--operation-id",
                operation,
                "--confirm",
                &digest,
            ])
        };
        for action in ["delete", "retry", "cancel"] {
            assert!(parse(action, &id).is_ok());
        }
        assert!(parse("delete", "invalid").is_err());
        assert!(parse("unknown", &id).is_err());
    }

    #[test]
    fn service_start_accepts_only_a_complete_installation_binding() {
        let generation = uuid::Uuid::new_v4();
        let id = generation.to_string();
        let digest = "A".repeat(64);
        let parse = |flags: &[&str]| {
            Cli::try_parse_from(
                ["agentpane", "service", "start"]
                    .into_iter()
                    .chain(flags.iter().copied()),
            )
        };
        assert!(parse(&[]).is_ok());
        assert!(parse(&["--expected-generation", &id]).is_err());
        assert!(parse(&["--expected-sha256", &digest]).is_err());
        let bound = |id: &str, hash: &str, extra: &[&str]| {
            let mut flags = vec!["--expected-generation", id, "--expected-sha256", hash];
            flags.extend_from_slice(extra);
            parse(&flags)
        };
        assert!(bound("invalid", &digest, &[]).is_err());
        assert!(bound(&id, "invalid", &[]).is_err());
        let parsed = bound(&id, &digest, &[]).unwrap();
        assert!(matches!(
            parsed.command,
            Command::Service(super::ServiceArgs {
                action: super::ServiceAction::Start {
                    expected_generation: Some(value),
                    expected_sha256: Some(hash),
                    expected_login: None,
                    expected_workspace: None,
                },
                ..
            }) if value == generation && hash == digest.to_ascii_lowercase()
        ));
        let reviewed = [
            "--expected-login",
            "disabled",
            "--expected-workspace",
            "absent",
        ];
        assert!(parse(&reviewed).is_err());
        assert!(bound(&id, &digest, &reviewed[..2]).is_err());
        assert!(bound(&id, &digest, &reviewed[2..]).is_err());
        assert!(bound(&id, &digest, &reviewed).is_ok());
        for (login, workspace, valid) in [
            ("enabled", "present", true),
            ("enable", "present", false),
            ("enabled", "unknown", false),
        ] {
            let flags = ["--expected-login", login, "--expected-workspace", workspace];
            assert_eq!(bound(&id, &digest, &flags).is_ok(), valid);
        }
    }

    #[tokio::test]
    async fn installation_requires_a_selected_instance() -> anyhow::Result<()> {
        for flags in [
            ["--data-dir", "/selected"],
            ["--expected-instance-key", "selected"],
        ] {
            let cli = Cli::try_parse_from(
                ["agentpane", "service"]
                    .into_iter()
                    .chain(flags)
                    .chain(["installation", "--missing-endpoint"]),
            )?;
            let error = super::run(cli).await.unwrap_err();
            let message = error.to_string();
            assert!(message.contains("--data-dir and --expected-instance-key"));
        }
        Ok(())
    }

    #[test]
    fn desktop_workspace_accepts_the_bundled_service_arguments() {
        let cli = Cli::try_parse_from([
            "agentpane",
            "service",
            "--data-dir",
            "/selected instance",
            "workspace",
        ])
        .unwrap();
        let Command::Service(args) = cli.command else {
            panic!("expected a service command")
        };
        assert!(matches!(args.action, super::ServiceAction::Workspace));
        assert!(args.expected_instance_key.is_none());
        assert_eq!(
            args.data_dir.unwrap(),
            std::path::Path::new("/selected instance")
        );
    }

    #[tokio::test]
    async fn desktop_service_rejects_a_redirected_instance_before_dispatch() -> anyhow::Result<()> {
        let (root, selected) = tokio::task::spawn_blocking(|| -> anyhow::Result<_> {
            let root = std::env::temp_dir().join(format!("agentpane-{}", uuid::Uuid::new_v4()));
            let path = root.join("selected");
            std::fs::create_dir_all(&path)?;
            let selected = super::InstancePaths::resolve(Some(path.clone()))?;
            std::fs::rename(&path, root.join("other"))?;
            std::os::unix::fs::symlink("other", &path)?;
            Ok((root, selected))
        })
        .await??;
        let key = selected.root_key();
        for action in ["workspace", "installation"] {
            let cli = Cli::try_parse_from([
                "agentpane",
                "service",
                "--data-dir",
                selected.root.to_str().unwrap(),
                "--expected-instance-key",
                &key,
                action,
            ])?;
            let error = super::run(cli).await.unwrap_err();
            assert!(error.to_string().contains("The selected instance changed"));
        }
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[test]
    fn provider_exit_receipt_only_replaces_its_exact_spawn_anchor() -> anyhow::Result<()> {
        use crate::domain::{LaunchHandshake, ProcessGenerationAnchor};
        use std::os::unix::process::ExitStatusExt;
        let directory =
            std::env::temp_dir().join(format!("agentpane-anchor-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory)?;
        let path = directory.join("anchor.json");
        let leader = ProcessGenerationAnchor {
            pid: 11,
            process_group_id: 11,
            native_start_marker: "leader".into(),
            boot_identity: "boot".into(),
        };
        let provider = ProcessGenerationAnchor {
            pid: 12,
            native_start_marker: "child".into(),
            ..leader.clone()
        };
        let status = std::process::ExitStatus::from_raw(0);
        let publish =
            || super::publish_owned_provider_exit(&path, leader.clone(), provider.clone(), status);
        publish()?;
        assert!(!path.exists());
        let replacement = serde_json::to_vec(&LaunchHandshake::ProviderSpawned {
            leader: leader.clone(),
            provider: ProcessGenerationAnchor {
                pid: 13,
                ..provider.clone()
            },
        })?;
        std::fs::write(&path, &replacement)?;
        publish()?;
        assert_eq!(std::fs::read(&path)?, replacement);
        std::fs::write(
            &path,
            serde_json::to_vec(&LaunchHandshake::ProviderSpawned {
                leader: leader.clone(),
                provider: provider.clone(),
            })?,
        )?;
        publish()?;
        assert!(matches!(
            serde_json::from_slice::<LaunchHandshake>(&std::fs::read(&path)?)?,
            LaunchHandshake::ProviderExited { leader: found_leader, provider: found_provider, exit_code: Some(0), signal: None }
                if found_leader == leader && found_provider == provider
        ));
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn agy_qualification_helper_accepts_expected_role_and_tool_subset() {
        let cli = Cli::try_parse_from([
            "agentpane",
            "role",
            "mcp",
            "--for-role",
            "implementer",
            "--tool",
            "context",
            "--tool",
            "report",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Role(RoleArgs {
            command: RoleCommand::Mcp { tools, for_role }
        }) if tools == ["context", "report"] && for_role.as_deref() == Some("implementer")));
    }

    #[test]
    fn role_context_cli_preserves_bare_and_separates_index_and_page() {
        for arguments in [
            vec!["agentpane", "role", "context"],
            vec!["agentpane", "role", "context", "--index"],
            vec!["agentpane", "role", "context", "--page", "cursor"],
        ] {
            assert!(Cli::try_parse_from(arguments).is_ok());
        }
        assert_eq!(
            Cli::try_parse_from([
                "agentpane",
                "role",
                "context",
                "--index",
                "--page",
                "cursor"
            ])
            .unwrap_err()
            .kind(),
            clap::error::ErrorKind::ArgumentConflict
        );
        assert!(
            Cli::try_parse_from(["agentpane", "role", "context", "--section", "task"]).is_err()
        );
    }

    #[test]
    fn functional_reports_require_their_own_marker_and_exclude_legacy_fields() {
        let mut args = vec![
            "agentpane".to_owned(),
            "role".into(),
            "report".into(),
            "--functional-v2".into(),
            "--operation-id=functional-cli".into(),
            "--status=passed".into(),
            format!("--binding-hash={}", "ab".repeat(32)),
            "--challenge=read-nonce".into(),
            "--session-mode=retained".into(),
        ];
        assert!(Cli::try_parse_from(&args).is_ok());
        args.push("--runtime-v1".into());
        assert!(Cli::try_parse_from(&args).is_err());
        args.pop();
        for legacy_field in [
            "--actual=direct_write,true,1,denied,os,native_session",
            "--nonce=legacy-nonce",
            "--missing-observation=model_evidence",
        ] {
            let mut wrong_mode = args.clone();
            wrong_mode.push(legacy_field.into());
            assert_eq!(
                Cli::try_parse_from(&wrong_mode).unwrap_err().kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{legacy_field} was accepted with --functional-v2"
            );
        }

        let runtime_args = vec![
            "agentpane".to_owned(),
            "role".into(),
            "report".into(),
            "--runtime-v1".into(),
            "--operation-id=runtime-cli".into(),
            "--status=failed".into(),
            "--failure-category=observation_unavailable".into(),
            "--actual=direct_write,true,1,denied,os,native_session".into(),
        ];
        assert!(Cli::try_parse_from(&runtime_args).is_ok());
        for functional_field in [
            format!("--binding-hash={}", "ab".repeat(32)),
            "--challenge=read-nonce".into(),
        ] {
            let mut wrong_mode = runtime_args.clone();
            wrong_mode.push(functional_field.clone());
            assert_eq!(
                Cli::try_parse_from(&wrong_mode).unwrap_err().kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{functional_field} was accepted with --runtime-v1"
            );
        }

        assert!(Cli::try_parse_from(["agentpane", "role", "report"]).is_ok());
        for source in ["--json={}", "--file=report.json"] {
            assert!(Cli::try_parse_from(["agentpane", "role", "report", source]).is_ok());
        }
        for (source, typed_field) in [
            (
                "--json={}",
                "--actual=direct_write,true,1,denied,os,native_session",
            ),
            ("--file=report.json", "--challenge=read-nonce"),
            ("--json={}", "--operation-id=typed-cli"),
            ("--file=report.json", "--session-mode=retained"),
        ] {
            assert_eq!(
                Cli::try_parse_from(["agentpane", "role", "report", source, typed_field])
                    .unwrap_err()
                    .kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{typed_field} was accepted with {source}"
            );
        }
    }

    #[test]
    fn runtime_report_accepts_the_missing_observation_flag_only_in_runtime_mode() {
        let Command::Role(args) = Cli::try_parse_from([
            "agentpane",
            "role",
            "report",
            "--runtime-v1",
            "--operation-id=missing-model",
            "--status=failed",
            "--failure-category=observation_unavailable",
            "--missing-observation=model_evidence",
            "--actual=direct_write,true,1,denied,os,native_session",
        ])
        .unwrap()
        .command
        else {
            panic!("role command was not parsed")
        };
        let super::RoleCommand::Report {
            missing_observation,
            ..
        } = args.command
        else {
            panic!("runtime report was not parsed")
        };
        assert_eq!(missing_observation.as_deref(), Some("model_evidence"));
        assert!(Cli::try_parse_from([
            "agentpane",
            "role",
            "report",
            "--missing-observation=model_evidence"
        ])
        .is_err());
    }

    #[test]
    fn serve_backup_flags_are_default_off_and_reject_orphans_and_out_of_range_intervals() {
        let Command::Serve(defaults) = Cli::try_parse_from(["agentpane", "serve"]).unwrap().command
        else {
            panic!("serve command was not parsed")
        };
        assert!(defaults.backup_every_hours.is_none());
        assert!(defaults.backup_dir.is_none());
        for hours in ["1", "24", "720"] {
            let Command::Serve(args) = Cli::try_parse_from([
                "agentpane",
                "serve",
                "--backup-every-hours",
                hours,
                "--backup-dir",
                "/tmp/agentpane-backups",
            ])
            .unwrap()
            .command
            else {
                panic!("serve command was not parsed")
            };
            assert_eq!(args.backup_every_hours, Some(hours.parse().unwrap()));
            assert_eq!(args.backup_dir, Some("/tmp/agentpane-backups".into()));
        }
        for hours in ["0", "721", "-1", "1.5", "bad"] {
            assert!(
                Cli::try_parse_from(["agentpane", "serve", "--backup-every-hours", hours]).is_err()
            );
        }
        assert!(Cli::try_parse_from([
            "agentpane",
            "serve",
            "--backup-dir",
            "/tmp/agentpane-backups"
        ])
        .is_err());
    }

    #[test]
    fn history_pane_command_takes_a_view_id_and_pages_only_generated_exports_securely() {
        let view = uuid::Uuid::new_v4().to_string();
        let Command::History(args) =
            Cli::try_parse_from(["agentpane", "history", "--view-id", &view])
                .unwrap()
                .command
        else {
            panic!("history command was not parsed")
        };
        assert_eq!(args.view_id, view);
        assert!(Cli::try_parse_from(["agentpane", "history", "--path", "/etc/passwd"]).is_err());

        let root =
            std::env::temp_dir().join(format!("agentpane-history-cli-{}", uuid::Uuid::new_v4()));
        let paths = crate::config::InstancePaths::resolve(Some(root.clone())).unwrap();
        let directory = paths.artifacts.join("history-exports");
        std::fs::create_dir_all(&directory).unwrap();
        let name = format!("{}-{}.txt", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let export = directory.join(&name);
        std::fs::write(&export, b"output\n").unwrap();
        assert_eq!(
            super::generated_history_export(&paths, &export).unwrap(),
            export
        );
        let outside = root.join(&name);
        std::fs::write(&outside, b"output\n").unwrap();
        let linked = directory.join(format!(
            "{}-{}.txt",
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4()
        ));
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        for refused in [
            outside.clone(),
            directory.join("notes.txt"),
            directory.join(format!("{name}.sh")),
            directory.join("..").join(&name),
            linked,
        ] {
            assert!(
                super::generated_history_export(&paths, &refused).is_err(),
                "{}",
                refused.display()
            );
        }

        let opened = || std::fs::File::open(&export).unwrap();
        let command = super::history_pager_command(opened(), Some("xterm-256color"));
        assert_eq!(command.get_program(), crate::cmux::HISTORY_PAGER);
        assert_eq!(
            command.get_args().count(),
            0,
            "the pager is never given a path it could reopen"
        );
        let mut environment = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_str().unwrap(),
                    value.and_then(|value| value.to_str()),
                )
            })
            .collect::<Vec<_>>();
        environment.sort();
        assert_eq!(
            environment,
            [
                ("LESSCHARSET", Some("utf-8")),
                ("LESSHISTFILE", Some("-")),
                ("LESSSECURE", Some("1")),
                ("TERM", Some("xterm-256color")),
            ]
        );
        let hostile = super::history_pager_command(opened(), Some("xterm;sh -c id"));
        assert!(hostile
            .get_envs()
            .any(|(key, value)| key == "TERM" && value == Some(std::ffi::OsStr::new("dumb"))));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn read_only_attachment_ignores_terminal_input_except_detach() {
        assert_eq!(
            attachment_input_action(b"ordinary keys", false),
            AttachmentInputAction::Ignore
        );
        assert_eq!(
            attachment_input_action(b"\x1b[?1;2c", false),
            AttachmentInputAction::Ignore
        );
        assert_eq!(
            attachment_input_action(&[0x1d], false),
            AttachmentInputAction::Detach
        );
        assert_eq!(
            attachment_input_action(b"ordinary keys", true),
            AttachmentInputAction::Forward
        );
    }

    #[test]
    fn unknown_live_keeps_output_connected_but_never_turns_durable_control_into_local_authority() {
        let unknown_live = serde_json::json!({
            "state": "unknown_live",
            "actual_input_state": "control",
            "desired_input_state": "control",
            "control_revision": 7,
            "applied_revision": 7,
        });
        let authority = persistent_cmux_input_authority(&unknown_live);
        assert_eq!(authority, PersistentCmuxInputAuthority::Hold);
        let notice = uuid::Uuid::new_v4();
        let mut output = super::AttachmentOutput {
            private_id: Some(notice),
            private_shown: true,
            ready: true,
            armed: true,
            ..Default::default()
        };
        output.pause();
        assert_eq!(output.revoked_id, Some(notice));
        assert!(!output.private_shown && !output.ready && !output.armed);
        assert_eq!(
            attachment_input_action(
                b"ordinary keys",
                authority == PersistentCmuxInputAuthority::Control
            ),
            AttachmentInputAction::Ignore,
            "Hold sends no input during this renewal interval"
        );
        assert_eq!(
            persistent_cmux_input_authority(&unknown_live),
            PersistentCmuxInputAuthority::Hold,
            "a later unknown_live sync remains Hold rather than reacquiring from durable actual state"
        );
        assert!(output.needs_notice(notice).is_err());
        let opening = uuid::Uuid::new_v4();
        assert!(output.needs_notice(opening).unwrap());
        output.private_id = Some(opening);
        output.private_shown = true;
        assert!(!output.needs_notice(opening).unwrap());
        let bound = serde_json::json!({
            "state": "view_only", "actual_input_state": "view_only", "control_revision": 7
        });
        assert_eq!(
            persistent_cmux_input_authority(&bound),
            PersistentCmuxInputAuthority::ViewOnly
        );
        output.pause();
        assert!(output.needs_notice(opening).is_err());
        assert!(output.needs_notice(uuid::Uuid::new_v4()).unwrap());
        assert_eq!(
            persistent_cmux_input_authority(&serde_json::json!({
                "state": "control",
                "actual_input_state": "control",
            })),
            PersistentCmuxInputAuthority::Control,
            "only an authenticated control sync can restore local input authority"
        );
    }
}
