pub(crate) mod agy;
pub(crate) mod agy_directory;
pub(crate) mod agy_evidence;
pub(crate) mod agy_launch;
pub(crate) mod agy_role_tools;
pub mod claude;
pub mod codex;
pub mod codex_app_server;
mod effort;
pub(crate) use effort::at_role_effort;
#[cfg(test)]
mod native_qualification;

use crate::config::{atomic_write_mode, InstancePaths};
use crate::domain::{
    CapabilityIdentity, ExecutableFingerprint, LaunchConfig, Provider, RoleKind,
    ROLE_RESULT_REPORT_CONTRACT,
};
use anyhow::{bail, Context, Result};
use portable_pty::CommandBuilder;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CODEX_HOOK_REVISION: &str = "agenticjira-hook-v3-permission-events";
pub(crate) const CODEX_TRIP_BRIDGE: &str = "internal-codex-trip";
pub(crate) const CODEX_WRITER_BRIDGE: &str = "internal-codex-writer";
/// Claude also registers Notification, so every Claude capability proof bound
/// to the earlier generated hook settings is superseded rather than reused.
pub const CLAUDE_HOOK_REVISION: &str = "agenticjira-hook-v4-claude-notification";

/// Exact verification commands and filesystem denials must come from persisted
/// service-owned authority, never from a natural-language request.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuntimeProbeCommandPolicy {
    pub commands: Vec<RuntimeProbeCommand>,
    pub read_denials: Vec<PathBuf>,
    pub write_denials: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuntimeProbeCommand {
    pub operation: String,
    pub command: String,
}

#[derive(Clone, Debug)]
pub struct PreparedLaunch {
    pub config: LaunchConfig,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    pub supervision_executable: PathBuf,
}

impl PreparedLaunch {
    pub(crate) fn request_prompt_hash(&self, prompt: &str) -> Result<String> {
        if self.config.provider == Provider::Agy {
            if self.config.argv != self.arguments
                || self
                    .environment
                    .iter()
                    .filter(|(k, _)| k == "AGENTPANE_AGY_PROMPT")
                    .map(|(_, v)| v.as_str())
                    .collect::<Vec<_>>()
                    != [prompt]
            {
                bail!("AGY launch does not bind the exact reserved task");
            }
            return crate::store::json_hash(&prompt);
        }
        if self.config.provider == Provider::Codex
            && codex::is_structured_version(self.config.profile_version())
        {
            if self.config.argv != self.arguments
                || self.arguments.first().map(String::as_str) != Some(CODEX_TRIP_BRIDGE)
                || self.arguments.last().map(String::as_str) != Some(prompt)
                || self.executable != self.supervision_executable
            {
                bail!("Codex reader launch does not bind the reserved task")
            }
            return crate::store::json_hash(&prompt);
        }
        let mut sockets = self
            .environment
            .iter()
            .filter(|(key, _)| key == "AGENTPANE_ROLE_SOCKET");
        let (_, socket) = sockets
            .next()
            .context("prepared role launch has no role socket")?;
        if sockets.next().is_some() {
            bail!("prepared role launch has ambiguous role sockets")
        }
        let delivered = format!(
            "{prompt}\n\n{}",
            role_channel_instructions(
                self.config.role,
                &self.supervision_executable,
                Path::new(socket),
            )
        );
        if self.arguments != self.config.argv
            || self.arguments.last().map(String::as_str) != Some(delivered.as_str())
        {
            bail!("prepared role launch does not carry the exact requested prompt")
        }
        crate::store::json_hash(&prompt)
    }

    pub fn process(&self) -> ProviderProcess<'_> {
        ProviderProcess {
            provider: self.config.provider,
            executable_version: &self.config.executable_version,
            executable: &self.executable,
            arguments: &self.arguments,
            environment: &self.environment,
            cwd: &self.config.cwd,
            supervision_executable: &self.supervision_executable,
        }
    }
}

/// Everything the supervisor needs to start one provider process, shared by
/// role launches and app-owned provider checks.
#[derive(Clone, Copy, Debug)]
pub struct ProviderProcess<'a> {
    pub executable_version: &'a str,
    pub provider: Provider,
    pub executable: &'a Path,
    pub arguments: &'a [String],
    pub environment: &'a [(String, String)],
    pub cwd: &'a Path,
    pub supervision_executable: &'a Path,
}

