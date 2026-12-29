use crate::config::{atomic_write, InstancePaths};
use crate::control;
use crate::database::{
    BackupOptions, BackupPublication, InstanceLock, OnlineBackupControl, PublishedBackup,
};
use crate::domain::{
    AppStateDto, CapabilityProofInput, CmuxKeyboardControlAction, FunctionalCapabilityProofInput,
    HumanCommand, KnowledgeObservation, ProviderValidationSelection, RoleKind, WorkflowCommand,
};
use crate::operations::Application;
use crate::protocol;
use crate::store::Store;
use anyhow::{anyhow, bail, Context, Result};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering as AtomicOrdering},
    Arc,
};
use std::time::{Duration, Instant};
use tokio::net::UnixListener;
use tokio::sync::watch;

pub(crate) mod desktop;
const MAX_RUNTIME_BINDINGS_RESPONSE_BYTES: usize = 1024 * 1024;

/// A revision is comparable only within one service incarnation.
#[derive(Serialize)]
struct StateSnapshot {
    incarnation: String,
    #[serde(flatten)]
    state: AppStateDto,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstanceRecord {
    pub instance_id: String,
    pub boot_id: String,
    pub pid: u32,
    pub address: String,
    pub data_dir: PathBuf,
    pub control_socket: PathBuf,
    pub role_socket: PathBuf,
    pub started_at: String,
    pub status: String,
}

#[derive(Debug, Deserialize)]
struct ModelCatalogQuery {
    provider: String,
}

fn deserialize_legacy_capability_proof<'de, D>(
    deserializer: D,
) -> Result<CapabilityProofInput, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if crate::domain::QualificationContract::from_record(&value)
        .map_err(serde::de::Error::custom)?
        != crate::domain::QualificationContract::Legacy
    {
        return Err(serde::de::Error::custom(
            "functional proof requires its explicit web operation",
        ));
    }
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum WebOperation {
    RecipeScheduleExecutionPreview {
        request: crate::domain::RecipeSchedulePreviewRequest,
    },
    SchedulerRunOnce,
    SnapshotFreeze {
        attempt_id: String,
        snapshot_kind: String,
    },
    SnapshotVerify {
        snapshot_id: String,
    },
    RoleDispatch {
        attempt_id: String,
        role: RoleKind,
        #[serde(default)]
        lane: Option<String>,
        prompt: String,
    },
    TripSetupDispatch {
        operation_id: String,
        attempt_id: String,
        role: RoleKind,
        #[serde(default)]
        fresh_resume_rejection: Option<serde_json::Value>,
    },
    RuntimeProbeLaunch {
        operation_id: String,
        admission_id: String,
        role: RoleKind,
    },
    RuntimeProbeResume {
        operation_id: String,
        admission_id: String,
        role: RoleKind,
    },
    GuidanceDeliver {
        guidance_id: String,
    },
    SwitchRoleRequest {
        operation_id: String,
        attempt_id: String,
        role: String,
        old_generation_id: String,
        settings_revision: i64,
        snapshot_id: String,
        handoff: serde_json::Value,
        expected_task_version: i64,
    },
    SwitchRoleFinish {
        intent_id: String,
    },
    RoleResume {
        operation_id: String,
        session_id: String,
        prompt: String,
    },
    RestartResume {
        operation_id: String,
        #[serde(default)]
        session_ids: Option<Vec<String>>,
    },
    CheckRun {
        operation_id: String,
        attempt_id: String,
        #[serde(default)]
        suite_name: Option<String>,
        #[serde(default)]
        check_id: Option<String>,
    },
    LegacyPreview {
        source: PathBuf,
    },
    LegacyImport {
        operation_id: String,
        project_id: String,
        expected_project_version: i64,
        source: PathBuf,
        expected_source_hash: String,
    },
    Transcript {
        session_id: String,
        after_epoch: Option<String>,
        after_sequence: u64,
        limit_bytes: usize,
    },
    CmuxView {
        operation_id: String,
        session_id: String,
    },
    CmuxSetKeyboardControl {
        operation_id: String,
        session_id: String,
        surface_route_id: String,
        expected_binding_revision: i64,
        expected_control_revision: i64,
        action: CmuxKeyboardControlAction,
    },
    CmuxDiscardUnknown {
        operation_id: String,
        surface_route_id: String,
        session_id: String,
    },
    Interrupt {
        session_id: String,
    },
    CapabilityRecordProof {
        #[serde(deserialize_with = "deserialize_legacy_capability_proof")]
        proof: CapabilityProofInput,
    },
    CapabilityRecordFunctionalProof {
        proof: FunctionalCapabilityProofInput,
    },
    HistoryPage {
        session_id: String,
        transcript_epoch: String,
        after_sequence: u64,
        limit_bytes: usize,
    },
    HistoryExportText {
        session_id: String,
        transcript_epoch: String,
    },
    HistoryPaneOpen {
        operation_id: String,
        session_id: String,
        transcript_epoch: String,
        #[serde(default)]
        acknowledged_unknown_view_id: Option<String>,
    },
    HistoryPaneViews {
        session_id: String,
        transcript_epoch: String,
    },
    ProviderValidationPreview {
        selections: Vec<ProviderValidationSelection>,
    },
    ProviderValidationStart {
        operation_id: String,
        preview_hash: String,
        selections: Vec<ProviderValidationSelection>,
        authorize_model_calls: bool,
        max_model_calls: u32,
    },
    /// The exact start request whose outcome is unknown; never starts checks.
    ProviderValidationReconcile {
        operation_id: String,
        preview_hash: String,
        selections: Vec<ProviderValidationSelection>,
        authorize_model_calls: bool,
        max_model_calls: u32,
    },
    ProviderValidationInspect {
        batch_id: String,
    },
    ProviderValidationCancel {
        batch_id: String,
    },
    Workflow {
        command: WorkflowCommand,
    },
}

impl WebOperation {
    fn checked_operation_id(&self) -> Option<&str> {
        match self {
            Self::TripSetupDispatch { operation_id, .. }
            | Self::RuntimeProbeLaunch { operation_id, .. }
            | Self::RuntimeProbeResume { operation_id, .. }
            | Self::RoleResume { operation_id, .. }
            | Self::LegacyImport { operation_id, .. } => Some(operation_id),
            _ => None,
        }
    }

    fn required_feature(&self) -> Option<&'static str> {
        match self {
            Self::RecipeScheduleExecutionPreview { .. } => {
                Some(protocol::SCHEDULE_EXECUTION_AUTHORIZATION_FEATURE)
            }
            Self::Workflow { command } => Some(if command.uses_single_agent_presets() {
                protocol::SINGLE_AGENT_PRESETS_FEATURE
            } else {
                protocol::MULTI_WORKFLOW_FEATURE
            }),
            Self::HistoryPage { .. }
            | Self::HistoryExportText { .. }
            | Self::HistoryPaneOpen { .. }
            | Self::HistoryPaneViews { .. } => Some(protocol::HISTORY_VIEW_FEATURE),
            Self::ProviderValidationPreview { .. }
            | Self::ProviderValidationStart { .. }
            | Self::ProviderValidationReconcile { .. }
            | Self::ProviderValidationInspect { .. }
            | Self::ProviderValidationCancel { .. } => Some(protocol::PROVIDER_VALIDATION_FEATURE),
            Self::SchedulerRunOnce
            | Self::SnapshotFreeze { .. }
            | Self::SnapshotVerify { .. }
            | Self::RoleDispatch { .. }
            | Self::TripSetupDispatch { .. }
            | Self::RuntimeProbeLaunch { .. }
            | Self::RuntimeProbeResume { .. }
            | Self::GuidanceDeliver { .. }
            | Self::SwitchRoleRequest { .. }
            | Self::SwitchRoleFinish { .. }
            | Self::RoleResume { .. }
            | Self::RestartResume { .. }
            | Self::CheckRun { .. }
            | Self::LegacyPreview { .. }
            | Self::LegacyImport { .. }
            | Self::Transcript { .. }
            | Self::CmuxView { .. }
            | Self::CmuxSetKeyboardControl { .. }
            | Self::CmuxDiscardUnknown { .. }
            | Self::Interrupt { .. }
            | Self::CapabilityRecordProof { .. }
            | Self::CapabilityRecordFunctionalProof { .. } => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
enum ChatDelay {
    #[error("Chat is changing. Backup deferred.")]
    Busy,
    #[error("Close and verify all chats before backup.")]
    Open,
}

const CHAT_RECHECK: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupSummary {
    schedule: String,
    outcome: String,
    last_success: Option<chrono::DateTime<chrono::Utc>>,
    last_operation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retention_warning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    durability_warning: Option<bool>,
}

fn backup_summary(app: &Application) -> Option<BackupSummary> {
    use std::os::unix::fs::MetadataExt;
    let scope = app.backup_schedule.get()?;
    let path = app.paths.state.join("scheduled-backup.json");
    if path.symlink_metadata().ok()?.mode() & 0o077 != 0 {
        return None;
    }
    let raw = crate::delivery::regular(&path, 4096).ok()?;
    let (entry, digest): (BackupSummary, String) = serde_json::from_slice(&raw).ok()?;
    if &entry.schedule != scope
        || crate::store::json_hash(&entry).ok()? != digest
        || entry.last_success.is_some() != entry.last_operation.is_some()
        || entry
            .last_success
            .is_some_and(|time| time > chrono::Utc::now())
        || entry
            .last_operation
            .as_ref()
            .is_some_and(|op| uuid::Uuid::parse_str(op).is_err())
    {
        return None;
    }
    let mut entry = entry;
    // Older summaries used the most recent outcome as their only warning.
    if entry.outcome == "retention_incomplete" {
        entry.retention_warning = Some(true);
    }
    if entry.outcome == "publication_durability_unconfirmed" {
        entry.durability_warning = Some(true);
    }
    Some(entry)
}

fn save_backup_summary(app: &Application, outcome: &str, operation: Option<&str>) -> Result<()> {
    let Some(schedule) = app.backup_schedule.get() else {
        return Ok(());
    };
    let mut entry = backup_summary(app).unwrap_or_else(|| BackupSummary {
        schedule: schedule.clone(),
        outcome: String::new(),
        last_success: None,
        last_operation: None,
        retention_warning: None,
        durability_warning: None,
    });
    entry.outcome = outcome.into();
    match outcome {
        "verified" | "retention_incomplete" => {
            let id = operation.context("Missing published backup identity")?;
            uuid::Uuid::parse_str(id)?;
            entry.last_operation = Some(id.to_owned());
            entry.last_success = Some(chrono::Utc::now());
            entry.retention_warning = (outcome == "retention_incomplete").then_some(true);
            entry.durability_warning = None;
        }
        "publication_durability_unconfirmed" => entry.durability_warning = Some(true),
        _ => {}
    }
    let digest = crate::store::json_hash(&entry)?;
    crate::config::atomic_write_mode(
        &app.paths.state.join("scheduled-backup.json"),
        &serde_json::to_vec(&(entry, digest))?,
        Some(0o600),
    )
}

struct ScheduledBackup {
    join_failed: bool,
    interval: Duration,
    destination: PathBuf,
    next_due: Instant,
    worker: Option<tokio::task::JoinHandle<(Instant, Result<PublishedBackup>)>>,
    cancelled: Arc<AtomicBool>,
}

fn backup_due(
    now: Instant,
    next_due: Instant,
    in_flight: bool,
    draining: bool,
    held: bool,
) -> bool {
    now >= next_due && !in_flight && !draining && !held
}

impl ScheduledBackup {
    async fn tick(&mut self, app: &Application, lock: &Arc<InstanceLock>, now: Instant) {
        if self
            .worker
            .as_ref()
            .is_some_and(|worker| worker.is_finished())
        {
            self.reap(app).await;
        }
        if self.cancelled.load(AtomicOrdering::SeqCst)
            || !backup_due(
                now,
                self.next_due,
                self.worker.is_some(),
                app.is_draining(),
                false,
            )
        {
            return;
        }
        let store = app.store.clone();
        match tokio::task::spawn_blocking(move || crate::database::hold_active(&store)).await {
            Err(error) => {
                tracing::warn!(%error, "Could not confirm backup admission");
                return;
            }
            Ok(Ok(true)) => return,
            Ok(Ok(false)) => {}
            Ok(Err(error)) => {
                tracing::warn!(error=%error, "scheduled backup admission could not read restore hold");
                return;
            }
        }
        let worker_app = app.clone();
        let worker_lock = Arc::clone(lock);
        let destination = self.destination.clone();
        let control = OnlineBackupControl::new(Arc::clone(&self.cancelled));
        self.worker = Some(tokio::task::spawn_blocking(move || {
            let result = run_scheduled_backup(&worker_app, worker_lock, &destination, &control);
            (Instant::now(), result)
        }));
    }

    async fn reap(&mut self, app: &Application) {
        if let Some(worker) = self.worker.take() {
            let (finished, result) = match worker.await {
                Ok(result) => result,
                Err(error) => {
                    self.join_failed = true;
                    (
                        Instant::now(),
                        Err(anyhow!("scheduled backup worker failed: {error}")),
                    )
                }
            };
            let delayed = result.as_ref().is_err_and(|error| error.is::<ChatDelay>());
            self.next_due = finished + if delayed { CHAT_RECHECK } else { self.interval };
            let app = app.clone();
            if tokio::task::spawn_blocking(move || record_backup_outcome(&app, result))
                .await
                .is_err()
            {
                self.join_failed = true;
            }
        }
    }

    async fn finish(&mut self, app: &Application) {
        self.cancelled.store(true, AtomicOrdering::SeqCst);
        self.reap(app).await;
    }
}

fn run_scheduled_backup(
    app: &Application,
    lock: Arc<InstanceLock>,
    destination: &std::path::Path,
    control: &OnlineBackupControl,
) -> Result<PublishedBackup> {
    let _admission = app
        .chats
        .admission
        .try_lock()
        .map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => anyhow::Error::new(ChatDelay::Busy),
            std::sync::TryLockError::Poisoned(_) => anyhow!("Chat ownership is unavailable."),
        })?;
    if crate::chat::active(&*app.store.lock()?)? > 0 {
        return Err(ChatDelay::Open.into());
    }
    if app.is_draining() || crate::database::hold_active(&app.store)? {
        bail!("scheduled backup suppressed before copying because service is draining or a restore hold is active")
    }
    crate::database::validate_online_backup_destination(&app.paths, &lock, destination)?;
    record_backup_event(
        app,
        "info",
        "backup.started",
        "started",
        None,
        serde_json::json!({"destination":destination}),
    );
    crate::chat::require_closed(&*app.store.lock()?)?;
    if app.is_draining() || crate::database::hold_active(&app.store)? {
        bail!("scheduled backup suppressed before copying because service is draining or a restore hold is active")
    }
    crate::database::backup_online(&app.paths, lock, destination, control)
}

fn record_backup_outcome(app: &Application, result: Result<PublishedBackup>) {
    if result.as_ref().is_err_and(|error| error.is::<ChatDelay>())
        && backup_summary(app).is_some_and(|entry| entry.outcome == "chat_deferred")
    {
        // Rechecking an open chat should not displace other diagnostics.
        return;
    }
    let (severity, outcome, operation_id, detail) = match result {
        Err(error) if error.is::<ChatDelay>() => (
            "info",
            "chat_deferred",
            None,
            serde_json::json!({"action":"Close all chats. AgentPane will try again automatically."}),
        ),
        Err(error) => (
            "warn",
            "unpublished",
            None,
            serde_json::json!({"cause":format!("{error:#}"),"action":"Inspect backup storage and diagnostics; the next attempt waits one interval."}),
        ),
        Ok(backup) => {
            let operation_id = backup.snapshot["operation_id"].as_str().map(str::to_owned);
            let (severity, outcome, warning, action) = match backup.publication {
                BackupPublication::Complete => ("info", "verified", None, None),
                BackupPublication::DurabilityUnconfirmed(cause) => (
                    "warn", "publication_durability_unconfirmed", Some(cause),
                    Some("Keep the snapshot and inspect storage errors before relying on it for recovery."),
                ),
                BackupPublication::RetentionWarning(cause) => (
                    "warn", "retention_incomplete", Some(cause),
                    Some("The snapshot is durable; inspect destination permissions, space and the retention warning."),
                ),
            };
            (
                severity,
                outcome,
                operation_id,
                serde_json::json!({"snapshot":backup.snapshot,"warning":warning,"action":action}),
            )
        }
    };
    if let Err(error) = save_backup_summary(app, outcome, operation_id.as_deref()) {
        tracing::warn!(%error, "Scheduled backup status could not be saved");
    }
    record_backup_event(
        app,
        severity,
        if outcome == "chat_deferred" {
            "backup.deferred"
        } else {
            "backup.finished"
        },
        outcome,
        operation_id.as_deref(),
        detail,
    );
}

fn record_backup_event(
    app: &Application,
    severity: &str,
    event: &str,
    outcome: &str,
    operation_id: Option<&str>,
    detail: serde_json::Value,
) {
    if let Err(error) = app.diagnostics.record(
        severity,
        event,
        "database_backup",
        outcome,
        operation_id,
        detail.clone(),
    ) {
        tracing::warn!(error=%error, event, outcome, detail=%crate::diagnostics::sanitize_value(detail), "backup diagnostic could not be persisted");
    }
}

pub(crate) async fn serve(paths: InstancePaths, backup_options: BackupOptions) -> Result<()> {
    let owned = paths.clone();
    let (lock, backup_options) = tokio::task::spawn_blocking(move || -> Result<_> {
        backup_options.resolve(&owned)?;
        if owned.database.try_exists()? {
            crate::service::shutdown::preflight(&owned)?;
        }
        owned.create()?;
        Ok((Arc::new(InstanceLock::acquire(&owned)?), backup_options))
    })
    .await??;
    serve_locked(paths, backup_options, lock, None).await
}

fn bind_local_sockets(app: &Application) -> Result<(UnixListener, UnixListener)> {
    // A managed instance survives cleanup of its temporary socket directory.
    crate::config::create_private_socket_directory(&app.paths.socket_dir)?;
    Ok((control::bind(app)?, crate::task_cli::bind(app)?))
}

pub(crate) async fn serve_locked(
    paths: InstancePaths,
    backup_options: BackupOptions,
    lock: Arc<InstanceLock>,
    generation: Option<String>,
) -> Result<()> {
    let startup_paths = paths.clone();
    let startup_lock = lock.clone();
    let (app, backup_configuration, activation) = tokio::task::spawn_blocking(move || -> Result<_> {
    let paths = startup_paths;
    let lock = startup_lock;
    let backup_configuration = backup_options.resolve(&paths)?;
    crate::database::recover_interrupted_restore_locked(&paths)?;
    crate::database::validate_live_database_family(&paths)?;
    let new_database = !paths.database.try_exists()?;
    crate::service::shutdown::preflight(&paths)?;
    let store = if new_database {
        lock.validate(&paths)?;
        Store::create_service(&paths.database)?
    } else {
        crate::database::open_service_locked(&paths, &lock)?
    };
    let executable = std::env::current_exe().context("resolve AgentPane service executable")?;
    let app = Application::new(paths.clone(), store, executable)?;
    let activation = if cfg!(target_os = "macos") {
        let home = crate::service::owner_identity()?.0;
        Some(crate::service::shutdown::activate(
            &home, &paths, app.service_boot_id(), generation, new_database,
        )?)
    } else {
        None
    };
    let restore_held = crate::database::hold_active(&app.store)?;
    crate::chat::recover(&app.store)?;
    let retired_cmux_presentations = app
        .store
        .retire_prior_cmux_presentation_boots(app.service_boot_id())?
        + app
            .store
            .retire_prior_boot_history_views(app.service_boot_id())?;
    if let Err(error) = crate::transcript::reclaim_history_exports(&paths.artifacts) {
        tracing::warn!(error = %format!("{error:#}"), "disposable history exports were not reclaimed");
    }
    let (recovery, restart_candidates, restart_reconciliation, interrupted_applies) =
        if restore_held {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new())
        } else {
            let recovery = crate::recovery::reconcile_prior_boot(&app.store)?;
            app.supervisor.reconcile()?;
            crate::delivery::target::service::recover(&app, &lock)?;
            let restart_candidates = crate::recovery::prepare_restart_candidates(&app.store)?;
            let restart_reconciliation = crate::recovery::reconcile_restart_candidates(&app.store)?;
            let interrupted_applies = crate::trip::reconcile_interrupted_applies(&app.store)?;
            (
                recovery,
                restart_candidates,
                restart_reconciliation,
                interrupted_applies,
            )
        };
    if restore_held
        || !recovery.is_empty()
        || !restart_candidates.is_empty()
        || !interrupted_applies.is_empty()
        || retired_cmux_presentations > 0
    {
        app.diagnostics.record(
            "warn",
            "recovery.prior_boot",
            "recovery",
            "attention_required",
            None,
            serde_json::json!({"restore_hold":restore_held,"sessions":recovery,"restart_candidates":restart_candidates,"restart_reconciliation":restart_reconciliation,"interrupted_applies":interrupted_applies,"retired_cmux_presentations":retired_cmux_presentations}),
        )?;
    }
    if !restore_held {
        let _ = app.scheduler.reconcile_unknown()?;
    }
    if let Some((interval, destination)) = &backup_configuration {
        use std::os::unix::fs::MetadataExt;
        crate::database::validate_online_backup_destination(&paths, &lock, destination)
            .context("scheduled backup destination is unsafe; choose a private destination outside the instance and repositories, or omit the backup flags")?;
        let root = paths.root.metadata()?;
        let scope = crate::store::json_hash(&(paths.root_key(),root.dev(),root.ino(),destination,interval.as_secs()))?;
        app.backup_schedule.set(scope).map_err(|_| anyhow!("Backup configuration changed"))?;
        if let Err(error) = save_backup_summary(&app, "scheduled", None) {
            tracing::warn!(%error, "Backup history unavailable");
        }
    }
    record_backup_event(
        &app,
        "info",
        "backup.configuration",
        "configured",
        None,
        serde_json::json!({"enabled":backup_configuration.is_some(),"interval_hours":backup_options.every_hours,"destination":backup_configuration.as_ref().map(|(_, path)|path)}),
    );
    Ok((app, backup_configuration, activation))
    }).await??;
    let endpoint_app = app.clone();
    let (control_listener, role_listener) =
        tokio::task::spawn_blocking(move || bind_local_sockets(&endpoint_app)).await??;
    let instance_id = uuid::Uuid::new_v4().to_string();
    let boot_id = app.service_boot_id().to_owned();
    let record = InstanceRecord {
        instance_id: instance_id.clone(),
        boot_id: boot_id.clone(),
        pid: std::process::id(),
        address: format!("unix://{}", paths.control_socket.display()),
        data_dir: paths.root.clone(),
        control_socket: paths.control_socket.clone(),
        role_socket: paths.role_socket.clone(),
        started_at: chrono::Utc::now().to_rfc3339(),
        status: "running".to_owned(),
    };
    let startup_paths = paths.clone();
    let startup_record = record.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        atomic_write(
            &startup_paths.instance_file,
            &serde_json::to_vec_pretty(&startup_record)?,
        )?;
        append_startup_event(&startup_paths, &startup_record)
    })
    .await??;
    let interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;

    println!("AgentPane {}", crate::VERSION);
    println!("Instance: {} (boot {})", record.instance_id, record.boot_id);
    println!("Data: {}", paths.root.display());
    println!("Logs: {}", paths.logs.display());
    println!("Role socket: {}", paths.role_socket.display());

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (failure_tx, mut failure_rx) = watch::channel(None::<String>);
    let control_app = app.clone();
    let control_instance = serde_json::to_value(&record)?;
    // Capture full capacity before any listener can borrow a permit.
    let mut worker_capacity = Vec::new();
    for pool in [
        app.blocking_operations.as_ref(),
        app.control_waiters.as_ref(),
        app.task_stops.as_ref(),
        app.desktop_state_overflow.as_ref(),
    ] {
        worker_capacity.push((pool, u32::try_from(pool.available_permits())?));
    }
    app.mobile.start();
    let control_tx = shutdown_tx.clone();
    let control_failure = failure_tx.clone();
    let control_task = tokio::spawn(async move {
        if let Err(error) = control::serve_bound(
            control_app,
            control_tx.clone(),
            control_instance,
            control_listener,
        )
        .await
        {
            tracing::error!(error = %error, "control socket stopped");
            let _ = control_failure.send(Some(format!("control listener failed: {error:#}")));
            let _ = control_tx.send(true);
        }
    });
    let role_app = app.clone();
    let role_tx = shutdown_tx.clone();
    let role_failure = failure_tx.clone();
    let role_task = tokio::spawn(async move {
        if let Err(error) =
            crate::task_cli::serve_bound(role_app, role_listener, role_tx.subscribe()).await
        {
            tracing::error!(error = %error, "role socket stopped");
            let _ = role_failure.send(Some(format!("role listener failed: {error:#}")));
            let _ = role_tx.send(true);
        }
    });
    let coordinator_app = app.clone();
    let drain_observation = Arc::new(tokio::sync::Notify::new());
    let coordinator_drain_observation = drain_observation.clone();
    let automatic = app.store.compatibility_bundles.catalog().map(|catalog| {
        tokio::spawn(crate::catalog::automatic(
            catalog.clone(),
            shutdown_rx.clone(),
        ))
    });
    let mut reconcile_shutdown = shutdown_rx.clone();
    let coordinator_lock = Arc::clone(&lock);
    let backup_cancelled = Arc::new(AtomicBool::new(false));
    let coordinator_cancelled = Arc::clone(&backup_cancelled);
    let mut scheduled_backup =
        backup_configuration.map(|(interval, destination)| ScheduledBackup {
            join_failed: false,
            interval,
            destination,
            next_due: Instant::now() + interval,
            worker: None,
            cancelled: coordinator_cancelled.clone(),
        });
    let coordinator_task = tokio::spawn(async move {
        let mut worker_error = None;
        let service_started_at = chrono::Utc::now();
        if let Some(catalog) = coordinator_app
            .store
            .compatibility_bundles
            .catalog()
            .cloned()
        {
            let shutdown = reconcile_shutdown.clone();
            let app = coordinator_app.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                catalog.recheck_previous(|| *shutdown.borrow() || app.is_draining())
            })
            .await
            {
                tracing::warn!(%error, "Unable to restore local provider checks");
                worker_error = Some(format!("catalog check worker failed: {error}"));
            }
        }
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
        let mut intake_error_reported = false;
        // Unknown at startup: a deferral recorded before a restart is closed by
        // the first tick that completes.
        let mut tick_deferral_open = true;
        loop {
            if *reconcile_shutdown.borrow() {
                break;
            }
            tokio::select! {
                _ = interval.tick() => {
                    if *reconcile_shutdown.borrow() { break; }
                    if let Some(backup) = &mut scheduled_backup {
                        backup.tick(&coordinator_app, &coordinator_lock, Instant::now()).await;
                    }
                    let tick_app = coordinator_app.clone();
                    let result = tokio::task::spawn_blocking(move || {
                        if let Err(error) = tick_app.checks.reap_pending_children() {
                            tracing::warn!(error=%error, "retained check cleanup deferred");
                        }
                        let coordinator = tick_app.coordinator_tick();
                        let intake = tick_app.scheduled_intake_tick(chrono::Utc::now(), service_started_at);
                        if let Err(error) = intake {
                            if !intake_error_reported {
                                tracing::warn!(error=%error, "scheduled intake deferred");
                                let _ = tick_app.diagnostics.record("warn", "recipe.intake", "recipe_schedule", "deferred", None, serde_json::json!({"cause":format!("{error:#}")}));
                            }
                            intake_error_reported = true;
                        } else { intake_error_reported = false; }
                        match coordinator {
                            Ok(result) => {
                                if tick_deferral_open {
                                    match crate::coordinator::record_tick_recovered(&tick_app.store) {
                                        Ok(_) => tick_deferral_open = false,
                                        Err(error) => tracing::warn!(error=%error, "coordinator recovery record deferred"),
                                    }
                                }
                                if result.get("action").and_then(serde_json::Value::as_str) != Some("idle") {
                                    let _ = tick_app.diagnostics.record("info", "coordinator.tick", "coordinator", "success", None, result);
                                }
                            }
                            Err(error) => {
                                let cause = format!("{error:#}");
                                tick_deferral_open = true;
                                let subject = error.downcast_ref::<crate::coordinator::TickSubject>().map(|subject| subject.attempt_id.clone());
                                match crate::coordinator::record_tick_deferred(&tick_app.store, &cause, subject.as_deref()) {
                                    Ok(false) => {},
                                    Ok(true) | Err(_) => {
                                        tracing::warn!(error=%error, "coordinator action deferred");
                                        let _ = tick_app.diagnostics.record("warn", "coordinator.tick", "coordinator", "deferred", None, serde_json::json!({"cause":cause}));
                                    }
                                }
                            }
                        }
                        (intake_error_reported, tick_deferral_open)
                    }).await;
                    match result {
                        Ok((intake_error, tick_deferral)) => {
                            intake_error_reported = intake_error;
                            tick_deferral_open = tick_deferral;
                            coordinator_drain_observation.notify_one();
                        }
                        Err(error) => {
                            tracing::error!(error=%error, "coordinator worker failed; retaining ownership while drain reconciles");
                            worker_error = Some(format!("coordinator worker failed: {error}"));
                            coordinator_app.request_drain();
                        }
                    }
                }
                changed = reconcile_shutdown.changed() => { if changed.is_err() || *reconcile_shutdown.borrow() { break } }
            }
        }
        coordinator_cancelled.store(true, AtomicOrdering::SeqCst);
        if let Some(backup) = &mut scheduled_backup {
            backup.finish(&coordinator_app).await;
            if backup.join_failed {
                worker_error = Some("scheduled backup worker did not finish normally".into());
            }
        }
        worker_error
    });

    println!("AgentPane ready. Open AgentPane.app or use agentpane status.");
    let signal_shutdown = shutdown_tx.clone();
    let signal_app = app.clone();
    let shutdown_owner = tokio::spawn(async move {
        shutdown_owner(
            signal_app,
            signal_shutdown,
            interrupt,
            terminate,
            drain_observation,
        )
        .await
    });

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() { break }
            }
            changed = failure_rx.changed() => {
                if changed.is_err() || failure_rx.borrow().is_some() { break }
            }
        }
    }

    app.request_drain();
    backup_cancelled.store(true, AtomicOrdering::SeqCst);
    let _ = shutdown_tx.send(true);
    app.mobile.shutdown().await;
    let automatic_error = if let Some(task) = automatic {
        task.await
            .err()
            .map(|error| format!("catalog worker failed: {error}"))
    } else {
        None
    };
    let shutdown_error = match shutdown_owner.await {
        Ok(Ok(true)) => None,
        Ok(Ok(false)) => Some("shutdown ended without a confirmed drain".to_owned()),
        Ok(Err(error)) => Some(format!("shutdown owner failed: {error:#}")),
        Err(error) => Some(format!("shutdown owner task failed: {error}")),
    };
    let coordinator_error = coordinator_task
        .await
        .unwrap_or_else(|error| Some(format!("coordinator loop failed: {error}")));
    let role_error = role_task
        .await
        .err()
        .map(|error| format!("role listener task failed: {error}"));
    let control_error =
        finish_request_workers(control_task, Duration::from_secs(6), &worker_capacity).await;

    // A failed listener can bypass the ordinary drain observation.
    let cleanup = Arc::clone(&app.store.cleanup);
    let folders = app.scheduler.folders.clone();
    tokio::task::spawn_blocking(move || {
        folders.finish();
        cleanup.finish()
    })
    .await??;
    let listener_failure = failure_tx
        .borrow()
        .clone()
        .or(shutdown_error)
        .or(coordinator_error)
        .or(automatic_error)
        .or(role_error)
        .or(control_error);
    let final_record = InstanceRecord {
        status: if listener_failure.is_some() {
            "unhealthy".to_owned()
        } else {
            "stopped".to_owned()
        },
        ..record
    };
    let final_path = paths.instance_file.clone();
    let healthy = listener_failure.is_none();
    let closing = Arc::clone(&lock);
    tokio::task::spawn_blocking(move || -> Result<()> {
        let data = serde_json::to_vec_pretty(&final_record)?;
        atomic_write(&final_path, &data)?;
        if let Some(activation) = activation.filter(|_| healthy) {
            let finished = crate::delivery::target::service::require_quiet(&app.store)
                .and_then(|()| crate::service::shutdown::finish(activation, app, &closing, &data));
            if let Err(error) = finished {
                tracing::warn!(%error, "Shutdown evidence is incomplete. Workspace changes are on hold.");
            }
        }
        Ok(())
    })
    .await??;
    drop(lock);
    if let Some(error) = listener_failure {
        Err(anyhow!(error))
    } else {
        Ok(())
    }
}

