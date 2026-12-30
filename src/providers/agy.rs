use super::bounded_inspection;
use crate::diagnostics::baseline::Stage;
use crate::model_catalog::{ModelCatalogEntry, ModelCatalogResponse, MAX_MODELS};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) const INTERACTIVE_VERSION: &str = "1.5.25";
pub(crate) const EMBEDDED_SERVER_VERSION: &str = "1.6.0";

pub(crate) fn check_local_compatibility(
    installation: &super::ProviderInstallation,
    diagnostics: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        installation.provider == crate::domain::Provider::Agy,
        "Expected an AGY installation"
    );
    let cli = super::local_cli_help(installation, &[])?;
    if !diagnostics {
        return super::require_help_entries(
            &cli,
            "Usage of agy:",
            &[
                "--conversation",
                "--model",
                "--effort",
                "--sandbox",
                "--settings",
                "--log-file",
                "--no-server",
            ],
        );
    }
    super::require_help_entries(&cli, "Available subcommands:", &["acp"])?;
    let acp = super::local_cli_help(installation, &["acp"])?;
    super::require_help_entries(
        &acp,
        "Flags:",
        &[
            "--stdio",
            "--process-per-session",
            "--sandbox",
            "--include-default-customizations",
            "--disable-telemetry",
            "--gemini-dir",
            "--app-data-dir",
            "--log-file",
        ],
    )
}

pub(crate) fn supports_interactive(version: &str) -> bool {
    matches!(
        version,
        INTERACTIVE_VERSION | "1.5.30" | "1.5.31" | "1.5.32" | EMBEDDED_SERVER_VERSION
    )
}

/// Keep the supervised language server inside the per-session sandbox.
pub(super) fn interactive_arguments(
    version: &str,
    model: &str,
    effort: &str,
    conversation: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    anyhow::ensure!(
        supports_interactive(version),
        "Unsupported interactive AGY release"
    );
    let mut args = vec![
        "--sandbox".into(),
        "--model".into(),
        model.into(),
        "--effort".into(),
        effort.into(),
    ];
    if version == EMBEDDED_SERVER_VERSION {
        args.push("--no-server".into());
    }
    if let Some(id) = conversation {
        args.extend([
            "--conversation".into(),
            uuid::Uuid::parse_str(id)?.to_string(),
        ]);
    }
    Ok(args)
}

// Local diagnostics have a smaller contract than an interactive role or writer.
#[derive(Clone, Copy, PartialEq)]
enum Diagnostics {
    VersionOnly,
    Account,
    AccountAndUsage,
}