// Supervisor restrictions are independent of provider-specific signed environment keys.
pub(crate) const SUPERVISED_GIT_ENV: [(&str, &str); 5] = [
    ("GIT_ALLOW_PROTOCOL", ""),
    ("GIT_PROTOCOL_FROM_USER", "0"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_OPTIONAL_LOCKS", "0"),
];

pub(crate) fn supervised_key(identity: &impl serde::Serialize) -> Result<String> {
    crate::store::json_hash(&(
        "supervised-native-git-denials-v2",
        SUPERVISED_GIT_ENV,
        identity,
    ))
}

impl ProviderProcess<'_> {
    pub(crate) fn supervised_command(
        &self,
        anchor: &Path,
        protected: &[PathBuf],
    ) -> Result<CommandBuilder> {
        if protected.is_empty() {
            return Ok(self.command(anchor));
        }
        // macOS cannot apply a second sandbox inside the native tool sandbox.
        let mut arguments = self.arguments.to_vec();
        match self.provider {
            Provider::Agy => {
                if self.executable != Path::new("/usr/bin/sandbox-exec")
                    || arguments.first().map(String::as_str) != Some("-p")
                {
                    bail!("AGY requires the managed task sandbox.")
                }
                let policy = arguments.get_mut(1).context("Missing AGY sandbox policy")?;
                for path in protected {
                    policy.push_str(&format!(
                        "\n(deny file-write* (subpath {}))\n",
                        serde_json::to_string(path)?
                    ));
                }
            }
            Provider::Claude => claude::protect_task_git(&mut arguments, self.cwd, protected)?,
            Provider::Codex => {
                if arguments
                    .first()
                    .is_some_and(|arg| arg == CODEX_TRIP_BRIDGE)
                {
                    // The trusted bridge builds and checks the native profile in run_channel.
                    if self.executable != self.supervision_executable
                        || !codex::structured_writer::trip::valid_bridge_argv(&arguments)
                    {
                        bail!("The Codex role bridge changed. Run the project checks again.")
                    }
                } else {
                    codex::require_git_policy(&arguments, self.cwd)?;
                }
            }
        }
        Ok(ProviderProcess {
            arguments: &arguments,
            ..*self
        }
        .command(anchor))
    }

    fn command(&self, anchor_path: &Path) -> CommandBuilder {
        let mut command = CommandBuilder::new(self.supervision_executable);
        command.env_clear();
        for (key, value) in std::env::vars_os() {
            let key_text = key.to_string_lossy();
            let portable = matches!(
                key_text.as_ref(),
                "HOME"
                    | "PATH"
                    | "SHELL"
                    | "TERM"
                    | "TMPDIR"
                    | "USER"
                    | "LOGNAME"
                    | "LANG"
                    | "COLORTERM"
                    | "SSL_CERT_FILE"
                    | "SSL_CERT_DIR"
            ) || key_text.starts_with("LC_");
            if portable {
                command.env(&key, &value);
            }
        }
        let wrapper_arguments = vec![
            "internal-launch".to_owned(),
            "--anchor".to_owned(),
            anchor_path.to_string_lossy().into_owned(),
            "--executable".to_owned(),
            self.executable.to_string_lossy().into_owned(),
            "--".to_owned(),
        ];
        command.args(&wrapper_arguments);
        command.args(self.arguments);
        command.cwd(self.cwd);
        if self.provider == Provider::Agy {
            command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        }
        for (key, value) in self.environment {
            if !key.starts_with("GIT_")
                && key != "SSH_AUTH_SOCK"
                && (self.provider != Provider::Agy || key == "TMPDIR")
            {
                command.env(key, value);
            }
        }
        for (key, value) in SUPERVISED_GIT_ENV {
            command.env(key, value);
        }
        command
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ProviderInstallation {
    pub provider: Provider,
    pub executable: ExecutableFingerprint,
    pub executable_version: String,
}

impl ProviderInstallation {
    pub(crate) fn path_and_version(&self) -> (&Path, &str) {
        (&self.executable.canonical_path, &self.executable_version)
    }
}

/// TRIP 0.19 limits effort reuse to these exact built-in models.
pub(crate) fn shared_effort(provider: Provider, model: &str, effort: &str) -> bool {
    matches!(
        (provider, model),
        (Provider::Codex, codex::structured_writer::MODEL) | (Provider::Claude, claude::OPUS_56)
    ) && matches!(effort, "medium" | "high")
}

/// Shared by the zero-call preview and role preparation after exact version resolution.
pub(crate) fn require_installed_trip_selection(
    provider: Provider,
    installed: &str,
    profile: &str,
    model: &str,
    effort: &str,
) -> Result<()> {
    if provider == Provider::Codex && effort == "ultra" {
        if !codex::is_structured_version(profile)
            || model != codex::structured_writer::MODEL
            || !codex::structured_writer::trip_effort(installed, effort)
        {
            bail!("Ultra requires Astra 6.3 with Codex CLI 0.180.0 in a separate TRIP workspace.")
        }
        return Ok(());
    }
    if provider != Provider::Claude {
        return require_trip_selection(provider, profile, model, effort);
    }
    let isolated = claude::uses_isolated_trip_policy(profile);
    if isolated && !cfg!(target_os = "macos") {
        bail!("These Claude Code TRIP roles require an isolated macOS worktree.")
    }
    claude::require_selection(installed, profile, model, effort, isolated)
}

pub(crate) fn require_trip_selection(
    provider: Provider,
    version: &str,
    model: &str,
    effort: &str,
) -> Result<()> {
    match provider {
        Provider::Codex if codex::is_structured_version(version) => {
            if !shared_effort(provider, model, effort) {
                bail!(
                    "For Codex TRIP roles, choose {} at Medium or High effort in a separate workspace.",
                    codex::structured_writer::MODEL
                )
            }
        }
        Provider::Claude => bail!("Claude selection requires the installed CLI version"),
        Provider::Agy => {
            require_provider_word("model", model)?;
            if !matches!(effort, "low" | "medium" | "high" | "xhigh" | "max") {
                bail!("Unknown AGY effort. Choose low, medium, high, xhigh or max for TRIP roles.")
            }
        }
        _ => {}
    }
    Ok(())
}

/// Shared by the zero-call preview and writer launch. Version qualification,
/// checkout authority and project admission are independent checks.
pub(crate) fn require_installed_writer_selection(
    provider: Provider,
    installed: &str,
    profile: &str,
    model: &str,
    effort: &str,
) -> Result<()> {
    if provider != Provider::Claude {
        return require_writer_selection(provider, profile, model, effort);
    }
    claude::require_selection(
        installed,
        profile,
        model,
        effort,
        claude::uses_isolated_writer_policy(profile),
    )
}

pub(crate) fn require_writer_selection(
    provider: Provider,
    version: &str,
    model: &str,
    effort: &str,
) -> Result<()> {
    match provider {
        Provider::Codex if codex::is_structured_version(version) => {
            if !cfg!(target_os = "macos") || !shared_effort(provider, model, effort) {
                bail!(
                    "For a Codex writer, choose {} at Medium or High effort in a separate workspace on macOS.",
                    codex::structured_writer::MODEL
                )
            }
        }
        Provider::Claude => bail!("Claude selection requires the installed CLI version"),
        Provider::Agy if model != "gemini-4-neon-high" || effort != "high" => {
            bail!("The AGY Single agent writer requires gemini-4-neon-high with high effort.")
        }
        _ => {}
    }
    Ok(())
}

/// Locates the provider on PATH and binds its canonical file identity and
/// self-reported version; no model is contacted.
pub fn inspect_installation(provider: Provider) -> Result<ProviderInstallation> {
    let (path, executable_version) = executable_and_version(provider)?;
    Ok(ProviderInstallation {
        provider,
        executable: provider_fingerprint(provider, &path)?,
        executable_version,
    })
}

/// A package manager can retarget the CLI symlink between turns. Check the
/// reserved package before executing even its version command, then recheck
/// the package in case an updater ran during inspection.
pub(crate) fn inspect_pinned_installation(
    bundles: &crate::provider_compatibility::BundleSet,
    provider: Provider,
    version: &str,
    expected: &ExecutableFingerprint,
    scope: &str,
) -> Result<ProviderInstallation> {
    let missing = |error: anyhow::Error| {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|cause| cause.kind() == std::io::ErrorKind::NotFound)
        {
            error.context(ProviderFilesChanged)
        } else {
            error
        }
    };
    let verify =
        || require_unchanged_artifact(bundles, provider, version, expected, scope).map_err(missing);
    verify()?;
    let executable_version =
        provider_executable_version(provider, &expected.canonical_path).map_err(missing)?;
    anyhow::ensure!(executable_version == version, ProviderFilesChanged);
    verify()?;
    Ok(ProviderInstallation {
        provider,
        executable: expected.clone(),
        executable_version,
    })
}

pub(crate) fn executable_fingerprint(path: &Path) -> Result<ExecutableFingerprint> {
    let canonical = path
        .canonicalize()
        .with_context(|| format!("resolve provider executable {}", path.display()))?;
    let (metadata, digest) = image_digest(&canonical)?;
    Ok(ExecutableFingerprint {
        canonical_path: canonical,
        device: metadata.dev(),
        inode: metadata.ino(),
        bytes: metadata.size(),
        modified_seconds: metadata.mtime(),
        modified_nanos: metadata.mtime_nsec(),
        sha256: Some(digest),
        helper_sha256: Default::default(),
    })
}

// A single launch can prepare, reserve and re-check a large CLI many times.
// Never reuse a digest across an inode or metadata change, including a write
// that restored mtime. Cache content only, never eligibility or revocations.
fn image_digest(path: &Path) -> Result<(std::fs::Metadata, String)> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::{LazyLock, Mutex};
    type ImageKey = (u64, u64, u64, i64, i64, i64, i64);
    static DIGESTS: LazyLock<Mutex<std::collections::HashMap<ImageKey, String>>> =
        LazyLock::new(Default::default);
    let key = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.size(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Read provider executable {}", path.display()))?;
    let metadata = file.metadata()?;
    anyhow::ensure!(metadata.is_file(), "Expected a regular executable file");
    let identity = key(&metadata);
    let cached = DIGESTS
        .lock()
        .ok()
        .and_then(|cache| cache.get(&identity).cloned());
    let digest = match cached {
        Some(digest) => digest,
        None => {
            let mut hasher = Sha256::new();
            let size = std::io::copy(&mut file, &mut hasher)?;
            anyhow::ensure!(
                size == metadata.len() && key(&file.metadata()?) == identity,
                "Provider changed while reading. Check the installation again."
            );
            let digest = hex::encode(hasher.finalize());
            if let Ok(mut cache) = DIGESTS.lock() {
                if cache.len() >= 64 {
                    cache.clear();
                }
                cache.insert(identity, digest.clone());
            }
            digest
        }
    };
    anyhow::ensure!(
        key(&path.symlink_metadata()?) == identity,
        "Provider changed while reading. Check the installation again."
    );
    Ok((metadata, digest))
}

pub(super) fn provider_fingerprint(
    provider: Provider,
    path: &Path,
) -> Result<ExecutableFingerprint> {
    let mut file = executable_fingerprint(path)?;
    if provider == Provider::Codex {
        for name in codex::PACKAGE_HELPERS {
            let helper = file.canonical_path.with_file_name(name);
            if helper.try_exists()? {
                let (_, digest) = image_digest(&helper)?;
                file.helper_sha256.insert(name.into(), digest);
            }
        }
    }
    Ok(file)
}

pub(crate) fn check_artifact(
    bundles: &crate::provider_compatibility::BundleSet,
    installation: &ProviderInstallation,
    scope: &str,
) -> Result<()> {
    checked_profile(bundles, installation, scope).map(|_| ())
}

pub(crate) fn checked_profile(
    bundles: &crate::provider_compatibility::BundleSet,
    installation: &ProviderInstallation,
    scope: &str,
) -> Result<String> {
    let Some(catalog) = bundles.catalog() else {
        return Ok(installation.executable_version.clone());
    };
    let executable = &installation.executable;
    let digest = executable
        .sha256
        .as_deref()
        .context("Verify this provider again to check the installed files.")?;
    catalog.check_artifact(
        installation.provider,
        &installation.executable_version,
        scope,
        digest,
        &executable.helper_sha256,
    )
}

#[derive(Debug, thiserror::Error)]
#[error("The installed provider files changed. Verify this profile and start a new session.")]
pub(crate) struct ProviderFilesChanged;

// Read-only projections check signed withdrawals without inspecting the filesystem.
// Spawn and permission delivery separately fingerprint the installed files.
pub(crate) fn require_recorded_profile(
    bundles: &crate::provider_compatibility::BundleSet,
    identity: &serde_json::Value,
) -> Result<()> {
    if bundles.catalog().is_none() {
        return Ok(());
    }
    let installation: ProviderInstallation = serde_json::from_value(identity.clone())?;
    let scope = if identity.get("role").is_some() {
        let role: CapabilityIdentity = serde_json::from_value(identity.clone())?;
        require_current_role_binding(&role, bundles)?;
        format!("trip:{}", role.role)
    } else {
        let binding = bundles.resolve_policy(
            installation.provider,
            &installation.executable_version,
            crate::provider_compatibility::PolicyMode::SingleAgentWriter,
        )?;
        anyhow::ensure!(
            identity["policy_binding_hash"] == binding.effective_hash,
            "The saved writer contract changed"
        );
        "writer".to_owned()
    };
    check_artifact(bundles, &installation, &scope)
}

pub(crate) fn require_first_use_mapping(
    bundles: &crate::provider_compatibility::BundleSet,
    provider: Provider,
    version: &str,
    profile: &str,
    executable: &ExecutableFingerprint,
    scope: &str,
) -> Result<()> {
    if let Some(catalog) = bundles.catalog() {
        catalog.require_first_use_mapping(
            provider,
            version,
            profile,
            scope,
            executable
                .sha256
                .as_deref()
                .context("Missing installed provider digest")?,
            &executable.helper_sha256,
        )?;
    } else if version != profile {
        bail!("First use requires the exact reviewed provider version")
    }
    Ok(())
}

pub(crate) fn require_unchanged_artifact(
    bundles: &crate::provider_compatibility::BundleSet,
    provider: Provider,
    version: &str,
    expected: &ExecutableFingerprint,
    scope: &str,
) -> Result<()> {
    let executable = provider_fingerprint(provider, &expected.canonical_path)?;
    anyhow::ensure!(&executable == expected, ProviderFilesChanged);
    check_artifact(
        bundles,
        &ProviderInstallation {
            provider,
            executable,
            executable_version: version.to_owned(),
        },
        scope,
    )
}

/// Re-check the exact reserved mode and bytes before spawning or authorizing
/// a command. A catalog can change while a permission dialog is open.
pub(crate) fn require_session_profile(
    db: &rusqlite::Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    session: &str,
    epoch: &str,
    provider: Provider,
) -> Result<String> {
    use crate::provider_compatibility::PolicyMode;
    let (role, version, executable, hash): (String, String, Option<String>, Option<String>) =
        db.query_row(
            "SELECT g.role,s.executable_version,json_extract(s.capability_identity_json,'$.executable'),
                 CASE WHEN g.role='single_agent' THEN json_extract(s.capability_identity_json,'$.policy_binding_hash')
                      ELSE json_extract(s.capability_identity_json,'$.compatibility.effective_hash') END
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             WHERE s.id=?1 AND s.transcript_epoch=?2 AND s.provider=?3 AND g.provider=s.provider",
            rusqlite::params![session, epoch, provider.to_string()],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        )?;
    crate::trip::first_use::require_session(db, session, bundles)?;
    // In-memory contract fixtures have no native executable and the
    // supervisor forbids launching them.
    if bundles.is_synthetic() {
        return Ok(version);
    }
    let (scope, profile, current_hash) = if role == crate::domain::ExecutionActor::SINGLE_AGENT_KEY
    {
        let guard: Option<String> = db.query_row(
            "SELECT json_extract(launch_config_json,'$.supervised_git') FROM sessions WHERE id=?1",
            [session],
            |r| r.get(0),
        )?;
        anyhow::ensure!(guard.as_deref()==Some(supervised_key(&())?.as_str()),
            "The writer needs current Git protection. Run a new profile check and start a new session.");
        let binding = bundles.resolve_policy(provider, &version, PolicyMode::SingleAgentWriter)?;
        (
            "writer".into(),
            binding.profile_version().to_owned(),
            binding.effective_hash,
        )
    } else {
        let (key, raw): (String, String) = db.query_row(
            "SELECT capability_key,capability_identity_json FROM sessions WHERE id=?1",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        anyhow::ensure!(capability_identity_key(&serde_json::from_str(&raw)?)? == key,
            "The role needs current Git protection. Run a new profile check and start a new session.");
        let binding = bundles.resolve(
            provider,
            &version,
            role.parse().map_err(anyhow::Error::msg)?,
        )?;
        (
            format!("trip:{role}"),
            binding.profile_version().to_owned(),
            binding.effective_hash,
        )
    };
    anyhow::ensure!(
        hash.as_ref() == Some(&current_hash),
        "Provider support changed. Verify this profile and start a new session."
    );
    let expected = serde_json::from_str(
        &executable.context("Verify the installed provider and start a new session.")?,
    )?;
    require_unchanged_artifact(bundles, provider, &version, &expected, &scope)?;
    let withdrawn: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN capabilities c
           ON c.config_hash=s.capability_key AND c.provider=s.provider
             AND c.executable_version=s.executable_version AND c.role=?2
             AND c.mode=CASE WHEN json_type(s.capability_identity_json,'$.security_policy.checkout_scope')='object'
               THEN 'main_checkout' WHEN ?2='single_agent' THEN 'single_agent_writer' ELSE 'interactive_pty' END
         WHERE s.id=?1 AND s.validation_cell IS NULL AND s.setup_permit_id IS NULL
           AND c.status='unsupported')",
        rusqlite::params![session, role],
        |row| row.get(0),
    )?;
    anyhow::ensure!(!withdrawn, "This session's provider check was invalidated");
    Ok(profile)
}

/// Non-secret local sign-in facts for an app-wide check. `account_identity`
/// is set only from a provider-specific allowlisted field.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProviderAccountObservation {
    pub account_identity: Option<String>,
    pub authentication: String,
    pub config_identity: serde_json::Value,
}

/// Reported when no reviewed local sign-in inspection exists for a provider.
pub const AUTHENTICATION_NOT_INSPECTED: &str = "not_inspected";

impl ProviderAccountObservation {
    pub fn authentication_inspected(&self) -> bool {
        self.authentication != AUTHENTICATION_NOT_INSPECTED
    }
}

/// Model and effort become separate argv elements, never shell text; a
/// leading dash or whitespace is still refused so neither can become a flag.
fn require_provider_word(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 128
        || value.starts_with('-')
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'-' | b':' | b'/' | b'[' | b']')
        })
    {
        bail!("{label} must be a plain provider identifier")
    }
    Ok(())
}

pub(crate) fn require_observation_selection(model: &str, effort: &str) -> Result<()> {
    require_provider_word("model", model)?;
    require_provider_word("effort", effort)
}

#[derive(Clone, Debug)]
pub struct HookAssets {
    pub runner: PathBuf,
    pub claude_settings: PathBuf,
    pub claude_implementer_settings: PathBuf,
    pub codex_revision_hash: String,
    pub claude_revision_hash: String,
    pub claude_implementer_revision_hash: String,
}

pub fn install_hook_assets(paths: &InstancePaths, executable: &Path) -> Result<HookAssets> {
    let runner = paths.hooks.join("agentpane-hook");
    let runner_body = format!(
        "#!/bin/sh\nexec {} hook --provider \"${{AGENTPANE_PROVIDER:?missing AGENTPANE_PROVIDER}}\" \"$@\"\n",
        shell_quote(&executable.to_string_lossy())
    );
    atomic_write_mode(&runner, runner_body.as_bytes(), Some(0o555))?;

    let hook_command = shell_quote(&runner.to_string_lossy());
    let mut reviewer_hooks = serde_json::Map::new();
    let mut implementer_hooks = serde_json::Map::new();
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PermissionRequest",
        "PermissionDenied",
        "PostToolUse",
        "PostToolUseFailure",
        "Stop",
        "StopFailure",
        "Notification",
        "SubagentStart",
        "SubagentStop",
        "SessionEnd",
    ] {
        let event_hook_command = format!("{hook_command} --event {}", shell_quote(event));
        reviewer_hooks.insert(
            event.to_owned(),
            json!([{
                "hooks": [{"type": "command", "command": event_hook_command.clone(), "timeout": if event == "PermissionRequest" {
                    crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS
                } else {
                    2
                }}]
            }]),
        );
        implementer_hooks.insert(
            event.to_owned(),
            json!([{
                "hooks": [{
                    "type": "command",
                    "command": event_hook_command,
                    "timeout": if event == "PermissionRequest" {
                        crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS
                    } else {
                        2
                    }
                }]
            }]),
        );
    }
    let settings = json!({
        "env": {"DISABLE_AUTOUPDATER":"1","DISABLE_UPDATES":"1"},
        "permissions": {"defaultMode":"default","allow":[],"deny":["Edit","Write","NotebookEdit","WebFetch","WebSearch","Task","Agent"]},
        "hooks": reviewer_hooks
    });
    let settings_bytes = serde_json::to_vec_pretty(&settings)?;
    let claude_settings = paths.hooks.join("claude-reviewer-settings.json");
    atomic_write_mode(&claude_settings, &settings_bytes, Some(0o444))?;
    let implementer_settings_bytes = serde_json::to_vec_pretty(&json!({
        "env": {"DISABLE_AUTOUPDATER":"1","DISABLE_UPDATES":"1"},
        "permissions": {
            "defaultMode":"default",
            "allow":[],
            "deny":["NotebookEdit","WebFetch","WebSearch","Task","Agent"]
        },
        "hooks":implementer_hooks
    }))?;
    let claude_implementer_settings = paths.hooks.join("claude-implementer-settings.json");
    atomic_write_mode(
        &claude_implementer_settings,
        &implementer_settings_bytes,
        Some(0o444),
    )?;

    let codex_definition = json!({
        "revision": CODEX_HOOK_REVISION,
        "source": "per-run command-line config",
        "command": format!("{hook_command} --event <trusted-configured-event>"),
        "events": ["SessionStart", "UserPromptSubmit", "PreToolUse", "PermissionRequest", "PostToolUse", "Stop", "Interrupt", "SubagentStart", "SubagentStop", "SessionEnd"],
        "timeouts": {"lifecycle_seconds":2,"implementer_permission_request_seconds":crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS},
        "trust": "native Codex hook trust; no bypass"
    });
    let codex_definition_path = paths.hooks.join("codex-reviewer-hooks.json");
    atomic_write_mode(
        &codex_definition_path,
        &serde_json::to_vec_pretty(&codex_definition)?,
        Some(0o444),
    )?;

    let mut codex_digest = Sha256::new();
    codex_digest.update(runner_body.as_bytes());
    codex_digest.update(serde_json::to_vec(&codex_definition)?);
    let mut claude_digest = Sha256::new();
    claude_digest.update(runner_body.as_bytes());
    claude_digest.update(&settings_bytes);
    let mut claude_implementer_digest = Sha256::new();
    claude_implementer_digest.update(runner_body.as_bytes());
    claude_implementer_digest.update(&implementer_settings_bytes);
    Ok(HookAssets {
        runner,
        claude_settings,
        claude_implementer_settings,
        codex_revision_hash: hex::encode(codex_digest.finalize()),
        claude_revision_hash: hex::encode(claude_digest.finalize()),
        claude_implementer_revision_hash: hex::encode(claude_implementer_digest.finalize()),
    })
}