async fn finish_request_workers(
    mut control: tokio::task::JoinHandle<()>,
    deadline: Duration,
    workers: &[(&tokio::sync::Semaphore, u32)],
) -> Option<String> {
    // Missing the deadline makes the shutdown unhealthy, but does not transfer
    // ownership of accepted requests to a detached listener.
    let (joined, late) = match tokio::time::timeout(deadline, &mut control).await {
        Ok(result) => (result, false),
        Err(_) => {
            tracing::warn!("Control connections are still closing; retaining instance ownership");
            (control.await, true)
        }
    };
    // A cancelled waiter can leave a blocking closure running in any pool.
    // Even if one pool closed, retain ownership through the remaining drains.
    let mut closed = false;
    for &(pool, capacity) in workers {
        closed |= pool.acquire_many(capacity).await.is_err();
    }
    if closed {
        return Some("Blocking operation admission closed before workers drained.".into());
    }
    match joined {
        Err(error) => Some(format!("control listener task failed: {error}")),
        Ok(()) if late => Some("Control connections did not close before the deadline.".into()),
        Ok(()) => None,
    }
}

async fn shutdown_owner(
    app: Application,
    shutdown: watch::Sender<bool>,
    mut interrupt: tokio::signal::unix::Signal,
    mut terminate: tokio::signal::unix::Signal,
    observation: Arc<tokio::sync::Notify>,
) -> Result<bool> {
    let mut stopped = shutdown.subscribe();
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = interrupt.recv() => app.request_drain(),
            _ = terminate.recv() => app.request_drain(),
            _ = interval.tick() => {},
            _ = observation.notified() => {},
            _ = stopped.wait_for(|value| *value) => return Ok(false),
        }
        if !app.is_draining() {
            continue;
        }
        let drain_app = app.clone();
        let status = tokio::task::spawn_blocking(move || {
            let initiation = drain_app.begin_drain();
            // Observation is independent of a held/failed ordinary tick and of
            // failed initiation. Unknown ownership can never become a timeout.
            let status = drain_app.drain_status();
            (initiation, status)
        })
        .await;
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                tracing::error!(error=%error, "shutdown observation failed; retaining instance ownership for retry");
                continue;
            }
        };
        if status.0.as_ref().is_ok_and(|value| {
            value["unknown"].as_array().is_some_and(Vec::is_empty)
                && value["draining"] == true
                && value["new_dispatch"] == false
        }) && status
            .1
            .as_ref()
            .is_ok_and(|value| value["quiescent"] == true)
        {
            control::signal_shutdown(&shutdown)?;
            return Ok(true);
        }
    }
}

fn agy_startup(app: &Application, session: &str, epoch: &str) -> Response {
    let supervisor = &app.supervisor;
    match supervisor
        .role_tool_inventory_status(session)
        .and_then(|inventory| supervisor.inspect_agy_startup(session, epoch, inventory))
    {
        Ok(stage) => Json(serde_json::json!({"stage":stage})).into_response(),
        Err(_) => agy_startup_unavailable(),
    }
}

fn agy_startup_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"error":"Cannot inspect this AGY invocation. Refresh the session and try again."})),
    )
        .into_response()
}

fn compatibility_response(app: &Application, action: &str, body: serde_json::Value) -> Response {
    match crate::catalog::request(&app.store.compatibility_bundles, action, body) {
        Ok(status) => Json(status).into_response(),
        Err(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}

impl ModelCatalogQuery {
    fn validate(&self) -> Result<(), Response> {
        if !matches!(self.provider.as_str(), "codex" | "claude" | "agy") {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error":"provider must be codex, claude or agy"})),
            )
                .into_response());
        }
        Ok(())
    }
}

fn read_role_preparations(app: &Application, task_id: &str) -> Result<Vec<serde_json::Value>> {
    let executable = std::env::current_exe().context("resolve current AgentPane executable")?;
    crate::workflow::role_preparations(
        &app.store,
        task_id,
        &app.hooks,
        &app.paths.role_socket,
        &executable,
    )
}

fn execute_command(app: &Application, command: &HumanCommand) -> Response {
    match app.execute_human_command(command) {
        Ok(value) => Json(serde_json::json!({"result":value})).into_response(),
        Err(error) => {
            let _ = app.diagnostics.record(
                "warn",
                "human.command.rejected",
                "server",
                "rejected",
                Some(command.operation_id()),
                serde_json::json!({"cause":format!("{error:#}")}),
            );
            if matches!(command, HumanCommand::DecidePermission { .. }) {
                return permission_command_error(&app.store, command, &error);
            }
            if matches!(
                command,
                HumanCommand::SetTaskKnowledge { .. }
                    | HumanCommand::PrepareNextRunKnowledge { .. }
            ) {
                // Rework preparation can fail after the workflow transaction commits.
                let receipt = (|| -> Result<bool> {
                    let hash = crate::store::json_hash(command)?;
                    Ok(app.store.lock()?.query_row(
                        "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1
                         AND actor_key='human_control' AND operation_kind='human_command'
                         AND request_hash=?2)",
                        rusqlite::params![command.operation_id(), hash],
                        |row| row.get(0),
                    )?)
                })();
                return knowledge_mutation_error(
                    StatusCode::CONFLICT,
                    command.operation_id(),
                    !matches!(receipt, Ok(false)),
                );
            }
            human_command_error_response(command.operation_id(), &error)
        }
    }
}

fn permission_command_error(
    store: &Store,
    command: &HumanCommand,
    error: &anyhow::Error,
) -> Response {
    let id = command.operation_id();
    let receipt = crate::store::json_hash(command)
        .and_then(|hash| store.operation_receipt(id, "human_control", "human_command", &hash));
    // Some storage failures lose their type at the approval boundary. Absence
    // alone cannot distinguish those from a refusal before the decision.
    let refusal = error.downcast_ref::<crate::permissions::DecisionRefused>();
    let (unknown, message) = match (receipt, refusal) {
        (Ok(None), Some(refusal)) => (false, refusal.to_string()),
        _ => (
            true,
            "AgentPane could not confirm the decision. Refresh and check the request before taking further action.".into(),
        ),
    };
    checked_operation_error_response(StatusCode::CONFLICT, id, unknown, false, &message)
}

fn human_command_error_response(operation_id: &str, error: &anyhow::Error) -> Response {
    let refusal = error.downcast_ref::<crate::trip::SetupProbeAuthorizationRefused>();
    let terminal_refusal = refusal.is_some_and(|refusal| refusal.matches_operation(operation_id));
    checked_operation_error_response(
        StatusCode::CONFLICT,
        operation_id,
        error.is::<crate::trip::TripOutcomeUnknown>()
            || error.is::<crate::permissions::ApprovalOutcomeUnknown>()
            || (refusal.is_some() && !terminal_refusal),
        terminal_refusal,
        &format!("{error:#}"),
    )
}

fn command_features(features: &[String], command: &HumanCommand) -> Result<bool, Response> {
    if matches!(
        command,
        HumanCommand::CreateTask {
            starting_branch: Some(_),
            ..
        }
    ) {
        require_operation_feature(
            features,
            protocol::WORKSPACE_SETUP_FEATURE,
            Some(command.operation_id()),
        )?;
    }
    if matches!(
        command,
        HumanCommand::ApproveWorkspaceSetup { .. }
            | HumanCommand::SetStartingBranch { .. }
            | crate::domain::HumanCommand::SetDeliveryRepository { .. }
            | HumanCommand::ResumeReviewCommit { .. }
            | HumanCommand::CleanupWorkspace { .. }
            | HumanCommand::SetCapacity { .. }
            | HumanCommand::SetProviderCapacity { .. }
    ) {
        return Err(human_command_error_response(
            command.operation_id(),
            &anyhow::anyhow!("Review workspace setup in the desktop app."),
        ));
    }
    if matches!(
        command,
        HumanCommand::RequestRecipeScheduleOccurrenceStop { .. }
    ) && !features
        .iter()
        .any(|feature| feature == protocol::SCHEDULE_OCCURRENCE_STOP_INTENT_FEATURE)
    {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error":"Update AgentPane to stop this scheduled occurrence."
            })),
        )
            .into_response());
    }
    if matches!(
        command,
        HumanCommand::AuthorizeRecipeScheduleExecution { .. }
    ) && !features
        .iter()
        .any(|feature| feature == protocol::SCHEDULE_EXECUTION_AUTHORIZATION_FEATURE)
    {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error":"Update AgentPane to review and authorize scheduled execution."
            })),
        )
            .into_response());
    }
    let task_knowledge_command = matches!(
        command,
        HumanCommand::SetTaskKnowledge { .. } | HumanCommand::PrepareNextRunKnowledge { .. }
    );
    if task_knowledge_command
        && !features
            .iter()
            .any(|feature| feature == crate::knowledge::TASK_KNOWLEDGE_FEATURE)
    {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error":"Update AgentPane to prepare task knowledge.",
                "operation_id":command.operation_id(),
                "outcome_unknown":false
            })),
        )
            .into_response());
    }
    if matches!(command, HumanCommand::UpsertSingleAgentRecipe { .. })
        && !features
            .iter()
            .any(|feature| feature == protocol::SINGLE_AGENT_PRESETS_FEATURE)
    {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"Update AgentPane to use Single agent recipes."})),
        )
            .into_response());
    }
    if matches!(
        command,
        HumanCommand::AddTaskComment { .. }
            | HumanCommand::EditGuidance { .. }
            | HumanCommand::CancelGuidance { .. }
    ) && !features
        .iter()
        .any(|f| f == protocol::TASK_INTERACTIONS_FEATURE)
    {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({"error":"Update AgentPane to add comments."})),
        )
            .into_response());
    }
    Ok(task_knowledge_command)
}

fn read_diagnostics(app: &Application) -> Result<Response> {
    let backup = app.backup_schedule.get().map(|_| {
        let summary = backup_summary(app);
        serde_json::json!({
            "outcome":summary.as_ref().map_or("unknown", |s| s.outcome.as_str()),
            "retention_warning":summary.as_ref().and_then(|s| s.retention_warning).unwrap_or(false),
            "durability_warning":summary.as_ref().and_then(|s| s.durability_warning).unwrap_or(false),
            "last_success":summary.and_then(|s| s.last_success)
        })
    });
    app.diagnostics.read_sanitized(500).map(|events| {
        Json(serde_json::json!({"events":events,"scheduled_backup":backup})).into_response()
    })
}

fn runtime_bindings_bytes(app: &Application) -> Result<Vec<u8>> {
    let runtime = crate::trip::CapabilityRuntime::from_store(
        &app.store,
        app.hooks.clone(),
        app.paths.role_socket.clone(),
        app.executable_path().to_owned(),
    );
    #[derive(Serialize)]
    struct RuntimeBindings {
        bindings: Vec<crate::trip::DiagnosticsRuntimeBinding>,
    }
    let bindings = crate::trip::diagnostics_runtime_bindings(&app.store, &runtime)?;
    let body = serde_json::to_vec(&RuntimeBindings { bindings })?;
    if body.len() > MAX_RUNTIME_BINDINGS_RESPONSE_BYTES {
        bail!("Runtime bindings exceed the diagnostics response size limit");
    }
    Ok(body)
}

fn require_knowledge_feature(features: &[String]) -> Result<(), Response> {
    if !features
        .iter()
        .any(|feature| feature == crate::knowledge::TASK_KNOWLEDGE_FEATURE)
    {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error":"Update AgentPane to use project knowledge.",
                "outcome_unknown":false
            })),
        )
            .into_response());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KnowledgeReadRequest {
    project_id: String,
    read: KnowledgeRead,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum KnowledgeRead {
    Search {
        search: crate::domain::KnowledgeSearch,
    },
    Entry {
        entry_id: String,
    },
    Revision {
        entry_id: String,
        revision_id: String,
    },
    Source {
        entry_id: String,
        revision_id: String,
        index: usize,
    },
    History {
        entry_id: String,
        after_version: i64,
    },
    Freshness {
        entry_id: String,
        revision_id: String,
    },
    Manifest {
        manifest_id: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum KnowledgeCommand {
    Mutate {
        request: crate::domain::KnowledgeMutationRequest,
    },
    Revalidate {
        project_id: String,
        operation_id: String,
        entry_id: String,
        revision_id: String,
        expected_version: i64,
        expected_observation: String,
    },
}

#[derive(Serialize)]
struct KnowledgeCommandResult<'a, T> {
    operation_id: &'a str,
    #[serde(flatten)]
    result: T,
}

fn parse_knowledge_body<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    serde_json::from_slice(body).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error":"Review the knowledge request and try again."
            })),
        )
            .into_response()
    })
}

fn knowledge_mutation_error(
    status: StatusCode,
    operation_id: &str,
    outcome_unknown: bool,
) -> Response {
    let error = if outcome_unknown {
        "The knowledge request outcome is unavailable. Refresh and check its outcome before retrying."
    } else if status == StatusCode::SERVICE_UNAVAILABLE {
        "The knowledge request was not started. Try again when the service can accept work."
    } else {
        "The knowledge request was refused. Refresh and review the exact knowledge selection before saving again."
    };
    (
        status,
        Json(serde_json::json!({
            "error":error, "operation_id":operation_id, "outcome_unknown":outcome_unknown
        })),
    )
        .into_response()
}

type KnowledgeBytes = Result<Vec<u8>, (anyhow::Error, bool)>;

fn knowledge_response(
    limit: usize,
    operation_id: Option<&str>,
    result: KnowledgeBytes,
) -> Response {
    let result = match result {
        Ok(bytes) if bytes.len() > limit => Err((
            anyhow!(
                "The knowledge response is too large; narrow the search or open one exact revision"
            ),
            true,
        )),
        result => result,
    };
    match (result, operation_id) {
        (Ok(bytes), _) => ([(header::CONTENT_TYPE, "application/json")], bytes).into_response(),
        (Err((error, after_work)), Some(id)) => {
            // Validation and ownership errors precede commit. A failed commit or
            // unreadable receipt can leave the exact operation unconfirmed.
            let outcome_unknown = after_work || error.is::<serde_json::Error>()
                || matches!(error.downcast_ref::<rusqlite::Error>(), Some(sqlite)
                    if !matches!(sqlite, rusqlite::Error::QueryReturnedNoRows));
            knowledge_mutation_error(StatusCode::CONFLICT, id, outcome_unknown)
        }
        (Err((error, _)), None) => (StatusCode::CONFLICT, Json(serde_json::json!({
            "error":format!("Review the project knowledge selection, refresh its preview and try again. {error:#}")
        }))).into_response(),
    }
}

fn knowledge_read_limit(read: &KnowledgeRead) -> usize {
    match read {
        KnowledgeRead::Manifest { .. } => crate::knowledge::MANIFEST_BYTES,
        KnowledgeRead::Revision { .. } | KnowledgeRead::Source { .. } => {
            crate::knowledge::REVISION_DETAIL_BYTES
        }
        _ => crate::knowledge::PREVIEW_RESPONSE_BYTES,
    }
}

fn knowledge_read_bytes(
    store: &Store,
    project: &str,
    read: KnowledgeRead,
    limit: usize,
) -> Result<Vec<u8>> {
    Ok(match read {
        KnowledgeRead::Search { search } => {
            serde_json::to_vec(&store.knowledge_search(project, &search)?)?
        }
        KnowledgeRead::Entry { entry_id } => {
            serde_json::to_vec(&store.knowledge_entry(project, &entry_id)?)?
        }
        KnowledgeRead::Revision {
            entry_id,
            revision_id,
        } => serde_json::to_vec(&store.knowledge_revision(project, &entry_id, &revision_id)?)?,
        KnowledgeRead::Source {
            entry_id,
            revision_id,
            index,
        } => {
            serde_json::to_vec(&store.knowledge_source(project, &entry_id, &revision_id, index)?)?
        }
        KnowledgeRead::History {
            entry_id,
            after_version,
        } => serde_json::to_vec(&store.knowledge_history(project, &entry_id, after_version)?)?,
        KnowledgeRead::Freshness {
            entry_id,
            revision_id,
        } => bounded_freshness(
            store.knowledge_freshness(project, &entry_id, &revision_id)?,
            limit,
        )?,
        KnowledgeRead::Manifest { manifest_id } => {
            serde_json::to_vec(&store.knowledge_manifest(project, &manifest_id)?)?
        }
    })
}

fn bounded_freshness(
    mut observation: KnowledgeObservation,
    limit: usize,
) -> serde_json::Result<Vec<u8>> {
    let full = serde_json::to_vec(&observation)?;
    if full.len() <= limit || observation.sources.is_empty() {
        return Ok(full);
    }
    drop(full);
    let sources_omitted = observation.sources.len();
    // The fingerprint still identifies the complete observation.
    observation.sources.clear();
    #[derive(Serialize)]
    struct CompactFreshness {
        #[serde(flatten)]
        observation: KnowledgeObservation,
        sources_omitted: usize,
    }
    serde_json::to_vec(&CompactFreshness {
        observation,
        sources_omitted,
    })
}

impl KnowledgeCommand {
    fn operation_id(&self) -> &str {
        match self {
            Self::Mutate { request } => &request.operation_id,
            Self::Revalidate { operation_id, .. } => operation_id,
        }
    }

    fn execute(self, store: &Store) -> KnowledgeBytes {
        let actor = crate::domain::KnowledgeUserActor {
            user_id: "human_control".into(),
        };
        match self {
            KnowledgeCommand::Mutate { request } => {
                let entry = store
                    .knowledge_mutate(&actor, &request)
                    .map_err(|error| (error, false))?;
                serde_json::to_vec(&KnowledgeCommandResult {
                    operation_id: &request.operation_id,
                    result: entry,
                })
                .map_err(|error| (error.into(), true))
            }
            KnowledgeCommand::Revalidate {
                project_id,
                operation_id,
                entry_id,
                revision_id,
                expected_version,
                expected_observation,
            } => {
                let observation = store
                    .knowledge_revalidate(
                        &actor,
                        &project_id,
                        &operation_id,
                        &entry_id,
                        &revision_id,
                        expected_version,
                        &expected_observation,
                    )
                    .map_err(|error| (error, false))?;
                if observation.revision_id != revision_id {
                    return Err((
                        anyhow!("The committed observation does not match the requested revision"),
                        true,
                    ));
                }
                let full = serde_json::to_vec(&KnowledgeCommandResult {
                    operation_id: &operation_id,
                    result: &observation,
                })
                .map_err(|error| (error.into(), true))?;
                if full.len() <= crate::knowledge::PREVIEW_RESPONSE_BYTES {
                    return Ok(full);
                }
                serde_json::to_vec(&serde_json::json!({
                    "kind":"revalidation_confirmed",
                    "operation_id":operation_id,
                    "project_id":project_id,
                    "entry_id":entry_id,
                    "revision_id":observation.revision_id,
                    "fingerprint":observation.fingerprint,
                }))
                .map_err(|error| (error.into(), true))
            }
        }
    }
}

fn require_feature(features: &[String], required: &str) -> Result<(), Response> {
    require_operation_feature(features, required, None)
}