impl Diagnostics {
    fn for_version(version: &str) -> Self {
        match (cfg!(target_os = "macos"), version) {
            (true, "1.5.20" | "1.5.25") => Self::Account,
            (true, "1.5.30" | "1.5.31" | "1.5.32" | EMBEDDED_SERVER_VERSION) => {
                Self::AccountAndUsage
            }
            _ => Self::VersionOnly,
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Installation {
    Unavailable,
    InspectionFailed,
    Installed {
        version: String,
        runtime: Runtime,
        sign_in: SignIn,
        #[serde(flatten)]
        quota: QuotaInspection,
    },
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Runtime {
    ManagedSignInBlockedInQualification,
    InteractiveRoleToolsObserved,
    Unqualified,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SignIn {
    Unchecked,
    CliAvailable,
    AuthenticationRequired,
    Undetermined,
}

pub(crate) fn inspect(
    bundles: &crate::provider_compatibility::BundleSet,
    supervisor: &crate::supervisor::Supervisor,
) -> Installation {
    if supervisor.agy_inspection_pending() {
        return Installation::InspectionFailed;
    }
    // Resolve the same entry point for version, account and quota.
    let executable = match super::locate_provider_executable(crate::domain::Provider::Agy) {
        Ok(path) if path.is_absolute() => path,
        Err(error) if missing_executable(&error) => return Installation::Unavailable,
        _ => return Installation::InspectionFailed,
    };
    inspect_with_profiles(
        bundles,
        Command::new(&executable),
        |version| check_sign_in(&executable, version, supervisor),
        || inspect_usage(&executable),
    )
}

fn missing_executable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<io::Error>().map(io::Error::kind) == Some(io::ErrorKind::NotFound)
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "gemini_quota_status", rename_all = "snake_case")]
pub(crate) enum QuotaInspection {
    Unsupported,
    Unchecked,
    Failed {
        gemini_quota_checked_at: chrono::DateTime<chrono::Utc>,
    },
    Available {
        gemini_quota_checked_at: chrono::DateTime<chrono::Utc>,
        gemini_quota: Vec<QuotaWindow>,
    },
}

impl QuotaInspection {
    fn observed(windows: Option<Vec<QuotaWindow>>) -> Self {
        let gemini_quota_checked_at = chrono::Utc::now();
        match windows.filter(|rows| !rows.is_empty()) {
            Some(gemini_quota) => Self::Available {
                gemini_quota_checked_at,
                gemini_quota,
            },
            None => Self::Failed {
                gemini_quota_checked_at,
            },
        }
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct QuotaWindow {
    window: &'static str,
    remaining_fraction: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset_time: Option<chrono::DateTime<chrono::Utc>>,
}

// A wrapper such as cmux needs to locate the underlying CLI. Keep only
// absolute search paths so the inspection workspace cannot supply commands.
fn inspection_path() -> anyhow::Result<std::ffi::OsString> {
    let path = std::env::var_os("PATH").ok_or_else(|| anyhow::anyhow!("missing PATH"))?;
    Ok(std::env::join_paths(
        std::env::split_paths(&path).filter(|p| p.is_absolute()),
    )?)
}

fn inspection_command(executable: &Path) -> Option<Command> {
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .env("HOME", std::env::var_os("HOME")?)
        .env("PATH", inspection_path().ok()?)
        .env("CMUX_ANTIGRAVITY_HOOKS_DISABLED", "1")
        .current_dir("/");
    Some(command)
}

// A model list can contact AGY. Keep it separate from passive local catalog checks.
pub(crate) fn models(bundles: &crate::provider_compatibility::BundleSet) -> ModelCatalogResponse {
    let unavailable = |reason| ModelCatalogResponse::unavailable("agy", reason);
    let failure = "Couldn’t load models. Check sign-in with agy login --status and try again, or enter an exact model ID.";
    let provider = crate::domain::Provider::Agy;
    let Ok(executable) = super::locate_provider_executable(provider) else {
        return unavailable("Couldn’t find AGY. Check the installation in Providers.");
    };
    let Some(mut command) = inspection_command(&executable) else {
        return unavailable(failure);
    };
    let Ok(version) = inspect_version(&mut command) else {
        return unavailable("Couldn’t check the AGY version. Check the installation in Providers.");
    };
    let profile = super::provider_fingerprint(provider, &executable).and_then(|executable| {
        let installation = super::ProviderInstallation {
            provider,
            executable,
            executable_version: version,
        };
        if let Some(catalog) = bundles.catalog() {
            let _ = catalog.inspect_local(&installation);
        }
        super::checked_profile(bundles, &installation, "diagnostics")
    });
    if !profile.is_ok_and(|v| {
        Diagnostics::for_version(&v) != Diagnostics::VersionOnly && supports_interactive(&v)
    }) {
        return unavailable("Model lookup is unavailable for this AGY installation. Check compatibility in Providers.");
    }
    let Some(mut command) = inspection_command(&executable) else {
        return unavailable(failure);
    };
    let Ok((status, bytes)) = bounded_inspection(
        command.arg("models"),
        "list AGY models",
        Duration::from_secs(8),
    ) else {
        return unavailable(failure);
    };
    if !status.success() {
        return unavailable(failure);
    }
    let Some(models) = model_entries(&bytes) else {
        return unavailable(failure);
    };
    ModelCatalogResponse {
        provider: "agy".into(),
        state: "available",
        advisory_only: true,
        fetched_at: Some(chrono::Utc::now().to_rfc3339()),
        stale: None,
        models,
        reason: None,
    }
}

// AGY prints one ID per line, optionally followed by a tab and a display label.
// Only project recognized public model IDs, never labels or diagnostics.
fn model_entries(bytes: &[u8]) -> Option<Vec<ModelCatalogEntry>> {
    let mut entries: Vec<ModelCatalogEntry> = Vec::new();
    for line in std::str::from_utf8(bytes).ok()?.lines() {
        if line.is_empty() || line == "Fetching available models..." {
            continue;
        }
        let slug = line.split('\t').next()?;
        super::require_provider_word("model", slug).ok()?;
        let (family, variant) = slug.split_once('-')?;
        if !variant.starts_with(|ch: char| ch.is_ascii_alphanumeric())
            || !variant
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        {
            return None;
        }
        if !matches!(family, "gemini" | "gemma" | "claude" | "gpt")
            || entries.iter().any(|entry| entry.slug == slug)
        {
            continue;
        }
        if entries.len() == MAX_MODELS {
            return None;
        }
        entries.push(ModelCatalogEntry {
            slug: slug.to_owned(),
            display_name: None,
            visibility: None,
            efforts: Vec::new(),
        });
    }
    (!entries.is_empty()).then_some(entries)
}

fn inspect_usage(executable: &Path) -> Option<Vec<QuotaWindow>> {
    let (status, bytes) = bounded_inspection(
        inspection_command(executable)?.args(["usage", "--json"]),
        "inspect AGY quota",
        Duration::from_secs(4),
    )
    .ok()?;
    if !status.success() {
        return None;
    }
    gemini_windows(&serde_json::from_slice(&bytes).ok()?)
}

// Only return known Gemini windows. Never forward account or error text.
fn gemini_windows(reply: &Value) -> Option<Vec<QuotaWindow>> {
    if reply["status"] != "SUCCESS" || reply["command"]["name"] != "usage" {
        return None;
    }
    let mut windows = Vec::new();
    for group in reply["command"]["data"]["groups"].as_array()? {
        if group["name"] != "Gemini Models" {
            continue;
        }
        for bucket in group["buckets"].as_array()? {
            let window = match (bucket["id"].as_str(), bucket["window"].as_str()) {
                (Some("gemini-weekly"), Some("weekly")) => "weekly",
                (Some("gemini-5h"), Some("5h")) => "5h",
                _ => continue,
            };
            let remaining_fraction = bucket["remaining_fraction"].as_f64()?;
            if !(0.0..=1.0).contains(&remaining_fraction)
                || windows.iter().any(|q: &QuotaWindow| q.window == window)
            {
                return None;
            }
            windows.push(QuotaWindow {
                window,
                remaining_fraction,
                // AGY can omit a reset even when it reports the remaining quota.
                reset_time: bucket["reset_time"].as_str().and_then(|s| s.parse().ok()),
            });
        }
    }
    Some(windows)
}

#[cfg(test)]
fn inspect_with(
    command: Command,
    account: impl FnOnce(&str) -> anyhow::Result<SignIn>,
    usage: impl FnOnce() -> Option<Vec<QuotaWindow>>,
) -> Installation {
    inspect_with_profiles(
        &crate::provider_compatibility::BundleSet::embedded(),
        command,
        account,
        usage,
    )
}

fn inspect_version(command: &mut Command) -> Result<String, Installation> {
    let result = bounded_inspection(
        command
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .current_dir("/")
            .arg("--version"),
        "inspect AGY version",
        Duration::from_secs(4),
    );
    let bytes = match result {
        Ok((status, bytes)) if status.success() => bytes,
        Err(error) if missing_executable(&error) => return Err(Installation::Unavailable),
        _ => return Err(Installation::InspectionFailed),
    };
    let Ok(output) = std::str::from_utf8(&bytes) else {
        return Err(Installation::InspectionFailed);
    };
    let version = output.trim();
    if version.len() > 96
        || !version.starts_with(|c: char| c.is_ascii_digit())
        || !version
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
    {
        return Err(Installation::InspectionFailed);
    }
    Ok(version.to_owned())
}

fn inspect_with_profiles(
    bundles: &crate::provider_compatibility::BundleSet,
    mut command: Command,
    account: impl FnOnce(&str) -> anyhow::Result<SignIn>,
    usage: impl FnOnce() -> Option<Vec<QuotaWindow>>,
) -> Installation {
    let version = match inspect_version(&mut command) {
        Ok(version) => version,
        Err(failure) => return failure,
    };
    let version = version.as_str();
    let provider = crate::domain::Provider::Agy;
    let installation = super::provider_fingerprint(provider, Path::new(command.get_program()))
        .ok()
        .map(|executable| super::ProviderInstallation {
            provider,
            executable,
            executable_version: version.to_owned(),
        });
    if let (Some(catalog), Some(installation)) = (bundles.catalog(), installation.as_ref()) {
        let _ = catalog.inspect_local(installation);
    }
    let profile_for = |scope: &str| {
        if bundles.catalog().is_none() {
            return Some(version.to_owned());
        }
        super::checked_profile(bundles, installation.as_ref()?, scope).ok()
    };
    let runtime = match (cfg!(target_os = "macos"), version) {
        (true, "1.5.20") => Runtime::ManagedSignInBlockedInQualification,
        (true, _)
            if ["writer", "trip:manager"]
                .iter()
                .any(|scope| profile_for(scope).is_some_and(|p| supports_interactive(&p))) =>
        {
            Runtime::InteractiveRoleToolsObserved
        }
        _ => Runtime::Unqualified,
    };
    let diagnostics =
        Diagnostics::for_version(profile_for("diagnostics").as_deref().unwrap_or_default());
    let sign_in = match diagnostics {
        Diagnostics::VersionOnly => SignIn::Unchecked,
        Diagnostics::Account | Diagnostics::AccountAndUsage => {
            account(version).unwrap_or(SignIn::Undetermined)
        }
    };
    let quota = match diagnostics {
        Diagnostics::AccountAndUsage if sign_in == SignIn::CliAvailable => {
            QuotaInspection::observed(usage())
        }
        Diagnostics::AccountAndUsage => QuotaInspection::Unchecked,
        _ => QuotaInspection::Unsupported,
    };
    Installation::Installed {
        version: version.to_owned(),
        runtime,
        sign_in,
        quota,
    }
}

// AGY resolves --gemini-dir relative to HOME. Keep its credential lookup intact,
// but give this inspection its own empty workspace, logs and session storage.
fn check_sign_in(
    executable: &Path,
    version: &str,
    supervisor: &crate::supervisor::Supervisor,
) -> anyhow::Result<SignIn> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("missing home"))?;
    let home = Path::new(&home);
    anyhow::ensure!(home.is_absolute(), "relative home");
    let relative =
        Path::new("Library/Caches").join(format!("agentpane-agy-{}", uuid::Uuid::new_v4()));
    let root = home.join(&relative);
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let result = (|| {
        let workspace = root.join("workspace");
        fs::create_dir(&workspace)?;
        let state = relative.join("state");
        let config = home.join(&state).join("antigravity-cli");
        fs::create_dir_all(&config)?;
        fs::write(
            config.join("settings.json"),
            br#"{"enableTerminalSandbox":true,"toolPermission":"request-review"}"#,
        )?;
        let mut command = Command::new(executable);
        command
            .env_clear()
            .envs(super::SUPERVISED_GIT_ENV)
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env("HOME", home)
            .env("PATH", inspection_path()?)
            .env("TMPDIR", &root)
            .env("LANG", "en_US.UTF-8")
            .current_dir(&workspace)
            .args([
                "acp",
                "--stdio",
                "--process-per-session",
                "--sandbox",
                "--include-default-customizations=false",
                "--disable-telemetry",
                "--gemini-dir",
            ])
            .arg(state)
            .args(["--app-data-dir", "antigravity-cli", "--log-file"])
            .arg(root.join("acp.log"));
        supervisor.inspect_agy_account(|| inspect_account(&mut command, &workspace, version))
    })();
    fs::remove_dir_all(root)?;
    result
}

fn inspect_account(
    command: &mut Command,
    workspace: &Path,
    version: &str,
) -> anyhow::Result<SignIn> {
    let workspace = workspace.to_owned();
    let version = version.to_owned();
    Ok(
        acp_exchange(command, Stage::OtherInventory, move |input, output| {
            Some(inspect_exchange(input, output, &workspace, &version))
        })?
        .unwrap_or(SignIn::Undetermined),
    )
}

#[derive(Debug, thiserror::Error)]
#[error("AgentPane could not confirm that the AGY reservation helper stopped.")]
pub(crate) struct UnresolvedHelper(pub(crate) Option<std::process::Child>);

fn acp_exchange<T: Send + 'static>(
    command: &mut Command,
    inventory_stage: Stage,
    exchange: impl FnOnce(std::process::ChildStdin, std::process::ChildStdout) -> Option<T>
        + Send
        + 'static,
) -> anyhow::Result<Option<T>> {
    use crate::supervisor::{
        child_group_current, inventory_for_until, native_start_marker, system_boot_identity,
    };

    let boot_identity = system_boot_identity()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let inventory = || {
        inventory_for_until(inventory_stage, || Instant::now() >= deadline)
            .ok()
            .flatten()
    };
    let mut child = command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = child.id();
    let leader = native_start_marker(pid).ok().map(|native_start_marker| {
        crate::domain::ProcessGenerationAnchor {
            pid,
            process_group_id: pid as i32,
            native_start_marker,
            boot_identity,
        }
    });

    let input = child.stdin.take();
    let output = child.stdout.take();
    let (send, recv) = std::sync::mpsc::channel();
    let worker = std::thread::Builder::new().spawn(move || {
        let result = match (input, output) {
            (Some(input), Some(output)) => exchange(input, output),
            _ => None,
        };
        let _ = send.send(result);
    });
    let exchange_deadline = deadline - Duration::from_secs(1);
    let result = worker.ok().and_then(|_| {
        recv.recv_timeout(exchange_deadline.saturating_duration_since(Instant::now()))
            .ok()
    });
    let mut killed = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let Some(leader) = leader else {
                    break;
                };
                if !inventory()
                    .is_some_and(|rows| !rows.iter().any(|row| row.pgid == leader.process_group_id))
                {
                    return Err(UnresolvedHelper(Some(child)).into());
                }
                return Ok(if status.success() && !killed {
                    result.flatten()
                } else {
                    None
                });
            }
            Err(_) => break,
            Ok(None) if Instant::now() >= deadline => break,
            Ok(None) if !killed && Instant::now() >= exchange_deadline => {
                let (Some(leader), Some(inventory), Ok(boot)) =
                    (leader.as_ref(), inventory(), system_boot_identity())
                else {
                    break;
                };
                if !child_group_current(leader, Some(child.id()), &boot, &inventory)
                    || Instant::now() >= deadline
                    || unsafe { libc::getpgid(pid as i32) } != leader.process_group_id
                {
                    break;
                }
                // No wait can reap this child between the generation check and delivery.
                if unsafe { libc::killpg(leader.process_group_id, libc::SIGKILL) } != 0 {
                    break;
                }
                killed = true;
            }
            Ok(None) => {}
        }
        std::thread::sleep(
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    Err(UnresolvedHelper(Some(child)).into())
}

fn with_acp<T>(
    mut input: impl Write,
    output: impl Read,
    version: &str,
    operation: impl FnOnce(&mut dyn FnMut(u8, &str, Value) -> Option<Value>) -> Option<T>,
) -> Option<T> {
    // Bound the entire exchange, including notifications and an unterminated frame.
    let mut reader = BufReader::new(output.take(super::INSPECTION_OUTPUT_LIMIT as u64));
    let mut request = |id: u8, method: &str, params: Value| -> Option<Value> {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .ok()?;
        input.flush().ok()?;
        let mut frame = Vec::new();
        loop {
            frame.clear();
            reader.read_until(b'\n', &mut frame).ok()?;
            if !frame.ends_with(b"\n") {
                return None;
            }
            let message: Value = serde_json::from_slice(&frame).ok()?;
            if message["jsonrpc"] != "2.0" {
                return None;
            }
            if message.get("id").is_some() {
                return (message["id"] == id
                    && message.get("method").is_none()
                    && (message.get("result").is_some() != message.get("error").is_some()))
                .then_some(message);
            }
            message["method"].as_str()?;
        }
    };
    let init = request(
        1,
        "initialize",
        json!({"protocolVersion":1, "clientInfo":{"name":"agentpane","version":env!("CARGO_PKG_VERSION")}, "clientCapabilities":{}}),
    );
    let init = init?;
    if init["result"]["protocolVersion"] != 1
        || init["result"]["agentInfo"]["version"] != version
        || init["result"]["agentInfo"]["name"] != "Antigravity ACP Server"
    {
        return None;
    }
    operation(&mut request)
}

fn inspect_exchange(
    input: impl Write,
    output: impl Read,
    workspace: &Path,
    version: &str,
) -> SignIn {
    let reply = with_acp(input, output, version, |request| {
        request(2, "session/list", json!({"cwd":workspace}))
    });
    let Some(reply) = reply else {
        return SignIn::Undetermined;
    };
    if reply["result"]["sessions"].is_array() {
        SignIn::CliAvailable
    } else if reply["error"]["code"] == -32000
        && reply["error"]["message"] == "Authentication required"
    {
        SignIn::AuthenticationRequired
    } else {
        SignIn::Undetermined
    }
}

pub(super) fn protect_task_writes(
    policy: &mut String,
    protected: &[PathBuf],
) -> anyhow::Result<()> {
    for path in protected {
        policy.push_str(&format!(
            "\n(deny file-write* (subpath {}))\n",
            serde_json::to_string(path)?
        ));
    }
    Ok(())
}

fn reservation_policy(git_denials: &str, protected: &[PathBuf]) -> anyhow::Result<String> {
    let mut policy = format!("(version 1)\n(allow default)\n{git_denials}");
    protect_task_writes(&mut policy, protected)?;
    Ok(policy)
}

pub(crate) fn reserve_conversation(
    version: &str,
    executable: &Path,
    workspace: &Path,
    scratch: &Path,
    git_denials: &str,
    protected: &[PathBuf],
    before_start: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<String> {
    use anyhow::Context;
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-p")
        .arg(reservation_policy(git_denials, protected)?)
        .arg(executable)
        .env_clear()
        .envs(super::SUPERVISED_GIT_ENV)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .env(
            "HOME",
            std::env::var_os("HOME").context("Missing CLI home")?,
        )
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("TMPDIR", scratch)
        .env("LANG", "en_US.UTF-8")
        .current_dir(workspace)
        .args([
            "acp",
            "--stdio",
            "--process-per-session",
            "--sandbox",
            "--include-default-customizations=false",
            "--disable-telemetry",
            "--log-file",
        ])
        .arg(scratch.join("reserve.log"));
    let workspace = workspace.to_owned();
    let version = version.to_owned();
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    // A local helper exit cannot acknowledge a lost conversation response.
    let pending = Arc::new(AtomicBool::new(false));
    let sent = Arc::clone(&pending);
    before_start()?;
    let reservation = acp_exchange(
        &mut command,
        Stage::SessionInventory,
        move |input, output| {
            with_acp(input, output, &version, |request| {
                sent.store(true, Ordering::Release);
                let reply = request(2, "session/new", json!({"cwd":workspace,"mcpServers":[]}))?;
                if reply.get("error").is_some() {
                    sent.store(false, Ordering::Release);
                    return None;
                }
                let id = uuid::Uuid::parse_str(reply["result"]["sessionId"].as_str()?)
                    .ok()?
                    .to_string();
                request(3, "session/close", json!({"sessionId":id}))?.get("result")?;
                sent.store(false, Ordering::Release);
                Some(id)
            })
        },
    )?;
    if pending.load(Ordering::Acquire) {
        return Err(UnresolvedHelper(None).into());
    }
    reservation.context("AGY could not reserve and close an empty conversation using the normal CLI account. Check AGY status and sign-in.")
}

pub(crate) fn single_agent_native(
    request: &super::SingleAgentLaunchRequest<'_>,
    installation: &super::ProviderInstallation,
) -> anyhow::Result<super::SingleAgentNative> {
    let template = request
        .bundles
        .profile_version(
            crate::domain::Provider::Agy,
            &installation.executable_version,
            "writer",
        )
        .ok_or_else(|| {
            anyhow::anyhow!(
                "This AGY version is no longer available. Check for compatibility updates."
            )
        })?;
    anyhow::ensure!(
        cfg!(target_os = "macos") && supports_interactive(&template),
        "AGY writer qualification requires the exact supported macOS CLI"
    );
    anyhow::ensure!(request.checkout_scope.is_none(), "AGY Single agent writers require an isolated worktree. Choose Isolated worktree for this task.");
    super::require_writer_selection(
        crate::domain::Provider::Agy,
        &template,
        request.model,
        request.effort,
    )?;
    let scope = super::single_agent_read_scope(request)?;
    let arguments = interactive_arguments(
        &template,
        request.model,
        request.effort,
        request.native_session_id,
    )?;
    let socket = request.role_socket.canonicalize()?;
    let mut security_policy = json!({"policy_revision":"agy-single-agent-writer-v1",
        "execution_actor":"single_agent","workspace_write":true,"worktree":"<worktree>",
        "protected_roots":scope.denied_roots,"role_tools":["context","report"],
        "native_task_delivery":"conversation_bound_pre_invocation","native_storage":"one_reserved_database"});
    if template == EMBEDDED_SERVER_VERSION {
        security_policy["language_server"] = "embedded".into();
    }
    let environment = vec![
        (
            "AGENTPANE_ROLE_SOCKET".into(),
            socket.to_string_lossy().into_owned(),
        ),
        ("AGENTPANE_ROLE_TOKEN".into(), request.token.into()),
        ("AGENTPANE_AGY_MODEL".into(), request.model.into()),
        ("AGENTPANE_AGY_EFFORT".into(), request.effort.into()),
        (
            "AGENTPANE_AGY_DENIALS".into(),
            serde_json::to_string(&scope.denied_roots)?,
        ),
        (
            "AGENTPANE_AGY_PROMPT".into(),
            format!(
                "{}\n\nUse the AgentPane MCP context and report tools for this Single agent task. Use absolute paths for native file tools. The assigned checkout is {}.",
                request.prompt, scope.worktree.display()
            ),
        ),
    ];
    Ok(super::SingleAgentNative {
        executable: installation.executable.canonical_path.clone(),
        executable_version: installation.executable_version.clone(),
        arguments,
        environment,
        role_socket: socket,
        account_identity: None,
        config_identity: json!({"revision":"agy-single-agent-writer-v1","policy_hash":crate::store::json_hash(&security_policy)?}),
        security_policy,
        hook_revision: "llmrelay-agy-hook-v1".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_keeps_git_and_task_denials_and_rechecks_before_start() -> anyhow::Result<()> {
        let git = r#"(deny file-write* (subpath "/fixture/git"))"#;
        let protected = [
            PathBuf::from("/fixture/original"),
            PathBuf::from("/fixture/setup"),
        ];
        let policy = reservation_policy(git, &protected)?;
        assert!(policy.contains(git));
        for path in &protected {
            assert!(policy.contains(&format!(
                "(deny file-write* (subpath {}))",
                serde_json::to_string(path)?
            )));
        }
        let error = reserve_conversation(
            "1.6.0",
            Path::new("/fixture/missing"),
            Path::new("/fixture/workspace"),
            Path::new("/fixture/scratch"),
            git,
            &protected,
            || anyhow::bail!("reservation changed"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "reservation changed");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reservation_sandbox_allows_scratch_and_protects_task_roots() -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root)?;
        for dir in ["git", "original", "setup", "scratch"] {
            fs::create_dir(root.join(dir))?;
            fs::write(root.join(dir).join("file"), "before")?;
        }
        let git = format!(
            "(deny file-write* (subpath {}))",
            serde_json::to_string(&root.join("git"))?
        );
        let helper = root.join("reserve");
        fs::write(
            &helper,
            r#"#!/bin/sh
read -r request || exit 1
for dir in git original setup; do
    (printf changed > "$dir/file") && exit 1
done
printf changed > "$TMPDIR/file" || exit 1
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"Antigravity ACP Server","version":"1.6.0"}}}'
read -r request || exit 1
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"b9057d21-ebcd-47ec-b694-78ec189db042"}}'
read -r request || exit 1
echo '{"jsonrpc":"2.0","id":3,"result":{}}'
"#,
        )?;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700))?;
        let id = reserve_conversation(
            "1.6.0",
            &helper,
            &root,
            &root.join("scratch"),
            &git,
            &[root.join("original"), root.join("setup")],
            || Ok(()),
        )?;
        assert_eq!(id, "b9057d21-ebcd-47ec-b694-78ec189db042");
        assert_eq!(fs::read_to_string(root.join("scratch/file"))?, "changed");
        for dir in ["git", "original", "setup"] {
            assert_eq!(fs::read_to_string(root.join(dir).join("file"))?, "before");
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn agy_models_return_only_distinct_public_ids_in_cli_order() {
        let output = b"Fetching available models...\r\n\
            gemini-4-neon-medium\tGemini 4 Neon (Medium)\r\n\
            gemini-4-neon-high\tsensitive account text\n\
            gemini-4-neon-medium\n\
            claude-opus-5-5\n\
            gpt-oss-120b\n\
            gemma-4\n";
        assert_eq!(
            json!(model_entries(output).unwrap()),
            json!([
                {"slug":"gemini-4-neon-medium","efforts":[]},
                {"slug":"gemini-4-neon-high","efforts":[]},
                {"slug":"claude-opus-5-5","efforts":[]},
                {"slug":"gpt-oss-120b","efforts":[]},
                {"slug":"gemma-4","efforts":[]}
            ])
        );
    }

    #[test]
    fn agy_models_reject_errors_secrets_and_unbounded_lists() {
        for output in [
            "Fetching available models...\n",
            "Error: Please sign in to view available models.",
            "gemini-4-neon-high\nuser@example.com",
            "sk-private-key",
            "--model",
            "gemini-4/../../other",
            "gemini-4 with extra text",
            "gemini-4\u{1b}[0m",
        ] {
            assert!(model_entries(output.as_bytes()).is_none());
        }
        assert!(model_entries(b"gemini-4\xff").is_none());
        assert!(model_entries(format!("gemini-{}", "x".repeat(122)).as_bytes()).is_none());
        let mut output: String = (0..MAX_MODELS).map(|i| format!("gemini-{i}\n")).collect();
        assert_eq!(model_entries(output.as_bytes()).unwrap().len(), MAX_MODELS);
        output.push_str("gemini-extra");
        assert!(model_entries(output.as_bytes()).is_none());
    }

    #[test]
    fn agy_quota_distinguishes_missing_usage_from_exhaustion() {
        for missing in [None, Some(vec![])] {
            let failed = json!(QuotaInspection::observed(missing));
            assert_eq!(failed["gemini_quota_status"], "failed");
            assert!(failed["gemini_quota_checked_at"].is_string());
            assert!(failed.get("gemini_quota").is_none());
        }
        let observed = json!(Installation::Installed {
            version: "1.5.31".into(),
            runtime: Runtime::InteractiveRoleToolsObserved,
            sign_in: SignIn::CliAvailable,
            quota: QuotaInspection::observed(Some(vec![QuotaWindow {
                window: "5h",
                remaining_fraction: 0.0,
                reset_time: None,
            }])),
        });
        assert_eq!(observed["gemini_quota_status"], "available");
        assert_eq!(observed["gemini_quota"][0]["remaining_fraction"], 0.0);
        assert!(observed["gemini_quota_checked_at"].is_string());
    }

    #[test]
    fn agy_quota_preserves_exhausted_week_when_short_window_has_no_reset() {
        let reply = json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
                {"id":"gemini-weekly","window":"weekly","remaining_fraction":0,"reset_time":"2026-12-12T22:16:16Z"},
                {"id":"gemini-5h","window":"5h","remaining_fraction":0.98993}
            ]}
        ]}}});
        assert_eq!(
            json!(gemini_windows(&reply).unwrap()),
            json!([
                {"window":"weekly","remaining_fraction":0.0,"reset_time":"2026-12-12T22:16:16Z"},
                {"window":"5h","remaining_fraction":0.98993}
            ])
        );
    }

    #[test]
    fn agy_quota_only_exposes_known_valid_gemini_windows() {
        let mut reply = json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly",
                "remaining_fraction":0.009,"reset_time":"2026-12-12T22:16:16Z","account":"private"},
                {"id":"other","window":"5h"}]}
        ]}}});
        assert_eq!(
            json!(gemini_windows(&reply).unwrap()),
            json!([{"window":"weekly",
            "remaining_fraction":0.009,"reset_time":"2026-12-12T22:16:16Z"}])
        );
        reply["command"]["data"]["groups"][0]["buckets"][0]["remaining_fraction"] = json!(1.2);
        assert!(gemini_windows(&reply).is_none());
        reply["status"] = "ERROR".into();
        assert!(gemini_windows(&reply).is_none());
    }

    #[test]
    fn agy_account_feedback_requires_a_correlated_response_to_session_list() {
        let init = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{
            "name":"Antigravity ACP Server","version":"1.5.25"}}});
        let mut sent = Vec::new();
        assert_eq!(
            inspect_exchange(
                &mut sent,
                format!("{init}\n").as_bytes(),
                Path::new("/fixture"),
                "1.5.20"
            ),
            SignIn::Undetermined
        );
        assert_eq!(sent.iter().filter(|&&b| b == b'\n').count(), 1);
        let required = json!({"code":-32000,"message":"Authentication required"});
        for (reply, expected) in [
            (
                json!({"id":2,"result":{"sessions":[]}}),
                SignIn::CliAvailable,
            ),
            (
                json!({"id":2,"error":required}),
                SignIn::AuthenticationRequired,
            ),
            (json!({"id":1,"error":required}), SignIn::Undetermined),
            (
                json!({"id":2,"result":{},"error":required}),
                SignIn::Undetermined,
            ),
            (
                json!({"id":2,"error":{"code":-32000,"message":"Unavailable"}}),
                SignIn::Undetermined,
            ),
            (
                json!({"id":2,"method":"session/request_permission"}),
                SignIn::Undetermined,
            ),
        ] {
            let mut reply = reply;
            reply["jsonrpc"] = json!("2.0");
            let replies = format!("{init}\n{reply}\n");
            let mut sent = Vec::new();
            assert_eq!(
                inspect_exchange(
                    &mut sent,
                    replies.as_bytes(),
                    Path::new("/fixture"),
                    "1.5.25"
                ),
                expected
            );
            let calls: Vec<Value> = serde_json::Deserializer::from_slice(&sent)
                .into_iter()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0]["method"], "initialize");
            assert_eq!(calls[1]["method"], "session/list");
            assert_eq!(calls[1]["params"], json!({"cwd":"/fixture"}));
        }
    }

    #[test]
    fn interactive_arguments_keep_the_versioned_server_mode_on_resume() -> anyhow::Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        for version in ["1.5.25", "1.5.30", "1.5.31", "1.5.32", "1.6.0"] {
            let args = |session| interactive_arguments(version, "model", "high", session);
            let mut expected = vec!["--sandbox", "--model", "model", "--effort", "high"];
            if version == "1.6.0" {
                expected.push("--no-server");
            }
            assert_eq!(args(None)?, expected);
            expected.extend(["--conversation", id.as_str()]);
            assert_eq!(args(Some(&id))?, expected);
            assert!(args(Some("invalid")).is_err());
        }
        let provider = crate::domain::Provider::Agy;
        let bundles = crate::provider_compatibility::BundleSet::embedded().with_catalog(
            crate::catalog::Catalog::for_tests(
                provider,
                "1.6.1",
                EMBEDDED_SERVER_VERSION,
                "writer",
            ),
        );
        let profile = bundles.resolve_policy(
            provider,
            "1.6.1",
            crate::provider_compatibility::PolicyMode::SingleAgentWriter,
        )?;
        assert!(
            interactive_arguments(profile.profile_version(), "model", "high", Some(&id))?
                .iter()
                .any(|arg| arg == "--no-server")
        );
        for version in ["1.5.32-beta", "1.5.33", "1.6.0-beta", "1.6.1"] {
            assert!(interactive_arguments(version, "model", "high", Some(&id)).is_err());
        }
        Ok(())
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn local_status_is_independent_of_role_qualification() {
        let command = |version: &str| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "echo \"$1\"", "fixture", version]);
            command
        };
        let account_only = inspect_with(
            command("1.5.20"),
            |_| Ok(SignIn::CliAvailable),
            || panic!("account inspection cannot request usage on this release"),
        );
        assert!(matches!(
            account_only,
            Installation::Installed {
                runtime: Runtime::ManagedSignInBlockedInQualification,
                sign_in: SignIn::CliAvailable,
                quota: QuotaInspection::Unsupported,
                ..
            }
        ));
        assert!(!supports_interactive("1.5.20"));
        let status = inspect_with(
            command("1.5.32"),
            |version| {
                assert_eq!(version, "1.5.32");
                Ok(SignIn::CliAvailable)
            },
            || {
                Some(vec![QuotaWindow {
                    window: "5h",
                    remaining_fraction: 0.5,
                    reset_time: None,
                }])
            },
        );
        assert!(matches!(
            status,
            Installation::Installed {
                runtime: Runtime::InteractiveRoleToolsObserved,
                sign_in: SignIn::CliAvailable,
                quota: QuotaInspection::Available { .. },
                ..
            }
        ));
        let uncertain = inspect_with(
            command("1.6.0"),
            |_| anyhow::bail!("timeout"),
            || panic!("cannot check usage"),
        );
        assert!(matches!(
            uncertain,
            Installation::Installed {
                runtime: Runtime::InteractiveRoleToolsObserved,
                sign_in: SignIn::Undetermined,
                quota: QuotaInspection::Unchecked,
                ..
            }
        ));
        let unknown = inspect_with(
            command("1.5.33"),
            |_| panic!("no account check"),
            || panic!("no usage check"),
        );
        assert!(matches!(
            unknown,
            Installation::Installed {
                runtime: Runtime::Unqualified,
                sign_in: SignIn::Unchecked,
                quota: QuotaInspection::Unsupported,
                ..
            }
        ));
    }

    #[test]
    fn agy_inspection_distinguishes_absence_failure_and_release_evidence() {
        fn inspect_command(command: Command) -> Installation {
            inspect_with(
                command,
                |_| Ok(SignIn::AuthenticationRequired),
                || panic!("no signed-in account"),
            )
        }
        fn fixture(script: &str) -> Installation {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script, "fixture"]);
            inspect_command(command)
        }
        assert_eq!(
            inspect_command(Command::new("/dev/null/no-agy")),
            Installation::InspectionFailed
        );
        assert_eq!(
            inspect_command(Command::new("/nonexistent-agentpane-agy")),
            Installation::Unavailable
        );
        assert_eq!(fixture("exit 1"), Installation::InspectionFailed);
        assert_eq!(
            fixture("echo 'unexpected output'"),
            Installation::InspectionFailed
        );
        assert_eq!(
            fixture(
                r#"test "$#" = 1 && test "$1" = --version && test "$AGY_CLI_DISABLE_AUTO_UPDATE" = true && echo 1.5.21"#
            ),
            Installation::Installed {
                version: "1.5.21".into(),
                runtime: Runtime::Unqualified,
                sign_in: SignIn::Unchecked,
                quota: QuotaInspection::Unsupported,
            }
        );
        #[cfg(target_os = "macos")]
        for (version, runtime) in [
            ("1.5.20", Runtime::ManagedSignInBlockedInQualification),
            ("1.5.25", Runtime::InteractiveRoleToolsObserved),
            ("1.5.30", Runtime::InteractiveRoleToolsObserved),
            ("1.5.31", Runtime::InteractiveRoleToolsObserved),
            ("1.5.32", Runtime::InteractiveRoleToolsObserved),
            ("1.6.0", Runtime::InteractiveRoleToolsObserved),
        ] {
            assert_eq!(
                fixture(&format!("echo {version}")),
                Installation::Installed {
                    version: version.into(),
                    runtime,
                    sign_in: SignIn::AuthenticationRequired,
                    quota: if matches!(version, "1.5.30" | "1.5.31" | "1.5.32" | "1.6.0") {
                        QuotaInspection::Unchecked
                    } else {
                        QuotaInspection::Unsupported
                    },
                }
            );
        }
        let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
        let supervisor = &app.supervisor;
        let retry = || supervisor.inspect_agy_account(|| Ok(SignIn::AuthenticationRequired));
        assert_eq!(retry().unwrap(), SignIn::AuthenticationRequired);
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .process_group(0)
            .spawn()
            .unwrap();
        assert!(child.wait().unwrap().success());
        let unresolved = supervisor.inspect_agy_account::<SignIn>(|| {
            assert!(retry().is_err());
            assert!(app.request_idle_shutdown().is_err());
            assert!(!app.is_draining());
            assert!(!supervisor.close_agy_inspection_admission(true));
            Err(UnresolvedHelper(Some(child)).into())
        });
        let helper = unresolved
            .unwrap_err()
            .downcast::<UnresolvedHelper>()
            .unwrap();
        assert!(helper.0.is_none());
        assert!(supervisor.agy_inspection_pending());
        supervisor.fail_process_inventory_for_tests(Some("unknown helper group"));
        supervisor.reconcile().unwrap();
        assert!(supervisor.agy_inspection_pending());
        assert!(retry().is_err());
        #[cfg(target_os = "macos")]
        {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "echo 1.5.30"]);
            assert!(matches!(
                inspect_with(command, |_| retry(), || panic!("no account evidence")),
                Installation::Installed {
                    sign_in: SignIn::Undetermined,
                    ..
                }
            ));
        }
        supervisor.fail_process_inventory_for_tests(None);
        supervisor.reconcile().unwrap();
        assert!(!supervisor.agy_inspection_pending());
        assert_eq!(retry().unwrap(), SignIn::AuthenticationRequired);
        supervisor
            .inspect_agy_account(|| {
                app.request_drain();
                let status = app.drain_status()?;
                assert_eq!(status["process_inventory"]["state"], "observed");
                assert_eq!(status["active"], serde_json::json!([]));
                assert_eq!(status["agy_inspection_pending"], true);
                assert_eq!(status["quiescent"], false);
                Ok(())
            })
            .unwrap();
        assert_eq!(app.drain_status().unwrap()["quiescent"], true);
        assert!(supervisor
            .inspect_agy_account::<()>(|| panic!("inspection admitted after drain"))
            .is_err());
        std::fs::remove_dir(&app.paths.socket_dir).unwrap();
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }
}