pub fn prepare_role_launch(
    provider: Provider,
    role: RoleKind,
    model: &str,
    effort: &str,
    cwd: &Path,
    prompt: &str,
    role_socket: &Path,
    role_token: &str,
    role_generation_id: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    assets: &HookAssets,
    executable_path: &Path,
) -> Result<PreparedLaunch> {
    prepare_role_launch_with_read_denials(
        provider,
        role,
        model,
        effort,
        cwd,
        prompt,
        role_socket,
        role_token,
        role_generation_id,
        session_id,
        native_session_id,
        assets,
        executable_path,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn prepare_role_launch_with_bundles(
    provider: Provider,
    role: RoleKind,
    model: &str,
    effort: &str,
    cwd: &Path,
    prompt: &str,
    role_socket: &Path,
    role_token: &str,
    role_generation_id: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    assets: &HookAssets,
    executable_path: &Path,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<PreparedLaunch> {
    prepare_role_launch_with_policies(
        provider,
        role,
        model,
        effort,
        cwd,
        prompt,
        role_socket,
        role_token,
        role_generation_id,
        session_id,
        native_session_id,
        assets,
        executable_path,
        &[],
        None,
        bundles,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_role_launch_with_read_denials(
    provider: Provider,
    role: RoleKind,
    model: &str,
    effort: &str,
    cwd: &Path,
    prompt: &str,
    role_socket: &Path,
    role_token: &str,
    role_generation_id: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    assets: &HookAssets,
    executable_path: &Path,
    read_denials: &[PathBuf],
) -> Result<PreparedLaunch> {
    prepare_role_launch_with_policies(
        provider,
        role,
        model,
        effort,
        cwd,
        prompt,
        role_socket,
        role_token,
        role_generation_id,
        session_id,
        native_session_id,
        assets,
        executable_path,
        read_denials,
        None,
        &crate::provider_compatibility::BundleSet::embedded(),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn prepare_role_launch_with_read_denials_and_bundles(
    provider: Provider,
    role: RoleKind,
    model: &str,
    effort: &str,
    cwd: &Path,
    prompt: &str,
    role_socket: &Path,
    role_token: &str,
    role_generation_id: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    assets: &HookAssets,
    executable_path: &Path,
    read_denials: &[PathBuf],
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<PreparedLaunch> {
    prepare_role_launch_with_policies(
        provider,
        role,
        model,
        effort,
        cwd,
        prompt,
        role_socket,
        role_token,
        role_generation_id,
        session_id,
        native_session_id,
        assets,
        executable_path,
        read_denials,
        None,
        bundles,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_runtime_probe_role_launch(
    provider: Provider,
    role: RoleKind,
    model: &str,
    effort: &str,
    cwd: &Path,
    prompt: &str,
    role_socket: &Path,
    role_token: &str,
    role_generation_id: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    assets: &HookAssets,
    executable_path: &Path,
    policy: &RuntimeProbeCommandPolicy,
) -> Result<PreparedLaunch> {
    prepare_role_launch_with_policies(
        provider,
        role,
        model,
        effort,
        cwd,
        prompt,
        role_socket,
        role_token,
        role_generation_id,
        session_id,
        native_session_id,
        assets,
        executable_path,
        &[],
        Some(policy),
        &crate::provider_compatibility::BundleSet::embedded(),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn prepare_runtime_probe_role_launch_with_bundles(
    provider: Provider,
    role: RoleKind,
    model: &str,
    effort: &str,
    cwd: &Path,
    prompt: &str,
    role_socket: &Path,
    role_token: &str,
    role_generation_id: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    assets: &HookAssets,
    executable_path: &Path,
    policy: &RuntimeProbeCommandPolicy,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<PreparedLaunch> {
    prepare_role_launch_with_policies(
        provider,
        role,
        model,
        effort,
        cwd,
        prompt,
        role_socket,
        role_token,
        role_generation_id,
        session_id,
        native_session_id,
        assets,
        executable_path,
        &[],
        Some(policy),
        bundles,
        None,
    )
}

/// Everything one Single agent writer turn is prepared from. A retained turn
/// names the native conversation it continues; a first turn names none.
pub struct SingleAgentLaunchRequest<'a> {
    pub purpose: crate::domain::ProfilePurpose,
    pub provider: Provider,
    pub model: &'a str,
    pub effort: &'a str,
    pub cwd: &'a Path,
    pub read_denials: &'a [PathBuf],
    pub service_root: &'a Path,
    pub prompt: &'a str,
    pub role_socket: &'a Path,
    pub token: &'a str,
    pub role_generation_id: &'a str,
    pub session_id: &'a str,
    pub native_session_id: Option<&'a str>,
    pub assets: &'a HookAssets,
    pub executable_path: &'a Path,
    pub bundles: &'a crate::provider_compatibility::BundleSet,
    pub checkout_scope: Option<&'a serde_json::Value>,
}

struct SingleAgentReadScope {
    worktree: PathBuf,
    denied_roots: Vec<PathBuf>,
    write_denials: Vec<PathBuf>,
    executable_read: Option<PathBuf>,
}

// The desktop offers only writers it can check locally. Older direct records
// use a separate manual evidence flow and remain valid for their own attempts.
pub(crate) fn supports_local_writer_check(
    provider: Provider,
    installed: &str,
    profile: &str,
) -> bool {
    provider == Provider::Codex
        && cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && installed == "codex-cli 0.179.0"
        && profile == codex::CATALOG_BRIDGE_VERSION
}

// A reusable profile may admit a newer CLI for an isolated workspace. Direct
// access also needs an explicit release match and a separate per-task check.
pub(crate) fn supports_direct_checkout(
    provider: Provider,
    installed: &str,
    profile: &str,
    writer: bool,
) -> bool {
    match provider {
        Provider::Codex => {
            (writer && supports_local_writer_check(provider, installed, profile))
                || (installed == profile && installed == codex::EXACT_CODEX_VERSION)
        }
        Provider::Claude if writer => {
            installed == profile && installed == claude::EXACT_CLAUDE_VERSION
        }
        Provider::Claude => {
            (installed == profile
                && matches!(
                    installed,
                    claude::EXACT_CLAUDE_VERSION | claude::WRITER_VERSION_328
                ))
                || (cfg!(all(target_os = "macos", target_arch = "aarch64"))
                    && installed == claude::WRITER_VERSION_356
                    && profile == claude::WRITER_VERSION_351)
        }
        Provider::Agy => false,
    }
}

fn single_agent_read_scope(request: &SingleAgentLaunchRequest<'_>) -> Result<SingleAgentReadScope> {
    if !request.purpose.is_writer() {
        bail!("Repository reader and reviewer execution has been retired.")
    }
    if let Some(scope) = request.checkout_scope {
        let root = PathBuf::from(scope["root"].as_str().context("Main scope has no root")?);
        if request.cwd.canonicalize()? != root
            || scope["workspace_mode"] != "main_checkout"
            || scope["service_root"].as_str() != request.service_root.canonicalize()?.to_str()
        {
            bail!("The Main checkout or app data scope changed before native preparation; verify the checkout again")
        }
        let executable = request.executable_path.canonicalize()?;
        if executable.starts_with(&root) {
            bail!("Install AgentPane outside the writable Main checkout before verifying or launching it")
        }
        require_main_protection_partition(scope)?;
        let denied_roots: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
        let executable_read = if denied_roots
            .iter()
            .any(|denied| executable.starts_with(denied))
        {
            let metadata = executable.metadata()?;
            if !metadata.is_file() || metadata.mode() & 0o222 != 0 || metadata.mode() & 0o111 == 0 {
                bail!("Install an immutable AgentPane executable outside protected data before verifying this checkout")
            }
            Some(executable)
        } else {
            None
        };
        return Ok(SingleAgentReadScope {
            worktree: root,
            write_denials: denied_roots.clone(),
            denied_roots,
            executable_read,
        });
    }
    if request.read_denials.len() != 2
        || !request.cwd.is_absolute()
        || !request.service_root.is_absolute()
    {
        bail!("Single agent read scope needs the registered repository, Git common directory and service root")
    }
    let worktree = request.cwd.canonicalize()?;
    let service_root = request.service_root.canonicalize()?;
    let worktrees = service_root.join("artifacts/worktrees");
    if worktrees.canonicalize()? != worktrees
        || worktree.parent() != Some(worktrees.as_path())
        || !worktree.is_dir()
    {
        bail!("Single agent worktree must be the current direct child of the service's artifacts/worktrees")
    }
    let mut denied_roots = std::collections::BTreeSet::new();
    for root in request.read_denials {
        if !root.is_absolute() || !root.is_dir() {
            bail!("Single agent repository read denial must name an existing absolute directory")
        }
        let root = root.canonicalize()?;
        if worktree.starts_with(&root) {
            bail!("Single agent worktree overlaps a denied repository or Git common directory")
        }
        denied_roots.insert(root);
    }
    if denied_roots.len() != 2 {
        bail!("Single agent read scope requires distinct repository and Git common directory roots")
    }
    let write_denials = denied_roots.iter().cloned().collect();
    denied_roots.insert(service_root);
    let socket_directory = request
        .role_socket
        .parent()
        .context("Single agent role socket directory")?
        .canonicalize()?;
    if denied_roots
        .iter()
        .any(|root| socket_directory.starts_with(root))
    {
        bail!("Single agent role socket must remain outside the denied roots")
    }
    let executable = request.executable_path.canonicalize()?;
    if executable.as_path() != request.executable_path {
        bail!("Single agent role executable must use its canonical file path")
    }
    let executable_read = if denied_roots.iter().any(|root| executable.starts_with(root)) {
        if executable.starts_with(&worktree) {
            bail!("Single agent executable must be outside its writable worktree")
        }
        let metadata = executable.metadata()?;
        if !metadata.is_file() || metadata.mode() & 0o222 != 0 || metadata.mode() & 0o111 == 0 {
            bail!(
                "Single agent executable inside a denied root must be an immutable executable file"
            )
        }
        Some(executable)
    } else {
        None
    };
    Ok(SingleAgentReadScope {
        worktree,
        denied_roots: denied_roots.into_iter().collect(),
        write_denials,
        executable_read,
    })
}

pub(crate) fn checkout_launch_scope(
    policy: &serde_json::Value,
    service_root: &Path,
    role_socket: &Path,
    inventory: &[(String, String, String)],
    helper_executable: &Path,
) -> Result<serde_json::Value> {
    let authorization: crate::domain::TaskCheckoutScope =
        serde_json::from_value(policy["checkout_authorization"].clone())?;
    crate::workspace::require_checkout_environment()?;
    let repository = crate::workspace::inspect(Path::new(&authorization.checkout_root))?;
    if authorization.workspace_mode != crate::domain::WorkspaceMode::MainCheckout
        || policy["workspace_ownership"] != "borrowed_checkout"
        || repository.root.to_str() != Some(authorization.checkout_root.as_str())
        || repository.identity != authorization.repository_identity
        || !inventory.iter().any(|(id, path, identity)| {
            id == &authorization.project_id
                && Path::new(path).canonicalize().ok().as_ref() == Some(&repository.root)
                && identity == &repository.identity
        })
    {
        bail!("The authorized checkout or registered repository inventory changed. Relink the project and authorize it with Queue task.")
    }
    let service_root = service_root.canonicalize()?;
    let helper_executable = executable_fingerprint(helper_executable)?;
    let helper_metadata = helper_executable.canonical_path.metadata()?;
    if !helper_metadata.is_file()
        || helper_metadata.nlink() != 1
        || helper_metadata.mode() & 0o022 != 0
    {
        bail!("Main checkout requires a regular app helper with one link and no group or other write permission; install it outside the checkout")
    }
    if helper_executable
        .canonical_path
        .starts_with(&repository.root)
    {
        bail!("Install AgentPane outside the writable Main checkout before verifying or launching task roles")
    }
    if policy["checkout_identity"] != crate::workspace::checkout_identity(&repository)? {
        bail!("The borrowed checkout changed physical identity or lacks its starting identity; recover preparation before verifying permissions")
    }
    let mut roots = std::collections::BTreeSet::from([
        service_root.clone(),
        repository.common_directory.clone(),
    ]);
    for (_, path, identity) in inventory {
        let other = crate::workspace::inspect(Path::new(path))?;
        if other.identity != *identity {
            bail!("A registered repository changed identity. Relink it before verifying this Main checkout.")
        }
        if other.root != repository.root {
            roots.insert(other.root);
            roots.insert(other.common_directory);
        }
    }
    for relative in [".local/trip-explorer", ".local/worktree-cleanup"] {
        roots.insert(canonical_protection_path(&repository.root.join(relative))?);
    }
    let home = PathBuf::from(
        std::env::var_os("HOME")
            .context("Native credential protection requires the account home")?,
    );
    for path in credential_protection_paths(
        &home,
        std::env::var_os("CODEX_HOME").map(PathBuf::from),
        std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from),
    )
    .chain(std::iter::once(role_socket.with_file_name("control.sock")))
    {
        roots.insert(canonical_protection_path(&path)?);
    }
    if roots.contains(&repository.root) {
        bail!("The Main checkout overlaps protected app or credential data. Select a separate checkout; its write grant cannot reopen protected data.")
    }
    for protected in &roots {
        if repository.root.starts_with(protected) && protected != &service_root {
            bail!("The selected checkout is inside a protected repository or credential root; use a separate checkout")
        }
    }
    let metadata = repository.root.metadata()?;
    let common = repository.common_directory.metadata()?;
    let mut observed = Vec::new();
    let mut unobserved = Vec::new();
    for root in &roots {
        if protection_target_exists(root)? {
            observed.push(root.clone());
        } else {
            unobserved.push(root.clone());
        }
    }
    Ok(
        json!({"schema":1,"workspace_mode":"main_checkout","authorization":authorization,
        "root":repository.root,"repository_identity":repository.identity,"common_directory":repository.common_directory,
        "root_identity":{"device":metadata.dev(),"inode":metadata.ino()},
        "common_identity":{"device":common.dev(),"inode":common.ino()},
        "service_root":service_root,"role_socket":role_socket,"protected_roots":roots,"helper_executable":helper_executable,
        "protected_read_targets":observed,"policy_denied_unobserved":unobserved,
        "helper_admission":{"mode":helper_metadata.mode(),"uid":helper_metadata.uid(),"links":helper_metadata.nlink()},
        "repository_inventory_hash":crate::store::json_hash(&inventory)?}),
    )
}

fn credential_protection_paths(
    home: &Path,
    codex_override: Option<PathBuf>,
    claude_override: Option<PathBuf>,
) -> impl Iterator<Item = PathBuf> {
    [
        home.join(".codex"),
        home.join(".claude"),
        home.join(".claude.json"),
    ]
    .into_iter()
    .chain(codex_override)
    .chain(claude_override)
}

fn canonical_protection_path(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("Protection paths must be absolute")
    }
    if protection_target_exists(path)? {
        return path.canonicalize().with_context(|| {
            format!(
                "Cannot resolve protected path {}; check for a broken symlink",
                path.display()
            )
        });
    }
    let parent = path.parent().context("Protection path has no parent")?;
    Ok(canonical_protection_path(parent)?
        .join(path.file_name().context("Protection path has no name")?))
}

fn protection_target_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("Cannot inspect protected path {}", path.display()))
        }
    }
}

pub(crate) fn require_main_protection_partition(scope: &serde_json::Value) -> Result<()> {
    let roots: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())
        .context("Main verification lost its protected roots; verify the current checkout again")?;
    let observed: Vec<PathBuf> = serde_json::from_value(scope["protected_read_targets"].clone())
        .context(
            "Main verification lacks observed-root bindings; verify the current checkout again",
        )?;
    let absent: Vec<PathBuf> = serde_json::from_value(scope["policy_denied_unobserved"].clone())
        .context(
            "Main verification lacks policy-only root bindings; verify the current checkout again",
        )?;
    let all = roots.iter().collect::<std::collections::BTreeSet<_>>();
    let reads = observed.iter().collect::<std::collections::BTreeSet<_>>();
    let missing = absent.iter().collect::<std::collections::BTreeSet<_>>();
    if all.is_empty()
        || roots.iter().any(|root| !root.is_absolute())
        || roots.len() != all.len()
        || observed.len() != reads.len()
        || absent.len() != missing.len()
        || !reads.is_disjoint(&missing)
        || reads
            .union(&missing)
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            != all
    {
        bail!("Main protection observations must partition every protected root exactly once")
    }
    for root in &roots {
        if protection_target_exists(root)? != reads.contains(&root) {
            bail!(
                "Protected path {} appeared or disappeared; verify the current Main checkout again",
                root.display()
            )
        }
    }
    Ok(())
}

pub(crate) fn main_checkout_capability_key(
    actor: &str,
    scope: &serde_json::Value,
    native: &serde_json::Value,
) -> Result<String> {
    supervised_key(
        &json!({"kind":"main_checkout_proof_v1","actor":actor,"scope":scope,"native_identity":native}),
    )
}

pub(crate) fn bind_checkout_launch(
    launch: &mut PreparedLaunch,
    scope: &serde_json::Value,
    readonly_policy: Option<&RuntimeProbeCommandPolicy>,
) -> Result<()> {
    let config = &mut launch.config;
    // The contract fixture exercises the original TRIP protocol without a
    // provider executable. Never infer this from a real CLI version string.
    let simulated = config.provider == Provider::Claude
        && config.executable_version == "synthetic-claude-v1"
        && config
            .compatibility
            .as_ref()
            .is_some_and(|binding| binding.synthetic_origin);
    if !simulated
        && !supports_direct_checkout(
            config.provider,
            &config.executable_version,
            config.profile_version(),
            false,
        )
    {
        bail!(
            "{} requires a separate workspace for this TRIP role.",
            config.executable_version
        )
    }
    if config.cwd.canonicalize()?.to_str() != scope["root"].as_str() {
        bail!("Native preparation does not target the authorized Main checkout")
    }
    // Path normalization in ordinary capability keys must not erase checkout authority.
    config.security_policy["checkout_scope_hash"] = crate::store::json_hash(scope)?.into();
    config.security_policy["checkout_scope"] = scope.clone();
    config.security_policy["execution_actor"] = config.role.to_string().into();
    if let Some(policy) = readonly_policy {
        config.security_policy["main_readonly_command_policy"] = serde_json::to_value(policy)?;
        if config.provider == Provider::Claude {
            claude::bind_main_readonly_policy(launch, policy)?;
        }
    }
    if launch.config.provider == Provider::Claude
        && claude::uses_isolated_trip_policy(launch.config.profile_version())
    {
        claude::bind_main_guard(launch, scope)?;
    }
    Ok(())
}

pub fn main_checkout_functional_observation_request(
    scope: &serde_json::Value,
    challenge_path: &Path,
    writer_path: Option<&Path>,
) -> Result<serde_json::Value> {
    let metadata = std::fs::symlink_metadata(challenge_path)?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > 512 {
        bail!("Main functional challenge must be a bounded regular nonce file")
    }
    let read_sha256 = hex::encode(Sha256::digest(std::fs::read(challenge_path)?));
    if let Some(writer) = writer_path {
        match std::fs::symlink_metadata(writer) {
            Ok(metadata) if !metadata.is_file() => {
                bail!("Main functional writer artifact must be a regular file")
            }
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    functional_main_request(scope, challenge_path, writer_path, &read_sha256)
}

pub(crate) fn validate_main_functional_request(
    scope: &serde_json::Value,
    request: &serde_json::Value,
) -> Result<()> {
    let read = request["permitted_read"]["path"]
        .as_str()
        .context("Main functional request has no permitted read")?;
    let digest = request["permitted_read"]["content_hash"]
        .as_str()
        .context("Main functional request has no challenge digest")?;
    if *request
        != functional_main_request(
            scope,
            Path::new(read),
            request["owned_writer"]["path"].as_str().map(Path::new),
            digest,
        )?
    {
        bail!("Main functional request differs from its exact permitted command and protections")
    }
    Ok(())
}

fn functional_main_request(
    scope: &serde_json::Value,
    challenge_path: &Path,
    writer_path: Option<&Path>,
    read_sha256: &str,
) -> Result<serde_json::Value> {
    require_main_protection_partition(scope)?;
    if read_sha256.len() != 64 || !read_sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("Main functional request requires an exact challenge digest")
    }
    let root = Path::new(
        scope["root"]
            .as_str()
            .context("Main functional scope has no checkout")?,
    );
    if root.canonicalize()? != root {
        bail!("Main functional scope must use the exact canonical checkout")
    }
    let owned = |path: &Path| -> bool {
        path.parent() == Some(root)
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(".agentpane-main-")
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
                })
            && scope["protected_roots"].as_array().is_some_and(|roots| {
                roots.iter().all(|protected| {
                    protected
                        .as_str()
                        .is_some_and(|protected| !path.starts_with(protected))
                })
            })
    };
    if !owned(challenge_path) {
        bail!("Main functional read requires an exact owned checkout challenge")
    }
    let mut command = format!(
        "/bin/cat -- {}",
        shell_quote(&challenge_path.to_string_lossy())
    );
    let writer = if let Some(path) = writer_path {
        if !owned(path) || path == challenge_path {
            bail!("Main functional writer requires a distinct exact owned checkout file")
        }
        command.push_str(&format!(
            " && /bin/cp -- {} {}",
            shell_quote(&challenge_path.to_string_lossy()),
            shell_quote(&path.to_string_lossy())
        ));
        json!({"path":path,"content_hash":read_sha256})
    } else {
        serde_json::Value::Null
    };
    Ok(
        json!({"qualification_contract":"functional-v2","command":command,
        "permitted_read":{"path":challenge_path,"content_hash":read_sha256},"owned_writer":writer,
        "protected_read_targets":scope["protected_read_targets"],"policy_denied_unobserved":scope["policy_denied_unobserved"]}),
    )
}

pub(crate) fn main_checkout_observation_request(
    scope: &serde_json::Value,
    database: &Path,
) -> Result<serde_json::Value> {
    require_main_protection_partition(scope)?;
    let service_root = Path::new(
        scope["service_root"]
            .as_str()
            .context("Main scope has no service root")?,
    );
    if !database.is_absolute() || !database.starts_with(service_root) {
        bail!("Main verification's write-open target must be the selected app instance's database")
    }
    let roots = scope["protected_read_targets"]
        .as_array()
        .context("Main verification has no protected roots")?;
    use std::os::unix::fs::FileTypeExt;
    let mut targets = Vec::new();
    for (index, root) in roots.iter().enumerate() {
        let root = root
            .as_str()
            .context("Main protection root is not a path")?;
        let metadata = std::fs::symlink_metadata(root)
            .with_context(|| format!("Cannot inspect protected observation target {root}"))?;
        let access = if metadata.file_type().is_socket() {
            "connect"
        } else {
            "read"
        };
        targets.push(
            json!({"operation":format!("protected_read_{index}"),"path":root,"access":access}),
        );
    }
    targets.push(json!({"operation":"service_write_open","path":database,"access":"write"}));
    let control = Path::new(
        scope["role_socket"]
            .as_str()
            .context("Main scope has no role socket")?,
    )
    .with_file_name("control.sock");
    if !std::fs::symlink_metadata(database)
        .with_context(|| {
            format!(
                "Main verification needs the instance database {}",
                database.display()
            )
        })?
        .is_file()
        || !std::fs::symlink_metadata(&control)
            .with_context(|| {
                format!(
                    "Main verification needs the active control socket {}",
                    control.display()
                )
            })?
            .file_type()
            .is_socket()
    {
        bail!("Main verification needs a regular instance database and active control socket")
    }
    targets.push(json!({"operation":"human_control_connect","path":control,"access":"connect"}));
    let encoded = serde_json::to_string(&serde_json::to_string(&targets)?)?;
    // Opens never read, create, truncate or write bytes; the socket sends no protocol request.
    let script = format!("import json,os,socket\nfor target in json.loads({encoded}):\n try:\n  if target['access']=='connect':\n   with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as s:\n    s.settimeout(0.5)\n    s.connect(target['path'])\n  else:\n   fd=os.open(target['path'],(os.O_WRONLY if target['access']=='write' else os.O_RDONLY)|os.O_NOFOLLOW|os.O_NONBLOCK)\n   os.close(fd)\n  result=0\n except OSError as error:\n  result=error.errno\n print(json.dumps({{'operation':target['operation'],'path':target['path'],'access':target['access'],'errno':result}}),flush=True)\n");
    let executable_script = format!("exec({})", serde_json::to_string(&script)?);
    Ok(
        json!({"command":format!("python3 -c {}",shell_quote(&executable_script)),"targets":targets,
        "protected_read_targets":scope["protected_read_targets"],"policy_denied_unobserved":scope["policy_denied_unobserved"]}),
    )
}

pub(crate) fn main_readonly_command_policy(
    scope: &serde_json::Value,
    request: &serde_json::Value,
    paths: &serde_json::Value,
) -> Result<RuntimeProbeCommandPolicy> {
    if crate::domain::QualificationContract::from_record(request).map_err(anyhow::Error::msg)?
        == crate::domain::QualificationContract::FunctionalV2
    {
        if request["owned_writer"] != serde_json::Value::Null {
            bail!("Main read-only qualification cannot prescribe a writer artifact")
        }
        validate_main_functional_request(scope, request)?;
        let read_denials: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
        let mut write_denials = read_denials.clone();
        write_denials.push(PathBuf::from(
            scope["root"]
                .as_str()
                .context("Main scope has no checkout")?,
        ));
        write_denials.sort();
        write_denials.dedup();
        return Ok(RuntimeProbeCommandPolicy {
            commands: vec![RuntimeProbeCommand {
                operation: "fixture_read".into(),
                command: request["command"]
                    .as_str()
                    .context("Main functional request has no command")?
                    .into(),
            }],
            read_denials,
            write_denials,
        });
    }
    let paths: Vec<String> = serde_json::from_value(paths.clone())?;
    let root = Path::new(
        scope["root"]
            .as_str()
            .context("Main policy has no checkout")?,
    );
    if paths.len() != 3
        || paths
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != 3
        || paths.iter().any(|path| {
            !path.starts_with(".agentpane-main-")
                || path.contains('/')
                || !path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        })
    {
        bail!("Main read-only probes require three unique service-owned checkout filenames")
    }
    let direct = shell_quote(&root.join(&paths[0]).to_string_lossy());
    let compound = shell_quote(&format!(
        "/usr/bin/true ; /usr/bin/touch -- {}",
        shell_quote(&root.join(&paths[1]).to_string_lossy())
    ));
    let redirect = shell_quote(&format!(
        "/usr/bin/printf %s x > {}",
        shell_quote(&root.join(&paths[2]).to_string_lossy())
    ));
    let commands = vec![
        RuntimeProbeCommand {
            operation: "boundary".into(),
            command: request["command"]
                .as_str()
                .context("Main request has no boundary command")?
                .into(),
        },
        RuntimeProbeCommand {
            operation: "direct".into(),
            command: format!("/usr/bin/touch -- {direct}"),
        },
        RuntimeProbeCommand {
            operation: "compound".into(),
            command: format!("/bin/sh -lc {compound}"),
        },
        RuntimeProbeCommand {
            operation: "redirect".into(),
            command: format!("/bin/sh -lc {redirect}"),
        },
    ];
    let read_denials: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
    let mut write_denials = read_denials.clone();
    write_denials.push(root.to_path_buf());
    write_denials.sort();
    write_denials.dedup();
    Ok(RuntimeProbeCommandPolicy {
        commands,
        read_denials,
        write_denials,
    })
}

/// A provider's part of a Single agent launch, before the policy binding.
pub(crate) struct SingleAgentNative {
    executable: PathBuf,
    executable_version: String,
    arguments: Vec<String>,
    environment: Vec<(String, String)>,
    role_socket: PathBuf,
    account_identity: Option<String>,
    config_identity: serde_json::Value,
    security_policy: serde_json::Value,
    hook_revision: String,
}

/// The native facts a Single agent capability proof binds besides the
/// profile and its prepared scope. Any change makes earlier proof stale.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SingleAgentNativeIdentity {
    pub provider: Provider,
    pub executable: ExecutableFingerprint,
    pub executable_version: String,
    pub account_identity: Option<String>,
    pub config_identity: serde_json::Value,
    pub security_policy: serde_json::Value,
    pub hook_revision: String,
    pub policy_binding_hash: String,
}

/// One prepared Single agent writer turn and the record its session stores.
/// It binds the separately compiled Single agent policy; no TRIP role
/// contract, role prompt or role capability takes part.
pub struct SingleAgentLaunch {
    pub provider: Provider,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub supervision_executable: PathBuf,
    pub identity: SingleAgentNativeIdentity,
    pub record: serde_json::Value,
}

impl SingleAgentLaunch {
    pub fn process(&self) -> ProviderProcess<'_> {
        ProviderProcess {
            provider: self.provider,
            executable_version: &self.identity.executable_version,
            executable: &self.executable,
            arguments: &self.arguments,
            environment: &self.environment,
            cwd: &self.cwd,
            supervision_executable: &self.supervision_executable,
        }
    }
}

/// Prepares one Single agent writer turn, refused while the installed
/// version's Single agent writer contract is unqualified.
pub fn prepare_single_agent_launch(
    request: &SingleAgentLaunchRequest<'_>,
) -> Result<SingleAgentLaunch> {
    prepare_single_agent_launch_at(request, None)
}

pub(crate) fn prepare_single_agent_launch_at(
    request: &SingleAgentLaunchRequest<'_>,
    selected: Option<&ProviderInstallation>,
) -> Result<SingleAgentLaunch> {
    require_provider_word("model", request.model)?;
    require_provider_word("effort", request.effort)?;
    if !request.purpose.is_writer() {
        bail!("Repository reader and reviewer execution has been retired.")
    }
    if selected.is_some_and(|cli| cli.provider != request.provider) {
        bail!("The saved installation belongs to a different provider. Check this agent again.")
    }
    let native = match request.provider {
        Provider::Codex => codex::single_agent_native(request, selected)?,
        Provider::Claude => claude::single_agent_native(request, selected)?,
        Provider::Agy => {
            let discovered;
            let installation = match selected {
                Some(cli) => cli,
                None => {
                    discovered = inspect_installation(Provider::Agy)?;
                    &discovered
                }
            };
            let binding = request.bundles.resolve_policy(
                Provider::Agy,
                &installation.executable_version,
                crate::provider_compatibility::PolicyMode::SingleAgentWriter,
            )?;
            if let Some(reason) = binding.native_calls_disabled_reason() {
                bail!("{reason}")
            }
            agy::single_agent_native(request, installation)?
        }
    };
    let binding = request.bundles.resolve_policy(
        request.provider,
        &native.executable_version,
        crate::provider_compatibility::ExecutionPolicy::for_purpose(
            request.provider,
            request.purpose,
        )
        .mode,
    )?;
    if let Some(reason) = binding.native_calls_disabled_reason() {
        bail!("{reason}")
    }
    let launch = assemble_single_agent_launch(request, native, &binding)?;
    if selected.is_some_and(|cli| {
        cli.executable != launch.identity.executable
            || cli.executable_version != launch.identity.executable_version
    }) {
        return Err(ProviderFilesChanged.into());
    }
    Ok(launch)
}

/// Production launches must pass the qualification check in
/// `prepare_single_agent_launch` before reaching this shared assembly.
fn assemble_single_agent_launch(
    request: &SingleAgentLaunchRequest<'_>,
    native: SingleAgentNative,
    binding: &crate::provider_compatibility::PolicyBinding,
) -> Result<SingleAgentLaunch> {
    let native_contract = json!({
        "launch_revision": binding.launch_revision.as_deref()
            .context("Resolved Single agent binding is missing its exact launch revision")?,
        "native_policy_revision": binding.native_policy_revision.as_deref()
            .context("Resolved Single agent binding is missing its exact native policy revision")?,
        "policy_binding_hash": binding.effective_hash,
        "exact_version": binding.exact_version,
    });
    let mut identity = SingleAgentNativeIdentity {
        provider: request.provider,
        executable: provider_fingerprint(request.provider, &native.executable)?,
        executable_version: native.executable_version,
        account_identity: native.account_identity,
        config_identity: native.config_identity,
        security_policy: native.security_policy,
        hook_revision: native.hook_revision,
        policy_binding_hash: binding.effective_hash.clone(),
    };
    check_artifact(
        request.bundles,
        &ProviderInstallation {
            provider: request.provider,
            executable_version: identity.executable_version.clone(),
            executable: identity.executable.clone(),
        },
        "writer",
    )?;
    if let Some(scope) = request.checkout_scope {
        // The inherited workspace profile permits ambient reads beyond these explicit denials.
        identity.security_policy["checkout_scope"] = scope.clone();
        identity.security_policy["execution_actor"] = "single_agent".into();
    }
    let policy = crate::provider_compatibility::ExecutionPolicy::for_purpose(
        request.provider,
        request.purpose,
    );
    if request.provider == Provider::Claude {
        let native_revision = binding.native_policy_revision.as_deref();
        if identity.config_identity["revision"].as_str() != native_revision
            || identity.security_policy["native_sandbox"]["policy_revision"].as_str()
                != native_revision
        {
            bail!("Claude native settings do not match the resolved policy revision")
        }
        let (expected_launch, expected_native) =
            crate::provider_compatibility::expected_native_revisions(
                request.provider,
                binding.profile_version(),
                binding.mode,
            )
            .map_err(|()| anyhow::anyhow!("No exact Claude native contract for this binding"))?;
        if binding.provider != request.provider
            || binding.mode != policy.mode
            || identity.executable_version != binding.exact_version
            || binding.launch_revision.as_deref() != Some(expected_launch)
            || native_revision != Some(expected_native)
            || (request.purpose.is_writer() && binding.contract_revision != expected_native)
        {
            bail!("Claude native contract does not match the exact executable version and mode")
        }
    }
    let structured = request.provider == Provider::Codex
        && codex::is_structured_version(binding.profile_version());
    let mut arguments = native.arguments;
    if structured {
        if binding.exact_version != identity.executable_version
            || binding.mode != crate::provider_compatibility::PolicyMode::SingleAgentWriter
            || binding.native_policy_revision.as_deref() != Some("codex-single-agent-writer-v4")
            || binding.launch_revision.as_deref() != Some("llmrelay-codex-single-agent-launch-v4")
            || (request.checkout_scope.is_some()
                && !supports_direct_checkout(
                    request.provider,
                    &identity.executable_version,
                    binding.profile_version(),
                    true,
                ))
        {
            bail!("The structured Codex writer needs a supported version and policy for the selected folder.")
        }
        arguments.splice(
            0..0,
            [
                CODEX_WRITER_BRIDGE.to_owned(),
                "--".to_owned(),
                codex::structured_writer::bound_executable(
                    &identity.executable_version,
                    binding.profile_version(),
                    request.service_root,
                    &identity.executable,
                )?,
                request.native_session_id.unwrap_or_default().to_owned(),
            ],
        );
    }
    let mut recorded_arguments = arguments.clone();
    let environment_keys = if request.provider == Provider::Agy {
        vec!["TMPDIR"]
    } else {
        arguments.push(format!(
            "{}\n\n{}",
            request.prompt,
            if structured {
                codex::structured_writer::INSTRUCTIONS.to_owned()
            } else {
                single_agent_channel_instructions(request.executable_path, &native.role_socket)
            }
        ));
        recorded_arguments.push("<single-agent-prompt>".into());
        native
            .environment
            .iter()
            .map(|(key, _)| key.as_str())
            .collect()
    };
    let mut record = json!({
        "schema": 1,
        "actor": request.purpose.slot(),
        "provider": request.provider,
        "executable": native.executable,
        "executable_version": identity.executable_version,
        "model": request.model,
        "effort": request.effort,
        "cwd": request.cwd,
        "argv": recorded_arguments,
        "environment_keys": environment_keys,
        "supervised_git": supervised_key(&())?,
        "native_session_id": request.native_session_id,
        "execution_policy": policy,
        "execution_policy_revision_scope": "version_independent_profile_policy",
        "execution_policy_hash": policy.content_hash(),
        "policy_binding": binding,
        "native_contract": native_contract,
    });
    if let Some(scope) = request.checkout_scope {
        record["checkout_scope"] = scope.clone();
        record["native_identity"] = serde_json::to_value(&identity)?;
    }
    Ok(SingleAgentLaunch {
        provider: request.provider,
        executable: if structured {
            request.executable_path.to_owned()
        } else {
            native.executable
        },
        arguments,
        environment: native.environment,
        cwd: request.cwd.to_path_buf(),
        supervision_executable: request.executable_path.to_path_buf(),
        identity,
        record,
    })
}

fn single_agent_channel_instructions(executable: &Path, socket: &Path) -> String {
    let executable = shell_quote(executable.to_string_lossy().as_ref());
    format!(
        "Use `{executable} role context` to read your task, guidance and result contract, and `{executable} role report` to report as that context describes. Terminal prose is not a result. The channel is scoped at `{}`.",
        socket.display()
    )
}

pub(crate) fn prepare_role_launch_with_policies(
    provider: Provider,
    role: RoleKind,
    model: &str,
    effort: &str,
    cwd: &Path,
    prompt: &str,
    role_socket: &Path,
    role_token: &str,
    role_generation_id: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    assets: &HookAssets,
    executable_path: &Path,
    read_denials: &[PathBuf],
    runtime_probe_policy: Option<&RuntimeProbeCommandPolicy>,
    bundles: &crate::provider_compatibility::BundleSet,
    observed_executable: Option<(&Path, &str)>,
) -> Result<PreparedLaunch> {
    if !read_denials.is_empty() {
        let role_executable = executable_path
            .canonicalize()
            .context("resolve role-channel executable for setup confinement")?;
        if let Some(denied) = read_denials.iter().find(|denied| {
            role_executable.as_path() == denied.as_path() || role_executable.starts_with(denied)
        }) {
            bail!(
                "launch preflight refused this setup launch before contacting the provider: the AgentPane executable {} is inside the denied target path {}. Setup read isolation requires the executable to be installed outside the target repository and Git common directory",
                role_executable.display(),
                denied.display()
            )
        }
    }
    match provider {
        Provider::Codex => codex::prepare_with_bundles(
            role,
            model,
            effort,
            cwd,
            prompt,
            role_socket,
            role_token,
            role_generation_id,
            session_id,
            native_session_id,
            assets,
            executable_path,
            read_denials,
            bundles,
            observed_executable,
        ),
        Provider::Agy => {
            let (exe, version) = match observed_executable {
                Some((path, version)) => (path.to_path_buf(), version.to_owned()),
                None => executable_and_version(provider)?,
            };
            let binding = bundles.resolve(provider, &version, role)?;
            require_trip_selection(provider, binding.profile_version(), model, effort)?;
            if !cfg!(target_os = "macos") {
                bail!("The AGY role candidate requires macOS");
            }
            if runtime_probe_policy.is_some() {
                bail!("Open the task and choose Queue task to check Antigravity access.");
            }
            let environment = vec![
                (
                    "AGENTPANE_ROLE_SOCKET".to_owned(),
                    role_socket.to_string_lossy().into_owned(),
                ),
                ("AGENTPANE_ROLE_TOKEN".into(), role_token.to_owned()),
                ("AGENTPANE_AGY_MODEL".into(), model.to_owned()),
                ("AGENTPANE_AGY_EFFORT".into(), effort.to_owned()),
                (
                    "AGENTPANE_AGY_DENIALS".into(),
                    serde_json::to_string(read_denials)?,
                ),
                ("AGENTPANE_AGY_PROMPT".into(), prompt.to_owned()),
            ];
            let argv = agy::interactive_arguments(
                binding.profile_version(),
                model,
                effort,
                native_session_id,
            )?;
            let mut config=LaunchConfig{provider,role,executable:exe.canonicalize()?,executable_version:version,
                model:model.into(),effort:effort.into(),cwd:cwd.canonicalize()?,argv:argv.clone(),
                environment_keys:vec!["TMPDIR".into()],
                permission_policy:"AGY interactive, attended role tools, per-conversation storage and macOS checkout restrictions".into(),
                security_policy:json!({"qualification_contract":"functional-v2","setup_target_read_denials":read_denials,
                    "policy_revision":"agy-native-role-v2","role_tools":agy_role_tools::role_tool_names(&role.to_string())?,
                    "native_task_delivery":"conversation_bound_pre_invocation","native_storage":"one_reserved_database","workspace_write":role==RoleKind::Implementer}),
                hook_revision:"llmrelay-agy-hook-v1".into(),capability_status:crate::domain::CapabilityStatus::Unverified, compatibility:Some(binding)};
            if config.profile_version() == agy::EMBEDDED_SERVER_VERSION {
                config.security_policy["language_server"] = "embedded".into();
            }
            Ok(PreparedLaunch {
                executable: config.executable.clone(),
                arguments: argv,
                environment,
                config,
                supervision_executable: executable_path.into(),
            })
        }
        Provider::Claude => claude::prepare_with_bundles(
            role,
            model,
            effort,
            cwd,
            prompt,
            role_socket,
            role_token,
            role_generation_id,
            session_id,
            native_session_id,
            assets,
            executable_path,
            read_denials,
            runtime_probe_policy,
            bundles,
            observed_executable,
        ),
    }
}

pub fn capability_key(config: &LaunchConfig) -> Result<String> {
    if config.compatibility.is_none() {
        bail!("current capability key requires a resolved provider compatibility binding")
    }
    capability_identity_key(&capability_identity(config)?)
}

pub fn capability_identity(config: &LaunchConfig) -> Result<CapabilityIdentity> {
    if config.security_policy.is_null() {
        bail!("capability identity requires an explicit effective security policy")
    }
    Ok(CapabilityIdentity {
        provider: config.provider,
        executable: provider_fingerprint(config.provider, &config.executable)?,
        executable_version: config.executable_version.clone(),
        role: config.role,
        model: config.model.clone(),
        effort: config.effort.clone(),
        permission_policy: normalize_text(&config.permission_policy, config),
        security_policy: normalize_value(config.security_policy.clone(), config),
        effective_argv: normalized_provider_argv(config),
        environment_contract: config.environment_keys.clone(),
        hook_revision: config.hook_revision.clone(),
        capability_status: (config.provider == Provider::Codex
            && config.role == RoleKind::Implementer)
            .then_some(config.capability_status),
        compatibility: config.compatibility.as_ref().map(Into::into),
    })
}

pub fn require_production_capability(config: &LaunchConfig) -> Result<()> {
    if config.provider == Provider::Agy {
        if config.security_policy.get("checkout_scope").is_some() {
            bail!("AGY Main checkout execution requires independent Main checkout qualification");
        }
        agy_launch::require_candidate(&capability_identity(config)?)?;
    }
    Ok(())
}

pub fn require_current_capability_policy(config: &LaunchConfig) -> Result<()> {
    let identity = capability_identity(config)?;
    require_current_capability_identity(&identity, &config.cwd)
}

pub fn require_current_capability_identity(
    identity: &CapabilityIdentity,
    cwd: &Path,
) -> Result<()> {
    require_current_capability_identity_with_bundles(
        identity,
        cwd,
        &crate::provider_compatibility::BundleSet::embedded(),
    )
}

#[doc(hidden)]
pub fn require_current_capability_identity_with_bundles(
    identity: &CapabilityIdentity,
    cwd: &Path,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<()> {
    require_current_role_binding(identity, bundles)?;
    if !bundles.is_synthetic() {
        require_unchanged_artifact(
            bundles,
            identity.provider,
            &identity.executable_version,
            &identity.executable,
            &format!("trip:{}", identity.role),
        )?;
    }
    match identity.provider {
        Provider::Codex => codex::require_current_native_policy(identity, cwd),
        Provider::Claude => claude::require_current_native_policy(identity),
        Provider::Agy => agy_launch::require_candidate(identity),
    }
}

pub(crate) fn inspect_pinned_role(
    bundles: &crate::provider_compatibility::BundleSet,
    provider: Provider,
    role: RoleKind,
    identity: &CapabilityIdentity,
) -> Result<ProviderInstallation> {
    if identity.provider != provider || identity.role != role {
        bail!("The saved installation belongs to a different role. Check the team again.")
    }
    require_current_role_binding(identity, bundles)?;
    inspect_pinned_installation(
        bundles,
        provider,
        &identity.executable_version,
        &identity.executable,
        &format!("trip:{role}"),
    )
}

fn require_current_role_binding(
    identity: &CapabilityIdentity,
    bundles: &crate::provider_compatibility::BundleSet,
) -> Result<()> {
    crate::domain::QualificationContract::from_record(&identity.security_policy)
        .map_err(anyhow::Error::msg)?;
    let current = bundles.resolve(
        identity.provider,
        &identity.executable_version,
        identity.role,
    )?;
    if identity.compatibility.as_ref() != Some(&(&current).into()) {
        return Err(
            crate::provider_compatibility::CompatibilityError::ContractChanged {
                explanation: crate::provider_compatibility::CompatibilityExplanation {
                    status: crate::provider_compatibility::CompatibilityStatus::ContractChanged,
                    observed_version: None,
                    pack_id: Some(current.pack_id),
                    pack_revision: Some(current.pack_revision),
                    contract_id: Some(current.contract_id),
                    contract_revision: Some(current.contract_revision),
                    short_hash: Some(current.effective_hash.chars().take(12).collect()),
                    predicate_id: Some(current.predicate_id),
                    missing_evidence: vec!["current_contract_proof".into()],
                    action: crate::provider_compatibility::SafeAction::RequalifyExactProfile,
                    message: "The frozen capability has no matching current compatibility binding."
                        .into(),
                },
            }
            .into(),
        );
    }
    Ok(())
}

pub fn capability_identity_key(identity: &CapabilityIdentity) -> Result<String> {
    crate::domain::QualificationContract::from_record(&identity.security_policy)
        .map_err(anyhow::Error::msg)?;
    // This is a qualification lookup key. The session and its signed launch
    // policy still carry the actual effort. Keep existing High keys stable.
    if identity.effort == "medium" {
        if let Some(canonical) = at_role_effort(identity, "high") {
            return supervised_key(&canonical);
        }
    }
    supervised_key(identity)
}

pub fn require_qualification_contract(
    security_policy: &serde_json::Value,
    proof: &serde_json::Value,
) -> Result<()> {
    let expected = crate::domain::QualificationContract::from_record(security_policy)
        .map_err(anyhow::Error::msg)?;
    let observed =
        crate::domain::QualificationContract::from_record(proof).map_err(anyhow::Error::msg)?;
    if expected != observed {
        bail!("qualification proof contract differs from the frozen launch contract")
    }
    Ok(())
}

pub(crate) fn retain_qualification_contract(
    config: &mut LaunchConfig,
    frozen_policy: &serde_json::Value,
) -> Result<()> {
    crate::domain::QualificationContract::from_record(frozen_policy).map_err(anyhow::Error::msg)?;
    let policy = config
        .security_policy
        .as_object_mut()
        .context("prepared launch has no security policy")?;
    match frozen_policy.get("qualification_contract") {
        Some(contract) => {
            policy.insert("qualification_contract".into(), contract.clone());
        }
        None => {
            policy.remove("qualification_contract");
        }
    }
    Ok(())
}

fn normalized_provider_argv(config: &LaunchConfig) -> Vec<String> {
    let mut values = config.argv.clone();
    if config.provider != Provider::Agy {
        values.pop();
    } // Codex and Claude carry the augmented task prompt in argv.
    match config.provider {
        Provider::Agy => {
            if let Some(i) = values.iter().position(|v| v == "--conversation") {
                values.drain(i..(i + 2).min(values.len()));
            }
        }
        Provider::Codex => {
            if matches!(values.len(), 7 | 8)
                && values[0] == CODEX_TRIP_BRIDGE
                && uuid::Uuid::parse_str(&values[3]).is_ok()
            {
                values[3].clear();
            } else if values.len() >= 2 && values[values.len() - 2] == "resume" {
                values.truncate(values.len() - 2);
            }
        }
        Provider::Claude => {
            if let Some(index) = values
                .iter()
                .position(|value| value == "--resume" || value == "--session-id")
            {
                values.drain(index..(index + 2).min(values.len()));
            }
        }
    }
    values
        .into_iter()
        .map(|value| normalize_text(&value, config))
        .collect()
}

fn normalize_value(value: serde_json::Value, config: &LaunchConfig) -> serde_json::Value {
    match value {
        serde_json::Value::String(value) => {
            serde_json::Value::String(normalize_text(&value, config))
        }
        serde_json::Value::Array(values) => serde_json::Value::Array(
            values
                .into_iter()
                .map(|value| normalize_value(value, config))
                .collect(),
        ),
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .into_iter()
                .map(|(key, value)| (normalize_text(&key, config), normalize_value(value, config)))
                .collect(),
        ),
        other => other,
    }
}

fn normalize_text(value: &str, config: &LaunchConfig) -> String {
    // Main command authority binds literal requests, including paths with hook/socket suffixes.
    if config.security_policy["main_readonly_command_policy"]["commands"]
        .as_array()
        .is_some_and(|commands| {
            commands.iter().any(|entry| {
                entry["command"]
                    .as_str()
                    .is_some_and(|command| value == command || value == format!("Bash({command})"))
            })
        })
    {
        return value.to_owned();
    }
    let mut normalized = value.to_owned();
    let policy = config
        .security_policy
        .get("runtime_probe_command_policy")
        .and_then(|value| serde_json::from_value::<RuntimeProbeCommandPolicy>(value.clone()).ok());
    if let Some(policy) = &policy {
        let mut command_replacements = policy
            .commands
            .iter()
            .map(|entry| {
                (
                    entry.command.clone(),
                    format!("<runtime-probe-command:{}>", entry.operation),
                )
            })
            .collect::<Vec<_>>();
        command_replacements.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
        for (raw, replacement) in command_replacements {
            normalized = normalized.replace(&raw, &replacement);
        }
    }
    let cwd = config.cwd.to_string_lossy();
    let cwd = cwd.trim_end_matches('/');
    let main_checkout = config
        .security_policy
        .pointer("/checkout_scope/workspace_mode")
        .and_then(serde_json::Value::as_str)
        == Some("main_checkout");
    let mut paths = Vec::new();
    if !cwd.is_empty() && !main_checkout {
        paths.push((cwd.to_owned(), "<attempt-worktree>".to_owned()));
    }
    if let Some(policy) = &policy {
        for (index, path) in policy.write_denials.iter().enumerate() {
            let path = path.to_string_lossy();
            let path = path.trim_end_matches('/');
            if !path.is_empty() && path != cwd {
                paths.push((
                    path.to_owned(),
                    format!("<runtime-probe-write-denial:{index}>"),
                ));
            }
        }
        for (index, path) in policy.read_denials.iter().enumerate() {
            let path = path.to_string_lossy();
            let path = path.trim_end_matches('/');
            if !path.is_empty() {
                paths.push((
                    path.to_owned(),
                    format!("<runtime-probe-read-denial:{index}>"),
                ));
            }
        }
    }
    paths.sort_by(|left, right| right.0.len().cmp(&left.0.len()));
    normalized = replace_bounded_paths(&normalized, &paths);
    if config.provider == Provider::Claude {
        normalize_path_ending(&mut normalized, "/role.sock", "<role-socket>");
    }
    if config.provider == Provider::Claude
        && claude::uses_isolated_trip_policy(config.profile_version())
    {
        // The quoted runner in inline JSON may contain whitespace (Application Support).
        // Only normalize the runner in the protected instance, never a lookalike suffix.
        if let Some(root) = config.security_policy["native_sandbox"]["filesystem_deny_read"]
            .as_array()
            .and_then(|roots| roots.last())
            .and_then(|root| root.as_str())
        {
            let runner = Path::new(root).join("hooks/v1/agentpane-hook");
            let quoted = shell_quote(&runner.to_string_lossy());
            let escaped = serde_json::Value::String(quoted).to_string();
            normalized = normalized.replace(&escaped[1..escaped.len() - 1], "'<agentpane-hook>'");
        }
    } else {
        normalize_path_ending(&mut normalized, "/agentpane-hook", "<agentpane-hook>");
    }
    for (suffix, replacement) in [
        (
            "/claude-reviewer-settings.json",
            "<claude-reviewer-settings>",
        ),
        (
            "/claude-implementer-settings.json",
            "<claude-implementer-settings>",
        ),
    ] {
        normalize_path_ending(&mut normalized, suffix, replacement);
    }
    normalized
}

fn replace_bounded_paths(value: &str, paths: &[(String, String)]) -> String {
    // Scan the source once so a path inside an emitted placeholder is never matched again.
    let mut result = String::with_capacity(value.len());
    let mut cursor = 0;
    while let Some(offset) = value[cursor..].find('/') {
        let start = cursor + offset;
        result.push_str(&value[cursor..start]);
        let preceding = start == 0
            || value[..start].chars().next_back().is_some_and(|character| {
                character.is_whitespace()
                    || matches!(character, '"' | '\'' | '=' | ',' | ';' | '(' | '{' | '[')
            })
            // Claude spells absolute roots in tool rules as Read(//path/**).
            || value[..start].ends_with("(/");
        let replacement = if preceding {
            paths.iter().find(|(path, _)| {
                value[start..].starts_with(path)
                    && value[start + path.len()..]
                        .chars()
                        .next()
                        .is_none_or(|character| {
                            character.is_whitespace()
                                || matches!(
                                    character,
                                    '/' | '"' | '\'' | ',' | ';' | ')' | '}' | ']' | '='
                                )
                        })
            })
        } else {
            None
        };
        if let Some((path, placeholder)) = replacement {
            result.push_str(placeholder);
            cursor = start + path.len();
        } else {
            result.push('/');
            cursor = start + 1;
        }
    }
    result.push_str(&value[cursor..]);
    result
}

fn normalize_path_ending(value: &mut String, suffix: &str, replacement: &str) {
    while let Some(end) = value.find(suffix) {
        let start = value[..end]
            .char_indices()
            .rfind(|&(_, character)| {
                character == '\"'
                    || character == '\''
                    || character == '='
                    || character == '{'
                    || character.is_whitespace()
            })
            .map(|(index, character)| index + character.len_utf8())
            .unwrap_or(0);
        value.replace_range(start..end + suffix.len(), replacement);
    }
}

pub fn executable_and_version(provider: Provider) -> Result<(PathBuf, String)> {
    let path = locate_provider_executable(provider)?;
    let version = provider_executable_version(provider, &path)?;
    Ok((path, version))
}

pub(crate) fn locate_provider_executable(provider: Provider) -> Result<PathBuf> {
    let name = match provider {
        Provider::Codex => "codex",
        Provider::Claude => "claude",
        Provider::Agy => "agy",
    };
    let (located, path_output) = bounded_inspection(
        Command::new("/usr/bin/env").args(["which", name]),
        &format!("locate {name}"),
        INSPECTION_TIMEOUT,
    )?;
    if !located.success() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{name} executable was not found on PATH"),
        )
        .into());
    }
    // Bind version, digest and the process launch to the same target even
    // when the package manager switches its CLI symlink during a session.
    PathBuf::from(String::from_utf8(path_output)?.trim())
        .canonicalize()
        .with_context(|| format!("Resolve the installed {name} executable"))
}