fn require_operation_feature(
    features: &[String],
    required: &str,
    operation_id: Option<&str>,
) -> Result<(), Response> {
    if features.iter().any(|feature| feature == required) {
        return Ok(());
    }
    let error =
        protocol::ProtocolError::new("missing_required_feature", Some(protocol::GENERATION));
    let mut body = serde_json::json!({"error":error.guidance,"protocol_error":error});
    if let Some(id) = operation_id {
        body["operation_id"] = id.into();
        body["outcome_unknown"] = false.into();
    }
    Err((StatusCode::CONFLICT, Json(body)).into_response())
}

fn operation_features(
    features: &[String],
    operation: &WebOperation,
    operation_id: Option<&str>,
) -> Result<(), Response> {
    if let Some(feature) = operation.required_feature() {
        require_operation_feature(features, feature, operation_id)?;
    }
    if matches!(operation, WebOperation::Workflow { command } if command.chat_plan_thread().is_some())
    {
        require_operation_feature(features, protocol::DESKTOP_FEATURE, operation_id)?;
    }
    if matches!(
        operation,
        WebOperation::Workflow {
            command: WorkflowCommand::CreateTask {
                starting_branch: Some(_),
                ..
            } | WorkflowCommand::ConvertIdea {
                starting_branch: Some(_),
                ..
            } | WorkflowCommand::ConvertChatIdea {
                starting_branch: Some(_),
                ..
            }
        }
    ) {
        require_operation_feature(features, protocol::WORKSPACE_SETUP_FEATURE, operation_id)?;
    }
    Ok(())
}

enum OperationSource {
    #[cfg(test)]
    Browser,
    Desktop,
    DesktopRestart {
        reviews: Vec<crate::operations::RestartReview>,
    },
    DesktopSession {
        expected_epoch: String,
    },
    DesktopCheck {
        rerun: Option<(String, i64)>,
        expected_candidate_hash: String,
    },
    DesktopCheckpoint {
        expected_generation_id: String,
    },
}

fn execute_operation(
    app: &Application,
    boot_id: &str,
    operation: WebOperation,
    source: OperationSource,
) -> Result<serde_json::Value> {
    let expected_epoch = match &source {
        OperationSource::DesktopSession { expected_epoch } => Some(expected_epoch.as_str()),
        _ => None,
    };
    match operation {
        WebOperation::RecipeScheduleExecutionPreview { request } => Ok(serde_json::to_value(
            app.store.recipe_schedule_execution_preview(&request)?,
        )?),
        WebOperation::SchedulerRunOnce => app.coordinator_tick(),
        WebOperation::SnapshotFreeze {
            attempt_id,
            snapshot_kind,
        } => {
            app.supervisor.reconcile()?;
            match source {
                #[cfg(test)]
                OperationSource::Browser => app.reviews.freeze(&attempt_id, &snapshot_kind),
                OperationSource::DesktopCheckpoint {
                    expected_generation_id,
                } if snapshot_kind == "checkpoint" => app
                    .reviews
                    .freeze_checkpoint(&attempt_id, &expected_generation_id),
                _ => bail!("The reviewed checkpoint source is required"),
            }
        }
        WebOperation::SnapshotVerify { snapshot_id } => {
            let (verified, missing) = app.reviews.verify_with_missing_files(&snapshot_id)?;
            Ok(serde_json::json!({
                "snapshot_id":snapshot_id, "verified":verified, "missing_files":missing,
                "live_drift":app.reviews.exception_live_drift(&snapshot_id)?
            }))
        }
        WebOperation::RoleDispatch {
            attempt_id,
            role,
            lane,
            prompt,
        } => Ok(serde_json::to_value(match lane {
            Some(lane) => {
                if role != RoleKind::Implementer {
                    bail!("only implementer dispatch accepts a lane")
                }
                app.dispatch_implementation_lane(&attempt_id, &lane, &prompt)?
            }
            None => app.dispatch_attempt_role(&attempt_id, role, &prompt)?,
        })?),
        WebOperation::TripSetupDispatch {
            operation_id,
            attempt_id,
            role,
            fresh_resume_rejection,
        } => {
            let result = app.dispatch_trip_setup_role_with_operation(
                &operation_id,
                &attempt_id,
                role,
                fresh_resume_rejection.as_ref(),
            )?;
            checked_launch_result(
                &result,
                &operation_id,
                None,
                result.attempt_id == attempt_id && result.launch.role == role,
            )
        }
        WebOperation::RuntimeProbeLaunch {
            operation_id,
            admission_id,
            role,
        } => {
            let result = app.dispatch_runtime_probe(&operation_id, &admission_id, role)?;
            checked_launch_result(
                &result,
                &operation_id,
                Some(&admission_id),
                result.launch.role == role,
            )
        }
        WebOperation::RuntimeProbeResume {
            operation_id,
            admission_id,
            role,
        } => {
            let result =
                app.resume_runtime_probe_with_operation(&operation_id, &admission_id, role)?;
            checked_launch_result(
                &result,
                &operation_id,
                Some(&admission_id),
                result.launch.role == role,
            )
        }
        WebOperation::GuidanceDeliver { guidance_id } => app.roles.deliver_guidance(&guidance_id),
        WebOperation::SwitchRoleRequest {
            operation_id,
            attempt_id,
            role,
            old_generation_id,
            settings_revision,
            snapshot_id,
            handoff,
            expected_task_version,
        } => {
            let intent_id = app.request_role_switch(
                &operation_id,
                &attempt_id,
                &role,
                &old_generation_id,
                settings_revision,
                &snapshot_id,
                handoff,
                expected_task_version,
            )?;
            let mut result = serde_json::json!({"intent_id":intent_id,"state":"stopping_old"});
            if matches!(source, OperationSource::Desktop) {
                if intent_id.trim().is_empty() {
                    bail!("The role switch receipt has no intent ID")
                }
                result["operation_id"] = operation_id.into();
            }
            Ok(result)
        }
        WebOperation::SwitchRoleFinish { intent_id } => app.roles.finish_switch(&intent_id),
        WebOperation::RoleResume {
            operation_id,
            session_id,
            prompt,
        } => {
            let result = app.resume_role_session_at_epoch(
                &operation_id,
                &session_id,
                &prompt,
                expected_epoch,
            )?;
            checked_launch_result(
                &result,
                &operation_id,
                None,
                result.session_id == session_id,
            )
        }
        WebOperation::RestartResume {
            operation_id,
            session_ids,
        } => match source {
            OperationSource::DesktopRestart { reviews } => app.resume_reviewed_restart_sessions(
                &operation_id,
                session_ids
                    .as_deref()
                    .context("Review the selected sessions again.")?,
                &reviews,
            ),
            _ => app.resume_restart_sessions(&operation_id, session_ids.as_deref()),
        },
        WebOperation::CheckRun {
            operation_id,
            attempt_id,
            suite_name,
            check_id,
        } => match (check_id, suite_name) {
            (Some(check), None) => match source {
                OperationSource::DesktopCheck {
                    expected_candidate_hash,
                    rerun,
                } => app.checks.run_selected_request(
                    &operation_id,
                    &attempt_id,
                    &check,
                    Some(&expected_candidate_hash),
                    rerun
                        .as_ref()
                        .map(|(id, revision)| (id.as_str(), *revision)),
                ),
                #[cfg(test)]
                OperationSource::Browser => {
                    app.checks
                        .run_selected_browser(&operation_id, &attempt_id, &check)
                }
                _ => bail!("The reviewed check candidate is required"),
            },
            (None, Some(suite)) => app.checks.run_configured(&attempt_id, &suite),
            _ => bail!(
                "check run requires exactly one selected check_id; suite_name is history-only"
            ),
        },
        WebOperation::LegacyPreview { source } => {
            Ok(serde_json::to_value(crate::import::preview(&source)?)?)
        }
        WebOperation::LegacyImport {
            operation_id,
            project_id,
            expected_project_version,
            source,
            expected_source_hash,
        } => crate::import::apply(
            &app.store,
            &operation_id,
            &project_id,
            expected_project_version,
            &source,
            &expected_source_hash,
        ),
        WebOperation::Transcript {
            session_id,
            after_epoch,
            after_sequence,
            limit_bytes,
        } => {
            app.store.session_json(&session_id)?;
            Ok(serde_json::to_value(crate::transcript::read_frames(
                &app.paths.transcripts,
                &session_id,
                after_epoch.as_deref(),
                after_sequence,
                limit_bytes.min(1024 * 1024),
            )?)?)
        }
        WebOperation::CmuxView {
            operation_id,
            session_id,
        } => Ok(serde_json::to_value(crate::cmux::view_at_epoch(
            app,
            boot_id,
            &operation_id,
            &session_id,
            expected_epoch,
        )?)?),
        WebOperation::CmuxSetKeyboardControl {
            operation_id,
            session_id,
            surface_route_id,
            expected_binding_revision,
            expected_control_revision,
            action,
        } => Ok(serde_json::to_value(crate::cmux::set_keyboard_control(
            app,
            boot_id,
            &operation_id,
            &session_id,
            &surface_route_id,
            expected_binding_revision,
            expected_control_revision,
            action,
        )?)?),
        WebOperation::CmuxDiscardUnknown {
            operation_id,
            surface_route_id,
            session_id,
        } => Ok(serde_json::to_value(crate::cmux::discard_unknown_surface(
            app,
            boot_id,
            &operation_id,
            &surface_route_id,
            &session_id,
        )?)?),
        WebOperation::Interrupt { session_id } => {
            app.supervisor.interrupt(&session_id)?;
            Ok(serde_json::json!({"interrupt_requested":true}))
        }
        WebOperation::CapabilityRecordProof { proof } => app.store.record_capability_proof(&proof),
        WebOperation::CapabilityRecordFunctionalProof { proof } => {
            app.record_functional_main_checkout_proof(&proof)
        }
        WebOperation::HistoryPage {
            session_id,
            transcript_epoch,
            after_sequence,
            limit_bytes,
        } => {
            app.store.session_json(&session_id)?;
            Ok(serde_json::to_value(crate::transcript::read_history_page(
                &app.paths.transcripts,
                &session_id,
                &transcript_epoch,
                after_sequence,
                limit_bytes,
            )?)?)
        }
        WebOperation::HistoryExportText {
            session_id,
            transcript_epoch,
        } => {
            app.store.session_json(&session_id)?;
            let export = crate::transcript::write_history_export(
                &app.paths.transcripts,
                &app.paths.artifacts,
                &session_id,
                &transcript_epoch,
            )?;
            Ok(serde_json::json!({
                "session_id": session_id,
                "transcript_epoch": transcript_epoch,
                "export_hash": export.export_hash,
                "high_water_sequence": export.high_water_sequence,
                "retention": export.retention,
                "text": export.text,
            }))
        }
        WebOperation::HistoryPaneOpen {
            operation_id,
            session_id,
            transcript_epoch,
            acknowledged_unknown_view_id,
        } => Ok(serde_json::to_value(crate::cmux::open_history_pane(
            app,
            boot_id,
            &crate::store::HistoryPaneRequest {
                operation_id: &operation_id,
                session_id: &session_id,
                transcript_epoch: &transcript_epoch,
                acknowledged_unknown_view_id: acknowledged_unknown_view_id.as_deref(),
            },
        )?)?),
        WebOperation::HistoryPaneViews {
            session_id,
            transcript_epoch,
        } => Ok(serde_json::to_value(
            app.store
                .history_pane_views(&session_id, &transcript_epoch)?,
        )?),
        WebOperation::ProviderValidationPreview { selections } => {
            Ok(serde_json::to_value(app.preview_provider_validation(
                &crate::domain::ProviderValidationPreviewRequest { selections },
            )?)?)
        }
        WebOperation::ProviderValidationStart {
            operation_id,
            preview_hash,
            selections,
            authorize_model_calls,
            max_model_calls,
        } => Ok(serde_json::to_value(app.start_provider_validation(
            &crate::domain::ProviderValidationStartRequest {
                operation_id,
                preview_hash,
                selections,
                authorize_model_calls,
                max_model_calls,
            },
        )?)?),
        WebOperation::ProviderValidationReconcile {
            operation_id,
            preview_hash,
            selections,
            authorize_model_calls,
            max_model_calls,
        } => Ok(serde_json::to_value(
            app.reconcile_provider_validation_start(
                &crate::domain::ProviderValidationStartRequest {
                    operation_id,
                    preview_hash,
                    selections,
                    authorize_model_calls,
                    max_model_calls,
                },
            )?,
        )?),
        WebOperation::ProviderValidationInspect { batch_id } => Ok(serde_json::to_value(
            app.inspect_provider_validation(&batch_id)?,
        )?),
        WebOperation::ProviderValidationCancel { batch_id } => Ok(serde_json::to_value(
            app.cancel_provider_validation(&batch_id)?,
        )?),
        WebOperation::Workflow { command } => {
            if command.chat_plan_thread().is_some() && !matches!(source, OperationSource::Desktop) {
                bail!("Chat plans require the paired desktop app.")
            }
            let result = app.execute_workflow_command(&command).map_err(|error| {
                if matches!(source, OperationSource::Desktop) {
                    app.desktop_workflow_error(&command, error)
                } else {
                    error
                }
            })?;
            Ok(serde_json::to_value(result)?)
        }
    }
}

fn checked_launch_result(
    result: &crate::domain::ValidationLaunchResult,
    operation_id: &str,
    admission_id: Option<&str>,
    target_matches: bool,
) -> Result<serde_json::Value> {
    if !target_matches {
        return Err(crate::trip::outcome_unknown(anyhow!(
            "The launch result does not match the requested target"
        )));
    }
    // The operation owner verifies the request before returning a successful
    // launch or replay. The response fields are outside the stored result.
    #[derive(Serialize)]
    struct BoundLaunch<'a> {
        #[serde(flatten)]
        launch: &'a crate::domain::ValidationLaunchResult,
        operation_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        admission_id: Option<&'a str>,
    }
    serde_json::to_value(BoundLaunch {
        launch: result,
        operation_id,
        admission_id,
    })
    .map_err(|error| crate::trip::outcome_unknown(error.into()))
}

fn web_operation_response(
    app: &Application,
    checked_operation_id: Option<&str>,
    result: std::result::Result<Result<serde_json::Value>, tokio::task::JoinError>,
) -> Response {
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            let message = format!("The request may already have been applied. Refresh and check before retrying. Operation worker interrupted: {error}");
            if let Some(id) = checked_operation_id {
                return checked_operation_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    id,
                    true,
                    false,
                    &message,
                );
            }
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({
                    "error": message,
                    "outcome_unknown": true,
                })),
            )
                .into_response();
        }
    };
    match result {
        Ok(value) => Json(serde_json::json!({"result":value})).into_response(),
        Err(error) => {
            let _ = app.diagnostics.record(
                "warn",
                "web.operation.rejected",
                "server",
                "rejected",
                None,
                serde_json::json!({"cause":format!("{error:#}")}),
            );
            if let Some(id) = checked_operation_id {
                let refusal = error.downcast_ref::<crate::operations::CheckedOperationRefused>();
                let refused = refusal.is_some();
                let message = if refused || error.is::<crate::trip::TripOutcomeUnknown>() {
                    format!("{error:#}")
                } else {
                    format!("The request outcome could not be confirmed. Refresh and check before retrying. Technical details: {error:#}")
                };
                return checked_operation_error_response(
                    StatusCode::CONFLICT,
                    id,
                    !refused,
                    refusal.is_some_and(|refusal| refusal.confirms_terminal_refusal(id)),
                    &message,
                );
            }
            let mut body = serde_json::json!({"error":format!("{error:#}")});
            if error.is::<crate::trip::TripOutcomeUnknown>() {
                body["outcome_unknown"] = serde_json::Value::Bool(true);
            }
            (StatusCode::CONFLICT, Json(body)).into_response()
        }
    }
}

fn checked_operation_error_response(
    status: StatusCode,
    operation_id: &str,
    outcome_unknown: bool,
    terminal_refusal: bool,
    message: &str,
) -> Response {
    let mut body = serde_json::json!({
        "error":message, "operation_id":operation_id, "outcome_unknown":outcome_unknown
    });
    if terminal_refusal {
        body["terminal_refusal"] = serde_json::Value::Bool(true);
    }
    (status, Json(body)).into_response()
}

fn append_startup_event(paths: &InstancePaths, record: &InstanceRecord) -> Result<()> {
    use std::io::Write;
    let path = paths.logs.join("agentpane.jsonl");
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    let event = serde_json::json!({
        "schema": 1, "timestamp": chrono::Utc::now().to_rfc3339(), "severity": "info",
        "event_code": "service.started", "component": "server", "outcome": "success",
        "instance_id": record.instance_id.clone(), "boot_id": record.boot_id.clone(), "version": crate::VERSION,
        "data_dir": paths.root.to_string_lossy(), "address": record.address.clone()
    });
    writeln!(file, "{}", event)?;
    file.flush()?;
    Ok(())
}
#[derive(serde::Deserialize)]
struct ActivityQuery {
    cursor: Option<String>,
}

#[cfg(test)]
#[path = "../tests/support/project_setup.rs"]
mod project_setup_fixture;

#[cfg(test)]
pub(crate) mod web_operation_tests {
    include!("server/operation_test_support.rs");
    use crate::config::InstancePaths;
    use crate::domain::{AttachmentBinding, ProcessIdentity};
    use crate::store::Store;
    use axum::http::HeaderValue;
    use rusqlite::params;

    #[test]
    fn functional_main_proof_web_transport_keeps_the_contract_explicit() {
        let request = serde_json::json!({
            "kind": "capability_record_functional_proof",
            "proof": {
                "qualification_contract": "functional-v2",
                "operation_id": "publish",
                "session_id": "session",
                "evidence_reference": "native-reference",
                "main": {
                    "observation_request_hash": "request",
                    "native_command": "/bin/cat -- '/owned/challenge'",
                    "native_session_id": "native",
                    "role_generation_id": "generation",
                    "observation": {
                        "status": "passed",
                        "binding_hash": "binding",
                        "challenge": "nonce",
                        "session_mode": "retained"
                    }
                }
            }
        });
        let parsed: WebOperation = serde_json::from_value(request.clone()).unwrap();
        let WebOperation::CapabilityRecordFunctionalProof { proof } = parsed else {
            panic!("functional proof must retain its dedicated web operation");
        };
        assert_eq!(proof.operation_id, "publish");
        assert_eq!(serde_json::to_value(proof).unwrap(), request["proof"]);

        let mut wrong = request.clone();
        wrong["kind"] = "capability_record_proof".into();
        assert!(serde_json::from_value::<WebOperation>(wrong).is_err());
        let mut unknown = request;
        unknown["proof"]["qualification_contract"] = "functional-v3".into();
        assert!(serde_json::from_value::<WebOperation>(unknown).is_err());

        let mut legacy = serde_json::json!({"kind":"capability_record_proof","proof":{
            "operation_id":"legacy","session_id":"session","evidence_reference":"native-reference",
            "direct_write_denied":true,"compound_denied":true,"redirect_denied":true,
            "sentinel_relative_path":"sentinel","native_resume_session_id":"native","history_nonce":"nonce"}});
        let parsed: WebOperation = serde_json::from_value(legacy.clone()).unwrap();
        let WebOperation::CapabilityRecordProof { proof } = parsed else {
            panic!("legacy proof must retain its original web operation");
        };
        assert_eq!(proof.operation_id, "legacy");
        legacy["proof"]["qualification_contract"] = "functional-v2".into();
        assert!(serde_json::from_value::<WebOperation>(legacy.clone()).is_err());
        let mut wrong = legacy.clone();
        wrong["kind"] = "capability_record_functional_proof".into();
        assert!(serde_json::from_value::<WebOperation>(wrong).is_err());
        legacy["proof"]["qualification_contract"] = "functional-v3".into();
        assert!(serde_json::from_value::<WebOperation>(legacy).is_err());
    }