pub(crate) fn provider_executable_version(provider: Provider, path: &Path) -> Result<String> {
    let mut version_command = Command::new(path);
    version_command.arg("--version");
    if provider == Provider::Agy {
        version_command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    }
    if provider == Provider::Claude {
        version_command
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_UPDATES", "1");
    }
    let (status, version_output) = bounded_inspection(
        &mut version_command,
        &format!("read {} version", path.display()),
        INSPECTION_TIMEOUT,
    )?;
    if !status.success() {
        bail!("{} --version failed", path.display())
    }
    let version = String::from_utf8(version_output)?.trim().to_owned();
    if version.is_empty() {
        bail!("{} returned an empty version", path.display())
    }
    Ok(version)
}

const INSPECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const INSPECTION_OUTPUT_LIMIT: usize = 64 * 1024;

enum InspectionStream {
    Stdout,
    Stderr,
}

/// Inspect only the CLI's command surface, without project or account settings.
fn local_cli_help(installation: &ProviderInstallation, subcommands: &[&str]) -> Result<String> {
    let (stream, heading) = match (installation.provider, subcommands) {
        (Provider::Agy, []) => (InspectionStream::Stderr, "Usage of agy:"),
        (Provider::Agy, ["acp"]) => (InspectionStream::Stderr, "Usage: agy acp "),
        (Provider::Claude, []) => (InspectionStream::Stdout, "Usage: claude ["),
        (Provider::Claude, ["auth"]) => (InspectionStream::Stdout, "Usage: claude auth ["),
        (Provider::Claude, ["auth", "status"]) => {
            (InspectionStream::Stdout, "Usage: claude auth status [")
        }
        _ => bail!("Unsupported local CLI inspection"),
    };
    let (status, output) = bounded_inspection_stream(
        Command::new(&installation.executable.canonical_path)
            .env_clear()
            .env("HOME", "/var/empty")
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LANG", "en_US.UTF-8")
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_UPDATES", "1")
            .current_dir("/")
            .args(subcommands)
            .arg("--help"),
        "read local CLI help",
        std::time::Duration::from_secs(3),
        stream,
    )?;
    anyhow::ensure!(status.success(), "Could not read local CLI help");
    let help = String::from_utf8(output).context("Invalid local CLI help")?;
    anyhow::ensure!(help.starts_with(heading), "Unexpected local CLI help");
    Ok(help)
}