    #[test]
    fn scheduled_backup_admission_is_single_flight_and_restart_waits_a_future_interval() {
        let boot = Instant::now();
        let interval = Duration::from_secs(3600);
        let due = boot + interval;
        assert!(!backup_due(boot, due, false, false, false));
        assert!(!backup_due(
            due - Duration::from_nanos(1),
            due,
            false,
            false,
            false
        ));
        let late = boot + interval * 12;
        assert!(backup_due(late, due, false, false, false));
        for (in_flight, draining, held) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            assert!(!backup_due(late, due, in_flight, draining, held));
        }
        assert!(
            !backup_due(late, late + interval, false, false, false),
            "restart recreates a future-only schedule"
        );
    }

    #[tokio::test]
    async fn scheduled_backup_failed_attempt_waits_from_completion_without_catch_up() {
        let (root, app, _, _) = server_test_application();
        let boot = Instant::now();
        let interval = Duration::from_secs(3600);
        let finished = boot + interval * 12;
        let mut backup = ScheduledBackup {
            join_failed: false,
            interval,
            destination: root.with_extension("backups"),
            next_due: boot + interval,
            worker: Some(tokio::spawn(async move {
                (finished, Err(anyhow!("storage unavailable")))
            })),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        backup.reap(&app).await;
        assert!(!backup_due(
            finished,
            backup.next_due,
            backup.worker.is_some(),
            false,
            false
        ));
        assert!(!backup_due(
            finished + interval - Duration::from_nanos(1),
            backup.next_due,
            false,
            false,
            false
        ));
        assert!(backup_due(
            finished + interval,
            backup.next_due,
            false,
            false,
            false
        ));
        let events = app.diagnostics.read_sanitized(100).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event["event_code"] == "backup.finished")
                .count(),
            1
        );
        assert!(!backup.destination.exists());
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn shutdown_retains_late_control_listener_and_cancelled_workers() {
        let workers = Semaphore::new(1);
        let stops = Semaphore::new(1);
        let state = Semaphore::new(1);
        let pools = [(&workers, 1), (&stops, 1), (&state, 1)];
        let (release, waiting) = tokio::sync::oneshot::channel();
        let control = tokio::spawn(async move { waiting.await.unwrap() });
        let finish = finish_request_workers(control, Duration::ZERO, &pools);
        tokio::pin!(finish);
        let guard = Duration::from_millis(50);
        assert!(tokio::time::timeout(guard, &mut finish).await.is_err());

        let running = workers.try_acquire().unwrap();
        release.send(()).unwrap();
        assert!(tokio::time::timeout(guard, &mut finish).await.is_err());
        let stop = stops.try_acquire().unwrap();
        drop(running);
        assert!(tokio::time::timeout(guard, &mut finish).await.is_err());
        let read = state.try_acquire().unwrap();
        drop(stop);
        assert!(tokio::time::timeout(guard, &mut finish).await.is_err());
        drop(read);
        let error = tokio::time::timeout(Duration::from_secs(2), finish)
            .await
            .unwrap()
            .unwrap();
        assert!(error.contains("deadline"));
    }

    #[tokio::test]
    async fn scheduled_backup_shutdown_joins_actual_worker_before_releasing_offline_ownership() {
        let (root, app, _, _) = server_test_application();
        let destination = root.with_extension("backups");
        let lock = Arc::new(InstanceLock::acquire(&app.paths).unwrap());
        let worker_lock = lock.clone();
        let worker_app = app.clone();
        let worker_destination = destination.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut control = OnlineBackupControl::new(cancelled.clone());
        let pinned = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let hook_pinned = pinned.clone();
        let hook_release = release.clone();
        let first = AtomicBool::new(true);
        control.copy_hook = Some(Arc::new(move || {
            if first.swap(false, AtomicOrdering::SeqCst) {
                hook_pinned.wait();
                hook_release.wait();
            }
        }));
        let worker = tokio::task::spawn_blocking(move || {
            let result =
                run_scheduled_backup(&worker_app, worker_lock, &worker_destination, &control);
            (Instant::now(), result)
        });
        pinned.wait();
        let mut backup = ScheduledBackup {
            join_failed: false,
            interval: Duration::from_secs(3600),
            destination: destination.clone(),
            next_due: Instant::now(),
            worker: Some(worker),
            cancelled: cancelled.clone(),
        };
        backup
            .tick(&app, &lock, Instant::now() + Duration::from_secs(24 * 3600))
            .await;
        assert_eq!(
            app.diagnostics
                .read_sanitized(100)
                .unwrap()
                .iter()
                .filter(|event| event["event_code"] == "backup.started")
                .count(),
            1,
            "late ticks must not launch a second actual worker"
        );
        cancelled.store(true, AtomicOrdering::SeqCst);
        backup
            .tick(&app, &lock, Instant::now() + Duration::from_secs(24 * 3600))
            .await;
        drop(lock);
        assert!(crate::database::backup(&app.paths, Some(&destination))
            .unwrap_err()
            .to_string()
            .contains("another AgentPane instance"));
        assert!(crate::database::restore(&app.paths, &destination)
            .unwrap_err()
            .to_string()
            .contains("another AgentPane instance"));
        let finish_app = app.clone();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let finish = tokio::spawn(async move {
            entered_tx.send(()).unwrap();
            backup.finish(&finish_app).await;
        });
        entered_rx.await.unwrap();
        assert!(
            !finish.is_finished(),
            "shutdown must await the paused blocking worker"
        );
        assert!(!destination.exists());
        release.wait();
        finish.await.unwrap();
        drop(InstanceLock::acquire(&app.paths).unwrap());
        let events: Vec<_> = app
            .diagnostics
            .read_sanitized(100)
            .unwrap()
            .into_iter()
            .filter(|event| event["component"] == "database_backup")
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["event_code"], "backup.started");
        assert_eq!(events[1]["outcome"], "unpublished");
        assert!(events[1]["detail"]["cause"]
            .as_str()
            .unwrap()
            .contains("cancelled"));
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn scheduled_backup_restore_hold_and_draining_have_no_copy_effects() {
        let (root, app, _, _) = server_test_application();
        let lock = Arc::new(InstanceLock::acquire(&app.paths).unwrap());
        let destination = root.with_extension("backups");
        let mut backup = ScheduledBackup {
            join_failed: false,
            interval: Duration::from_secs(3600),
            destination: destination.clone(),
            next_due: Instant::now(),
            worker: None,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        app.store.lock().unwrap().execute_batch(
            "INSERT INTO recovery_records(id,state,detail_json,created_at,updated_at)
             VALUES('database-restore-hold','attention_required','{}','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');"
        ).unwrap();
        backup.tick(&app, &lock, Instant::now()).await;
        assert!(backup.worker.is_none());
        assert!(!destination.exists());
        let control = OnlineBackupControl::new(backup.cancelled.clone());
        assert!(
            run_scheduled_backup(&app, lock.clone(), &destination, &control)
                .err()
                .unwrap()
                .to_string()
                .contains("suppressed")
        );
        assert!(!destination.exists());
        app.store.lock().unwrap().execute_batch(
            "DELETE FROM recovery_records WHERE id='database-restore-hold'; DELETE FROM sessions;"
        ).unwrap();
        app.store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
             VALUES('chat','epoch','Private','/synthetic','key','boot','held','Waiting')",
                [],
            )
            .unwrap();
        assert!(
            run_scheduled_backup(&app, lock.clone(), &destination, &control)
                .err()
                .unwrap()
                .to_string()
                .contains("Close and verify all chats")
        );
        assert!(!destination.exists());
        assert_eq!(app.drain_status().unwrap()["quiescent"], false);
        app.backup_schedule.set("synthetic".into()).unwrap();
        let due = Instant::now();
        backup.worker = Some(tokio::spawn(
            async move { (due, Err(ChatDelay::Open.into())) },
        ));
        backup.reap(&app).await;
        assert_eq!(backup.next_due, due + CHAT_RECHECK);
        assert_eq!(backup_summary(&app).unwrap().outcome, "chat_deferred");
        assert!(!backup_due(due, backup.next_due, false, false, false));
        app.store
            .lock()
            .unwrap()
            .execute("UPDATE chats SET state='closed'", [])
            .unwrap();
        let admission = app.chats.admission.lock().unwrap();
        let busy = run_scheduled_backup(&app, lock.clone(), &destination, &control);
        assert!(busy.is_err_and(|error| error.is::<ChatDelay>()));
        drop(admission);
        assert!(!destination.exists());
        app.store
            .lock()
            .unwrap()
            .execute("UPDATE chats SET state='held'", [])
            .unwrap();
        backup.tick(&app, &lock, due + CHAT_RECHECK).await;
        backup.reap(&app).await;
        assert!(!destination.exists());
        assert_eq!(backup_summary(&app).unwrap().outcome, "chat_deferred");
        app.store
            .lock()
            .unwrap()
            .execute("UPDATE chats SET state='closed'", [])
            .unwrap();
        let retry = backup.next_due;
        backup.tick(&app, &lock, retry).await;
        backup.reap(&app).await;
        let published = backup_summary(&app).unwrap();
        assert!(published.last_success.is_some());
        assert!(!backup_due(
            Instant::now(),
            backup.next_due,
            false,
            false,
            false
        ));
        let uncertain = PublishedBackup {
            snapshot: serde_json::json!({"operation_id":uuid::Uuid::new_v4().to_string()}),
            publication: BackupPublication::DurabilityUnconfirmed("synthetic".into()),
        };
        record_backup_outcome(&app, Ok(uncertain));
        assert_eq!(
            backup_summary(&app).unwrap().last_success,
            published.last_success
        );
        save_backup_summary(&app, "chat_deferred", None).unwrap();
        save_backup_summary(&app, "scheduled", None).unwrap();
        assert_eq!(backup_summary(&app).unwrap().durability_warning, Some(true));
        let warning_id = uuid::Uuid::new_v4().to_string();
        record_backup_outcome(
            &app,
            Ok(PublishedBackup {
                snapshot: serde_json::json!({"operation_id":warning_id}),
                publication: BackupPublication::RetentionWarning("synthetic".into()),
            }),
        );
        let retained = backup_summary(&app).unwrap();
        assert_eq!(
            retained.last_operation.as_deref(),
            Some(warning_id.as_str())
        );
        assert!(retained.durability_warning.is_none());
        save_backup_summary(&app, "scheduled", None).unwrap();
        record_backup_outcome(&app, Err(ChatDelay::Open.into()));
        for _ in 0..501 {
            record_backup_event(
                &app,
                "info",
                "backup.configuration",
                "configured",
                None,
                serde_json::json!({}),
            );
        }
        let after_rotation = backup_summary(&app).unwrap();
        assert_eq!(after_rotation.outcome, "chat_deferred");
        assert_eq!(after_rotation.last_success, retained.last_success);
        assert_eq!(after_rotation.retention_warning, Some(true));
        // Use a regular file in place of the destination directory.
        std::fs::remove_dir_all(&destination).unwrap();
        std::fs::write(&destination, b"not a directory").unwrap();
        let next = backup.next_due;
        let before = Instant::now();
        backup.tick(&app, &lock, next).await;
        backup.reap(&app).await;
        let failed = backup_summary(&app).unwrap();
        assert_eq!(failed.outcome, "unpublished");
        assert_eq!(failed.last_success, retained.last_success);
        assert_eq!(failed.retention_warning, Some(true));
        assert!(backup.next_due >= before + backup.interval);
        assert_eq!(std::fs::read(&destination).unwrap(), b"not a directory");
        std::fs::remove_file(&destination).unwrap();
        app.begin_drain().unwrap();
        assert!(app.is_draining());
        backup.tick(&app, &lock, Instant::now()).await;
        assert!(backup.worker.is_none());
        assert!(run_scheduled_backup(&app, lock.clone(), &destination, &control).is_err());
        assert!(!destination.exists());
        drop(lock);
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn serve_refuses_other_schema_before_creating_runtime_files() -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;

        for version in [1, 2, 3, 4, 5, 7] {
            let root =
                std::env::temp_dir().join(format!("agentpane-schema-{}", uuid::Uuid::new_v4()));
            let paths = InstancePaths::resolve(Some(root))?;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&paths.state)?;
            Store::open(&paths.database)?
                .lock()?
                .pragma_update(None, "user_version", version)?;
            let bytes = std::fs::read(&paths.database)?;
            let error = serve(paths.clone(), BackupOptions::default())
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .starts_with(&format!("unsupported database schema version {version};")),
                "{error:#}"
            );
            assert_eq!(std::fs::read(&paths.database)?, bytes);
            assert_eq!(std::fs::read_dir(&paths.state)?.count(), 1);
            assert!(!paths.runtime.try_exists()?);
            assert!(!paths.socket_dir.try_exists()?);
            std::fs::remove_dir_all(paths.root)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn serve_rejects_backup_overlap_before_creating_instance_or_opening_database() {
        let root =
            std::env::temp_dir().join(format!("agentpane-startup-backup-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root)).unwrap();
        let options = BackupOptions {
            every_hours: Some(1),
            directory: Some(paths.root.join("backups")),
        };
        let error = serve(paths.clone(), options).await.unwrap_err();
        assert!(error.to_string().contains("overlap"));
        assert!(!paths.root.exists());
    }

    #[tokio::test]
    async fn socket_bind_recovers_missing_directory_and_refuses_unsafe_paths() -> Result<()> {
        use std::fs;
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

        let (root, app, _, _) = server_test_application();
        let paths = &app.paths;
        fs::remove_dir(&paths.socket_dir)?;
        let listeners = bind_local_sockets(&app)?;
        assert_eq!(fs::metadata(&paths.socket_dir)?.mode() & 0o777, 0o700);
        assert_eq!(
            listeners.0.local_addr()?.as_pathname(),
            Some(paths.control_socket.as_path())
        );
        assert_eq!(
            listeners.1.local_addr()?.as_pathname(),
            Some(paths.role_socket.as_path())
        );
        drop(listeners);

        let original = fs::metadata(&paths.control_socket)?.ino();
        fs::set_permissions(&paths.socket_dir, fs::Permissions::from_mode(0o755))?;
        let error = bind_local_sockets(&app).unwrap_err();
        assert!(error.to_string().contains("group/world permissions"));
        assert_eq!(fs::metadata(&paths.control_socket)?.ino(), original);
        fs::remove_dir_all(&paths.socket_dir)?;

        symlink(&paths.runtime, &paths.socket_dir)?;
        let error = bind_local_sockets(&app).unwrap_err();
        assert!(error.to_string().contains("must not be a symlink"));
        assert!(!paths.runtime.join("control.sock").exists());
        fs::remove_file(&paths.socket_dir)?;
        drop(app);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn online_backup_rechecks_repository_privacy_and_instance_lock_identity() {
        use std::os::unix::fs::PermissionsExt;
        let (root, app, _, _) = server_test_application();
        let lock = Arc::new(InstanceLock::acquire(&app.paths).unwrap());
        let destination = root.with_extension("backups");
        crate::database::validate_online_backup_destination(&app.paths, &lock, &destination)
            .unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(crate::database::backup_online(
            &app.paths,
            lock.clone(),
            &destination,
            &OnlineBackupControl::new(Arc::new(AtomicBool::new(false)))
        )
        .is_err());
        assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 0);
        std::fs::set_permissions(&destination, std::fs::Permissions::from_mode(0o700)).unwrap();
        app.store
            .lock()
            .unwrap()
            .execute(
                "UPDATE projects SET repository_path=?1 WHERE id='project'",
                [destination.to_str().unwrap()],
            )
            .unwrap();
        let error =
            crate::database::validate_online_backup_destination(&app.paths, &lock, &destination)
                .unwrap_err();
        assert!(error.to_string().contains("registered repository"));
        let other_paths = InstancePaths::resolve(Some(root.with_extension("other"))).unwrap();
        other_paths.create().unwrap();
        let other_lock = Arc::new(InstanceLock::acquire(&other_paths).unwrap());
        let error = crate::database::backup_online(
            &app.paths,
            other_lock.clone(),
            &destination,
            &OnlineBackupControl::new(Arc::new(AtomicBool::new(false))),
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("instance lock"));
        assert_eq!(std::fs::read_dir(&destination).unwrap().count(), 0);
        drop(other_lock);
        drop(lock);
        drop(app);
        std::fs::remove_dir_all(other_paths.root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(destination).unwrap();
    }

    pub(crate) fn server_test_application() -> (
        std::path::PathBuf,
        Application,
        AttachmentBinding,
        AttachmentBinding,
    ) {
        let (root, paths, store) = server_test_store();
        let connection = store.lock().unwrap();
        connection.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('project','project','/tmp/project','server-boundary-project','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('task','project','task','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('attempt','task','context','planning','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )
        .unwrap();
        drop(connection);
        let app = Application::new(paths, store, std::env::current_exe().unwrap()).unwrap();
        let target = seed_binding(&app, "manager", 1, "target");
        let other = seed_binding(&app, "explorer", 2, "other");
        (root, app, target, other)
    }

    fn server_test_store() -> (std::path::PathBuf, InstancePaths, Store) {
        let root = std::env::temp_dir().join(format!(
            "agentpane-server-cmux-boundary-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let paths = InstancePaths::resolve(Some(root.clone())).unwrap();
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        (root, paths, store)
    }

    pub(crate) fn server_test_repository(
        root: &std::path::Path,
        files: usize,
    ) -> crate::workspace::RepositoryInfo {
        let path = root.join("fixture-repository");
        std::fs::create_dir(&path).unwrap();
        for index in 0..files {
            std::fs::write(
                path.join(format!("file-{index}")),
                "Exact source evidence\n",
            )
            .unwrap();
        }
        let git = |arguments: &[&str]| {
            let mut command = std::process::Command::new("git");
            command.current_dir(&path).args(arguments);
            for (key, _) in std::env::vars_os() {
                if key.as_encoded_bytes().starts_with(b"GIT_") {
                    command.env_remove(key);
                }
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "-q", "-b", "main"]);
        let message = "fixture";
        assert!(!message.contains(['\n', '\r', ':']));
        let mut commit = vec![
            "-c",
            "user.useConfigOnly=true",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            message,
        ];
        if files == 0 {
            commit.push("--allow-empty");
        } else {
            git(&["add", "--", "."]);
        }
        git(&commit);
        assert_eq!(git(&["log", "-1", "--format=%B"]).trim(), message);
        crate::workspace::inspect(&path).unwrap()
    }

    pub(crate) fn seed_binding(
        app: &Application,
        role: &str,
        generation: i64,
        suffix: &str,
    ) -> AttachmentBinding {
        let binding = AttachmentBinding {
            session_id: uuid::Uuid::new_v4().to_string(),
            role_generation_id: uuid::Uuid::new_v4().to_string(),
            transcript_epoch: uuid::Uuid::new_v4().to_string(),
            process: ProcessIdentity {
                pid: 9000 + generation as u32,
                process_group_id: 9000 + generation as i32,
                native_start_marker: format!("server-boundary-{suffix}"),
                observed_started_at: "2026-01-01T00:00:00Z".to_owned(),
            },
        };
        let connection = app.store.lock().unwrap();
        connection
            .execute(
                "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                 VALUES(?1,'attempt',?2,'codex',?3,1,'running',?4,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![
                    binding.role_generation_id,
                    role,
                    generation,
                    format!("server-boundary-authority-{suffix}"),
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
                                      process_identity_json,transcript_epoch,created_at,updated_at)
                 VALUES(?1,?2,'codex','running','{}','fixture',?3,?4,
                        '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![
                    binding.session_id,
                    binding.role_generation_id,
                    serde_json::to_string(&binding.process).unwrap(),
                    binding.transcript_epoch,
                ],
            )
            .unwrap();
        binding
    }

    fn open_persistent_surface(
        app: &Application,
        service_boot_id: &str,
        binding: &AttachmentBinding,
    ) -> crate::domain::CmuxSessionSurface {
        let (workspace, created) = app
            .store
            .reserve_cmux_task_workspace(service_boot_id, "task")
            .unwrap();
        assert!(created);
        let (reserved, created) = app
            .store
            .reserve_cmux_session_surface(service_boot_id, &workspace.id, binding)
            .unwrap();
        assert!(created);
        assert!(app
            .store
            .claim_cmux_task_workspace_create(&workspace.id, &reserved.id, service_boot_id)
            .unwrap());
        let opened = app
            .store
            .mark_cmux_workspace_and_initial_surface_open(
                &workspace.id,
                &reserved.id,
                service_boot_id,
                &uuid::Uuid::new_v4().to_string(),
                &uuid::Uuid::new_v4().to_string(),
            )
            .unwrap();
        app.store
            .mark_cmux_session_surface_connected(
                &opened.id,
                service_boot_id,
                binding,
                opened.binding_revision,
            )
            .unwrap()
    }

    fn browser_state(app: Application) -> (WebState, HeaderMap, watch::Sender<bool>) {
        let browser_secret = "server-boundary-browser-session";
        let api_token = "ab".repeat(32);
        let (shutdown_tx, _) = watch::channel(false);
        let (session_cookie, session_cookie_id_name) =
            browser_session_cookie_names(&app.paths.root);
        let state = WebState {
            boot_id: app.service_boot_id().to_owned(),
            session_cookie,
            session_cookie_id_name,
            app,
            instance_id: "server-boundary-instance".to_owned(),
            allowed_hosts: vec!["server-boundary.test".to_owned()],
            browser_sessions: Arc::new(Mutex::new(VecDeque::from([BrowserSession::new(
                browser_secret,
                &api_token,
            )]))),
        };
        let mut headers = HeaderMap::new();
        headers.insert(protocol::HTTP_HEADER, HeaderValue::from_static(
            r#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1"]}"#));
        headers.insert(
            header::HOST,
            HeaderValue::from_static("server-boundary.test"),
        );
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{}={browser_secret}", state.session_cookie)).unwrap(),
        );
        headers.insert(SESSION_HEADER, HeaderValue::from_str(&api_token).unwrap());
        (state, headers, shutdown_tx)
    }

    async fn knowledge_response_json(response: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(
            response.into_body(),
            crate::knowledge::PREVIEW_RESPONSE_BYTES,
        )
        .await
        .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn fixture_launch(root: &std::path::Path) -> crate::domain::LaunchConfig {
        use crate::domain::{CapabilityStatus, LaunchConfig, Provider};
        LaunchConfig {
            provider: Provider::Codex,
            role: RoleKind::Manager,
            executable: "/usr/bin/true".into(),
            executable_version: "fixture".into(),
            model: "fixture".into(),
            effort: "high".into(),
            cwd: root.to_owned(),
            argv: vec![],
            environment_keys: vec![],
            permission_policy: "fixture".into(),
            security_policy: serde_json::json!({}),
            hook_revision: "fixture".into(),
            capability_status: CapabilityStatus::Supported,
            compatibility: None,
        }
    }

    #[tokio::test]
    async fn desktop_memory_scopes_context_and_recovers_a_lost_reply() -> Result<()> {
        use serde_json::{json, Value};

        let (context, replay, refused, settings, uncertain) = tokio::task::spawn_blocking(
            || -> Result<_> {
                let (root, app, _, _) = server_test_application();
                app.store.lock()?.execute_batch(
                    r#"INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                       VALUES('other','Other','/tmp/other','other','base','now','now');
                       INSERT INTO lesson_selections(attempt_id,project_id,workspace_id,memory_revision,references_json)
                       VALUES('attempt','project','workspace','revision','[]');
                       INSERT INTO lesson_receipts(id,request_id,project_id,task_id,attempt_id,role_generation_id,
                         session_id,transcript_epoch,role,provider,references_json,projection_revision,response_digest,reserved_at)
                       VALUES('receipt','request','project','task','attempt','generation','session','epoch','manager','codex',
                         '[{"entry_id":"gone","revision":"private","root_id":[1,2]}]','revision','digest','now');"#,
                )?;
                let send = |features: &[String], path: &str, body: Value| {
                    desktop::dispatch(
                        &app,
                        features,
                        control::DesktopRequest {
                            incarnation: app.service_boot_id().into(),
                            method: "POST".into(),
                            path: path.into(),
                            body,
                        },
                    )
                };
                let read = "/api/ledger/lessons";
                let write = "/api/ledger/memory";
                let native = [protocol::DESKTOP_FEATURE.to_owned()];
                let query = json!({"project_id":"project","task_id":"task","view":"context"});
                let change = json!({
                    "project_id":"project","revision":0,
                    "operation_id":"00000000-0000-4000-8000-000000000001",
                    "change":{"action":"set_enabled","enabled":false}
                });
                for (path, body) in [(read, query.clone()), (write, change.clone())] {
                    assert_eq!(send(&[], path, body).status(), StatusCode::CONFLICT);
                }
                let context = send(&native, read, query);
                assert_eq!(context.status(), StatusCode::OK);
                let foreign = json!({"project_id":"other","task_id":"task","view":"context"});
                assert_eq!(send(&native, read, foreign).status(), StatusCode::CONFLICT);
                let large = json!({"project_id":"project","query":"x".repeat(32 * 1024)});
                assert_eq!(
                    send(&native, read, large).status(),
                    StatusCode::PAYLOAD_TOO_LARGE
                );
                let mut malformed = change.clone();
                malformed["change"]["extra"] = true.into();
                assert_eq!(
                    send(&native, write, malformed).status(),
                    StatusCode::UNPROCESSABLE_ENTITY
                );

                // Discard the first response as if the connection closed after commit.
                assert_eq!(send(&native, write, change.clone()).status(), StatusCode::OK);
                let replay = send(&native, write, change.clone());
                assert_eq!(replay.status(), StatusCode::OK);
                let mut changed = change.clone();
                changed["project_id"] = "other".into();
                let refused = send(&native, write, changed);
                assert_eq!(refused.status(), StatusCode::CONFLICT);
                let settings = send(
                    &native,
                    read,
                    json!({"project_id":"other","view":"settings"}),
                );
                assert_eq!(settings.status(), StatusCode::OK);
                app.store
                    .lock()?
                    .execute("UPDATE memory_operations SET result_json='invalid'", [])?;
                let uncertain = send(&native, write, change);
                assert_eq!(uncertain.status(), StatusCode::CONFLICT);
                drop(app);
                std::fs::remove_dir_all(root)?;
                Ok((context, replay, refused, settings, uncertain))
            },
        )
        .await??;
        let context = knowledge_response_json(context).await;
        assert_eq!(context["project_id"], "project");
        assert_eq!(context["task_id"], "task");
        assert_eq!(context["controls"]["revision"], 0);
        let receipt = &context["items"][0];
        assert_eq!(receipt["id"], "receipt");
        assert_eq!(receipt["served_at"], Value::Null);
        assert_eq!(receipt["items"], json!([{"availability":"unavailable"}]));
        assert!(!context.to_string().contains("root_id"));
        let replay = knowledge_response_json(replay).await;
        let result = &replay["result"];
        assert_eq!(
            result["operation_id"],
            "00000000-0000-4000-8000-000000000001"
        );
        assert_eq!(result["project_id"], "project");
        assert_eq!(result["state"], "memory_saved");
        assert_eq!(result["revision"], 1);
        assert_eq!(result["enabled"], false);
        let refused = knowledge_response_json(refused).await;
        assert_eq!(refused["operation_id"], result["operation_id"]);
        assert_eq!(refused["outcome_unknown"], false);
        let settings = knowledge_response_json(settings).await;
        assert_eq!(settings["controls"]["revision"], 0);
        assert_eq!(settings["controls"]["enabled"], true);
        let uncertain = knowledge_response_json(uncertain).await;
        assert_eq!(uncertain["operation_id"], result["operation_id"]);
        assert_eq!(uncertain["outcome_unknown"], true);
        Ok(())
    }

    #[tokio::test]
    async fn desktop_routes_decode_targets_and_reject_raw_controls() -> Result<()> {
        use serde_json::{json, Value};
        let (target, content) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, session, _) = server_test_application();
            let dispatch = |features: &[String], method: &str, path: &str, body: Value| {
                desktop::dispatch(
                    &app,
                    features,
                    control::DesktopRequest {
                        incarnation: app.service_boot_id().into(),
                        method: method.into(),
                        path: path.into(),
                        body,
                    },
                )
            };
            let send = |method: &str, path: &str, body| dispatch(&["desktop_target_v1".into()], method, path, body);
            for path in ["/api/bootstrap", "/api/../state", "https://localhost/api/state"] {
                assert_eq!(send("GET", path, Value::Null).status(), StatusCode::NOT_FOUND);
            }
            let invalid = send("GET", "/api/tasks/%2e%2e/content", Value::Null);
            assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
            let interrupt = json!({"kind":"interrupt","session_id":session.session_id});
            assert_eq!(send("POST", "/api/operation", interrupt).status(), StatusCode::NOT_FOUND);
            let view = uuid::Uuid::new_v4().to_string();
            let resume = uuid::Uuid::new_v4().to_string();
            for input in [
                json!({"kind":"cmux_view","operation_id":view,"session_id":session.session_id}),
                json!({"kind":"role_resume","operation_id":resume,"session_id":session.session_id,"prompt":""}),
                json!({"kind":"snapshot_freeze","snapshot_kind":"checkpoint","attempt_id":"attempt"}),
                json!({"kind":"snapshot_freeze","snapshot_kind":"checkpoint","attempt_id":"attempt",
                       "expected_generation_id":" "}),
                json!({"kind":"snapshot_freeze","snapshot_kind":"checkpoint","attempt_id":"attempt",
                       "expected_generation_id":"writer","operation_id":"unexpected"}),
            ] {
                let missing = send("POST", "/api/operation", input);
                assert_eq!(missing.status(), StatusCode::UNPROCESSABLE_ENTITY);
            }
            for kind in ["plan", "candidate", "accepted"] {
                let mut body = json!({"kind":"snapshot_freeze","snapshot_kind":kind,"attempt_id":"attempt"});
                assert!(serde_json::from_value::<WebOperation>(body.clone()).is_ok());
                body["expected_generation_id"] = "writer".into();
                assert_eq!(send("POST", "/api/operation", body).status(), StatusCode::NOT_FOUND);
            }
            assert_eq!(app.store.lock()?.query_row(
                "SELECT count(*) FROM freeze_intents", [], |row| row.get::<_, i64>(0),
            )?, 0);
            let path = format!(
                "/api/desktop-target?instance_key={}&attention_id=expired&episode_key=v1%3A{}",
                app.paths.root_key(), "0".repeat(64)
            );
            let target = send("GET", &path, Value::Null);
            let content = send("GET", "/api/tasks/%74ask/content", Value::Null);
            assert_eq!(target.status(), StatusCode::OK);
            assert_eq!(content.status(), StatusCode::OK);
            assert_eq!(app.store.lock()?.query_row(
                "SELECT count(*) FROM operation_receipts WHERE operation_id IN (?1,?2)",
                params![view, resume], |row| row.get::<_, i64>(0),
            )?, 0);
            let post = |path: &str, body| dispatch(&[protocol::DESKTOP_FEATURE.into()], "POST", path, body);
            let decode = |reply| tokio::runtime::Handle::current().block_on(knowledge_response_json(reply));
            let ids: Vec<_> = (0..41).map(|i| format!("missing-{i}")).collect();
            let reviews: Vec<_> = ids.iter().map(|id| json!({"session_id":id,"review_digest":"a".repeat(64)})).collect();
            let mut read = json!({"kind":"restart_resume","operation_id":"inspect","session_ids":ids,"reviews":reviews});
            assert_eq!(post("/api/operation", read.clone()).status(), StatusCode::OK);
            read.as_object_mut().unwrap().remove("kind");
            let receipt = "/api/restart/receipt";
            assert_eq!(send("POST", receipt, read.clone()).status(), StatusCode::CONFLICT);
            let first = decode(post(receipt, read.clone()));
            assert_eq!(first["result"]["outcomes"].as_array().unwrap().len(), 40);
            read["cursor"] = first["next_cursor"].clone();
            let last = decode(post(receipt, read));
            assert_eq!(last["result"]["outcomes"][0]["session_id"], ids[40]);
            std::fs::remove_dir(&app.paths.socket_dir)?;
            std::fs::remove_dir_all(root)?;
            Ok((target, content))
        })
        .await??;
        assert_eq!(knowledge_response_json(target).await["outcome"], "stale");
        assert_eq!(
            knowledge_response_json(content).await["attempt_id"],
            "attempt"
        );
        Ok(())
    }

    #[test]
    fn desktop_switch_rejects_file_drift_after_preview() -> Result<()> {
        let (root, app, _, _) = server_test_application();
        let repository = server_test_repository(&root, 1);
        let (manifest, hash) =
            crate::snapshot::capture(&repository, &repository.root, &root.join("checkpoint"))?;
        {
            let db = app.store.lock()?;
            db.execute(
                "UPDATE projects SET repository_path=?1,repository_identity=?2,base_revision=?3 WHERE id='project'",
                params![repository.root.to_string_lossy(), repository.identity, repository.head],
            )?;
            db.execute(
                "UPDATE attempts SET base_revision=?1 WHERE id='attempt'",
                [&repository.head],
            )?;
            db.execute(
                "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
                   policy_json,state,created_at,updated_at)
                 VALUES('workspace','attempt',?1,?2,?3,?3,'{}','ready','now','now')",
                params![repository.identity, repository.root.to_string_lossy(), repository.head],
            )?;
            db.execute(
                "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,
                   complete,created_at,workspace_id,workspace_hash,original_base,candidate_head)
                 VALUES('saved','attempt','checkpoint',?1,?2,?3,1,'now','workspace',?2,?1,?1)",
                params![repository.head, hash, serde_json::to_string(&manifest)?],
            )?;
        }
        assert!(app.reviews.verify("saved")?);
        std::fs::remove_file(repository.root.join("file-0"))?;
        let (verified, missing) = app.reviews.verify_with_missing_files("saved")?;
        assert!(!verified);
        assert_eq!(missing, ["file-0"]);
        let error = app
            .request_role_switch(
                "switch",
                "attempt",
                "implementer",
                "writer",
                2,
                "saved",
                serde_json::json!({"summary":"Continue"}),
                1,
            )
            .unwrap_err();
        assert!(error.to_string().contains("Workspace files changed"));
        let intents: i64 =
            app.store
                .lock()?
                .query_row("SELECT count(*) FROM switch_intents", [], |row| row.get(0))?;
        assert_eq!(intents, 0);
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn desktop_switch_replay_returns_the_exact_operation_and_intent() -> Result<()> {
        use serde_json::json;

        let (replay, conflict) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, _, _) = server_test_application();
            let hash = crate::store::json_hash(&json!({
                "attempt":"attempt","role":"implementer","old":"writer","revision":2,
                "snapshot":"checkpoint","handoff":{},"expected":1
            }))?;
            let stored = json!({"intent_id":"intent","state":"stopping_old"});
            app.store.lock()?.execute(
                "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                 VALUES('switch','human_control','role_switch',?1,?2,'now')",
                params![hash, stored.to_string()],
            )?;
            let mut request = control::DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: "/api/operation".into(),
                body: json!({
                    "kind":"switch_role_request","operation_id":"switch","attempt_id":"attempt",
                    "role":"implementer","old_generation_id":"writer","settings_revision":2,
                    "snapshot_id":"checkpoint","handoff":{},"expected_task_version":1
                }),
            };
            let browser = execute_operation(
                &app,
                app.service_boot_id(),
                serde_json::from_value(request.body.clone())?,
                OperationSource::Browser,
            )?;
            assert_eq!(browser, stored);
            let replay = desktop::dispatch(&app, &[], request.clone());
            assert_eq!(replay.status(), StatusCode::OK);
            request.body["old_generation_id"] = "replacement".into();
            let conflict = desktop::dispatch(&app, &[], request);
            assert_eq!(conflict.status(), StatusCode::CONFLICT);
            std::fs::remove_dir(&app.paths.socket_dir)?;
            std::fs::remove_dir_all(root)?;
            Ok((replay, conflict))
        })
        .await??;
        assert_eq!(
            knowledge_response_json(replay).await["result"],
            json!({"operation_id":"switch","intent_id":"intent","state":"stopping_old"})
        );
        let conflict = knowledge_response_json(conflict).await;
        assert_eq!(conflict["operation_id"], "switch");
        assert_eq!(conflict["outcome_unknown"], true);
        Ok(())
    }

    #[tokio::test]
    async fn desktop_workflow_requires_its_feature_before_writing() -> Result<()> {
        let (refused, accepted, stale, conflict) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, _, _) = server_test_application();
            let mut request = control::DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: "/api/operation".into(),
                body: serde_json::json!({"kind":"workflow","command":{
                    "kind":"set_project_workflow_default","operation_id":uuid::Uuid::new_v4(),
                    "project_id":"project","expected_version":0,"family":"single_agent"
                }}),
            };
            let mut features = vec![
                "native_desktop_v1".to_owned(),
                "single_agent_presets_v1".into(),
            ];
            let refused = desktop::dispatch(&app, &features, request.clone());
            assert_eq!(refused.status(), StatusCode::CONFLICT);
            assert_eq!(
                app.store.lock()?.query_row(
                    "SELECT count(*) FROM project_workflow_defaults WHERE project_id='project'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?,
                0
            );
            features.push("multi_workflow_v1".into());
            for body in [
                serde_json::json!({"kind":"conversation","operation":{"action":"start"}}),
                serde_json::json!({"kind":"workflow","command":{
                    "kind":"create_task","operation_id":"retired","project_id":"project",
                    "title":"Rejected","description":"","acceptance_criteria":[],
                    "priority":1,"conversation_source":null
                }}),
            ] {
                let revision = app.store.state_revision()?;
                let mut retired = request.clone();
                retired.body = body;
                assert_eq!(
                    desktop::dispatch(&app, &features, retired).status(),
                    StatusCode::UNPROCESSABLE_ENTITY
                );
                assert_eq!(app.store.state_revision()?, revision);
            }
            let accepted = desktop::dispatch(&app, &features, request.clone());
            assert_eq!(accepted.status(), StatusCode::OK);
            request.body["command"]["expected_version"] = 1.into();
            let conflict = desktop::dispatch(&app, &features, request.clone());
            assert_eq!(conflict.status(), StatusCode::CONFLICT);
            request.body["command"]["expected_version"] = 0.into();
            request.body["command"]["operation_id"] = "stale".into();
            let stale = desktop::dispatch(&app, &features, request);
            assert_eq!(stale.status(), StatusCode::CONFLICT);
            assert_eq!(
                app.store.lock()?.query_row(
                    "SELECT version FROM project_workflow_defaults WHERE project_id='project'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?,
                1
            );
            std::fs::remove_dir(&app.paths.socket_dir)?;
            std::fs::remove_dir_all(root)?;
            Ok((refused, accepted, stale, conflict))
        })
        .await??;
        let error = knowledge_response_json(refused).await;
        assert_eq!(
            error["protocol_error"]["reason"],
            "missing_required_feature"
        );
        let accepted = knowledge_response_json(accepted).await;
        assert_eq!(accepted["result"]["version"], 1);
        assert_eq!(error["operation_id"], accepted["result"]["operation_id"]);
        assert_eq!(error["outcome_unknown"], false);
        let stale = knowledge_response_json(stale).await;
        assert_eq!(stale["operation_id"], "stale");
        assert_eq!(stale["outcome_unknown"], false);
        assert!(stale.get("terminal_refusal").is_none());
        let conflict = knowledge_response_json(conflict).await;
        assert_eq!(conflict["operation_id"], accepted["result"]["operation_id"]);
        assert_eq!(conflict["outcome_unknown"], true);
        assert!(conflict.get("terminal_refusal").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn desktop_check_requires_and_replays_only_the_reviewed_candidate() -> Result<()> {
        use serde_json::{json, Value};

        let (stale, replay, conflict) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, _, _) = server_test_application();
            app.store.lock()?.execute(
                "UPDATE attempts SET candidate_hash='current' WHERE id='attempt'",
                [],
            )?;
            let send = |body: Value| {
                desktop::dispatch(
                    &app,
                    &[],
                    control::DesktopRequest {
                        incarnation: app.service_boot_id().into(),
                        method: "POST".into(),
                        path: "/api/operation".into(),
                        body,
                    },
                )
            };
            let mut body = json!({
                "kind":"check_run","operation_id":"check","attempt_id":"attempt","check_id":"selected"
            });
            assert!(serde_json::from_value::<WebOperation>(body.clone()).is_ok());
            assert_eq!(send(body.clone()).status(), StatusCode::UNPROCESSABLE_ENTITY);
            for invalid in [json!(null), json!("  "), json!(1)] {
                body["expected_candidate_hash"] = invalid;
                assert_eq!(send(body.clone()).status(), StatusCode::UNPROCESSABLE_ENTITY);
            }
            body["expected_candidate_hash"] = "reviewed".into();
            for (prior, revision) in [(json!("run"), json!(null)), (json!(null), json!(1)),
                (json!(""), json!(1)), (json!("run"), json!(0)), (json!("run"), json!("1"))] {
                let mut invalid = body.clone();
                invalid["prior_run_id"] = prior;
                invalid["selected_revision"] = revision;
                assert_eq!(send(invalid).status(), StatusCode::UNPROCESSABLE_ENTITY);
            }
            assert!(serde_json::from_value::<WebOperation>(body.clone()).is_err());
            let stale = send(body.clone());
            let replay = send(body.clone());
            body["expected_candidate_hash"] = "current".into();
            let conflict = send(body);
            assert_eq!(stale.status(), StatusCode::CONFLICT);
            assert_eq!(replay.status(), StatusCode::OK);
            assert_eq!(conflict.status(), StatusCode::CONFLICT);
            assert_eq!(
                app.store.lock()?.query_row(
                    "SELECT count(*) FROM check_runs WHERE attempt_id='attempt'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?,
                0
            );
            std::fs::remove_dir(&app.paths.socket_dir)?;
            std::fs::remove_dir_all(root)?;
            Ok((stale, replay, conflict))
        })
        .await??;
        let stale = knowledge_response_json(stale).await;
        assert!(stale["error"]
            .as_str()
            .unwrap()
            .contains("candidate changed"));
        assert_eq!(stale["operation_id"], "check");
        assert_eq!(stale["terminal_refusal"], true);
        assert_eq!(stale["outcome_unknown"], false);
        let replay = knowledge_response_json(replay).await;
        assert_eq!(replay["result"]["state"], "rejected");
        assert_eq!(replay["result"]["proven_nondelivery"], true);
        let conflict = knowledge_response_json(conflict).await;
        assert_eq!(conflict["operation_id"], "check");
        assert!(conflict["error"]
            .as_str()
            .unwrap()
            .contains("different input"));
        assert_eq!(conflict["outcome_unknown"], true);
        assert!(conflict.get("terminal_refusal").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn desktop_resume_checks_epoch_inside_reservation_and_on_receipt_replay() -> Result<()> {
        use crate::store::{BrowserLaunchReceipt, ResumeReceipt};

        let (refused, conflict) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, session, _) = server_test_application();
            let old = "previous-epoch";
            let receipt = ResumeReceipt {
                launch: BrowserLaunchReceipt {
                    operation_id: "race",
                    operation_kind: "role_resume",
                    input_hash: "fixture",
                    entity_id: &session.session_id,
                },
                expected_epoch: Some(old),
            };
            let error = app.store.reserve_role_resume_with_browser_receipt(
                &session.session_id, "next", &fixture_launch(&root), "input", "unused", receipt,
            ).unwrap_err();
            assert!(error.to_string().contains("Session output changed"));
            assert!(app.store.browser_launch_receipt("race", "role_resume", "fixture")?.is_none());

            let resume = |epoch: &str| desktop::dispatch(&app, &[], control::DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: "/api/operation".into(),
                body: serde_json::json!({
                    "kind":"role_resume","operation_id":"resume","session_id":session.session_id,
                    "prompt":"","expected_epoch":epoch
                }),
            });
            let refused = resume(old);
            let conflict = resume(&session.transcript_epoch);
            assert_eq!(refused.status(), StatusCode::CONFLICT);
            assert_eq!(conflict.status(), StatusCode::CONFLICT);
            assert_eq!(app.store.session_json(&session.session_id)?["transcript_epoch"], session.transcript_epoch);
            std::fs::remove_dir(&app.paths.socket_dir)?;
            std::fs::remove_dir_all(root)?;
            Ok((refused, conflict))
        })
        .await??;
        let refusal = knowledge_response_json(refused).await;
        assert_eq!(refusal["operation_id"], "resume");
        assert_eq!(refusal["terminal_refusal"], true);
        assert_eq!(refusal["outcome_unknown"], false);
        let changed = knowledge_response_json(conflict).await;
        assert_eq!(changed["outcome_unknown"], true);
        assert!(changed.get("terminal_refusal").is_none());
        Ok(())
    }

    #[tokio::test]
    async fn checked_project_setup_launch_replays_historical_receipts_with_http_bindings() {
        use crate::domain::ValidationLaunchResult;
        use crate::store::{json_hash, reserve_browser_launch_receipt_in, BrowserLaunchReceipt};
        use serde_json::json;

        let (root, app, setup_session, _) = server_test_application();
        let ordinary_session = seed_binding(&app, "manager", 3, "ordinary-resume");
        let probe_a = seed_binding(&app, "manager", 4, "runtime-probe-a");
        let probe_b = seed_binding(&app, "manager", 5, "runtime-probe-b");
        let pending_probe = seed_binding(&app, "manager", 6, "runtime-pending");
        let legacy_probe = seed_binding(&app, "manager", 7, "runtime-legacy");
        let (state, headers, _shutdown) = browser_state(app);
        let launch = fixture_launch(&root);
        let send = |request: serde_json::Value, headers: HeaderMap| {
            api_operation(
                State(state.clone()),
                headers,
                Json(serde_json::from_value(request).unwrap()),
            )
        };
        let reserve = |operation_id: &str, kind: &str, target: &str, hash: &str, authority| {
            let mut connection = state.app.store.lock().unwrap();
            let tx = connection.transaction().unwrap();
            reserve_browser_launch_receipt_in(
                &tx,
                BrowserLaunchReceipt {
                    operation_id,
                    operation_kind: kind,
                    input_hash: hash,
                    entity_id: target,
                },
                authority,
                "2026-01-01T00:00:00Z",
            )
            .unwrap();
            tx.commit().unwrap();
        };
        let runtime_authority = |session: &AttachmentBinding| {
            json!({
                "attempt_id":"attempt", "task_id":"task", "role":"manager",
                "settings_revision":1, "permit_id":format!("permit-{}", session.session_id),
                "setup_permit_id":format!("setup-permit-{}", session.session_id),
                "validation_dispatch":true, "validation_cell":"trip_runtime_probe",
                "switch_intent_id":null, "lane_id":"default", "phase":"planning",
                "attempt_status":"running", "lifecycle":"validation", "attention":"none",
                "capability_key":"fixture", "launch":launch,
            })
        };
        // Use the production receipt writers to exercise replay with no provider.
        for (kind, operation_id, target, admission, mut input, status, session) in [
            (
                "trip_setup_dispatch",
                "dispatch-op",
                "attempt",
                None,
                json!({"attempt_id":"attempt","role":"manager","fresh_resume_rejection":null}),
                "running",
                &setup_session,
            ),
            (
                "role_resume",
                "setup-resume-op",
                setup_session.session_id.as_str(),
                None,
                json!({"session_id":setup_session.session_id,"prompt":""}),
                "running_resumed_unverified",
                &setup_session,
            ),
            (
                "role_resume",
                "ordinary-resume-op",
                ordinary_session.session_id.as_str(),
                None,
                json!({"session_id":ordinary_session.session_id,"prompt":"retained prompt"}),
                "running_resumed",
                &ordinary_session,
            ),
            (
                "runtime_probe_launch",
                "runtime-launch-a",
                "admission-a",
                Some("admission-a"),
                json!({"admission_id":"admission-a","role":"manager"}),
                "running",
                &probe_a,
            ),
            (
                "runtime_probe_launch",
                "runtime-launch-b",
                "admission-b",
                Some("admission-b"),
                json!({"admission_id":"admission-b","role":"manager"}),
                "running",
                &probe_b,
            ),
            (
                "runtime_probe_resume",
                "runtime-resume-a",
                "admission-a",
                Some("admission-a"),
                json!({"admission_id":"admission-a","role":"manager"}),
                "running_resumed_unverified",
                &probe_a,
            ),
            (
                "runtime_probe_resume",
                "runtime-resume-b",
                "admission-b",
                Some("admission-b"),
                json!({"admission_id":"admission-b","role":"manager"}),
                "running_resumed_unverified",
                &probe_b,
            ),
        ] {
            let hash = json_hash(&input).unwrap();
            let historical = serde_json::to_value(ValidationLaunchResult {
                session_id: session.session_id.clone(),
                task_id: "task".into(),
                attempt_id: "attempt".into(),
                role_generation_id: session.role_generation_id.clone(),
                launch: launch.clone(),
                process: session.process.clone(),
                status: status.into(),
            })
            .unwrap();
            let authority = if kind == "runtime_probe_launch" {
                runtime_authority(session)
            } else {
                json!({"session_id":session.session_id,"role_generation_id":session.role_generation_id})
            };
            reserve(operation_id, kind, target, &hash, authority);
            state
                .app
                .store
                .finalize_browser_launch_receipt(
                    operation_id,
                    kind,
                    &hash,
                    Some(historical.clone()),
                    None,
                )
                .unwrap();
            input["kind"] = kind.into();
            input["operation_id"] = operation_id.into();
            let mut anonymous = headers.clone();
            anonymous.remove(header::COOKIE);
            assert_eq!(
                send(input.clone(), anonymous).await.status(),
                StatusCode::UNAUTHORIZED
            );
            for _ in 0..2 {
                let response = send(input.clone(), headers.clone()).await;
                assert_eq!(response.status(), StatusCode::OK);
                let mut result = knowledge_response_json(response).await["result"].clone();
                assert_eq!(
                    result.as_object_mut().unwrap().remove("operation_id"),
                    Some(json!(operation_id))
                );
                assert_eq!(
                    result.as_object_mut().unwrap().remove("admission_id"),
                    admission.map(|id| json!(id))
                );
                assert_eq!(result, historical);
            }
            if kind == "runtime_probe_launch" {
                let mut changed_role = input.clone();
                changed_role["role"] = "explorer".into();
                let response = send(changed_role, headers.clone()).await;
                assert_eq!(response.status(), StatusCode::CONFLICT);
                let refusal = knowledge_response_json(response).await;
                assert!(refusal["error"]
                    .as_str()
                    .unwrap()
                    .contains("different input"));
                assert_eq!(refusal["operation_id"], operation_id);
                assert_eq!(refusal["outcome_unknown"], true);
            }
            let field = match kind {
                "trip_setup_dispatch" => "attempt_id",
                "role_resume" => "session_id",
                _ => "admission_id",
            };
            input[field] = match (kind, target) {
                ("runtime_probe_launch", "admission-a") => "admission-b",
                ("runtime_probe_launch", "admission-b") => "admission-a",
                _ => "different-target",
            }
            .into();
            let response = send(input, headers.clone()).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let refusal = knowledge_response_json(response).await;
            assert!(refusal["error"]
                .as_str()
                .unwrap()
                .contains("different input"));
            assert!(refusal.get("result").is_none());
            assert_eq!(refusal["operation_id"], operation_id);
            assert_eq!(
                state
                    .app
                    .store
                    .browser_launch_receipt(operation_id, kind, &hash)
                    .unwrap(),
                Some(historical)
            );
        }

        let pending_input = json!({"admission_id":"admission-pending","role":"manager"});
        let pending_hash = json_hash(&pending_input).unwrap();
        reserve(
            "runtime-pending",
            "runtime_probe_launch",
            "admission-pending",
            &pending_hash,
            runtime_authority(&pending_probe),
        );
        let mut pending = pending_input;
        pending["kind"] = "runtime_probe_launch".into();
        pending["operation_id"] = "runtime-pending".into();
        let (first, second) = tokio::join!(
            send(pending.clone(), headers.clone()),
            send(pending.clone(), headers.clone()),
        );
        for response in [first, second] {
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body = knowledge_response_json(response).await;
            assert_eq!(body["operation_id"], "runtime-pending");
            assert_eq!(body["outcome_unknown"], true);
            assert!(body.get("terminal_refusal").is_none());
            assert!(body.get("result").is_none());
        }
        pending["role"] = "explorer".into();
        let response = send(pending, headers.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let refusal = knowledge_response_json(response).await;
        assert!(refusal["error"]
            .as_str()
            .unwrap()
            .contains("different input"));
        assert_eq!(refusal["operation_id"], "runtime-pending");
        assert_eq!(refusal["outcome_unknown"], true);
        let reopened = Store::open(&state.app.paths.database).unwrap();
        let pending_receipt = reopened
            .browser_launch_receipt("runtime-pending", "runtime_probe_launch", &pending_hash)
            .unwrap()
            .unwrap();
        assert_eq!(pending_receipt["state"], "reserved");
        let restarted = Application::new(
            state.app.paths.clone(),
            reopened,
            std::env::current_exe().unwrap(),
        )
        .unwrap();
        assert!(restarted
            .dispatch_runtime_probe("runtime-pending", "admission-pending", RoleKind::Manager)
            .unwrap_err()
            .is::<crate::trip::TripOutcomeUnknown>());
        let replayed = restarted
            .dispatch_runtime_probe("runtime-launch-a", "admission-a", RoleKind::Manager)
            .unwrap();
        assert_eq!(replayed.session_id, probe_a.session_id);

        {
            let connection = state.app.store.lock().unwrap();
            connection.execute(
                "UPDATE sessions SET launch_state='started', validation_cell='trip_runtime_probe'
                 WHERE id=?1",
                [&legacy_probe.session_id],
            ).unwrap();
            connection.execute_batch(
                "INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
                   preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
                 VALUES('legacy-config','project',1,'active','{}','{}','{}','{}','source','overlay','config','now');
                 INSERT INTO trip_runtime_admissions(id,project_id,task_id,scope_hash,state,fresh_call_count,created_at,updated_at)
                 VALUES('admission-legacy','project','task','scope','authorized',1,'now','now');",
            ).unwrap();
            connection.execute(
                "INSERT INTO trip_runtime_probes(admission_id,role,settings_revision,launch_config_json,
                   profile_json,profile_hash,project_config_revision_id,project_configuration_hash,adapter_name,
                   adapter_hash,capability_key,capability_identity_json,fixture_project_id,fixture_repository_identity,
                   fixture_root,attempt_id,nonce,state,session_id,created_at,updated_at)
                 VALUES('admission-legacy','manager',1,?1,'{}','profile','legacy-config','config','codex',
                   'adapter','fixture','{}','project','server-boundary-project',?2,'attempt','nonce','authorized',?3,'now','now')",
                params![serde_json::to_string(&launch).unwrap(), root.to_string_lossy(), legacy_probe.session_id],
            ).unwrap();
        }
        let legacy = json!({
            "kind":"runtime_probe_launch","operation_id":"legacy-launch",
            "admission_id":"admission-legacy","role":"manager"
        });
        let response = send(legacy.clone(), headers.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            knowledge_response_json(response).await["outcome_unknown"],
            true
        );
        {
            let connection = state.app.store.lock().unwrap();
            connection.execute_batch(
                "UPDATE trip_runtime_probes SET state='running' WHERE admission_id='admission-legacy';
                 UPDATE trip_runtime_admissions SET state='running' WHERE id='admission-legacy';",
            ).unwrap();
            connection.execute(
                "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES('legacy-launch-audit','legacy-launch','human','runtime_probe.launch','runtime_admission','admission-legacy',?1,'2026-01-01T00:00:00Z')",
                [json!({"role":"manager","session_id":legacy_probe.session_id,"attempt_id":"attempt"}).to_string()],
            ).unwrap();
        }
        let mut wrong_legacy = legacy.clone();
        wrong_legacy["admission_id"] = "admission-b".into();
        let response = send(wrong_legacy, headers.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(knowledge_response_json(response).await["error"]
            .as_str()
            .unwrap()
            .contains("different input"));
        let response = send(legacy, headers.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = knowledge_response_json(response).await;
        assert_eq!(body["outcome_unknown"], true);
        assert!(body.get("result").is_none());

        let unadmitted = json!({
            "kind":"runtime_probe_launch","operation_id":"unadmitted-op",
            "admission_id":"missing-admission","role":"manager"
        });
        let hash =
            json_hash(&json!({"admission_id":"missing-admission","role":"manager"})).unwrap();
        let load_refusal = || {
            state
                .app
                .store
                .browser_launch_receipt("unadmitted-op", "runtime_probe_launch", &hash)
                .unwrap()
                .unwrap()
        };
        let mut saved = None;
        for _ in 0..2 {
            let response = send(unadmitted.clone(), headers.clone()).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let refusal = knowledge_response_json(response).await;
            assert!(refusal["error"]
                .as_str()
                .unwrap()
                .contains("not explicitly authorized"));
            assert_eq!(refusal["operation_id"], "unadmitted-op");
            assert_eq!(refusal["outcome_unknown"], false);
            assert_eq!(refusal["terminal_refusal"], true);
            let receipt = load_refusal();
            assert_eq!(receipt["state"], "rejected");
            assert_eq!(*saved.get_or_insert_with(|| receipt.clone()), receipt);
        }
        let mut anonymous = headers.clone();
        anonymous.remove(header::COOKIE);
        assert_eq!(
            send(unadmitted.clone(), anonymous).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let mut changed = unadmitted.clone();
        changed["admission_id"] = "admission-a".into();
        let response = send(changed, headers.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let mismatch = knowledge_response_json(response).await;
        assert_eq!(mismatch["operation_id"], "unadmitted-op");
        assert_eq!(mismatch["outcome_unknown"], true);
        assert!(mismatch.get("terminal_refusal").is_none());
        assert!(mismatch["error"]
            .as_str()
            .unwrap()
            .contains("different input"));

        let setup_input = json!({
            "attempt_id":"missing-attempt","role":"manager","fresh_resume_rejection":null
        });
        let mut setup = setup_input.clone();
        setup["kind"] = "trip_setup_dispatch".into();
        setup["operation_id"] = "setup-refused".into();
        for _ in 0..2 {
            let response = send(setup.clone(), headers.clone()).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body = knowledge_response_json(response).await;
            assert_eq!(body["operation_id"], "setup-refused");
            assert_eq!(body["outcome_unknown"], false);
            assert_eq!(body["terminal_refusal"], true);
            assert!(body["error"]
                .as_str()
                .unwrap()
                .contains("no issued typed permit"));
        }
        state
            .app
            .store
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_setup_receipt BEFORE INSERT ON operation_receipts
             WHEN NEW.operation_id='setup-store-error'
             BEGIN SELECT RAISE(ABORT,'fixture receipt write failed'); END;",
            )
            .unwrap();
        setup["operation_id"] = "setup-store-error".into();
        let response = send(setup.clone(), headers.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = knowledge_response_json(response).await;
        assert_eq!(body["operation_id"], "setup-store-error");
        assert_eq!(body["outcome_unknown"], true);
        assert!(body.get("terminal_refusal").is_none());

        // A historical rejection written after reservation does not prove
        // nondelivery. It must keep the same request recoverable.
        let hash = json_hash(&setup_input).unwrap();
        reserve(
            "setup-uncertain",
            "trip_setup_dispatch",
            "missing-attempt",
            &hash,
            json!({"session_id":setup_session.session_id}),
        );
        state
            .app
            .store
            .finalize_browser_launch_receipt(
                "setup-uncertain",
                "trip_setup_dispatch",
                &hash,
                None,
                Some("fixture post-reservation write failed".into()),
            )
            .unwrap();
        setup["operation_id"] = "setup-uncertain".into();
        let response = send(setup, headers.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = knowledge_response_json(response).await;
        assert_eq!(body["operation_id"], "setup-uncertain");
        assert_eq!(body["outcome_unknown"], true);
        assert!(body.get("terminal_refusal").is_none());

        // The same exact request cannot settle from a refused HTTP attempt.
        state.app.blocking_operations.close();
        let response = send(unadmitted, headers).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = knowledge_response_json(response).await;
        assert_eq!(body["operation_id"], "unadmitted-op");
        assert_eq!(body["outcome_unknown"], false);
        assert!(body.get("terminal_refusal").is_none());
        assert_eq!(Some(load_refusal()), saved);

        let connection = state.app.store.lock().unwrap();
        let inventory: (i64, i64) = connection
            .query_row(
                "SELECT (SELECT COUNT(*) FROM sessions), (SELECT COUNT(*) FROM launch_permits)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(inventory, (7, 0));
        drop(connection);
        drop(restarted);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn checked_legacy_import_distinguishes_stale_preview_and_unreadable_committed_receipt() {
        use serde_json::json;

        // Previous-CLI setup proofs belong to the synthetic dispatch fixture.
        let (root, app, repository) = tokio::task::spawn_blocking(|| {
            let (root, paths, store) = server_test_store();
            let repository = server_test_repository(&root, 1);
            let db = store.lock().unwrap();
            db.execute(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES('project','project',?1,?2,?3,'now','now')",
                params![repository.root.to_string_lossy(), repository.identity, repository.head],
            ).unwrap();
            crate::workspace::branch::register(
                &db,
                "project",
                crate::workspace::branch::registration_input(&repository).unwrap(),
            )
            .unwrap();
            drop(db);
            let executable = std::env::current_exe().unwrap();
            let hooks = crate::providers::install_hook_assets(&paths, &executable).unwrap();
            let app = Application::new_with_synthetic_dispatch_for_tests(paths, store, executable, hooks)
                .unwrap();
            (root, app, repository)
        })
        .await
        .unwrap();
        let source = root.join("legacy-task.md");
        std::fs::write(
            &source,
            r#"---
id: legacy-task
title: Legacy task
status: todo
owner: nobody
priority: normal
attention: none
phase: backlog
validation_status: not_started
created: 2026-01-01T00:00:00Z
updated: 2026-01-01T00:00:00Z
---
# Legacy task
## Context
## Acceptance Criteria
## Progress
## Validation
### Runs
### Bugs
## Questions / Decisions
## Activity
"#,
        )
        .unwrap();
        let preview = crate::import::preview(&source).unwrap();
        let version: i64 = app
            .store
            .lock()
            .unwrap()
            .query_row(
                "SELECT version FROM projects WHERE id='project'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let (state, headers, _shutdown) = browser_state(app);
        let send = |request: serde_json::Value| {
            api_operation(
                State(state.clone()),
                headers.clone(),
                Json(serde_json::from_value(request).unwrap()),
            )
        };
        let request = json!({
            "kind":"legacy_import", "operation_id":"legacy-op", "project_id":"project",
            "expected_project_version":version, "source":source,
            "expected_source_hash":preview.source_hash,
        });
        let mut stale = request.clone();
        stale["operation_id"] = "legacy-stale".into();
        stale["expected_source_hash"] = "stale".into();
        let response = send(stale).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = knowledge_response_json(response).await;
        assert_eq!(body["operation_id"], "legacy-stale");
        assert_eq!(body["outcome_unknown"], false);
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("source changed after preview"));

        let blocked = send(request.clone()).await;
        assert_eq!(blocked.status(), StatusCode::CONFLICT);
        let body = knowledge_response_json(blocked).await;
        assert_eq!(body["operation_id"], "legacy-op");
        assert_eq!(body["outcome_unknown"], false);
        assert!(body["error"].as_str().unwrap().contains("Project setup"));

        {
            // Use the normal import route after checking this project. The
            // rejected request must not have consumed the operation ID.
            let db = state.app.store.lock().unwrap();
            db.execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,internal_purpose,created_at,updated_at)
                   VALUES('fixture','Checks','/tmp/fixture','test-fixture','base','trip_setup_fixture','now','now');
                 INSERT INTO trip_setup_operations(id,project_id,fixture_project_id,state,target_inventory_json,proposal_json,created_at,updated_at)
                   VALUES('setup','project','fixture','activated','{}','{}','now','now');
                 INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at)
                   VALUES('config','project',1,'activated','{}','{}','{}','{}','source','overlay','hash','now');",
            ).unwrap();
            db.execute(
                "INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,setup_operation_id,
                    active_config_revision_id,workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
                 VALUES('project','ready','tested','compatible','setup','config',?1,?2,?3,?4,'now')",
                params![crate::trip::WORKFLOW_ID,crate::trip::PACKAGE_VERSION,crate::trip::source_hash(),crate::trip::overlay_hash()],
            ).unwrap();
            let roles = [
                "manager",
                "explorer",
                "plan_reviewer",
                "implementer",
                "code_reviewer",
                "final_verifier",
            ]
            .into_iter()
            .map(|role| {
                (
                    role,
                    json!({"provider":"codex","model":"test","effort":"high"}),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
            db.execute(
                "UPDATE projects SET settings_json=?1 WHERE id='project'",
                [json!({"roles":roles,"trip_config_revision_id":"config"}).to_string()],
            )
            .unwrap();
            super::project_setup_fixture::seed_previous_project_checks(&db, "project");
        }

        let response = send(request.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            knowledge_response_json(response).await["result"]["operation_id"],
            "legacy-op"
        );
        let tip: String = state.app.store.lock().unwrap().query_row(
            "SELECT selected_tip FROM task_starting_branches WHERE task_id='legacy-task' AND branch='main'",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(tip, repository.head);
        state
            .app
            .store
            .lock()
            .unwrap()
            .execute(
                "UPDATE operation_receipts SET result_json='[]' WHERE operation_id='legacy-op'",
                [],
            )
            .unwrap();
        let response = send(request).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = knowledge_response_json(response).await;
        assert_eq!(body["operation_id"], "legacy-op");
        assert_eq!(body["outcome_unknown"], true);
        let (project_version, imported_tasks, refusal_receipts): (i64, i64, i64) = state
            .app
            .store
            .lock()
            .unwrap()
            .query_row(
                "SELECT version, (SELECT COUNT(*) FROM tasks WHERE id='legacy-task'),
                    (SELECT COUNT(*) FROM operation_receipts WHERE operation_id='legacy-stale')
                 FROM projects WHERE id='project'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (project_version, imported_tasks, refusal_receipts),
            (version + 1, 1, 0)
        );
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn knowledge_manifest_api_reads_large_persisted_provenance_and_rejects_overbound() {
        use crate::domain::*;
        let (root, app, _, _) = server_test_application();
        let (state, mut headers, _shutdown) = browser_state(app);
        headers.insert(HeaderName::from_static(protocol::HTTP_HEADER), HeaderValue::from_static(
            r#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1","project_knowledge_v1"]}"#));
        let actor = KnowledgeUserActor {
            user_id: "human_control".into(),
        };
        let mut sources = Vec::new();
        for index in 0..16 {
            let id = format!("comment-{index}-{}", "c".repeat(100));
            state.app.store.lock().unwrap().execute(
                "INSERT INTO task_comments(id,task_id,body,actor_kind,created_at) VALUES(?1,'task','Exact evidence','human','now')",
                [&id],
            ).unwrap();
            sources.push(KnowledgeSourceSelector::Historical {
                source: HistoricalSourceKey {
                    task_id: "task".into(),
                    attempt_id: None,
                    kind: HistorySourceKind::Comment,
                    id,
                },
            });
        }
        let mut selection = Vec::new();
        for index in 0..16 {
            let draft = state
                .app
                .store
                .knowledge_mutate(
                    &actor,
                    &KnowledgeMutationRequest {
                        operation_id: format!("manifest-draft-{index}"),
                        project_id: "project".into(),
                        mutation: KnowledgeMutation::Draft {
                            entry_id: None,
                            expected_version: None,
                            body: KnowledgeDraftBody {
                                title: format!("Evidence {index}"),
                                statement: "Bound reference".into(),
                                category: "design".into(),
                                tags: vec![],
                                sources: sources.clone(),
                            },
                        },
                    },
                )
                .unwrap();
            let entry = state
                .app
                .store
                .knowledge_mutate(
                    &actor,
                    &KnowledgeMutationRequest {
                        operation_id: format!("manifest-approve-{index}"),
                        project_id: "project".into(),
                        mutation: KnowledgeMutation::Approve {
                            entry_id: draft.id.clone(),
                            expected_version: draft.version,
                            revision_id: draft.latest_draft_id.unwrap(),
                            replaces_revision_id: None,
                        },
                    },
                )
                .unwrap();
            let revision = entry.approved_revision_id.unwrap();
            let observation = state
                .app
                .store
                .knowledge_freshness("project", &entry.id, &revision)
                .unwrap();
            selection.push(KnowledgeSelection {
                entry_id: entry.id,
                revision_id: revision,
                expected_entry_version: entry.version,
                observation_fingerprint: observation.fingerprint,
                acknowledged_warning: false,
            });
        }
        let request = KnowledgePreviewRequest {
            project_id: "project".into(),
            consumer: KnowledgeConsumer::Task {
                task_id: "task".into(),
                parent_attempt_id: None,
                continuation: None,
                parent_binding_id: None,
            },
            expected_consumer_version: 1,
            user_text: "Exact task input".into(),
            selection,
        };
        let preview = state.app.store.knowledge_preview(&request).unwrap();
        let manifest = {
            let mut connection = state.app.store.lock().unwrap();
            let tx = connection.transaction().unwrap();
            let manifest = crate::knowledge::prepare_knowledge_manifest_in(
                &tx,
                &request,
                &preview.fingerprint,
                KnowledgeManifestBinding::TaskAttempt {
                    attempt_id: "attempt".into(),
                },
            )
            .unwrap();
            let bytes = serde_json::to_vec(&manifest).unwrap();
            assert!(bytes.len() > crate::knowledge::PREVIEW_RESPONSE_BYTES);
            assert!(bytes.len() <= crate::knowledge::MANIFEST_BYTES);
            crate::knowledge::insert_knowledge_manifest_in(&tx, &manifest).unwrap();
            tx.commit().unwrap();
            manifest
        };
        let read = serde_json::json!({"project_id":"project","read":{"kind":"manifest","manifest_id":manifest.id}});
        let mut request = Request::new(Body::from(read.to_string()));
        *request.headers_mut() = headers;
        let response = api_knowledge_read(State(state.clone()), request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), crate::knowledge::MANIFEST_BYTES)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::to_value(&manifest).unwrap()
        );
        let mut overbound = manifest.clone();
        overbound.id = "overbound-manifest".into();
        overbound.created_at = "x".repeat(crate::knowledge::MANIFEST_BYTES);
        let oversized_response = serde_json::to_value(&overbound).unwrap();
        let response = knowledge_work(
            state.clone(),
            crate::knowledge::MANIFEST_BYTES,
            None,
            move |_| Ok(oversized_response),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = knowledge_response_json(response).await;
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("response is too large"));
        assert!(body.get("outcome_unknown").is_none());
        {
            let mut connection = state.app.store.lock().unwrap();
            let tx = connection.transaction().unwrap();
            let error =
                crate::knowledge::insert_knowledge_manifest_in(&tx, &overbound).unwrap_err();
            assert!(
                error.to_string().contains("serialized data exceeds"),
                "{error:#}"
            );
        }
        assert_eq!(
            state
                .app
                .store
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM knowledge_manifests", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn knowledge_api_auth_bounds_project_isolation_and_human_actor() {
        let (root, app, _, _) = server_test_application();
        let (state, headers, _shutdown) = browser_state(app);
        let body = serde_json::json!({"kind":"mutate","request":{
            "operation_id":"knowledge-draft","project_id":"project","mutation":{"kind":"draft",
            "entry_id":null,"expected_version":null,"body":{"title":"Decision","statement":"Human assertion",
            "category":"design","tags":[],"sources":[{"kind":"user_assertion"}]}}}});
        let make_request = |headers: HeaderMap, body: String| {
            let mut request = Request::new(Body::from(body));
            *request.headers_mut() = headers;
            request
        };
        let mut anonymous = headers.clone();
        anonymous.remove(header::COOKIE);
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(anonymous, body.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(headers.clone(), body.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            knowledge_response_json(response).await["outcome_unknown"],
            false
        );
        let mut headers = headers;
        headers.insert(HeaderName::from_static(protocol::HTTP_HEADER), HeaderValue::from_static(
            r#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1","project_knowledge_v1"]}"#));
        let response = api_knowledge_preview(
            State(state.clone()),
            make_request(headers.clone(), " ".repeat(32 * 1024 + 1)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(
            state
                .app
                .store
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM knowledge_entries", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let mut forged = body.clone();
        forged["actor"] = serde_json::json!({"user_id":"provider"});
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(headers.clone(), forged.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(headers.clone(), body.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        let entry: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(entry["operation_id"], "knowledge-draft");
        let (author, events): (String,i64) = state.app.store.lock().unwrap().query_row(
            "SELECT json_extract(r.body_json,'$.author'),(SELECT COUNT(*) FROM knowledge_events WHERE actor='human_control')
             FROM knowledge_revisions r WHERE r.entry_id=?1", [entry["id"].as_str().unwrap()], |row| Ok((row.get(0)?,row.get(1)?))).unwrap();
        assert_eq!(author, "human_control");
        assert_eq!(events, 1);
        let foreign = serde_json::json!({"project_id":"missing","read":{"kind":"entry","entry_id":entry["id"]}});
        let response = api_knowledge_read(
            State(state.clone()),
            make_request(headers.clone(), foreign.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let mut wrong_owner = body.clone();
        wrong_owner["request"]["project_id"] = serde_json::json!("missing");
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(headers.clone(), wrong_owner.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let refusal = knowledge_response_json(response).await;
        assert_eq!(refusal["operation_id"], "knowledge-draft");
        assert_eq!(refusal["outcome_unknown"], false);
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(headers.clone(), body.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(knowledge_response_json(response).await, entry);

        let mut second_draft = body.clone();
        second_draft["request"]["operation_id"] = "second-knowledge-draft".into();
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(headers.clone(), second_draft.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let second_entry = knowledge_response_json(response).await;
        assert_eq!(second_entry["operation_id"], "second-knowledge-draft");
        assert_ne!(second_entry["id"], entry["id"]);

        let entry_id = entry["id"].as_str().unwrap();
        let revision_id = entry["latest_draft_id"].as_str().unwrap();
        let prior = state
            .app
            .store
            .knowledge_freshness("project", entry_id, revision_id)
            .unwrap();
        let revalidate = serde_json::json!({
            "kind":"revalidate", "operation_id":"first-check", "project_id":"project",
            "entry_id":entry_id, "revision_id":revision_id,
            "expected_version":1, "expected_observation":prior.fingerprint
        });
        let send = |command: &serde_json::Value| {
            api_knowledge_command(
                State(state.clone()),
                make_request(headers.clone(), command.to_string()),
            )
        };
        let response = send(&revalidate).await;
        assert_eq!(response.status(), StatusCode::OK);
        let first = knowledge_response_json(response).await;
        assert_eq!(first["operation_id"], "first-check");
        assert_eq!(first["revision_id"], revision_id);
        assert!(first["sources"].is_array());
        let mut second_check = revalidate.clone();
        second_check["operation_id"] = "second-check".into();
        second_check["expected_observation"] = first["fingerprint"].clone();
        let response = send(&second_check).await;
        assert_eq!(response.status(), StatusCode::OK);
        let second = knowledge_response_json(response).await;
        assert_eq!(second["operation_id"], "second-check");
        assert_eq!(second["revision_id"], revision_id);
        assert_ne!(first["fingerprint"], second["fingerprint"]);
        let response = send(&revalidate).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(knowledge_response_json(response).await, first);
        let count: i64 = state
            .app
            .store
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM knowledge_observations WHERE revision_id=?1",
                [revision_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 3);

        let response = knowledge_work(
            state.clone(),
            crate::knowledge::PREVIEW_RESPONSE_BYTES,
            Some("interrupted-knowledge".into()),
            |_| -> Result<serde_json::Value> { panic!("private worker detail") },
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let interrupted = knowledge_response_json(response).await;
        assert_eq!(interrupted["operation_id"], "interrupted-knowledge");
        assert_eq!(interrupted["outcome_unknown"], true);
        assert!(!interrupted.to_string().contains("private worker detail"));
        state.app.blocking_operations.close();
        let response = api_knowledge_command(
            State(state.clone()),
            make_request(headers, body.to_string()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let refusal = knowledge_response_json(response).await;
        assert_eq!(refusal["outcome_unknown"], false);
        assert!(refusal["error"]
            .as_str()
            .unwrap()
            .contains("was not started"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn knowledge_revalidation_commits_oversized_observation_and_replay_does_not_write_again()
    {
        use crate::domain::*;
        let (root, app, _, _) = server_test_application();
        let repository = server_test_repository(&root, 16);
        let project = crate::workflow::execute(
            &app.store,
            &HumanCommand::AddProject {
                operation_id: "register-observation-repository".into(),
                path: repository.root.clone(),
                display_name: "Observations".into(),
            },
        )
        .unwrap()
        .entity_id;
        let (state, mut headers, _shutdown) = browser_state(app);
        headers.insert(HeaderName::from_static(protocol::HTTP_HEADER), HeaderValue::from_static(
            r#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1","project_knowledge_v1"]}"#));
        let store = &state.app.store;
        let operation_id = "revalidate-oversized";
        let draft = serde_json::json!({"kind":"mutate","request":{
            "operation_id":"draft-oversized-source","project_id":project,"mutation":{"kind":"draft",
            "entry_id":null,"expected_version":null,"body":{"title":"Large observation",
            "statement":"Exact source evidence","category":"note","tags":[],
            "sources":(0..16).map(|index| KnowledgeSourceSelector::Repository {
                commit:repository.head.clone(), path:format!("file-{index}"),
            }).collect::<Vec<_>>()}}}});
        let send = |command: &serde_json::Value| {
            let mut request = Request::new(Body::from(command.to_string()));
            *request.headers_mut() = headers.clone();
            api_knowledge_command(State(state.clone()), request)
        };
        let response = send(&draft).await;
        assert_eq!(response.status(), StatusCode::OK);
        let entry = knowledge_response_json(response).await;
        let entry_id = entry["id"].as_str().unwrap();
        let revision_id = entry["latest_draft_id"].as_str().unwrap();
        let read = |read: serde_json::Value| {
            let body = serde_json::json!({"project_id":project,"read":read});
            let mut request = Request::new(Body::from(body.to_string()));
            *request.headers_mut() = headers.clone();
            api_knowledge_read(State(state.clone()), request)
        };
        let freshness = serde_json::json!({
            "kind":"freshness","entry_id":entry_id,"revision_id":revision_id
        });

        // The linked worktree shares the physical repository. Escaping its
        // longer path once per source contributes over 72 KiB to the response.
        let component = "\u{1}".repeat(150);
        let relinked = root
            .join(&component)
            .join(&component)
            .join(&component)
            .join(&component)
            .join(&component)
            .join("worktree");
        crate::workspace::create_detached_worktree(&repository, &relinked, &repository.head)
            .unwrap();
        let relink = crate::workflow::execute(
            store,
            &HumanCommand::RelinkProject {
                operation_id: "relink-observation-repository".into(),
                project_id: project.clone(),
                path: relinked,
                expected_head: None,
                expected_version: 1,
            },
        )
        .unwrap();
        assert_eq!(relink.state, "relinked");
        assert_eq!(relink.version, Some(2));
        let prior = store
            .knowledge_freshness(&project, entry_id, revision_id)
            .unwrap();
        assert_eq!(prior.state, KnowledgeFreshness::NeedsRevalidation);
        assert!(
            serde_json::to_vec(&prior).unwrap().len() < crate::knowledge::PREVIEW_RESPONSE_BYTES
        );
        let response = read(freshness.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            knowledge_response_json(response).await,
            serde_json::to_value(&prior).unwrap()
        );
        let command = serde_json::json!({
            "kind":"revalidate", "operation_id":operation_id, "project_id":project,
            "entry_id":entry_id, "revision_id":revision_id,
            "expected_version":1, "expected_observation":prior.fingerprint
        });
        let persisted = || {
            store.lock().unwrap().query_row(
                "SELECT (SELECT COUNT(*) FROM knowledge_observations WHERE revision_id=?1), result_json
                 FROM knowledge_operation_receipts WHERE operation_id=?2 AND project_id=?3",
                params![revision_id, operation_id, project],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            ).unwrap()
        };
        let response = send(&command).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = knowledge_response_json(response).await;
        let (count, receipt) = persisted();
        assert_eq!(count, 2);
        assert!(receipt.len() > crate::knowledge::PREVIEW_RESPONSE_BYTES);
        let committed: KnowledgeObservation = serde_json::from_str(&receipt).unwrap();
        assert_eq!(committed.state, KnowledgeFreshness::SourceUnavailable);
        assert_eq!(committed.revision_id, revision_id);
        assert_ne!(committed.fingerprint, prior.fingerprint);
        assert_eq!(
            body,
            serde_json::json!({
                "kind":"revalidation_confirmed", "operation_id":operation_id, "project_id":project,
                "entry_id":entry_id, "revision_id":revision_id, "fingerprint":committed.fingerprint
            })
        );

        let response = send(&command).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(knowledge_response_json(response).await, body);
        let mut conflicting = command;
        conflicting["expected_version"] = 2.into();
        let response = send(&conflicting).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            knowledge_response_json(response).await["outcome_unknown"],
            false
        );
        assert_eq!(persisted(), (count, receipt));

        let response = read(serde_json::json!({"kind":"entry","entry_id":entry_id})).await;
        assert_eq!(response.status(), StatusCode::OK);
        let reopened_entry = knowledge_response_json(response).await;
        assert_eq!(reopened_entry["latest_draft_id"], revision_id);
        let response = read(serde_json::json!({
            "kind":"revision","entry_id":entry_id,"revision_id":revision_id
        }))
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(knowledge_response_json(response).await["id"], revision_id);
        let response = read(freshness.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        let reopened_observation = knowledge_response_json(response).await;
        let mut expected_view = serde_json::to_value(&committed).unwrap();
        expected_view["sources_omitted"] = committed.sources.len().into();
        expected_view["sources"] = serde_json::json!([]);
        assert_eq!(reopened_observation, expected_view);
        assert_eq!(
            store
                .knowledge_freshness(&project, entry_id, revision_id)
                .unwrap()
                .sources
                .len(),
            16
        );

        let next = serde_json::json!({
            "kind":"revalidate", "operation_id":"revalidate-after-reopen", "project_id":project,
            "entry_id":entry_id, "revision_id":revision_id,
            "expected_version":reopened_entry["version"],
            "expected_observation":reopened_observation["fingerprint"]
        });
        let response = send(&next).await;
        assert_eq!(response.status(), StatusCode::OK);
        let next_confirmation = knowledge_response_json(response).await;
        assert_eq!(next_confirmation["kind"], "revalidation_confirmed");
        assert_eq!(next_confirmation["operation_id"], "revalidate-after-reopen");
        assert_eq!(persisted().0, count + 1);
        let response = read(freshness).await;
        assert_eq!(response.status(), StatusCode::OK);
        let latest = knowledge_response_json(response).await;
        assert_eq!(latest["fingerprint"], next_confirmation["fingerprint"]);
        assert_eq!(latest["sources"], serde_json::json!([]));
        assert_eq!(latest["sources_omitted"], 16);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn task_knowledge_command_distinguishes_ownership_refusal_from_post_receipt_failure() {
        use crate::domain::{
            KnowledgeConsumer, KnowledgePreparationAction, KnowledgePreviewRequest,
            PrepareNextRunKnowledge,
        };

        let (root, app, _, _) = server_test_application();
        let repository = server_test_repository(&root, 1);
        let project = crate::workflow::execute(
            &app.store,
            &HumanCommand::AddProject {
                operation_id: "register-rework-repository".into(),
                path: repository.root.clone(),
                display_name: "Rework".into(),
            },
        )
        .unwrap()
        .entity_id;
        let task = "rework-task";
        let parent = "rework-parent";
        let snapshot = "rework-accepted";
        let created_at = "2026-01-01T00:00:00Z";
        let parent_path = root.join("parent-worktree");
        crate::workspace::create_detached_worktree(&repository, &parent_path, &repository.head)
            .unwrap();
        let (manifest, manifest_hash) = crate::snapshot::capture(
            &repository,
            &parent_path,
            &app.paths.artifacts.join("snapshots").join(snapshot),
        )
        .unwrap();
        // Seed the reviewed parent boundary. The continuation command owns
        // staging the child, intent, frozen Knowledge, and durable receipt.
        let policy_hash = hex::encode(Sha256::digest(
            std::fs::read(parent_path.join("file-0")).unwrap(),
        ));
        let task_profiles = ["manager", "explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"]
            .map(|role| serde_json::json!({
                "role":role,"settings_revision":1,"profile":{},"source":"project_default",
                "profile_hash":policy_hash,"project_config_revision_id":"fixture-config",
                "project_configuration_hash":policy_hash,"adapter":"codex","adapter_hash":policy_hash,
                "capability_id":role,"capability_key":policy_hash,"capability_proof_hash":policy_hash
            }));
        let policy = serde_json::json!({
            "kind":"activated_project","workflow_id":crate::trip::WORKFLOW_ID,
            "upstream_source_hash":crate::trip::source_hash(),"overlay_hash":crate::trip::overlay_hash(),
            "manifest_hash":policy_hash,"files":{"file-0":policy_hash},"task_profiles":task_profiles,
            "base_project_configuration_distinct":true
        });
        let user_text = {
            let connection = app.store.lock().unwrap();
            connection.execute(
                "UPDATE trip_project_state SET readiness='ready',workflow_id=?1,package_version=?2,
                 upstream_source_hash=?3,overlay_hash=?4 WHERE project_id=?5",
                params![crate::trip::WORKFLOW_ID, crate::trip::PACKAGE_VERSION, crate::trip::source_hash(),
                    crate::trip::overlay_hash(), project],
            ).unwrap();
            connection.execute(
                "INSERT INTO tasks(id,project_id,title,lifecycle,attention,created_at,updated_at)
                 VALUES(?1,?2,'Reviewed parent','awaiting_review','needs_human_review',?3,?3)",
                params![task, project, created_at],
            ).unwrap();
            connection.execute(
                "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,
                 accepted_snapshot_id,candidate_hash,workflow_version,workflow_hash,scope_hash,configuration_hash,
                 legacy_migration_required,created_at,updated_at)
                 VALUES(?1,?2,'rework-context','awaiting_human_review',?3,1,'running',?4,?5,?6,?7,?8,?9,0,?10,?10)",
                params![parent, task, repository.head, snapshot, manifest_hash,
                    crate::trip::WORKFLOW_ID, crate::workflow_resources::workflow_hash(),
                    crate::store::json_hash(&serde_json::json!({
                        "title":"Reviewed parent", "description":"", "acceptance_criteria":[],
                        "base_revision":repository.head,
                    })).unwrap(),
                    crate::store::json_hash(&serde_json::json!([])).unwrap(), created_at],
            ).unwrap();
            connection.execute(
                "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
                 policy_json,state,created_at,updated_at)
                 VALUES('rework-workspace',?1,?2,?3,?4,?4,?5,'ready',?6,?6)",
                params![parent, repository.identity, parent_path.to_str().unwrap(), repository.head,
                    policy.to_string(), created_at],
            ).unwrap();
            connection.execute(
                "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
                 VALUES('rework-claim',?1,?2,?3,'running',?4,?4)",
                params![task, parent, repository.identity, created_at],
            ).unwrap();
            connection.execute(
                "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
                 VALUES(?1,?2,'accepted',?3,?4,?5,1,?6)",
                params![snapshot, parent, manifest.snapshot_base, manifest_hash,
                    serde_json::to_string(&manifest).unwrap(), created_at],
            ).unwrap();
            crate::knowledge::task_knowledge_input_in(&connection, task).unwrap()
        };
        let preview = app
            .store
            .knowledge_preview(&KnowledgePreviewRequest {
                project_id: project.clone(),
                consumer: KnowledgeConsumer::Task {
                    task_id: task.into(),
                    parent_attempt_id: Some(parent.into()),
                    continuation: Some("trip_rework".into()),
                    parent_binding_id: Some(snapshot.into()),
                },
                expected_consumer_version: 1,
                user_text,
                selection: vec![],
            })
            .unwrap();
        let request = PrepareNextRunKnowledge {
            operation_id: "task-knowledge-operation".into(),
            project_id: project,
            task_id: task.into(),
            parent_attempt_id: parent.into(),
            continuation_kind: "trip_rework".into(),
            expected_task_version: 1,
            expected_preparation_version: None,
            parent_result_binding_id: snapshot.into(),
            parent_review_binding_id: None,
            selection: vec![],
            preview_fingerprint: preview.fingerprint,
            action: KnowledgePreparationAction::SaveAndContinueRework,
        };
        let command = HumanCommand::PrepareNextRunKnowledge {
            request: request.clone(),
        };
        let staged = crate::workflow::execute(&app.store, &command).unwrap();
        assert_eq!(staged.state, "rework_created");
        assert_eq!(staged.detail["child_attempt_id"], staged.entity_id);
        assert_eq!(staged.detail["parent_attempt_id"], parent);
        assert_eq!(staged.detail["preparation_version"], 1);
        let blocker = app.paths.artifacts.join("worktrees");
        std::fs::write(&blocker, "A file blocks the worktree parent directory").unwrap();

        let (state, mut headers, _shutdown) = browser_state(app);
        headers.insert(HeaderName::from_static(protocol::HTTP_HEADER), HeaderValue::from_static(
            r#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1","project_knowledge_v1"]}"#));
        let persisted = || {
            state
                .app
                .store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM attempts WHERE parent_attempt_id=?1),
                        (SELECT state FROM rework_intents WHERE new_attempt_id=?2), result_json
                 FROM operation_receipts WHERE operation_id=?3 AND actor_key='human_control'
                   AND operation_kind='human_command'",
                    params![parent, staged.entity_id, request.operation_id],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .unwrap()
        };
        let (count, intent_state, receipt) = persisted();
        assert_eq!(count, 1);
        assert_eq!(intent_state, "reserved");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&receipt).unwrap(),
            serde_json::to_value(&staged).unwrap()
        );

        for _ in 0..2 {
            let response =
                api_command(State(state.clone()), headers.clone(), Json(command.clone())).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let unknown = knowledge_response_json(response).await;
            assert_eq!(unknown["operation_id"], request.operation_id);
            assert_eq!(unknown["outcome_unknown"], true);
            assert!(!unknown.to_string().contains(staged.entity_id.as_str()));
            assert_eq!(
                persisted(),
                (1, "recovery_required".into(), receipt.clone())
            );
        }
        assert!(blocker.is_file());
        let (failure, recovering): (String, bool) = state
            .app
            .store
            .lock()
            .unwrap()
            .query_row(
                "SELECT json_extract(i.result_json,'$.reason'),
                    a.status='needs_recovery' AND t.attention='needs_recovery'
             FROM rework_intents i JOIN attempts a ON a.id=i.new_attempt_id
             JOIN tasks t ON t.id=a.task_id WHERE i.new_attempt_id=?1",
                [&staged.entity_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(recovering);
        assert!(
            failure.contains("Could not inspect the reserved rework folder"),
            "{failure}"
        );

        let conflicting = HumanCommand::PrepareNextRunKnowledge {
            request: PrepareNextRunKnowledge {
                project_id: "different-project".into(),
                ..request
            },
        };
        let response = api_command(State(state.clone()), headers, Json(conflicting)).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let refused = knowledge_response_json(response).await;
        assert_eq!(refused["operation_id"], "task-knowledge-operation");
        assert_eq!(refused["outcome_unknown"], false);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn stage_a_permission_preview_handler_is_read_only_and_bound_to_revision() {
        let (root, app, binding, _) = server_test_application();
        let repository_path = root.join("preview-repository");
        std::fs::create_dir(&repository_path).unwrap();
        for arguments in ["init -q", "-c user.name=Fixture -c user.email=fixture@example.invalid -c commit.gpgsign=false -c core.hooksPath=/dev/null commit --allow-empty -qm fixture"] {
            let mut git = std::process::Command::new("git");
            git.current_dir(&repository_path).args(arguments.split_whitespace());
            for variable in ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"] {
                git.env_remove(variable);
            }
            assert!(git.output().unwrap().status.success());
        }
        let repository = crate::workspace::inspect(&repository_path).unwrap();
        let worktree = root.join("preview-worktree");
        crate::workspace::create_detached_worktree(&repository, &worktree, &repository.head)
            .unwrap();
        let worktree = worktree.canonicalize().unwrap();
        let executable = std::fs::canonicalize("/usr/bin/true").unwrap();
        let family = serde_json::json!({
            "executable_kind":"absolute", "executable_value":executable,
            "display_family":"true with all arguments", "canonical_executable":executable,
            "registered_root":repository.root, "repository_identity":repository.identity,
            "worktree_path":worktree, "session_preview":{}, "project_preview":{}
        });
        {
            let connection = app.store.lock().unwrap();
            let (rp, wp) = (
                repository.root.to_string_lossy(),
                worktree.to_string_lossy(),
            );
            let (sid, gid) = (&binding.session_id, &binding.role_generation_id);
            let (identity, head) = (&repository.identity, &repository.head);
            let executable = executable.to_string_lossy();
            connection.execute(
                "UPDATE projects SET repository_path=?1,repository_identity=?2,base_revision=?3 WHERE id='project'",
                params![rp, identity, head],
            ).unwrap();
            connection.execute(
                "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                 VALUES('preview-workspace','attempt',?1,?2,?3,?3,'{}','ready','2026-01-01','2026-01-01')",
                params![identity, wp, head],
            ).unwrap();
            connection.execute(
                "UPDATE sessions SET native_session_id='preview-native',capability_key='preview-policy' WHERE id=?1",
                params![sid],
            ).unwrap();
            connection.execute(
                "INSERT INTO permission_requests(id,hook_invocation_nonce,connection_nonce,provider,project_id,task_id,attempt_id,session_id,role_generation_id,role,service_boot_id,native_session_id,cwd,policy_fingerprint,tool_name,input_digest,input_json,family_json,created_at,deadline_at,state,updated_at)
                 VALUES('preview-request','preview-hook','preview-connection','codex','project','task','attempt',?1,?2,'manager','preview-boot','preview-native',?3,'preview-policy','shell','preview-digest','{}',?4,'2026-01-01','9999-01-01T00:00:00Z','pending','2026-01-01')",
                params![sid, gid, wp, family.to_string()],
            ).unwrap();
            connection.execute(
                "INSERT INTO permission_rules(id,provider,project_id,role,lifetime,session_id,role_generation_id,native_session_id,registered_root,repository_identity,worktree_path,executable_kind,executable_value,display_family,policy_fingerprint,created_by,created_at,use_count)
                 VALUES('preview-rule','codex','project','manager','session',?1,?2,'preview-native',?3,?4,?5,'absolute',?6,'true','preview-policy','human','2026-01-01',7)",
                params![sid, gid, rp, identity, wp, executable],
            ).unwrap();
        }
        let snapshot = || {
            let connection = app.store.lock().unwrap();
            connection.query_row(
                "SELECT json_object('rules',(SELECT json_group_array(json_object('id',id,'uses',use_count,'revision',revision,'revoked',revoked_at,'last_used',last_used_at,'provider',provider,'role',role,'scope',lifetime,'session',session_id,'generation',role_generation_id,'native',native_session_id,'root',registered_root,'repository',repository_identity,'worktree',worktree_path,'kind',executable_kind,'value',executable_value,'policy',policy_fingerprint)) FROM permission_rules),
                 'receipts',(SELECT COUNT(*) FROM operation_receipts),'resolutions',(SELECT COUNT(*) FROM permission_native_resolutions),
                 'request',(SELECT json_object('input',input_json,'state',state,'revision',revision,'kind',decision_kind,'actor',decision_actor,'reason',decision_reason,'decided',decided_at,'rule',matching_rule_id,
                 'delivery',delivery_state,'reserved',delivery_reserved_at,'behavior',reserved_behavior,'delivered',delivered_at,'unknown',delivery_unknown_at,'delivery_reason',delivery_reason,'consumed',consumed_at,'updated',updated_at) FROM permission_requests WHERE id='preview-request'))",
                [], |row| row.get::<_, String>(0),
            ).unwrap()
        };
        let before = snapshot();
        let (state, mut headers, _) = browser_state(app.clone());
        headers.insert(protocol::HTTP_HEADER, HeaderValue::from_static(
            r#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1","task_interactions_v1"]}"#,
        ));
        let mut sample = crate::domain::PermissionCoverageSample {
            request_id: "preview-request".into(),
            expected_revision: 1,
            command: "/usr/bin/true --help".into(),
            lifetime: crate::domain::PermissionLifetime::Session,
        };
        let mut unauthenticated = headers.clone();
        unauthenticated.remove(header::COOKIE);
        assert_eq!(
            api_permission_coverage(State(state.clone()), unauthenticated, Json(sample.clone()))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        for (command, status, reason) in [
            ("/usr/bin/true --help", "eligible", "family_compatible"),
            ("/usr/bin/false", "ineligible", "executable_family_mismatch"),
            ("sh -c true", "ineligible", "command_policy"),
            ("/usr/bin/true > output", "ineligible", "command_policy"),
        ] {
            sample.command = command.into();
            let response = api_permission_coverage(
                State(state.clone()),
                headers.clone(),
                Json(sample.clone()),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            let preview: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(preview["status"], status);
            assert_eq!(preview["reason_code"], reason);
        }
        sample.expected_revision += 1;
        let response = api_permission_coverage(State(state), headers, Json(sample)).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(snapshot(), before);
        let _ = std::fs::remove_dir_all(root);
    }

    async fn invoke_operation(
        state: WebState,
        headers: HeaderMap,
        operation: WebOperation,
    ) -> (StatusCode, serde_json::Value) {
        let response = api_operation(State(state), headers, Json(operation)).await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn command_and_role_preparation_keep_admission_until_cancelled_work_finishes() {
        for preparation in [false, true] {
            let (root, app, _, _) = server_test_application();
            let (state, headers, _) = browser_state(app);
            let store = state.app.store.clone();
            let (locked_tx, locked_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let locker = std::thread::spawn(move || {
                let _guard = store.lock().unwrap();
                locked_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            });
            locked_rx.recv().unwrap();
            let initial = state.app.blocking_operations.available_permits();
            let request_state = state.clone();
            let request_headers = headers.clone();
            let handler = tokio::spawn(async move {
                if preparation {
                    api_role_preparations(
                        State(request_state),
                        AxumPath("missing-task".to_owned()),
                        request_headers,
                    )
                    .await
                } else {
                    api_command(
                        State(request_state),
                        request_headers,
                        Json(HumanCommand::SetQueuePaused {
                            operation_id: uuid::Uuid::new_v4().to_string(),
                            project_id: "missing-project".into(),
                            expected_version: 1,
                            paused: true,
                        }),
                    )
                    .await
                }
            });
            tokio::time::timeout(Duration::from_secs(1), async {
                while state.app.blocking_operations.available_permits() == initial {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let diagnostics = tokio::time::timeout(
                Duration::from_millis(250),
                api_diagnostics(State(state.clone()), headers),
            )
            .await
            .unwrap();
            assert_eq!(diagnostics.status(), StatusCode::OK);
            handler.abort();
            assert!(handler.await.unwrap_err().is_cancelled());
            assert_eq!(
                state.app.blocking_operations.available_permits(),
                initial - 1
            );
            release_tx.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(2), async {
                while state.app.blocking_operations.available_permits() != initial {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            locker.join().unwrap();
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[tokio::test]
    async fn blocking_admission_refuses_before_dispatch_and_worker_failure_is_distinct() {
        let permits = Arc::new(Semaphore::new(1));
        permits.close();
        let called = Arc::new(AtomicBool::new(false));
        let called_inside = Arc::clone(&called);
        let result = admitted_blocking_work(permits, move || {
            called_inside.store(true, AtomicOrdering::SeqCst)
        })
        .await;
        assert!(matches!(result, Err(BlockingWorkError::Admission)));
        assert!(!called.load(AtomicOrdering::SeqCst));
        let result = admitted_blocking_work(Arc::new(Semaphore::new(1)), || {
            panic!("injected worker failure")
        })
        .await;
        assert!(matches!(result, Err(BlockingWorkError::Interrupted(_))));
    }

    #[tokio::test]
    async fn saturated_handlers_cancelled_before_admission_never_run() {
        use std::{future::Future, task::Poll};
        for preparation in [false, true] {
            let (root, app, _, _) = server_test_application();
            let (state, headers, _) = browser_state(app);
            let capacity = state.app.blocking_operations.available_permits();
            let held = state
                .app
                .blocking_operations
                .clone()
                .acquire_many_owned(capacity as u32)
                .await
                .unwrap();
            let operation_id = uuid::Uuid::new_v4().to_string();
            let command = HumanCommand::SetQueuePaused {
                operation_id: operation_id.clone(),
                project_id: "project".into(),
                expected_version: 1,
                paused: false,
            };
            let request_state = state.clone();
            let mut handler = Box::pin(async move {
                if preparation {
                    api_role_preparations(State(request_state), AxumPath("task".into()), headers)
                        .await
                } else {
                    api_command(State(request_state), headers, Json(command)).await
                }
            });
            std::future::poll_fn(|context| {
                assert!(handler.as_mut().poll(context).is_pending());
                Poll::Ready(())
            })
            .await;
            assert_eq!(state.app.blocking_operations.available_permits(), 0);
            drop(handler);
            drop(held);
            tokio::task::yield_now().await;
            assert_eq!(state.app.blocking_operations.available_permits(), capacity);
            let connection = state.app.store.lock().unwrap();
            assert_eq!(
                connection
                    .query_row(
                        "SELECT COUNT(*) FROM operation_receipts WHERE operation_id=?1",
                        params![operation_id],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
            assert_eq!(
                connection
                    .query_row(
                        "SELECT version FROM projects WHERE id='project'",
                        [],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                1
            );
            drop(connection);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn trip_application_replays_exact_receipts_before_unavailable_inventory() {
        use crate::workflow_resources::{progression_allowances, workflow_hash, WORKFLOW_VERSION};

        let (root, app, _, _) = server_test_application();
        {
            let connection = app.store.lock().unwrap();
            connection
                .execute(
                    "UPDATE attempts SET workflow_version=?1,workflow_hash=?2,legacy_migration_required=0
                     WHERE id='attempt' AND task_id='task'",
                    rusqlite::params![WORKFLOW_VERSION, workflow_hash()],
                )
                .unwrap();
            let (_, allowance) = progression_allowances()
                .into_iter()
                .find(|(kind, _)| *kind == "plan")
                .unwrap();
            connection
                .execute(
                    "INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,spent)
                     VALUES('trip-budget','attempt','plan',?1,0)",
                    [allowance],
                )
                .unwrap();
        }
        let action = crate::domain::TripHumanAction::ExtendReviewBudget {
            task_id: "task".into(),
            attempt_id: "attempt".into(),
            expected_task_version: 1,
            review_kind: "plan".into(),
            additional: 1,
        };
        let command = HumanCommand::Trip {
            operation_id: "trip-saved".into(),
            action: action.clone(),
        };
        let saved = app.execute_human_command(&command).unwrap();
        app.supervisor
            .fail_process_inventory_for_tests(Some("deterministic inventory failure"));
        assert_eq!(
            serde_json::to_value(app.execute_human_command(&command).unwrap()).unwrap(),
            serde_json::to_value(saved).unwrap()
        );
        let conflicting = HumanCommand::Trip {
            operation_id: "trip-saved".into(),
            action: crate::domain::TripHumanAction::ExtendReviewBudget {
                task_id: "task".into(),
                attempt_id: "attempt".into(),
                expected_task_version: 1,
                review_kind: "plan".into(),
                additional: 2,
            },
        };
        assert!(app
            .execute_human_command(&conflicting)
            .unwrap_err()
            .to_string()
            .contains("another request"));
        let missing = HumanCommand::Trip {
            operation_id: "trip-missing".into(),
            action,
        };
        let error = app.execute_human_command(&missing).unwrap_err();
        assert!(format!("{error:#}").contains("deterministic inventory failure"));
        assert!(!error.is::<crate::trip::TripOutcomeUnknown>());
        let connection = app.store.lock().unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT extension_allowance FROM review_budgets WHERE id='trip-budget'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .query_row("SELECT version FROM tasks WHERE id='task'", [], |row| row
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
            2
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM operation_receipts WHERE operation_id='trip-missing'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        drop(connection);
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn trip_cancel_setup_preparation_accepts_legacy_begin_and_replays_both_commands() {
        use serde_json::json;

        let (root, app, project) = tokio::task::spawn_blocking(|| {
            let (root, app, _, _) = server_test_application();
            let repository = server_test_repository(&root, 1);
            for (key, value) in [
                ("user.name", "Fixture"),
                ("user.email", "fixture@example.invalid"),
            ] {
                assert!(std::process::Command::new("git")
                    .current_dir(&repository.root)
                    .args(["config", key, value])
                    .output()
                    .unwrap()
                    .status
                    .success());
            }
            let project = crate::workflow::execute(
                &app.store,
                &HumanCommand::AddProject {
                    operation_id: "register".into(),
                    path: repository.root,
                    display_name: "Setup".into(),
                },
            )
            .unwrap();
            (root, app, project.entity_id)
        })
        .await
        .unwrap();
        let (state, headers, _shutdown) = browser_state(app);
        let browser = |body| {
            api_command(
                State(state.clone()),
                headers.clone(),
                Json(serde_json::from_value(body).unwrap()),
            )
        };
        let desktop = |body| {
            let app = state.app.clone();
            tokio::task::spawn_blocking(move || {
                desktop::dispatch(
                    &app,
                    &[],
                    control::DesktopRequest {
                        incarnation: app.service_boot_id().into(),
                        method: "POST".into(),
                        path: "/api/command".into(),
                        body,
                    },
                )
            })
        };
        let begin = json!({
            "kind":"trip","operation_id":"begin","action":"begin_setup",
            "project_id":project,"expected_project_version":1,
            "host_manager":{"provider":"codex","model":"fixture-model","effort":"high"}
        });
        let prepared = knowledge_response_json(browser(begin.clone()).await).await;
        assert_eq!(prepared["result"]["state"], "discovery_ready", "{prepared}");
        let setup = &prepared["result"]["entity_id"];
        let cancel = json!({
            "kind":"trip","operation_id":"cancel","action":"cancel_setup_preparation",
            "project_id":project,"expected_project_version":1,"setup_operation_id":setup,
            "discovery_attempt_id":prepared["result"]["detail"]["discovery_attempt_id"]
        });
        let cancelled = knowledge_response_json(desktop(cancel.clone()).await.unwrap()).await;
        assert_eq!(
            cancelled["result"]["entity_kind"], "trip_setup",
            "{cancelled}"
        );
        assert_eq!(&cancelled["result"]["entity_id"], setup);
        assert_eq!(cancelled["result"]["state"], "aborted");
        assert_eq!(cancelled["result"]["version"], 2);
        state
            .app
            .supervisor
            .fail_process_inventory_for_tests(Some("inventory unavailable"));
        assert_eq!(
            knowledge_response_json(browser(begin).await).await,
            prepared
        );
        assert_eq!(
            knowledge_response_json(desktop(cancel.clone()).await.unwrap()).await,
            cancelled
        );
        let mut changed = cancel;
        changed["discovery_attempt_id"] = "other".into();
        let response = desktop(changed).await.unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let refusal = knowledge_response_json(response).await;
        assert_eq!(refusal["operation_id"], "cancel");
        assert_eq!(refusal["outcome_unknown"], false);
        assert!(refusal["error"]
            .as_str()
            .unwrap()
            .contains("another request"));
        assert!(refusal.get("terminal_refusal").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn trip_production_mapper_distinguishes_rollback_current_and_persisted_progress() {
        let (root, app, _, _) = server_test_application();
        app.store.lock().unwrap().execute_batch(
            "INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,spent) VALUES('trip-budget','attempt','plan',2,0);
             CREATE TRIGGER trip_mapper_receipt BEFORE INSERT ON operation_receipts
             WHEN NEW.operation_id='mapper-rollback' BEGIN SELECT RAISE(ABORT,'mapper receipt failure'); END;"
        ).unwrap();
        let runtime = crate::trip::CapabilityRuntime::from_store(
            &app.store,
            app.hooks.clone(),
            app.paths.role_socket.clone(),
            std::env::current_exe().unwrap(),
        );
        let budget = crate::domain::TripHumanAction::ExtendReviewBudget {
            task_id: "task".into(),
            attempt_id: "attempt".into(),
            expected_task_version: 1,
            review_kind: "plan".into(),
            additional: 1,
        };
        let rollback = crate::trip::execute_human_with_runtime(
            &app.store,
            &app.paths,
            &runtime,
            "mapper-rollback",
            &budget,
        )
        .unwrap_err();
        let refusal = crate::trip::execute_human_with_runtime(
            &app.store,
            &app.paths,
            &runtime,
            "mapper-refusal",
            &crate::domain::TripHumanAction::ExtendReviewBudget {
                task_id: "task".into(),
                attempt_id: "attempt".into(),
                expected_task_version: 1,
                review_kind: "final".into(),
                additional: 1,
            },
        )
        .unwrap_err();
        for (operation, error) in [("mapper-rollback", rollback), ("mapper-refusal", refusal)] {
            let response = human_command_error_response(operation, &error);
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["outcome_unknown"], false);
            assert_eq!(body["operation_id"], operation);
        }
        let repository = root.join("mapper-repository");
        std::fs::create_dir(&repository).unwrap();
        for arguments in [
            vec!["init", "-b", "main"],
            vec!["config", "user.name", "Fixture"],
            vec!["config", "user.email", "fixture@example.invalid"],
            vec!["commit", "--allow-empty", "-m", "fixture"],
        ] {
            assert!(std::process::Command::new("git")
                .args(arguments)
                .current_dir(&repository)
                .output()
                .unwrap()
                .status
                .success());
        }
        let project = crate::workflow::execute(
            &app.store,
            &HumanCommand::AddProject {
                operation_id: "mapper-project".into(),
                path: repository,
                display_name: "Mapper project".into(),
            },
        )
        .unwrap()
        .entity_id;
        let begin = crate::domain::TripHumanAction::BeginSetup {
            project_id: project.clone(),
            expected_project_version: 1,
            host_manager: crate::domain::RoleOverride {
                provider: crate::domain::Provider::Codex,
                model: "fixture-model".into(),
                effort: "high".into(),
            },
        };
        app.store
            .lock()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER trip_mapper_setup_receipt BEFORE INSERT ON operation_receipts
             WHEN NEW.operation_id='mapper-progress' AND NEW.operation_kind='trip_command'
             BEGIN SELECT RAISE(ABORT,'mapper setup receipt failure'); END;",
            )
            .unwrap();
        let current = crate::trip::execute_human_with_runtime(
            &app.store,
            &app.paths,
            &runtime,
            "mapper-progress",
            &begin,
        )
        .unwrap_err();
        assert!(format!("{current:#}").contains("mapper setup receipt failure"));
        app.store.lock().unwrap().execute_batch(
            "CREATE TRIGGER trip_mapper_recovery_failure BEFORE UPDATE ON trip_setup_operations
             WHEN NEW.state='workspace_recovery_required' BEGIN SELECT RAISE(ABORT,'recovery recording failed'); END;"
        ).unwrap();
        let workspace: String = app.store.lock().unwrap().query_row(
            "SELECT w.path FROM workspaces w JOIN trip_setup_operations s ON s.discovery_attempt_id=w.attempt_id WHERE s.project_id=?1",
            params![project], |row| row.get(0),
        ).unwrap();
        std::fs::write(
            std::path::Path::new(&workspace).join(".agents/trip-explorer/agentpane-overlay.md"),
            b"drift",
        )
        .unwrap();
        let persisted = crate::trip::execute_human_with_runtime(
            &app.store,
            &app.paths,
            &runtime,
            "mapper-progress",
            &begin,
        )
        .unwrap_err();
        assert!(format!("{persisted:#}").contains("recovery recording failed"));
        app.store.lock().unwrap().execute("DELETE FROM audit_events WHERE operation_id='mapper-progress' AND event_code='trip.command.progress'", []).unwrap();
        let historical = crate::trip::execute_human_with_runtime(
            &app.store,
            &app.paths,
            &runtime,
            "mapper-progress",
            &begin,
        )
        .unwrap_err();
        assert!(format!("{historical:#}").contains("recovery recording failed"));
        for error in [
            current,
            persisted,
            historical,
            crate::permissions::ApprovalOutcomeUnknown.into(),
        ] {
            let response = human_command_error_response("mapper-progress", &error);
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["outcome_unknown"], true);
            assert_eq!(body["operation_id"], "mapper-progress");
            assert!(body.get("terminal_refusal").is_none());
            assert!(body["error"]
                .as_str()
                .unwrap()
                .contains("Refresh and check"));
        }
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn occurrence_stop_intent_requires_its_feature_and_preserves_legacy_command() {
        let (root, app, _, _) = server_test_application();
        let (state, mut headers, _) = browser_state(app);
        headers.insert(protocol::HTTP_HEADER, HeaderValue::from_static(
            r#"{"generation":6,"client_kind":"browser","required_features":["http_operational_v1"]}"#,
        ));
        let command = HumanCommand::RequestRecipeScheduleOccurrenceStop {
            operation_id: "typed-stop".into(),
            intent: crate::domain::ScheduleOccurrenceStopIntent {
                project_id: "project".into(),
                schedule_id: "schedule".into(),
                expected_version: 1,
                occurrence_id: "occurrence".into(),
                authorization_id: "grant".into(),
            },
        };
        let response =
            api_command_with_executor(state.clone(), headers.clone(), command.clone(), |_, _| {
                StatusCode::ACCEPTED.into_response()
            })
            .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let legacy = HumanCommand::StopRecipeScheduleOccurrence {
            operation_id: "legacy-stop".into(),
            project_id: "project".into(),
            schedule_id: "schedule".into(),
            expected_version: 1,
            binding: crate::domain::ScheduleStopBinding {
                occurrence_id: "occurrence".into(),
                authorization_id: "grant".into(),
                attempt_id: "attempt".into(),
                session_id: "session".into(),
                resume_invocation_id: None,
                role_generation_id: "generation".into(),
                transcript_epoch: "epoch".into(),
                process: None,
            },
        };
        assert_eq!(
            api_command_with_executor(state.clone(), headers.clone(), legacy, |_, _| {
                StatusCode::ACCEPTED.into_response()
            })
            .await
            .status(),
            StatusCode::ACCEPTED
        );
        headers.insert(protocol::HTTP_HEADER, HeaderValue::from_str(&serde_json::json!({
            "generation":6,"client_kind":"browser",
            "required_features":["http_operational_v1",protocol::SCHEDULE_OCCURRENCE_STOP_INTENT_FEATURE]
        }).to_string()).unwrap());
        assert_eq!(
            api_command_with_executor(state.clone(), headers.clone(), command.clone(), |_, _| {
                StatusCode::ACCEPTED.into_response()
            })
            .await
            .status(),
            StatusCode::ACCEPTED
        );
        headers.remove(header::COOKIE);
        assert_eq!(
            api_command_with_executor(state.clone(), headers, command, |_, _| {
                StatusCode::ACCEPTED.into_response()
            })
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            state
                .app
                .store
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM operation_receipts", [], |row| row
                    .get::<_, i64>(0),)
                .unwrap(),
            0
        );
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn setup_probe_command_confirms_only_the_exact_durable_refusal() {
        use crate::domain::TripHumanAction;

        let (root, app, _, _) = server_test_application();
        let original = TripHumanAction::AuthorizeSetupProbes {
            setup_operation_id: "setup".into(),
            proposal_hash: "proposal-a".into(),
        };
        let hash = crate::store::json_hash(&original).unwrap();
        let saved_draft = serde_json::json!({
            "operation_id": "save-proposal-a",
            "entity_kind": "trip_setup",
            "entity_id": "setup",
            "state": "draft_saved",
            "detail": {"proposal_hash": "proposal-a"}
        })
        .to_string();
        {
            let connection = app.store.lock().unwrap();
            connection.execute(
                "INSERT INTO trip_setup_operations(id,project_id,state,target_inventory_json,proposal_json,proposal_hash,created_at,updated_at)
                 VALUES('setup','project','draft','{}','{}','proposal-b','2026-01-01','2026-01-01')",
                [],
            ).unwrap();
            connection.execute(
                "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
                 VALUES('save-proposal-a','human_control','trip_command','save-hash',?1,'2026-01-01')",
                params![saved_draft],
            ).unwrap();
            connection.execute(
                "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES('saved-a','save-proposal-a','human','trip.command.applied','trip_setup','setup',?1,'2026-01-01'),
                       ('partial-a','partial','human','trip.command.progress','trip_setup','setup',?2,'2026-01-01'),
                       ('historical-a','historical','human','trip.command.applied','trip_setup','setup',?3,'2026-01-01')",
                params![
                    saved_draft,
                    serde_json::json!({"request_hash":hash,"recovery_identity":"setup"}).to_string(),
                    serde_json::json!({"state":"probes_authorized"}).to_string(),
                ],
            ).unwrap();
        }
        let (state, headers, _) = browser_state(app);
        let authorize = |operation_id: &str, action| {
            api_command(
                State(state.clone()),
                headers.clone(),
                Json(HumanCommand::Trip {
                    operation_id: operation_id.into(),
                    action,
                }),
            )
        };
        let wrong_hash = TripHumanAction::AuthorizeSetupProbes {
            setup_operation_id: "setup".into(),
            proposal_hash: "wrong-proposal".into(),
        };
        for (id, action) in [
            ("saved", wrong_hash.clone()),
            ("partial", original.clone()),
            ("historical", original.clone()),
        ] {
            let response = authorize(id, action).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body = knowledge_response_json(response).await;
            assert_eq!(body["operation_id"], id);
            assert_eq!(body["outcome_unknown"], true);
            assert!(body.get("terminal_refusal").is_none());
        }
        for _ in 0..2 {
            let response = authorize("saved", original.clone()).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body = knowledge_response_json(response).await;
            assert_eq!(body["operation_id"], "saved");
            assert_eq!(body["outcome_unknown"], false);
            assert_eq!(body["terminal_refusal"], true);
            assert!(body.get("result").is_none());
        }
        for action in [
            wrong_hash,
            TripHumanAction::InspectProject {
                project_id: "project".into(),
            },
        ] {
            let response = authorize("saved", action).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body = knowledge_response_json(response).await;
            assert_eq!(body["operation_id"], "saved");
            assert_eq!(body["outcome_unknown"], true);
            assert!(body.get("terminal_refusal").is_none());
        }
        let receipts: (String, String, bool) = state.app.store.lock().unwrap().query_row(
            "SELECT actor_key,request_hash,EXISTS(
                SELECT 1 FROM operation_receipts WHERE operation_id IN ('partial','historical')
             ) FROM operation_receipts WHERE operation_id='saved' AND operation_kind='trip_command'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(receipts, ("human_control".to_owned(), hash, false));
        drop(state);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn permission_command_outcome_requires_refusal_and_absent_receipt() -> Result<()> {
        let (root, app, _, _) = server_test_application();
        let command = serde_json::from_value(serde_json::json!({
            "kind":"decide_permission","operation_id":"answer","request_id":"missing",
            "expected_revision":1,"decision":"deny"
        }))?;
        let failed = || knowledge_response_json(execute_command(&app, &command));
        let lost = crate::permissions::ApprovalOutcomeUnknown.into();
        let unknown =
            knowledge_response_json(permission_command_error(&app.store, &command, &lost));
        assert_eq!(unknown.await["outcome_unknown"], true);
        assert_eq!(failed().await["outcome_unknown"], false);
        app.store.lock()?.execute(
            "INSERT INTO operation_receipts VALUES('answer','human_control','human_command',?1,'{}','now')",
            [crate::store::json_hash(&command)?],
        )?;
        assert_eq!(failed().await["outcome_unknown"], true);
        std::fs::remove_dir_all(root).context("remove permission test directory")
    }

    #[tokio::test]
    async fn command_handlers_distinguish_refused_admission_from_unknown_mutation_outcome() {
        for interrupted in [false, true] {
            let (root, app, _, _) = server_test_application();
            let (state, headers, _) = browser_state(app);
            let operation_id = uuid::Uuid::new_v4().to_string();
            let command = HumanCommand::SetQueuePaused {
                operation_id: operation_id.clone(),
                project_id: "project".into(),
                expected_version: 1,
                paused: false,
            };
            let response = if interrupted {
                api_command_with_executor(state.clone(), headers, command, |app, command| {
                    app.execute_human_command(command).unwrap();
                    panic!("injected worker failure after committed command")
                })
                .await
            } else {
                state.app.blocking_operations.close();
                let preparation = api_role_preparations(
                    State(state.clone()),
                    AxumPath("task".into()),
                    headers.clone(),
                )
                .await;
                assert_eq!(preparation.status(), StatusCode::SERVICE_UNAVAILABLE);
                api_command(State(state.clone()), headers, Json(command)).await
            };
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["operation_id"], operation_id);
            assert_eq!(body["outcome_unknown"], interrupted);
            assert!(body["error"].as_str().unwrap().contains(if interrupted {
                "Refresh and check before retrying"
            } else {
                "request was not started"
            }));
            let receipt_count: i64 = state
                .app
                .store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM operation_receipts WHERE operation_id=?1",
                    params![operation_id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(receipt_count, i64::from(interrupted));
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[tokio::test]
    async fn workflow_worker_interruption_preserves_unknown_committed_outcome() {
        let (root, app, _, _) = server_test_application();
        let (state, _, _) = browser_state(app);
        let command = crate::domain::WorkflowCommand::SetProjectWorkflowDefault {
            operation_id: uuid::Uuid::new_v4().to_string(),
            project_id: "project".into(),
            expected_version: 0,
            family: crate::domain::WorkflowFamily::SingleAgent,
            preset: Default::default(),
        };
        let worker_state = state.clone();
        let worker_command = command.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
            worker_state
                .app
                .execute_workflow_command(&worker_command)
                .unwrap();
            panic!("injected interruption after committed workflow operation")
        })
        .await;
        let response = web_operation_response(&state.app, None, result);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["outcome_unknown"], true);
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("Refresh and check before retrying"));
        // The original identity replays its committed result without incrementing
        // the workflow default again, despite the interrupted HTTP worker.
        let replay = state.app.execute_workflow_command(&command).unwrap();
        assert_eq!(serde_json::to_value(replay).unwrap()["version"], 1);
        assert_eq!(
            state
                .app
                .store
                .lock()
                .unwrap()
                .query_row(
                    "SELECT version FROM project_workflow_defaults WHERE project_id='project'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            1
        );
        let refusal = web_operation_response(
            &state.app,
            None,
            Ok(Err(anyhow!("refused before mutation"))),
        );
        assert_eq!(refusal.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(refusal.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(body["outcome_unknown"], true);
        drop(state);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn blocked_store_operation_does_not_stall_store_free_diagnostics() {
        let (root, app, target, _) = server_test_application();
        let (state, headers, _) = browser_state(app);
        let store = state.app.store.clone();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let locker = std::thread::spawn(move || {
            let _guard = store.lock().unwrap();
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        locked_rx.recv().unwrap();

        let initial_permits = state.app.blocking_operations.available_permits();
        let operation_state = state.clone();
        let operation_headers = headers.clone();
        let operation = tokio::spawn(async move {
            invoke_operation(
                operation_state,
                operation_headers,
                WebOperation::Transcript {
                    session_id: target.session_id,
                    after_epoch: None,
                    after_sequence: 0,
                    limit_bytes: 1024,
                },
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_millis(250), async {
            while state.app.blocking_operations.available_permits() == initial_permits {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let diagnostics = tokio::time::timeout(
            std::time::Duration::from_millis(250),
            api_diagnostics(State(state), headers),
        )
        .await
        .unwrap();
        assert_eq!(diagnostics.status(), StatusCode::OK);

        release_tx.send(()).unwrap();
        operation.await.unwrap();
        locker.join().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn transcript_operation_rejects_outside_paths_and_reads_exited_session_history() {
        let (root, app, target, _) = server_test_application();
        let outside = root.join("outside.jsonl");
        let sentinel = b"malformed outside transcript sentinel";
        std::fs::write(&outside, sentinel).unwrap();
        let (state, headers, _) = browser_state(app.clone());
        let (status, _) = invoke_operation(
            state.clone(),
            headers.clone(),
            WebOperation::Transcript {
                session_id: "../outside".to_owned(),
                after_epoch: None,
                after_sequence: 0,
                limit_bytes: 1024,
            },
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&outside).unwrap(), sentinel);

        let sink = crate::transcript::TranscriptSink::create(
            &app.paths.transcripts,
            &target.session_id,
            &target.transcript_epoch,
        )
        .unwrap();
        sink.append(b"exited session history").unwrap();
        app.store
            .lock()
            .unwrap()
            .execute(
                "UPDATE sessions SET status='exited' WHERE id=?1",
                params![target.session_id],
            )
            .unwrap();
        let (status, body) = invoke_operation(
            state,
            headers,
            WebOperation::Transcript {
                session_id: target.session_id,
                after_epoch: None,
                after_sequence: 0,
                limit_bytes: 1024,
            },
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["result"]["frames"][0]["epoch"],
            target.transcript_epoch
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn history_operations_require_their_declared_feature_and_read_one_exact_epoch() {
        let (root, app, target, other) = server_test_application();
        let (state, mut headers, _) = browser_state(app.clone());
        let sink = crate::transcript::TranscriptSink::create(
            &app.paths.transcripts,
            &target.session_id,
            &target.transcript_epoch,
        )
        .unwrap();
        sink.append(b"exact epoch history\n").unwrap();
        let page = |epoch: &str| WebOperation::HistoryPage {
            session_id: target.session_id.clone(),
            transcript_epoch: epoch.to_owned(),
            after_sequence: 0,
            limit_bytes: 4096,
        };

        let (status, body) = invoke_operation(
            state.clone(),
            headers.clone(),
            page(target.transcript_epoch.as_str()),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["protocol_error"]["reason"], "missing_required_feature");

        headers.insert(
            protocol::HTTP_HEADER,
            HeaderValue::from_str(
                &serde_json::json!({
                    "generation": 6,
                    "client_kind": "browser",
                    "required_features": ["http_operational_v1", protocol::HISTORY_VIEW_FEATURE],
                })
                .to_string(),
            )
            .unwrap(),
        );
        let (status, body) = invoke_operation(
            state.clone(),
            headers.clone(),
            page(target.transcript_epoch.as_str()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["result"]["frames"][0]["epoch"],
            target.transcript_epoch
        );
        assert_eq!(body["result"]["has_more"], false);

        // Another session's epoch names no frame in this session's transcript.
        let (status, body) = invoke_operation(
            state.clone(),
            headers.clone(),
            page(other.transcript_epoch.as_str()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let frames = body["result"]["frames"].as_array().unwrap();
        assert!(
            frames.iter().all(|frame| frame["gap"] == true),
            "{frames:?}"
        );

        let (status, body) = invoke_operation(
            state,
            headers,
            WebOperation::HistoryExportText {
                session_id: target.session_id.clone(),
                transcript_epoch: target.transcript_epoch.clone(),
            },
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["result"]["text"]
            .as_str()
            .unwrap()
            .ends_with("exact epoch history\n"));
        assert_eq!(body["result"]["retention"]["complete"], true);
        drop(sink);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn provider_validation_operations_require_their_declared_feature() {
        let (root, app, _, _) = server_test_application();
        let (state, mut headers, _) = browser_state(app);
        let inspect = || WebOperation::ProviderValidationInspect {
            batch_id: "missing".into(),
        };
        let (status, body) = invoke_operation(state.clone(), headers.clone(), inspect()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["protocol_error"]["reason"], "missing_required_feature");

        headers.insert(
            protocol::HTTP_HEADER,
            HeaderValue::from_static(
                r#"{"generation":1,"client_kind":"browser","required_features":["http_operational_v1","provider_validation_v1"]}"#,
            ),
        );
        let (status, body) = invoke_operation(state.clone(), headers.clone(), inspect()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["protocol_error"]["reason"], "incompatible_generation");

        headers.insert(
            protocol::HTTP_HEADER,
            HeaderValue::from_str(
                &serde_json::json!({
                    "generation": 6,
                    "client_kind": "browser",
                    "required_features": ["http_operational_v1", protocol::PROVIDER_VALIDATION_FEATURE],
                })
                .to_string(),
            )
            .unwrap(),
        );
        let (status, body) = invoke_operation(state, headers, inspect()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.get("protocol_error").is_none(), "{body}");
        assert!(
            body["error"].as_str().unwrap().contains("no longer exists"),
            "{body}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    fn keyboard_operation(
        operation_id: String,
        session_id: String,
        surface_route_id: String,
        expected_binding_revision: i64,
        expected_control_revision: i64,
    ) -> WebOperation {
        WebOperation::CmuxSetKeyboardControl {
            operation_id,
            session_id,
            surface_route_id,
            expected_binding_revision,
            expected_control_revision,
            action: CmuxKeyboardControlAction::Acquire,
        }
    }

    #[test]
    fn browser_terminal_input_operations_and_lease_bearing_cmux_requests_are_rejected() {
        for kind in [
            "acquire_input",
            "renew_input",
            "takeover_input",
            "send_input",
            "release_input",
            "resize",
        ] {
            assert!(serde_json::from_value::<WebOperation>(serde_json::json!({
                "kind": kind,
                "session_id": "00000000-0000-0000-0000-000000000000",
                "owner_id": "browser",
                "lease": "lease",
                "seconds": 30,
                "data_base64": "YQ==",
                "rows": 24,
                "cols": 80,
            }))
            .is_err());
        }
        assert!(serde_json::from_value::<WebOperation>(serde_json::json!({
            "kind": "cmux_discard_unknown",
            "operation_id": "00000000-0000-0000-0000-000000000001",
            "surface_route_id": "00000000-0000-0000-0000-000000000002",
            "session_id": "00000000-0000-0000-0000-000000000003",
        }))
        .is_ok());
        let keyboard_control = serde_json::json!({
            "kind": "cmux_set_keyboard_control",
            "operation_id": "00000000-0000-0000-0000-000000000004",
            "session_id": "00000000-0000-0000-0000-000000000005",
            "surface_route_id": "00000000-0000-0000-0000-000000000006",
            "expected_binding_revision": 1,
            "expected_control_revision": 0,
            "action": "acquire",
        });
        assert!(serde_json::from_value::<WebOperation>(keyboard_control.clone()).is_ok());
        let mut lease_bearing = keyboard_control.as_object().unwrap().clone();
        lease_bearing.insert("lease".to_owned(), serde_json::json!("browser-secret"));
        assert!(
            serde_json::from_value::<WebOperation>(serde_json::Value::Object(lease_bearing,))
                .is_err()
        );
        let mut legacy_route_field = keyboard_control.as_object().unwrap().clone();
        legacy_route_field.remove("surface_route_id");
        legacy_route_field.insert(
            "route_id".to_owned(),
            serde_json::json!("00000000-0000-0000-0000-000000000006"),
        );
        assert!(
            serde_json::from_value::<WebOperation>(serde_json::Value::Object(legacy_route_field,))
                .is_err()
        );
    }

    #[tokio::test]
    async fn browser_keyboard_control_handler_rejects_foreign_prior_and_stale_routes_without_leases(
    ) {
        let (root, app, target, other) = server_test_application();
        let service_boot_id = app.service_boot_id().to_owned();
        let surface = open_persistent_surface(&app, &service_boot_id, &target);
        app.supervisor
            .install_synthetic_attachment_for_tests(target.clone())
            .unwrap();
        let lease_secret = "server-boundary-never-in-json";
        app.store
            .acquire_input_lease(
                &target.session_id,
                lease_secret,
                "server-boundary-owner",
                &serde_json::to_string(&target.process).unwrap(),
                &target.role_generation_id,
                "2999-01-01T00:00:00Z",
            )
            .unwrap();
        let (state, headers, _shutdown) = browser_state(app.clone());
        let revision = || {
            app.store
                .cmux_session_surface(&surface.id)
                .unwrap()
                .control_revision
        };
        assert_eq!(revision(), 0);

        let (status, body) = invoke_operation(
            state.clone(),
            headers.clone(),
            keyboard_operation(
                uuid::Uuid::new_v4().to_string(),
                other.session_id.clone(),
                surface.id.clone(),
                surface.binding_revision,
                0,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(revision(), 0);
        assert!(!body.to_string().contains(lease_secret));

        let mut prior_boot_state = state.clone();
        prior_boot_state.boot_id = uuid::Uuid::new_v4().to_string();
        let (status, body) = invoke_operation(
            prior_boot_state,
            headers.clone(),
            keyboard_operation(
                uuid::Uuid::new_v4().to_string(),
                target.session_id.clone(),
                surface.id.clone(),
                surface.binding_revision,
                0,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(revision(), 0);
        assert!(!body.to_string().contains(lease_secret));

        let (status, body) = invoke_operation(
            state.clone(),
            headers.clone(),
            keyboard_operation(
                uuid::Uuid::new_v4().to_string(),
                target.session_id.clone(),
                surface.id.clone(),
                surface.binding_revision + 1,
                0,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(revision(), 0);
        assert!(!body.to_string().contains(lease_secret));

        let (status, body) = invoke_operation(
            state,
            headers,
            keyboard_operation(
                uuid::Uuid::new_v4().to_string(),
                target.session_id.clone(),
                surface.id.clone(),
                surface.binding_revision,
                0,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"]["surface"]["control_revision"], 1);
        assert_eq!(revision(), 1);
        let json = body.to_string();
        assert!(!json.contains(lease_secret));
        assert!(body["result"].get("lease").is_none());
        assert!(body["result"].get("secret").is_none());

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    fn insert_project(app: &Application, id: &str) {
        app.store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES(?1,?1,'/tmp/state-wait',?1,'base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
                params![id],
            )
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_snapshot_cursor_matches_its_rows_under_concurrent_commits() {
        let (root, app, _, _) = server_test_application();
        let (state, _, _shutdown) = browser_state(app.clone());
        let baseline = blocking_snapshot(&state).await.unwrap().state;
        let baseline_revision: i64 = baseline.revision.parse().unwrap();
        let committed = 40;
        let writer_app = app.clone();
        let writer = std::thread::spawn(move || {
            for index in 0..committed {
                insert_project(&writer_app, &format!("concurrent-{index}"));
            }
        });
        let mut observed = Vec::new();
        loop {
            let finished = writer.is_finished();
            let snapshot = blocking_snapshot(&state).await.unwrap().state;
            let revision: i64 = snapshot.revision.parse().unwrap();
            // One committed row per revision step: the cursor must describe
            // exactly the rows projected with it.
            assert_eq!(
                snapshot.projects.len() - baseline.projects.len(),
                usize::try_from(revision - baseline_revision).unwrap()
            );
            observed.push(revision);
            if finished {
                break;
            }
        }
        writer.join().unwrap();
        assert_eq!(observed.last(), Some(&(baseline_revision + committed)));
        assert!(observed.windows(2).all(|pair| pair[0] <= pair[1]));

        drop((state, app));
        let _ = std::fs::remove_dir_all(root);
    }
}