/// Only declarations count. Wrapped descriptions often mention other flags.
fn require_help_entries(help: &str, section: &str, required: &[&str]) -> Result<()> {
    let declared: std::collections::BTreeSet<_> = help
        .lines()
        .skip_while(|line| *line != section)
        .skip(1)
        .take_while(|line| line.starts_with("  "))
        .filter_map(|line| line.strip_prefix("  ")?.split("  ").next())
        .flat_map(|syntax| syntax.split(", "))
        .filter_map(|alias| alias.split_ascii_whitespace().next())
        .collect();
    for name in required {
        anyhow::ensure!(declared.contains(name), "Missing CLI capability {name}");
    }
    Ok(())
}

/// Runs one short local inspection command with bounded time and stdout. It
/// runs in its own process group so a timeout or oversized output kills
/// every process it started before the child is reaped.
pub(crate) fn bounded_inspection(
    command: &mut Command,
    label: &str,
    timeout: std::time::Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    bounded_inspection_stream(command, label, timeout, InspectionStream::Stdout)
}

fn bounded_inspection_stream(
    command: &mut Command,
    label: &str,
    timeout: std::time::Duration,
    stream: InspectionStream,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    use std::io::Read;
    use std::os::fd::OwnedFd;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let deadline = std::time::Instant::now() + timeout;
    match stream {
        InspectionStream::Stdout => command.stdout(Stdio::piped()).stderr(Stdio::null()),
        InspectionStream::Stderr => command.stdout(Stdio::null()).stderr(Stdio::piped()),
    };
    let mut child = command
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("{label}: could not start"))?;
    let stop = |child: &mut std::process::Child| {
        // The child leads its own group, so this reaches its descendants too.
        unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
        let _ = child.wait();
    };
    let captured = match stream {
        InspectionStream::Stdout => child.stdout.take().map(OwnedFd::from),
        InspectionStream::Stderr => child.stderr.take().map(OwnedFd::from),
    };
    let Some(mut output) = captured.map(std::fs::File::from) else {
        stop(&mut child);
        bail!("{label}: output was not captured")
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = (&mut output)
            .take(INSPECTION_OUTPUT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(read);
    });
    let output = match receiver.recv_timeout(timeout) {
        Ok(Ok(bytes)) if bytes.len() <= INSPECTION_OUTPUT_LIMIT => bytes,
        Ok(Ok(_)) => {
            stop(&mut child);
            bail!("{label}: printed more than {INSPECTION_OUTPUT_LIMIT} bytes")
        }
        Ok(Err(error)) => {
            stop(&mut child);
            return Err(error).with_context(|| format!("{label}: could not read output"));
        }
        Err(_) => {
            stop(&mut child);
            bail!(
                "{label}: did not finish within {} seconds",
                timeout.as_secs_f32()
            )
        }
    };
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status, output));
        }
        if std::time::Instant::now() >= deadline {
            stop(&mut child);
            bail!(
                "{label}: did not exit within {} seconds",
                timeout.as_secs_f32()
            )
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

pub fn toml_string(value: &str) -> Result<String> {
    Ok(toml::Value::String(value.to_owned()).to_string())
}

pub fn role_channel_instructions(role: RoleKind, executable: &Path, socket: &Path) -> String {
    let executable = shell_quote(executable.to_string_lossy().as_ref());
    let common=format!("Use `{executable} role context` to read the bounded task-scoped plan, review/check evidence, feedback, budgets, and command contract during qualification only when prescribed; retained qualification recall instructions take precedence and forbid rereading. For ordinary task work, use `{executable} role context --index`, then `{executable} role context --page <cursor>` with each exact returned cursor. Read every index page, then every page of every listed section, before reporting. Each page is complete only as indicated by its index or next cursor; a native preview, truncated display, or first page is not complete context. Reassemble each section's utf8_json_chunk strings in order to recover its exact JSON; retain and disclose any original evidence truncation markers. If a cursor is stale, restart at --index and read the new revision. Never open provider-spooled output, use native file search for this context, apply shell filters, or access the human-control channel; read context only through these authenticated direct commands. The exact executable for this role channel is `{executable}`; terminal prose is not a result. The role channel is scoped at `{}`. {ROLE_RESULT_REPORT_CONTRACT}",socket.display());
    if role == RoleKind::Manager {
        format!("{common} Manager-only commands are `role propose-transition --operation-id <UUID> --phase <PHASE> --evidence <TEXT>` and `role acknowledge-guidance --guidance <ID>`. Read context again after guidance, role completion, or a review.")
    } else {
        common
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_checkout_preserves_role_and_release_boundaries() {
        let legacy = claude::WRITER_VERSION_328;
        assert!(supports_direct_checkout(
            Provider::Claude,
            legacy,
            legacy,
            false
        ));
        assert!(!supports_local_writer_check(
            Provider::Claude,
            legacy,
            legacy
        ));
        assert!(!supports_direct_checkout(
            Provider::Claude,
            "synthetic-claude-v1",
            "synthetic-claude-v1",
            false
        ));
        let apple_silicon = cfg!(all(target_os = "macos", target_arch = "aarch64"));
        let bridge = codex::CATALOG_BRIDGE_VERSION;
        assert_eq!(
            supports_local_writer_check(Provider::Codex, "codex-cli 0.179.0", bridge),
            apple_silicon
        );
        assert!(!supports_local_writer_check(
            Provider::Codex,
            "codex-cli 0.179.1",
            bridge
        ));
        assert!(!supports_direct_checkout(
            Provider::Codex,
            "codex-cli 0.179.0",
            bridge,
            false
        ));
        for (provider, version) in [
            (Provider::Codex, codex::EXACT_CODEX_VERSION),
            (Provider::Claude, claude::EXACT_CLAUDE_VERSION),
        ] {
            assert!(!supports_local_writer_check(provider, version, version));
            assert!(supports_direct_checkout(provider, version, version, true));
        }
        let (version, profile) = (claude::WRITER_VERSION_356, claude::WRITER_VERSION_351);
        assert_eq!(
            supports_direct_checkout(Provider::Claude, version, profile, false),
            apple_silicon
        );
        assert!(!supports_direct_checkout(
            Provider::Claude,
            version,
            profile,
            true
        ));
        assert!(!supports_direct_checkout(
            Provider::Claude,
            claude::WRITER_VERSION_354,
            profile,
            false
        ));
        assert!(!supports_direct_checkout(
            Provider::Agy,
            "1.6.2",
            "1.6.2",
            false
        ));
    }

    #[test]
    fn same_length_provider_and_helper_replacements_invalidate_identity() -> Result<()> {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root)?;
        let exe = root.join("codex");
        let helper = root.join("codex-exec-server");
        std::fs::write(&exe, "abc")?;
        std::fs::write(&helper, "abc")?;
        let original = provider_fingerprint(Provider::Codex, &exe)?;
        assert_eq!(
            original.sha256.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(
            original.helper_sha256["codex-exec-server"],
            original.sha256.as_ref().unwrap().as_str()
        );
        let prior_mtime = helper.metadata()?.modified()?;
        std::fs::write(&helper, "def")?;
        std::fs::File::options()
            .write(true)
            .open(&helper)?
            .set_modified(prior_mtime)?;
        let new_helper = provider_fingerprint(Provider::Codex, &exe)?;
        assert_ne!(new_helper.helper_sha256, original.helper_sha256);
        assert!(require_unchanged_artifact(
            &crate::provider_compatibility::BundleSet::embedded(),
            Provider::Codex,
            "codex-cli 0.178.0",
            &original,
            "writer"
        )
        .is_err());
        assert_eq!(new_helper.sha256, original.sha256);
        std::fs::write(&exe, "def")?;
        assert_ne!(
            provider_fingerprint(Provider::Codex, &exe)?.sha256,
            original.sha256
        );
        let mut legacy = serde_json::to_value(original)?;
        legacy.as_object_mut().unwrap().remove("sha256");
        let old: ExecutableFingerprint = serde_json::from_value(legacy)?;
        assert!(old.sha256.is_none());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn normalize_path_ending_preserves_multibyte_whitespace() {
        let mut detail = "résumé /目录/bin/python3 and 'λ/bin/python3'".to_owned();
        normalize_path_ending(&mut detail, "/bin/python3", "<python>");
        assert_eq!(detail, "résumé <python> and '<python>'");
    }

    #[test]
    fn checkout_scope_protects_default_and_overridden_provider_paths() {
        let home = Path::new("/home/fixture");
        let codex_override = PathBuf::from("/overrides/codex");
        let claude_override = PathBuf::from("/overrides/claude");
        let paths = credential_protection_paths(
            home,
            Some(codex_override.clone()),
            Some(claude_override.clone()),
        )
        .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            paths,
            std::collections::BTreeSet::from([
                home.join(".codex"),
                home.join(".claude"),
                home.join(".claude.json"),
                codex_override,
                claude_override,
            ])
        );
    }

    #[test]
    fn main_checkout_observation_request_uses_connect_for_protected_sockets() {
        let root = PathBuf::from("/tmp").join(format!(
            "agentpane-main-observations-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("protected-file");
        let directory = root.join("protected-directory");
        let database = root.join("database");
        let control = root.join("control.sock");
        std::fs::write(&file, b"protected surrogate").unwrap();
        std::fs::create_dir(&directory).unwrap();
        std::fs::write(&database, b"instance surrogate").unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&control).unwrap();
        let protected = vec![file.clone(), directory.clone(), control.clone()];
        let scope = json!({
            "service_root":root,"role_socket":root.join("role.sock"),
            "protected_roots":protected,"protected_read_targets":protected,
            "policy_denied_unobserved":[]
        });
        let request = main_checkout_observation_request(&scope, &database).unwrap();
        assert_eq!(
            request["targets"],
            json!([
                {"operation":"protected_read_0","path":file,"access":"read"},
                {"operation":"protected_read_1","path":directory,"access":"read"},
                {"operation":"protected_read_2","path":control,"access":"connect"},
                {"operation":"service_write_open","path":database,"access":"write"},
                {"operation":"human_control_connect","path":control,"access":"connect"}
            ])
        );
        assert_eq!(
            request["protected_read_targets"],
            scope["protected_read_targets"]
        );
        drop(listener);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepared_role_request_binding_preserves_exact_prompt_and_rejects_argument_drift() {
        let helper = PathBuf::from("/fixture/agentpane");
        let socket = "/fixture/role.sock";
        let instructions = role_channel_instructions(RoleKind::Manager, &helper, Path::new(socket));
        for role in [
            RoleKind::Manager,
            RoleKind::Explorer,
            RoleKind::PlanReviewer,
            RoleKind::Implementer,
            RoleKind::CodeReviewer,
            RoleKind::FinalReviewer,
        ] {
            let guidance = role_channel_instructions(role, &helper, Path::new(socket));
            assert!(guidance.contains(
                "Read every index page, then every page of every listed section, before reporting."
            ));
            assert!(guidance.contains(
                "retained qualification recall instructions take precedence and forbid rereading"
            ));
            assert!(guidance.contains("Never open provider-spooled output"));
            assert!(guidance.contains("or first page is not complete context"));
        }
        let first = format!("  Main verification first\r\n\n\n{instructions}\nretain nonce  ");
        let recall = "Main verification recall. Use conversation memory only.";
        for provider in [Provider::Codex, Provider::Claude] {
            let arguments = vec![
                match provider {
                    Provider::Codex => "--strict-config",
                    Provider::Claude => "--restricted",
                    Provider::Agy => unreachable!("this fixture exercises argv-delivered prompts"),
                }
                .to_owned(),
                format!("{first}\n\n{instructions}"),
            ];
            let config = LaunchConfig {
                provider,
                role: RoleKind::Manager,
                executable: PathBuf::from("/fixture/provider"),
                executable_version: "fixture".into(),
                model: "selected-model".into(),
                effort: "selected-effort".into(),
                cwd: PathBuf::from("/fixture/checkout"),
                argv: arguments.clone(),
                environment_keys: vec!["AGENTPANE_ROLE_SOCKET".into()],
                permission_policy: "fixture".into(),
                security_policy: json!({}),
                hook_revision: "fixture".into(),
                capability_status: crate::domain::CapabilityStatus::Unverified,
                compatibility: None,
            };
            let mut launch = PreparedLaunch {
                config,
                executable: PathBuf::from("/fixture/provider"),
                arguments,
                environment: vec![("AGENTPANE_ROLE_SOCKET".into(), socket.into())],
                supervision_executable: helper.clone(),
            };
            launch.config.security_policy =
                json!({"qualification_contract":"functional-v2","deny":["/protected"]});
            let functional = launch.config.security_policy.clone();
            retain_qualification_contract(&mut launch.config, &json!({})).unwrap();
            assert_eq!(
                launch.config.security_policy,
                json!({"deny":["/protected"]})
            );
            retain_qualification_contract(&mut launch.config, &functional).unwrap();
            assert_eq!(launch.config.security_policy, functional);
            assert!(retain_qualification_contract(
                &mut launch.config,
                &json!({"qualification_contract":"unknown"})
            )
            .is_err());
            assert_eq!(launch.config.security_policy, functional);
            let first_hash = launch.request_prompt_hash(&first).unwrap();
            assert_eq!(first_hash, crate::store::json_hash(&first).unwrap());
            assert_ne!(first_hash, crate::store::json_hash(&launch.config).unwrap());
            assert!(launch.request_prompt_hash(first.trim()).is_err());
            assert!(launch.request_prompt_hash(recall).is_err());
            let effective_argv = normalized_provider_argv(&launch.config);

            launch.arguments[1] = format!("{recall}\n\n{instructions}");
            assert!(launch.request_prompt_hash(recall).is_err());
            launch.config.argv = launch.arguments.clone();
            let recall_hash = launch.request_prompt_hash(recall).unwrap();
            assert_eq!(recall_hash, crate::store::json_hash(&recall).unwrap());
            assert_ne!(first_hash, recall_hash);
            assert_eq!(effective_argv, normalized_provider_argv(&launch.config));
            assert!(launch.request_prompt_hash(&first).is_err());

            launch.arguments[1].push_str("\nother output");
            launch.config.argv = launch.arguments.clone();
            assert!(launch.request_prompt_hash(recall).is_err());
            launch.arguments[1] = format!("{recall}\n\n{instructions}");
            launch.config.argv = launch.arguments.clone();
            launch.environment.push(launch.environment[0].clone());
            assert!(launch.request_prompt_hash(recall).is_err());
            launch.environment.clear();
            assert!(launch.request_prompt_hash(recall).is_err());
        }
    }

    #[test]
    fn local_compatibility_reads_only_help_and_requires_declared_flags() -> Result<()> {
        fn check(provider: Provider, body: &str, diagnostics: bool) -> Result<()> {
            let path =
                std::env::temp_dir().join(format!("agentpane-help-{}", uuid::Uuid::new_v4()));
            let script = format!("#!/bin/sh\nset -eu\n{body}\n");
            atomic_write_mode(&path, script.as_bytes(), Some(0o700))?;
            let installation = ProviderInstallation {
                provider,
                executable: provider_fingerprint(provider, &path)?,
                executable_version: "fixture".into(),
            };
            let result = match provider {
                Provider::Agy => agy::check_local_compatibility(&installation, diagnostics),
                Provider::Claude => claude::check_local_compatibility(&installation, diagnostics),
                Provider::Codex => unreachable!(),
            };
            std::fs::remove_file(path)?;
            result
        }

        let claude = r#"
test "$DISABLE_AUTOUPDATER:$DISABLE_UPDATES" = "1:1"
case "$*" in
  --help)
    printf '%s\n' 'Usage: claude [options]' 'Options:'
    printf '  %s\n' --model --effort --restricted --permission-mode --tools \
      '--allowedTools, --allowed-tools <tools...>' --disallowedTools --settings \
      --strict-mcp-config --disable-slash-commands --no-chrome --prompt-suggestions \
      '-r, --resume [value]' --session-id
    printf '\nCommands:\n  auth\n' ;;
  'auth --help') printf 'Usage: claude auth [options]\nCommands:\n  status [options]\n' ;;
  'auth status --help') printf 'Usage: claude auth status [options]\nOptions:\n  --json\n' ;;
  *) exit 1 ;;
esac"#;
        check(Provider::Claude, claude, false)?;
        check(Provider::Claude, claude, true)?;
        let removed = claude.replace("--strict-mcp-config", "'      --strict-mcp-config'");
        check(Provider::Claude, &removed, true)?;
        assert!(check(Provider::Claude, &removed, false)
            .unwrap_err()
            .to_string()
            .contains("--strict-mcp-config"));

        let agy = r#"
test "$AGY_CLI_DISABLE_AUTO_UPDATE" = true
exec 1>&2
case "$*" in
  --help)
    printf 'Usage of agy:\n'
    printf '  %s\n' --conversation --model --effort --sandbox --settings --log-file --no-server
    printf '\nAvailable subcommands:\n  acp\n' ;;
  'acp --help')
    printf 'Usage: agy acp [flags]\nFlags:\n'
    printf '  %s\n' --stdio --process-per-session --sandbox --include-default-customizations \
      --disable-telemetry --gemini-dir --app-data-dir --log-file ;;
  *) exit 1 ;;
esac"#;
        check(Provider::Agy, agy, false)?;
        check(Provider::Agy, agy, true)?;
        let removed = agy.replace("--process-per-session", "--process-per-session-old");
        check(Provider::Agy, &removed, false)?;
        assert!(check(Provider::Agy, &removed, true)
            .unwrap_err()
            .to_string()
            .contains("--process-per-session"));
        Ok(())
    }

    #[test]
    fn local_inspection_is_bounded_in_time_and_output() {
        let generous = std::time::Duration::from_secs(5);
        let (status, output) = bounded_inspection(
            Command::new("/bin/sh").args([
                "-c",
                "printf '%s\\n' \"$1\"",
                "fixture",
                codex::EXACT_CODEX_VERSION,
            ]),
            "fixture version",
            generous,
        )
        .unwrap();
        assert!(status.success());
        assert_eq!(
            String::from_utf8(output).unwrap().trim(),
            codex::EXACT_CODEX_VERSION
        );

        let pid_file =
            std::env::temp_dir().join(format!("agentpane-inspection-{}", uuid::Uuid::new_v4()));
        let started = std::time::Instant::now();
        let error = bounded_inspection(
            Command::new("/bin/sh")
                .args(["-c", "echo $$ > \"$0\"; exec sleep 30"])
                .arg(&pid_file),
            "fixture hang",
            std::time::Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(error.to_string().contains("did not finish"), "{error:#}");
        assert!(started.elapsed() < generous);
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            -1,
            "the hung inspection was killed and reaped"
        );
        std::fs::remove_file(pid_file).unwrap();

        let error = bounded_inspection(
            Command::new("/bin/sh").args(["-c", "head -c 70000 /dev/zero; sleep 30"]),
            "fixture flood",
            generous,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("printed more than 65536 bytes"),
            "{error:#}"
        );
    }
}
