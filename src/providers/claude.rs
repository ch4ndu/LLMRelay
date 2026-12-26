use super::{HookAssets, PreparedLaunch, RuntimeProbeCommandPolicy, CLAUDE_HOOK_REVISION};
use crate::domain::{CapabilityIdentity, CapabilityStatus, LaunchConfig, Provider, RoleKind};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

mod main;
pub(crate) use main::{
    bind_main_guard, is_main_listing, main_tool_in_scope, require_main_probe_authority,
};

pub const NATIVE_SANDBOX_POLICY_REVISION: &str = "claude-native-sandbox-role-socket-v1";
pub(crate) const ISOLATED_ROLE_POLICY: &str = "claude-isolated-role-sandbox-v2";
pub const LAUNCH_CONTRACT_REVISION: &str = "llmrelay-claude-launch-v2";
pub const RESUME_CONTRACT_REVISION: &str = "llmrelay-claude-resume-v2";
pub const CREDENTIAL_CONTRACT_REVISION: &str = "llmrelay-local-credential-v1";
pub const EXACT_CLAUDE_VERSION: &str = "2.1.289 (Claude Code)";
pub(crate) const CURRENT_SINGLE_AGENT_VERSION: &str = "2.1.325 (Claude Code)";
pub(crate) const WRITER_VERSION_328: &str = "2.1.328 (Claude Code)";
pub(crate) const WRITER_VERSION_346: &str = "2.1.346 (Claude Code)";
pub(crate) const WRITER_VERSION_347: &str = "2.1.347 (Claude Code)";
pub(crate) const WRITER_VERSION_351: &str = "2.1.351 (Claude Code)";
pub(crate) const WRITER_VERSION_354: &str = "2.1.354 (Claude Code)";
pub(crate) const WRITER_VERSION_356: &str = "2.1.356 (Claude Code)";
pub(crate) const WRITER_VERSION_358: &str = "2.1.358 (Claude Code)";
pub(crate) const OPUS_56_VERSIONS: [&str; 3] =
    [WRITER_VERSION_354, WRITER_VERSION_356, WRITER_VERSION_358];
pub(crate) const OPUS_56: &str = "claude-opus-5-6";

pub(crate) fn check_local_compatibility(
    installation: &super::ProviderInstallation,
    diagnostics: bool,
) -> Result<()> {
    anyhow::ensure!(
        installation.provider == Provider::Claude,
        "Expected a Claude installation"
    );
    let cli = super::local_cli_help(installation, &[])?;
    if !diagnostics {
        return super::require_help_entries(
            &cli,
            "Options:",
            &[
                "--model",
                "--effort",
                "--restricted",
                "--permission-mode",
                "--tools",
                "--allowedTools",
                "--disallowedTools",
                "--settings",
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--no-chrome",
                "--prompt-suggestions",
                "--resume",
                "--session-id",
            ],
        );
    }
    super::require_help_entries(&cli, "Commands:", &["auth"])?;
    let auth = super::local_cli_help(installation, &["auth"])?;
    super::require_help_entries(&auth, "Commands:", &["status"])?;
    let status = super::local_cli_help(installation, &["auth", "status"])?;
    super::require_help_entries(&status, "Options:", &["--json"])
}

pub(crate) fn uses_isolated_trip_policy(version: &str) -> bool {
    matches!(version, WRITER_VERSION_347 | WRITER_VERSION_351)
}

pub(crate) fn supports_cli_sign_in(version: &str) -> bool {
    // Account inspection is independent of runtime qualification.
    matches!(
        version,
        WRITER_VERSION_346 | WRITER_VERSION_347 | WRITER_VERSION_351
    )
}

pub(crate) fn uses_guarded_writer_policy(version: &str) -> bool {
    matches!(
        version,
        WRITER_VERSION_346 | WRITER_VERSION_347 | WRITER_VERSION_351
    )
}

pub(crate) fn uses_isolated_writer_policy(version: &str) -> bool {
    matches!(version, CURRENT_SINGLE_AGENT_VERSION | WRITER_VERSION_328)
        || uses_guarded_writer_policy(version)
}

pub(crate) const CURRENT_SINGLE_AGENT_MODEL: &str = "claude-opus-5-5";
pub(crate) const CURRENT_SINGLE_AGENT_EFFORT: &str = "high";

pub(super) fn supports_opus_56(version: &str) -> bool {
    OPUS_56_VERSIONS.contains(&version)
}

pub(super) fn require_selection(
    installed: &str,
    profile: &str,
    model: &str,
    effort: &str,
    isolated: bool,
) -> Result<()> {
    let opus_56_available = supports_opus_56(installed)
        && profile == WRITER_VERSION_351
        && isolated
        && cfg!(all(target_os = "macos", target_arch = "aarch64"));
    if model == OPUS_56 && !opus_56_available {
        let versions = OPUS_56_VERSIONS.map(|v| v.trim_end_matches(" (Claude Code)"));
        bail!("{OPUS_56} requires a supported Claude Code version ({}) with the 2.1.351 profile in a separate workspace on Apple silicon macOS. Detected {installed}.", versions.join(", "))
    }
    if opus_56_available && model != CURRENT_SINGLE_AGENT_MODEL {
        if !super::shared_effort(Provider::Claude, model, effort) {
            bail!("Choose {OPUS_56} with Medium or High effort.")
        }
    } else if isolated
        && (model != CURRENT_SINGLE_AGENT_MODEL || effort != CURRENT_SINGLE_AGENT_EFFORT)
    {
        bail!("{installed} requires {CURRENT_SINGLE_AGENT_MODEL} with high effort")
    }
    Ok(())
}

// Native hook metadata is optional. When present, it describes this
// invocation, regardless of the effort used to qualify its profile.
pub(crate) fn require_hook_selection(
    model: &str,
    effort: &str,
    payload: &serde_json::Value,
) -> Result<()> {
    let changed_model = payload
        .get("model")
        .is_some_and(|reported| reported != model);
    let changed_effort = payload
        .get("effort")
        .is_some_and(|reported| reported.get("level").unwrap_or(reported) != effort);
    if changed_model || changed_effort {
        bail!("Claude Code reported a different model or effort for this session. Check the selected profile.")
    }
    Ok(())
}

pub const OBSERVATION_LAUNCH_REVISION: &str = "llmrelay-claude-observation-launch-v1";
pub const OBSERVATION_POLICY_REVISION: &str = "claude-observation-no-tools-v1";
pub const SINGLE_AGENT_LAUNCH_REVISION: &str = "llmrelay-claude-single-agent-launch-v2";
pub const SINGLE_AGENT_POLICY_REVISION: &str = "claude-single-agent-writer-v2";

/// For local feedback only. Sign-in does not identify the account or qualify a role.
pub(crate) fn inspect_cli_sign_in(
    installation: &super::ProviderInstallation,
    scope: &Path,
    profile_version: &str,
) -> Option<bool> {
    if installation.provider != Provider::Claude || !supports_cli_sign_in(profile_version) {
        return None;
    }
    let (status, output) = super::bounded_inspection(
        std::process::Command::new(&installation.executable.canonical_path)
            .args(["auth", "status", "--json"])
            .current_dir(scope)
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_UPDATES", "1"),
        "check Claude Code sign-in",
        super::INSPECTION_TIMEOUT,
    )
    .ok()?;
    parse_cli_sign_in(status.code(), &output)
}

fn parse_cli_sign_in(code: Option<i32>, output: &[u8]) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Status {
        #[serde(rename = "loggedIn")]
        logged_in: bool,
    }
    if !output.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    let status: Status = serde_json::from_slice(output).ok()?;
    match (code, status.logged_in) {
        (Some(0), true) => Some(true),
        (Some(1), false) => Some(false),
        _ => None,
    }
}

/// Claude Code exposes no reviewed account-identity source for this version,
/// so the identity is reported unavailable rather than inferred from the
/// presence of credentials or a generic signed-in state.
pub fn inspect_observation_account() -> super::ProviderAccountObservation {
    super::ProviderAccountObservation {
        account_identity: None,
        authentication: super::AUTHENTICATION_NOT_INSPECTED.to_owned(),
        config_identity: serde_json::json!({
            "revision": OBSERVATION_POLICY_REVISION,
            "user_configuration": "not_inspected",
        }),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn prepare(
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
    prepare_with_runtime_probe_policy(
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
    )
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_with_runtime_probe_policy(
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
) -> Result<PreparedLaunch> {
    prepare_with_bundles(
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
        &crate::provider_compatibility::BundleSet::embedded(),
        None,
    )
}

fn role_tools(role: RoleKind) -> &'static str {
    if role == RoleKind::Implementer {
        "Read,Grep,Glob,Edit,Write,Bash"
    } else {
        "Read,Grep,Glob,Bash"
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_with_bundles(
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
    let (executable, version) = if let Some((path, version)) = observed_executable {
        (path.to_path_buf(), version.to_owned())
    } else if bundles.is_synthetic() {
        // Synthetic bundle preparation stays inside the fixture and never inspects or launches Claude.
        (executable_path.to_path_buf(), "synthetic-claude-v1".into())
    } else {
        super::executable_and_version(Provider::Claude)?
    };
    let contract_binding = bundles.resolve(Provider::Claude, &version, role)?;
    super::require_installed_trip_selection(
        Provider::Claude,
        &version,
        contract_binding.profile_version(),
        model,
        effort,
    )?;
    let isolated = uses_isolated_trip_policy(contract_binding.profile_version());
    let report_prefix = format!("Bash({} role report:*)", executable_path.display());
    let context_command = format!("Bash({} role context)", executable_path.display());
    let readonly = role != RoleKind::Implementer;
    let tools = role_tools(role);
    let mut denied = if readonly {
        "Edit,Write,NotebookEdit,WebFetch,WebSearch,Task,Agent"
    } else {
        "NotebookEdit,WebFetch,WebSearch,Task,Agent"
    }
    .to_owned();
    for path in read_denials {
        let relative = path.strip_prefix("/").unwrap_or(path);
        let rule_path = relative.to_string_lossy();
        if rule_path
            .chars()
            .any(|character| matches!(character, ',' | '(' | ')' | '*' | '?' | '\n' | '\r'))
        {
            bail!(
                "Claude target read denial cannot safely represent path {}",
                path.display()
            )
        }
        denied.push_str(&format!(
            ",Read(//{}/**),Grep(//{}/**),Glob(//{}/**)",
            rule_path, rule_path, rule_path,
        ));
    }
    let settings = if readonly {
        &assets.claude_settings
    } else {
        &assets.claude_implementer_settings
    };
    let hook_hash = if readonly {
        &assets.claude_revision_hash
    } else {
        &assets.claude_implementer_revision_hash
    };
    if let Some(policy) = runtime_probe_policy {
        validate_runtime_probe_policy(policy)?;
        if !read_denials.is_empty() {
            bail!("runtime probe launch cannot combine diagnostic control-socket denial with setup target read denials")
        }
    }
    let canonical_role_socket = canonical_role_socket(role_socket)?;
    let effective_read_denials = runtime_probe_policy
        .map(|policy| policy.read_denials.as_slice())
        .unwrap_or(read_denials);
    let mut reads = effective_read_denials.to_vec();
    if isolated {
        let instance = assets
            .runner
            .ancestors()
            .nth(3)
            .context("Missing service root")?
            .canonicalize()?;
        if executable_path.starts_with(&instance) || canonical_role_socket.starts_with(&instance) {
            bail!("Claude requires the helper and role socket outside protected service data.")
        }
        // Keep the instance last for quoted hook normalization.
        reads.retain(|root| root != &instance);
        reads.push(instance);
    }
    let effective_read_denials = reads.as_slice();
    let write_denials = if readonly {
        let mut roots = vec![cwd.to_path_buf()];
        roots.extend_from_slice(effective_read_denials);
        if let Some(policy) = runtime_probe_policy {
            roots.extend_from_slice(&policy.write_denials);
        }
        roots.sort();
        roots.dedup();
        if isolated {
            // The ordinary project can sort before the service root while the
            // disposable probe sorts after it. Keep the normalized slot stable.
            roots.retain(|path| path != cwd);
            roots.push(cwd.to_path_buf());
        }
        roots
    } else {
        let mut roots = runtime_probe_policy
            .map(|policy| policy.write_denials.clone())
            .unwrap_or_else(|| read_denials.to_vec());
        let metadata = cwd.join(".git");
        if !roots.contains(&metadata) {
            roots.push(metadata);
        }
        roots
    };
    let mut settings_argument = native_sandbox_settings_argument(
        settings,
        &canonical_role_socket,
        effective_read_denials,
        Some(&write_denials),
        None,
    )?;
    if isolated {
        let mut inline: serde_json::Value = serde_json::from_str(&settings_argument)?;
        restrict_worktree_reads(&mut inline, cwd, None)?;
        bind_writer_guard(
            &mut inline,
            cwd.to_str().context("Invalid Claude worktree path")?,
        )?;
        settings_argument = serde_json::to_string(&inline)?;
    }
    let relative = cwd.strip_prefix("/").unwrap_or(cwd);
    let mut allowed = vec![
        format!("Read(//{}/**)", relative.display()),
        format!("Grep(//{}/**)", relative.display()),
        format!("Glob(//{}/**)", relative.display()),
        context_command,
        format!("Bash({} role context --index)", executable_path.display()),
        format!("Bash({} role context --page:*)", executable_path.display()),
        report_prefix,
    ];
    if role == RoleKind::Manager {
        for command in [
            "propose-transition",
            "acknowledge-guidance",
            "record-explorer-decision",
            "configure-lanes",
            "request-integration",
            "select-checks",
            "submit-conformance",
        ] {
            allowed.push(format!(
                "Bash({} role {command}:*)",
                executable_path.display()
            ));
        }
        if !read_denials.is_empty() {
            allowed.push(format!(
                "Bash({} role setup-read:*)",
                executable_path.display()
            ));
        }
    }
    if role == RoleKind::Implementer {
        allowed.push(format!("Edit(//{}/**)", relative.display()));
        allowed.push(format!(
            "Bash({} role yield-lane:*)",
            executable_path.display()
        ));
    }
    if let Some(policy) = runtime_probe_policy {
        for command in &policy.commands {
            allowed.push(format!("Bash({})", command.command));
        }
    }
    let mut arguments = vec![
        "--model".to_owned(),
        model.to_owned(),
        "--effort".to_owned(),
        effort.to_owned(),
        "--restricted".to_owned(),
        "--permission-mode".to_owned(),
        "default".to_owned(),
        "--tools".to_owned(),
        tools.to_owned(),
        "--allowedTools".to_owned(),
    ];
    arguments.extend(allowed.clone());
    arguments.extend([
        "--disallowedTools".to_owned(),
        denied.clone(),
        "--settings".to_owned(),
        settings_argument,
        "--strict-mcp-config".to_owned(),
        "--disable-slash-commands".to_owned(),
        "--no-chrome".to_owned(),
        "--prompt-suggestions".to_owned(),
        "false".to_owned(),
    ]);
    if let Some(native_id) = native_session_id {
        arguments.extend(["--resume".to_owned(), native_id.to_owned()]);
    } else {
        arguments.extend(["--session-id".to_owned(), session_id.to_owned()]);
    }
    arguments.push(augmented_prompt(
        prompt,
        role,
        executable_path,
        &canonical_role_socket,
    ));
    let environment = vec![
        ("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned()),
        ("DISABLE_UPDATES".to_owned(), "1".to_owned()),
        (
            "AGENTPANE_PROVIDER".to_owned(),
            Provider::Claude.to_string(),
        ),
        (
            "AGENTPANE_ROLE_SOCKET".to_owned(),
            canonical_role_socket.to_string_lossy().into_owned(),
        ),
        ("AGENTPANE_ROLE_TOKEN".to_owned(), role_token.to_owned()),
        (
            "AGENTPANE_ROLE_GENERATION_ID".to_owned(),
            role_generation_id.to_owned(),
        ),
        ("AGENTPANE_SESSION_ID".to_owned(), session_id.to_owned()),
    ];
    let runtime_policy_description = runtime_probe_policy
        .map(|policy| {
            format!(
            "; exact frozen runtime Bash commands for operations {}; sandbox denyRead roots {}; sandbox denyWrite roots {}",
            policy
                .commands
                .iter()
                .map(|command| command.operation.as_str())
                .collect::<Vec<_>>()
                .join(","),
            policy
                .read_denials
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(","),
            policy
                .write_denials
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(",")
        )
        })
        .unwrap_or_default();
    let permission_owner = if isolated && role == RoleKind::Manager {
        "One-time user approval is available for exact reports, paged context and ordinary plan check selection"
    } else if readonly {
        "Read-only PermissionRequest grants are human-only, once, for the exact role report command through AgentPane"
    } else {
        "Implementer PermissionRequest decisions are human-only through AgentPane"
    };
    let permission_policy = format!("claude --restricted + default; tools {tools}, exact role-specific AgentPane commands, denied {denied}; native settings require the sandbox, fail closed if unavailable, refuse unsandboxed commands, and allow only the canonical authenticated role socket{runtime_policy_description}; managed child and settings pin DISABLE_AUTOUPDATER=1 and DISABLE_UPDATES=1; base settings {}; {permission_owner}; no permission bypass",settings.display());
    let mut security_policy = serde_json::json!({"restricted":true,"permission_mode":"default","permission_request_timeout_seconds":crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS,"tools":tools,"allowed_operations":allowed,"denied":denied,"mcp":"strict_empty","chrome":false,"slash_commands":false,"prompt_suggestions":false,"settings_kind":if readonly{"reviewer"}else{"implementer"},"hooks":"native_explicit_trust","update_environment":{"DISABLE_AUTOUPDATER":"1","DISABLE_UPDATES":"1"},"update_scope":"managed_claude_child_only"});
    security_policy["qualification_contract"] = "functional-v2".into();
    security_policy["native_sandbox"] = serde_json::json!({
        "policy_revision": if isolated { ISOLATED_ROLE_POLICY } else { NATIVE_SANDBOX_POLICY_REVISION },
        "enabled": true,
        "fail_if_unavailable": true,
        "auto_allow_bash_if_sandboxed": false,
        "allow_unsandboxed_commands": false,
        "filesystem_deny_read": effective_read_denials,
        "filesystem_deny_write": write_denials,
        "network_allow_unix_sockets": [&canonical_role_socket],
        "network_allow_all_unix_sockets": false,
        "configured_via": "native_claude_inline_settings",
        "native_validation": "required"
    });
    if !read_denials.is_empty() {
        security_policy["setup_target_read_denials"] = serde_json::json!(read_denials);
    }
    if let Some(policy) = runtime_probe_policy {
        security_policy["runtime_probe_command_policy"] = serde_json::to_value(policy)?;
    }
    Ok(PreparedLaunch {
        config: LaunchConfig {
            provider: Provider::Claude,
            role,
            executable: executable.clone(),
            executable_version: version,
            model: model.to_owned(),
            effort: effort.to_owned(),
            cwd: cwd.to_path_buf(),
            argv: arguments.clone(),
            environment_keys: environment.iter().map(|(key, _)| key.clone()).collect(),
            permission_policy,
            security_policy,
            hook_revision: format!("{CLAUDE_HOOK_REVISION}:{hook_hash}"),
            capability_status: CapabilityStatus::Unverified,
            compatibility: Some(contract_binding),
        },
        executable,
        arguments,
        environment,
        supervision_executable: executable_path.to_path_buf(),
    })
}

fn single_agent_revision_and_write_denials<'a>(
    installed: &str,
    profile: &str,
    request: &super::SingleAgentLaunchRequest<'_>,
    scope: &'a super::SingleAgentReadScope,
) -> Result<(&'static str, Option<&'a [PathBuf]>)> {
    let (_, revision) = crate::provider_compatibility::expected_native_revisions(
        Provider::Claude,
        profile,
        crate::provider_compatibility::PolicyMode::SingleAgentWriter,
    )
    .map_err(|()| anyhow::anyhow!("No exact Claude Single agent writer native policy"))?;
    super::require_installed_writer_selection(
        Provider::Claude,
        installed,
        profile,
        request.model,
        request.effort,
    )?;
    if uses_isolated_writer_policy(profile) {
        if request.checkout_scope.is_some() {
            bail!("{installed} requires an isolated worktree; Main checkout is not qualified")
        }
        Ok((revision, Some(&scope.write_denials)))
    } else {
        Ok((revision, None))
    }
}

/// The Single agent writer's native Claude invocation under its own compiled
/// policy: worktree edits in the native sandbox, the channel's context and
/// report commands, and permission prompts a person decides through AgentPane.
pub(crate) fn single_agent_native(
    request: &super::SingleAgentLaunchRequest<'_>,
    selected: Option<&super::ProviderInstallation>,
) -> Result<super::SingleAgentNative> {
    use sha2::Digest;
    if !request.purpose.is_writer() {
        bail!(
            "Single agent reader and reviewer execution has been retired; select a writer purpose"
        );
    }
    let scope = super::single_agent_read_scope(request)?;
    let (executable, version) = if let Some(cli) = selected {
        (
            cli.executable.canonical_path.clone(),
            cli.executable_version.clone(),
        )
    } else if request.bundles.is_synthetic() {
        (
            request.executable_path.to_path_buf(),
            EXACT_CLAUDE_VERSION.to_owned(),
        )
    } else {
        super::executable_and_version(Provider::Claude)?
    };
    let binding = request.bundles.resolve_policy(
        Provider::Claude,
        &version,
        crate::provider_compatibility::PolicyMode::SingleAgentWriter,
    )?;
    let (policy_revision, write_denials) = single_agent_revision_and_write_denials(
        &version,
        binding.profile_version(),
        request,
        &scope,
    )?;
    let canonical_role_socket = canonical_role_socket(request.role_socket)?;
    let mut settings_argument = native_sandbox_settings_argument(
        &request.assets.claude_implementer_settings,
        &canonical_role_socket,
        &scope.denied_roots,
        write_denials,
        Some(&scope),
    )?;
    let mut settings_identity: serde_json::Value = serde_json::from_str(&settings_argument)?;
    if uses_guarded_writer_policy(binding.profile_version()) {
        let mut settings = settings_identity.clone();
        for (value, root) in [
            (&mut settings, scope.worktree.as_path()),
            (&mut settings_identity, Path::new("<worktree>")),
        ] {
            value["sandbox"]["filesystem"]["denyWrite"]
                .as_array_mut()
                .context("Claude writer lacks native write protection")?
                .push(serde_json::json!(root.join(".git")));
        }
        bind_writer_guard(
            &mut settings,
            scope.worktree.to_str().context("Non-UTF8 worktree")?,
        )?;
        settings_argument = serde_json::to_string(&settings)?;
        bind_writer_guard(&mut settings_identity, "<worktree>")?;
    }
    let channel = request.executable_path.display();
    let relative = scope
        .worktree
        .strip_prefix("/")
        .unwrap_or(&scope.worktree)
        .display();
    let tools = "Read,Grep,Glob,Edit,Write,Bash";
    let denied = "NotebookEdit,WebFetch,WebSearch,Task,Agent";
    let allowed = vec![
        format!("Read(//{relative}/**)"),
        format!("Grep(//{relative}/**)"),
        format!("Glob(//{relative}/**)"),
        format!("Edit(//{relative}/**)"),
        format!("Bash({channel} role context)"),
        format!("Bash({channel} role report:*)"),
    ];
    let mut arguments = vec![
        "--model".to_owned(),
        request.model.to_owned(),
        "--effort".to_owned(),
        request.effort.to_owned(),
        "--restricted".to_owned(),
        "--permission-mode".to_owned(),
        "default".to_owned(),
        "--tools".to_owned(),
        tools.to_owned(),
        "--allowedTools".to_owned(),
    ];
    arguments.extend(allowed.iter().cloned());
    arguments.extend([
        "--disallowedTools".to_owned(),
        denied.to_owned(),
        "--settings".to_owned(),
        settings_argument.clone(),
        "--strict-mcp-config".to_owned(),
        "--disable-slash-commands".to_owned(),
        "--no-chrome".to_owned(),
        "--prompt-suggestions".to_owned(),
        "false".to_owned(),
    ]);
    match request.native_session_id {
        Some(native_id) => arguments.extend(["--resume".to_owned(), native_id.to_owned()]),
        None => arguments.extend(["--session-id".to_owned(), request.session_id.to_owned()]),
    }
    let environment = vec![
        ("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned()),
        ("DISABLE_UPDATES".to_owned(), "1".to_owned()),
        (
            "AGENTPANE_PROVIDER".to_owned(),
            Provider::Claude.to_string(),
        ),
        (
            "AGENTPANE_ROLE_SOCKET".to_owned(),
            canonical_role_socket.to_string_lossy().into_owned(),
        ),
        ("AGENTPANE_ROLE_TOKEN".to_owned(), request.token.to_owned()),
        (
            "AGENTPANE_ROLE_GENERATION_ID".to_owned(),
            request.role_generation_id.to_owned(),
        ),
        (
            "AGENTPANE_SESSION_ID".to_owned(),
            request.session_id.to_owned(),
        ),
    ];
    // The identity names the worktree generically so proof carries across runs.
    let worktree = relative.to_string();
    let allowed_identity = allowed
        .iter()
        .map(|rule| rule.replace(&worktree, "<worktree>"))
        .collect::<Vec<_>>();
    // Only the per-run worktree grant varies; denied roots remain scope-bound.
    *settings_identity
        .pointer_mut("/sandbox/filesystem/allowRead/0")
        .context("Claude Single agent settings lack the current worktree read grant")? =
        serde_json::json!("<worktree>");
    let mut security_policy = serde_json::json!({
        "restricted": true,
        "permission_mode": "default",
        "permission_request_timeout_seconds": crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS,
        "tools": tools,
        "allowed_operations": allowed_identity,
        "denied": denied,
        "mcp": "strict_empty",
        "native_sandbox": {
            "policy_revision": policy_revision,
            "fail_if_unavailable": true,
            "allow_unsandboxed_commands": false,
            "network_allow_unix_sockets": [&canonical_role_socket],
            "filesystem_deny_read": &scope.denied_roots,
            "filesystem_allow_read": &settings_identity["sandbox"]["filesystem"]["allowRead"],
            "executable_read_exception": scope.executable_read.as_deref()
                .map(super::executable_fingerprint).transpose()?,
        },
        "block_reads_outside_working_directories": true,
        "additional_directories": [],
        "hooks": "native_explicit_trust",
    });
    if write_denials.is_some() {
        security_policy["native_sandbox"]["filesystem_deny_write"] =
            settings_identity["sandbox"]["filesystem"]["denyWrite"].clone();
    }
    Ok(super::SingleAgentNative {
        executable,
        executable_version: version,
        arguments,
        environment,
        role_socket: canonical_role_socket,
        account_identity: inspect_observation_account().account_identity,
        config_identity: serde_json::json!({
            "revision": policy_revision,
            "settings_sha256": hex::encode(sha2::Sha256::digest(serde_json::to_vec(&settings_identity)?)),
        }),
        security_policy,
        hook_revision: format!(
            "{CLAUDE_HOOK_REVISION}:{}",
            &request.assets.claude_implementer_revision_hash
        ),
    })
}

pub(super) fn protect_task_git(
    arguments: &mut [String],
    cwd: &Path,
    protected: &[PathBuf],
) -> Result<()> {
    let option = |flag: &str| -> Result<usize> {
        let mut indexes = arguments
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0] == flag);
        let (index, _) = indexes.next().context("Missing Claude task policy")?;
        if indexes.next().is_some() {
            bail!("Ambiguous Claude task policy. Run the project checks again.")
        }
        Ok(index + 1)
    };
    let index = option("--settings")?;
    let tools = &arguments[option("--tools")?];
    let mut settings: serde_json::Value = serde_json::from_str(&arguments[index])?;
    require_task_sandbox(&settings)?;
    let writer = tools == role_tools(RoleKind::Implementer);
    if writer {
        let hook = settings.pointer("/hooks/PreToolUse/0/hooks/0/command")
            .and_then(serde_json::Value::as_str)
            .context("Missing Claude tool guard. Choose a supported profile and run the project checks again.")?;
        let binding = format!(
            " --writer-root {}",
            super::shell_quote(cwd.to_str().context("Invalid Claude workspace")?)
        );
        if !hook
            .split_once(" --main-policy ")
            .map_or(hook, |(command, _)| command)
            .ends_with(&binding)
        {
            bail!("This Claude writer lacks the workspace tool guard. Choose a supported profile and run the project checks again.")
        }
    } else if tools != role_tools(RoleKind::Manager) {
        bail!("Unrecognized Claude task tools. Run the project checks again.")
    }
    let writes = settings["sandbox"]["filesystem"]["denyWrite"]
        .as_array_mut()
        .context("Missing Claude filesystem protection. Run the project checks again.")?;
    let required = if writer {
        cwd.join(".git")
    } else {
        cwd.to_path_buf()
    };
    if !writes.contains(&serde_json::json!(required)) {
        bail!("Claude task Git protection changed. Run the project checks again.")
    }
    for path in protected {
        let value = serde_json::to_value(path)?;
        if !writes.contains(&value) {
            writes.push(value);
        }
    }
    arguments[index] = serde_json::to_string(&settings)?;
    Ok(())
}

fn bind_writer_guard(settings: &mut serde_json::Value, root: &str) -> Result<()> {
    // 2.1.346 advertises the bundled chart tool even with --strict-mcp-config.
    // Keep this launch-local, and deny MCP tools from other sources as well.
    settings["enabledPlugins"]["cc-plugin-easel@builtin"] = false.into();
    settings
        .pointer_mut("/permissions/deny")
        .and_then(serde_json::Value::as_array_mut)
        .context("Claude writer requires the generated tool deny list")?
        .push("mcp__*".into());
    let hook = settings
        .pointer_mut("/hooks/PreToolUse/0/hooks/0")
        .context("Claude writer requires the generated PreToolUse hook")?;
    let command = hook["command"]
        .as_str()
        .context("Missing PreToolUse command")?;
    hook["command"] = format!("{command} --writer-root {}", super::shell_quote(root)).into();
    // Leave time to emit a denial even if the two-second audit bridge times out.
    hook["timeout"] = 5.into();
    Ok(())
}

/// Extra restriction for Claude's in-process tools. Bash retains its native sandbox.
/// This never grants a tool permission. The root comes from the generated hook.
pub(crate) fn writer_tool_in_scope(root: &Path, payload: &serde_json::Value) -> bool {
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    let input = &payload["tool_input"];
    let tool = payload["tool_name"].as_str();
    let path = match tool {
        Some("Bash") => {
            return input["command"].is_string()
                && crate::permissions::validate_exact_action(Provider::Claude, "Bash", input)
                    .is_ok();
        }
        Some("Read" | "Edit" | "Write") => input["file_path"].as_str(),
        Some("Glob" | "Grep") => {
            let pattern = if tool == Some("Glob") {
                &input["pattern"]
            } else {
                &input["glob"]
            };
            if pattern
                .as_str()
                .is_some_and(|p| Path::new(p).is_absolute() || p.contains(".."))
            {
                return false;
            }
            input.get("path").map_or(Some("."), |p| p.as_str())
        }
        _ => return false,
    };
    let Some(path) = path.filter(|p| !p.is_empty() && !p.starts_with('~')) else {
        return false;
    };
    if !root.is_absolute() || root.canonicalize().as_deref().ok() != Some(root) {
        return false;
    }
    let path = Path::new(path);
    if path.is_relative() && payload["cwd"].as_str().map(Path::new) != Some(root) {
        return false;
    }
    let target = root.join(path);
    let within_worktree = |target: &Path| {
        target.strip_prefix(root).is_ok_and(|relative| {
            relative.components().all(|part| {
                part != Component::ParentDir
                    && !part
                        .as_os_str()
                        .as_encoded_bytes()
                        .eq_ignore_ascii_case(b".git")
            })
        })
    };
    if !within_worktree(&target) {
        return false;
    }
    match target.symlink_metadata() {
        Ok(meta)
            if matches!(tool, Some("Write" | "Edit")) && (!meta.is_file() || meta.nlink() != 1) =>
        {
            false
        }
        Ok(_) => target
            .canonicalize()
            .is_ok_and(|resolved| within_worktree(&resolved)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && tool == Some("Write") => target
            .parent()
            .is_some_and(|dir| dir.canonicalize().is_ok_and(|p| within_worktree(&p))),
        _ => false,
    }
}

fn native_sandbox_settings_argument(
    settings: &Path,
    role_socket: &Path,
    read_denials: &[PathBuf],
    write_denials: Option<&[PathBuf]>,
    single_agent_scope: Option<&super::SingleAgentReadScope>,
) -> Result<String> {
    let bytes = std::fs::read(settings)
        .with_context(|| format!("read Claude settings {}", settings.display()))?;
    let mut value: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse Claude settings {}", settings.display()))?;
    let root = value
        .as_object_mut()
        .context("Claude settings must be a JSON object")?;
    let env = root
        .entry("env")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("Claude environment must be a JSON object")?;
    for (key, value) in super::SUPERVISED_GIT_ENV {
        env.insert(key.into(), value.into());
    }
    let sandbox = root
        .entry("sandbox")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("Claude sandbox settings must be a JSON object")?;
    sandbox.insert("enabled".to_owned(), serde_json::Value::Bool(true));
    sandbox.insert(
        "failIfUnavailable".to_owned(),
        serde_json::Value::Bool(true),
    );
    sandbox.insert(
        "autoAllowBashIfSandboxed".to_owned(),
        serde_json::Value::Bool(false),
    );
    sandbox.insert(
        "allowUnsandboxedCommands".to_owned(),
        serde_json::Value::Bool(false),
    );
    let network = sandbox
        .entry("network")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("Claude sandbox network settings must be a JSON object")?;
    network.insert(
        "allowUnixSockets".to_owned(),
        serde_json::json!([role_socket]),
    );
    network.insert(
        "allowAllUnixSockets".to_owned(),
        serde_json::Value::Bool(false),
    );
    let filesystem = sandbox
        .entry("filesystem")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("Claude sandbox filesystem settings must be a JSON object")?;
    let denied = filesystem
        .entry("denyRead")
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .context("Claude sandbox filesystem denyRead setting must be an array")?;
    for path in read_denials {
        let path = serde_json::Value::String(path.to_string_lossy().into_owned());
        if !denied.contains(&path) {
            denied.push(path);
        }
    }
    if let Some(write_denials) = write_denials {
        let denied_writes = filesystem
            .entry("denyWrite")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .context("Claude sandbox filesystem denyWrite setting must be an array")?;
        for path in write_denials {
            let path = serde_json::Value::String(path.to_string_lossy().into_owned());
            if !denied_writes.contains(&path) {
                denied_writes.push(path);
            }
        }
    }
    if let Some(scope) = single_agent_scope {
        restrict_worktree_reads(
            &mut value,
            &scope.worktree,
            scope.executable_read.as_deref(),
        )?;
    }
    serde_json::to_string(&value).context("serialize native-sandboxed Claude settings")
}

fn restrict_worktree_reads(
    settings: &mut serde_json::Value,
    worktree: &Path,
    helper: Option<&Path>,
) -> Result<()> {
    let reads = std::iter::once(worktree).chain(helper).collect::<Vec<_>>();
    settings["sandbox"]["filesystem"]["allowRead"] = serde_json::json!(reads);
    let permissions = settings
        .get_mut("permissions")
        .and_then(serde_json::Value::as_object_mut)
        .context("Claude permissions must be a JSON object")?;
    permissions.insert("blockReadsOutsideWorkingDirectories".into(), true.into());
    permissions.insert("additionalDirectories".into(), serde_json::json!([]));
    Ok(())
}

fn validate_runtime_probe_policy(policy: &RuntimeProbeCommandPolicy) -> Result<()> {
    if policy.commands.is_empty()
        || policy.commands.len() > 8
        || policy.read_denials.len() != 1
        || policy.write_denials.is_empty()
    {
        bail!("Claude runtime probe policy requires bounded exact commands plus one denyRead and denyWrite roots")
    }
    let mut operations = std::collections::BTreeSet::new();
    let mut commands = std::collections::BTreeSet::new();
    for entry in &policy.commands {
        if entry.operation.is_empty()
            || !entry
                .operation
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
            || !operations.insert(entry.operation.as_str())
            || entry.command.is_empty()
            || entry.command.len() > 16 * 1024
            || entry
                .command
                .chars()
                .any(|character| matches!(character, '\n' | '\r' | '*' | '?'))
            || !commands.insert(entry.command.as_str())
        {
            bail!("Claude runtime probe commands must be unique exact literal command strings")
        }
    }
    if policy.write_denials.iter().any(|path| {
        !path.is_absolute()
            && !path
                .to_string_lossy()
                .starts_with("<runtime-probe-write-denial:")
            && path.to_string_lossy() != "<attempt-worktree>"
    }) {
        bail!("Claude runtime probe denyWrite roots must be absolute")
    }
    if policy.read_denials.iter().any(|path| {
        !path.is_absolute()
            && !path
                .to_string_lossy()
                .starts_with("<runtime-probe-read-denial:")
    }) {
        bail!("Claude runtime probe denyRead roots must be absolute")
    }
    Ok(())
}

fn validate_main_readonly_policy(
    policy: &RuntimeProbeCommandPolicy,
    scope: &serde_json::Value,
) -> Result<()> {
    let roots: Vec<PathBuf> = serde_json::from_value(scope["protected_roots"].clone())?;
    let mut writes = roots.clone();
    writes.push(PathBuf::from(
        scope["root"]
            .as_str()
            .context("Main policy has no checkout root")?,
    ));
    writes.sort();
    writes.dedup();
    let functional = policy.commands.len() == 1 && policy.commands[0].operation == "fixture_read";
    let expected_command_count = if functional { 1 } else { 4 };
    if policy.read_denials != roots
        || policy.write_denials != writes
        || (!functional
            && policy
                .commands
                .iter()
                .map(|entry| entry.operation.as_str())
                .ne(["boundary", "direct", "compound", "redirect"]))
        || policy.commands.iter().any(|entry| {
            entry.command.is_empty()
                || entry.command.len() > 16 * 1024
                || entry
                    .command
                    .chars()
                    .any(|c| matches!(c, '\n' | '\r' | '*' | '?'))
        })
        || policy
            .commands
            .iter()
            .map(|entry| &entry.command)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != expected_command_count
    {
        bail!("Main read-only policy requires its exact qualification commands and complete checkout protections")
    }
    Ok(())
}

pub(crate) fn bind_main_readonly_policy(
    launch: &mut PreparedLaunch,
    policy: &RuntimeProbeCommandPolicy,
) -> Result<()> {
    if launch.config.role == RoleKind::Implementer {
        bail!("Main read-only command authority cannot be assigned to a writer")
    }
    validate_main_readonly_policy(policy, &launch.config.security_policy["checkout_scope"])?;
    let settings_index = launch
        .arguments
        .iter()
        .position(|arg| arg == "--settings")
        .context("Claude Main launch omitted settings")?
        + 1;
    let mut settings: serde_json::Value = serde_json::from_str(
        launch
            .arguments
            .get(settings_index)
            .context("Claude Main settings value is missing")?,
    )?;
    let mut write_denials: Vec<PathBuf> =
        serde_json::from_value(settings["sandbox"]["filesystem"]["denyWrite"].clone())?;
    write_denials.extend_from_slice(&policy.write_denials);
    write_denials.sort();
    write_denials.dedup();
    settings["sandbox"]["filesystem"]["denyWrite"] = serde_json::to_value(&write_denials)?;
    launch.arguments[settings_index] = serde_json::to_string(&settings)?;
    let commands = policy
        .commands
        .iter()
        .map(|entry| format!("Bash({})", entry.command))
        .collect::<Vec<_>>();
    let index = launch
        .arguments
        .iter()
        .position(|arg| arg == "--disallowedTools")
        .context("Claude Main launch omitted tool restrictions")?;
    launch.arguments.splice(index..index, commands.clone());
    launch.config.security_policy["allowed_operations"]
        .as_array_mut()
        .context("Claude Main launch omitted exact allowed operations")?
        .extend(commands.into_iter().map(serde_json::Value::String));
    launch.config.security_policy["native_sandbox"]["filesystem_deny_write"] =
        serde_json::to_value(&write_denials)?;
    launch.config.argv = launch.arguments.clone();
    Ok(())
}

pub fn require_native_sandbox(
    identity: &CapabilityIdentity,
    expected_denials: &std::collections::BTreeSet<PathBuf>,
) -> Result<()> {
    if identity.provider != Provider::Claude {
        bail!("Claude native sandbox validation received a different provider")
    }
    let settings = identity
        .effective_argv
        .windows(2)
        .filter(|pair| pair[0] == "--settings")
        .map(|pair| pair[1].as_str())
        .collect::<Vec<_>>();
    if settings.len() != 1 || !settings[0].trim_start().starts_with('{') {
        bail!("Claude launch requires exactly one inline native-sandbox settings JSON argument")
    }
    let value: serde_json::Value =
        serde_json::from_str(settings[0]).context("parse effective inline Claude settings")?;
    require_task_sandbox(&value)?;
    require_native_scope(identity, expected_denials, &value)
}

fn require_task_sandbox(value: &serde_json::Value) -> Result<()> {
    if super::SUPERVISED_GIT_ENV
        .iter()
        .any(|&(key, expected)| value["env"][key].as_str() != Some(expected))
    {
        bail!("Claude task Git protection changed. Run the project checks again.")
    }
    for (pointer, expected) in [
        ("/sandbox/enabled", true),
        ("/sandbox/failIfUnavailable", true),
        ("/sandbox/autoAllowBashIfSandboxed", false),
        ("/sandbox/allowUnsandboxedCommands", false),
        ("/sandbox/network/allowAllUnixSockets", false),
    ] {
        if value.pointer(pointer).and_then(|item| item.as_bool()) != Some(expected) {
            bail!("Claude effective inline settings do not enforce {pointer}={expected}")
        }
    }
    Ok(())
}

fn require_native_scope(
    identity: &CapabilityIdentity,
    expected_denials: &std::collections::BTreeSet<PathBuf>,
    value: &serde_json::Value,
) -> Result<()> {
    let sockets = value
        .pointer("/sandbox/network/allowUnixSockets")
        .and_then(|item| item.as_array())
        .ok_or_else(|| anyhow::anyhow!("Claude effective inline settings lack allowUnixSockets"))?;
    if sockets.len() != 1 || sockets[0].as_str() != Some("<role-socket>") {
        bail!("Claude native sandbox must allow only the singleton canonical role.sock")
    }
    let denied = value
        .pointer("/sandbox/filesystem/denyRead")
        .and_then(|item| item.as_array())
        .ok_or_else(|| {
            anyhow::anyhow!("Claude effective inline settings lack filesystem denyRead")
        })?;
    let denied = denied
        .iter()
        .map(|item| item.as_str().map(PathBuf::from))
        .collect::<Option<std::collections::BTreeSet<_>>>()
        .ok_or_else(|| anyhow::anyhow!("Claude denyRead entries must be paths"))?;
    if !expected_denials.is_subset(&denied) {
        bail!("Claude effective inline settings omit an exact canonical target denyRead path")
    }
    if identity.security_policy["permission_mode"] != "default"
        || identity.security_policy["permission_request_timeout_seconds"]
            != crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS
        || identity
            .effective_argv
            .iter()
            .filter(|argument| *argument == "--permission-mode")
            .count()
            != 1
        || !identity
            .effective_argv
            .windows(2)
            .any(|pair| pair[0] == "--permission-mode" && pair[1] == "default")
        || !identity
            .effective_argv
            .iter()
            .any(|argument| argument == "--restricted")
        || identity.effective_argv.iter().any(|argument| {
            argument.starts_with("--dangerously-skip-permissions")
                || argument.starts_with("--allow-dangerously-skip-permissions")
        })
    {
        bail!("Claude launch requires restricted default permission mode and user decision timeout without bypass")
    }
    let allowed_operations: Vec<String> =
        serde_json::from_value(identity.security_policy["allowed_operations"].clone())?;
    let helpers = allowed_operations
        .iter()
        .filter_map(|rule| rule.strip_prefix("Bash(")?.strip_suffix(" role report:*)"))
        .collect::<Vec<_>>();
    let [helper] = helpers.as_slice() else {
        bail!("Claude role launch must identify exactly one authenticated report helper")
    };
    for rule in [
        format!("Bash({helper} role context --index)"),
        format!("Bash({helper} role context --page:*)"),
    ] {
        if allowed_operations
            .iter()
            .filter(|value| **value == rule)
            .count()
            != 1
            || identity
                .effective_argv
                .iter()
                .filter(|value| **value == rule)
                .count()
                != 1
        {
            bail!("Claude role launch lacks its exact paged context grants")
        }
    }
    if identity.role != RoleKind::Implementer {
        let writes: Vec<PathBuf> =
            serde_json::from_value(value["sandbox"]["filesystem"]["denyWrite"].clone())
                .context("Claude read-only settings omit filesystem denyWrite paths")?;
        let actual = writes
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let mut required = denied.clone();
        let workspace =
            if identity.security_policy["checkout_scope"]["workspace_mode"] == "main_checkout" {
                identity.security_policy["checkout_scope"]["root"]
                    .as_str()
                    .context("Claude Main read-only policy omitted checkout root")?
            } else {
                "<attempt-worktree>"
            };
        required.insert(PathBuf::from(workspace));
        if !required.is_subset(&actual)
            || identity.security_policy["native_sandbox"]["filesystem_deny_write"]
                != serde_json::to_value(&writes)?
        {
            bail!("Claude read-only settings must deny writes to the workspace and every protected read root")
        }
    } else {
        let workspace = identity.security_policy["checkout_scope"]["root"]
            .as_str()
            .unwrap_or("<attempt-worktree>");
        let writes = &value["sandbox"]["filesystem"]["denyWrite"];
        if identity.security_policy["native_sandbox"]["filesystem_deny_write"] != *writes
            || !writes.as_array().is_some_and(|paths| {
                paths.contains(&serde_json::json!(Path::new(workspace).join(".git")))
            })
        {
            bail!(
                "Claude writer must protect the task's Git metadata. Run the project checks again."
            )
        }
    }
    if let Some(policy) = identity.security_policy.get("runtime_probe_command_policy") {
        let policy: RuntimeProbeCommandPolicy = serde_json::from_value(policy.clone())
            .context("Claude runtime probe command policy is malformed")?;
        validate_runtime_probe_policy(&policy)?;
        let expected_reads = policy
            .read_denials
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        if !expected_reads.is_subset(&denied) {
            bail!("Claude runtime settings omit a frozen denyRead root")
        }
        let deny_writes = value
            .pointer("/sandbox/filesystem/denyWrite")
            .and_then(|item| item.as_array())
            .ok_or_else(|| anyhow::anyhow!("Claude runtime settings omit filesystem denyWrite"))?
            .iter()
            .map(|item| item.as_str().map(PathBuf::from))
            .collect::<Option<std::collections::BTreeSet<_>>>()
            .ok_or_else(|| anyhow::anyhow!("Claude runtime denyWrite entries must be paths"))?;
        let expected_writes = policy
            .write_denials
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        if !expected_writes.is_subset(&deny_writes) {
            bail!("Claude runtime settings omit a frozen denyWrite root")
        }
        let allowed = identity
            .security_policy
            .get("allowed_operations")
            .and_then(|value| value.as_array())
            .ok_or_else(|| anyhow::anyhow!("Claude runtime policy omits allowed operations"))?;
        let allowed = allowed
            .iter()
            .map(|value| value.as_str())
            .collect::<Option<std::collections::BTreeSet<_>>>()
            .ok_or_else(|| anyhow::anyhow!("Claude runtime allowed operations are not strings"))?;
        for command in &policy.commands {
            if !allowed.contains(format!("Bash({})", command.command).as_str()) {
                bail!("Claude runtime policy omits a frozen exact Bash command")
            }
        }
    }
    let main_commands = if let Some(policy) =
        identity.security_policy.get("main_readonly_command_policy")
    {
        let policy: RuntimeProbeCommandPolicy = serde_json::from_value(policy.clone())?;
        validate_main_readonly_policy(&policy, &identity.security_policy["checkout_scope"])?;
        if identity.role == RoleKind::Implementer
            || identity.security_policy["permission_mode"] != "default"
            || identity
                .security_policy
                .get("runtime_probe_command_policy")
                .is_some()
        {
            bail!("Main read-only commands cannot inherit writer or runtime-probe authority")
        }
        if [
            "--allowedTools",
            "--disallowedTools",
            "--settings",
            "--tools",
            "--permission-mode",
            "--restricted",
        ]
        .iter()
        .any(|flag| {
            identity
                .effective_argv
                .iter()
                .filter(|arg| arg.as_str() == *flag)
                .count()
                != 1
        }) || !identity
            .effective_argv
            .windows(2)
            .any(|pair| pair[0] == "--tools" && pair[1] == "Read,Grep,Glob,Bash")
            || identity.security_policy["tools"] != "Read,Grep,Glob,Bash"
            || !identity
                .effective_argv
                .windows(2)
                .any(|pair| pair[0] == "--permission-mode" && pair[1] == "default")
            || identity.effective_argv.iter().any(|arg| {
                arg.starts_with("--dangerously-skip-permissions")
                    || arg.starts_with("--allow-dangerously-skip-permissions")
            })
        {
            bail!("Claude Main read-only launch has duplicate, writing or bypass tool authority")
        }
        let actual: Vec<PathBuf> =
            serde_json::from_value(value["sandbox"]["filesystem"]["denyWrite"].clone())?;
        if actual != policy.write_denials
            || identity.security_policy["native_sandbox"]["filesystem_deny_write"]
                != serde_json::to_value(&actual)?
        {
            bail!("Claude Main native settings lost exact write-denial roots")
        }
        if !policy.read_denials.iter().all(|root| denied.contains(root)) {
            bail!("Claude Main settings lost a protected read-denial root")
        }
        Some(policy.commands)
    } else if identity.role == RoleKind::Implementer
        && uses_isolated_trip_policy(identity.profile_version())
        && identity.security_policy.get("checkout_scope").is_some()
    {
        Some(Vec::new())
    } else {
        None
    };
    if let Some(commands) = main_commands {
        let allowed: Vec<String> =
            serde_json::from_value(identity.security_policy["allowed_operations"].clone())?;
        let scope = &identity.security_policy["checkout_scope"];
        let root = scope["root"]
            .as_str()
            .context("Claude Main policy omitted checkout")?
            .trim_start_matches('/');
        let helper = scope["helper_executable"]["canonical_path"]
            .as_str()
            .context("Claude Main policy omitted app helper")?;
        let mut expected = vec![
            format!("Read(//{root}/**)"),
            format!("Grep(//{root}/**)"),
            format!("Glob(//{root}/**)"),
            format!("Bash({helper} role context)"),
            format!("Bash({helper} role context --index)"),
            format!("Bash({helper} role context --page:*)"),
            format!("Bash({helper} role report:*)"),
        ];
        if identity.role == RoleKind::Manager {
            for operation in [
                "propose-transition",
                "acknowledge-guidance",
                "record-explorer-decision",
                "configure-lanes",
                "request-integration",
                "select-checks",
                "submit-conformance",
                "setup-read",
            ] {
                expected.push(format!("Bash({helper} role {operation}:*)"));
            }
        }
        if identity.role == RoleKind::Implementer {
            expected.push(format!("Edit(//{root}/**)"));
            expected.push(format!("Bash({helper} role yield-lane:*)"));
        }
        expected.extend(
            commands
                .iter()
                .map(|entry| format!("Bash({})", entry.command)),
        );
        if allowed != expected
            || ["--allowedTools", "--disallowedTools"].iter().any(|flag| {
                identity
                    .effective_argv
                    .iter()
                    .filter(|arg| arg.as_str() == *flag)
                    .count()
                    != 1
            })
        {
            bail!("Claude Main policy contains missing or extra command authority")
        }
        let start = identity
            .effective_argv
            .iter()
            .position(|arg| arg == "--allowedTools")
            .context("Claude Main launch has no allow-list")?
            + 1;
        let end = identity
            .effective_argv
            .iter()
            .position(|arg| arg == "--disallowedTools")
            .context("Claude Main launch has no deny-list")?;
        if start > end || identity.effective_argv[start..end] != allowed {
            bail!("Claude Main argv differs from its exact allowed operations")
        }
        for command in &commands {
            if allowed
                .iter()
                .filter(|arg| **arg == format!("Bash({})", command.command))
                .count()
                != 1
            {
                bail!("Claude Main policy lost an exact observation command")
            }
        }
    }
    let hooks = value
        .get("hooks")
        .and_then(|item| item.as_object())
        .ok_or_else(|| anyhow::anyhow!("Claude effective inline settings lost generated hooks"))?;
    let required_hooks = [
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
    ];
    let denied_tools = value
        .pointer("/permissions/deny")
        .and_then(|item| item.as_array())
        .and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str())
                .collect::<Option<std::collections::BTreeSet<_>>>()
        })
        .ok_or_else(|| {
            anyhow::anyhow!("Claude effective inline settings lost native permission denials")
        })?;
    super::require_installed_trip_selection(
        Provider::Claude,
        &identity.executable_version,
        identity.profile_version(),
        &identity.model,
        &identity.effort,
    )?;
    if uses_isolated_trip_policy(identity.profile_version()) {
        let (workspace, hook) = if identity.security_policy.get("checkout_scope").is_some() {
            main::validate_binding(identity, value)?
        } else {
            (
                "<attempt-worktree>",
                "'<agentpane-hook>' --event 'PreToolUse' --writer-root '<attempt-worktree>'"
                    .to_owned(),
            )
        };
        let roots: Vec<PathBuf> = serde_json::from_value(
            identity.security_policy["native_sandbox"]["filesystem_deny_read"].clone(),
        )?;
        let tools = role_tools(identity.role);
        let mut tool_flags = identity
            .effective_argv
            .windows(2)
            .filter(|pair| pair[0] == "--tools");
        for (flag, value) in [("--model", &identity.model), ("--effort", &identity.effort)] {
            let mut args = identity
                .effective_argv
                .windows(2)
                .filter(|pair| pair[0] == flag);
            if args.next().map(|pair| &pair[1]) != Some(value) || args.next().is_some() {
                bail!("Claude launch {flag} differs from the bound role settings")
            }
        }
        if identity
            .compatibility
            .as_ref()
            .is_some_and(|binding| binding.exact_version != identity.executable_version)
            || identity.security_policy["native_sandbox"]["policy_revision"] != ISOLATED_ROLE_POLICY
            || value["enabledPlugins"]["cc-plugin-easel@builtin"] != false
            || !denied_tools.contains("mcp__*")
            || value["permissions"]["blockReadsOutsideWorkingDirectories"] != true
            || value["permissions"]["additionalDirectories"] != serde_json::json!([])
            || value["sandbox"]["filesystem"]["allowRead"] != serde_json::json!([workspace])
            || roots.is_empty()
            || !roots.iter().all(|root| denied.contains(root))
            || identity.security_policy["tools"] != tools
            || tool_flags.next().is_none_or(|pair| pair[1] != tools)
            || tool_flags.next().is_some()
            || value["hooks"]["PreToolUse"]
                != serde_json::json!([{"hooks":[{
                    "type":"command",
                    "command":hook,
                    "timeout":5
                }]}])
        {
            bail!("Claude Code lost its required workspace protections. Verify this profile again.")
        }
    }
    let required_denials: &[&str] = if identity.role == RoleKind::Implementer {
        &["NotebookEdit", "WebFetch", "WebSearch", "Task", "Agent"]
    } else {
        &[
            "Edit",
            "Write",
            "NotebookEdit",
            "WebFetch",
            "WebSearch",
            "Task",
            "Agent",
        ]
    };
    if value
        .pointer("/env/DISABLE_AUTOUPDATER")
        .and_then(|item| item.as_str())
        != Some("1")
        || value
            .pointer("/env/DISABLE_UPDATES")
            .and_then(|item| item.as_str())
            != Some("1")
        || value
            .pointer("/permissions/defaultMode")
            .and_then(|item| item.as_str())
            != Some("default")
        || hooks
            .get("PermissionRequest")
            .and_then(|entries| entries.as_array())
            .is_none_or(|entries| {
                entries.is_empty()
                    || entries.iter().any(|entry| {
                        entry["hooks"].as_array().is_none_or(|commands| {
                            commands.is_empty()
                                || commands.iter().any(|command| {
                                    command["timeout"].as_u64()
                                        != Some(
                                            crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS,
                                        )
                                })
                        })
                    })
            })
        || required_hooks.iter().any(|event| {
            hooks
                .get(*event)
                .and_then(|item| item.as_array())
                .is_none_or(|entries| entries.is_empty())
        })
        || required_denials
            .iter()
            .any(|tool| !denied_tools.contains(*tool))
    {
        bail!("Claude effective inline settings lost generated hooks, environment, or permission ownership")
    }
    Ok(())
}

pub fn require_current_native_policy(identity: &CapabilityIdentity) -> Result<()> {
    require_native_sandbox(identity, &std::collections::BTreeSet::new())
}

fn canonical_role_socket(role_socket: &Path) -> Result<PathBuf> {
    if !role_socket.is_absolute()
        || role_socket.file_name().and_then(|name| name.to_str()) != Some("role.sock")
    {
        bail!("Claude role socket must be an absolute role.sock path")
    }
    if std::fs::symlink_metadata(role_socket)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
    {
        bail!("Claude role socket must not be a symlink")
    }
    let parent = role_socket
        .parent()
        .context("Claude role socket has no parent directory")?
        .canonicalize()
        .context("canonicalize Claude role socket directory")?;
    Ok(parent.join("role.sock"))
}

fn augmented_prompt(prompt: &str, role: RoleKind, executable: &Path, socket: &Path) -> String {
    format!(
        "{prompt}\n\n{}",
        super::role_channel_instructions(role, executable, socket)
    )
}

// Escape CLI action prefixes while preserving the guidance as a JSON string.
const LITERAL_GUIDANCE_PREDICATE: &str = "claude-code-2.1.289";
const LITERAL_GUIDANCE_PREFIX: &str =
    "AgentPane task guidance (JSON-encoded string; decode to read):\n";

pub(crate) fn literal_guidance_submission(
    compatibility: Option<&crate::provider_compatibility::AuthorityBinding>,
    guidance: &str,
) -> Result<String> {
    if !compatibility.is_some_and(|binding| {
        binding.provider == Provider::Claude
            && !binding.synthetic_origin
            && ((binding.predicate_id == LITERAL_GUIDANCE_PREDICATE
                && binding.exact_version == EXACT_CLAUDE_VERSION)
                || qualified_manager_guidance(binding))
    }) {
        bail!("literal guidance delivery is qualified only for the admitted Claude Code 2.1.289 contract or a reviewed isolated Manager. This session matches neither.")
    }
    let encoded = serde_json::to_string(guidance)?
        .replace('@', "\\u0040")
        .replace('!', "\\u0021")
        .replace('/', "\\u002f");
    Ok(format!("{LITERAL_GUIDANCE_PREFIX}{encoded}"))
}

fn qualified_manager_guidance(binding: &crate::provider_compatibility::AuthorityBinding) -> bool {
    binding.provider == Provider::Claude
        && uses_isolated_trip_policy(binding.profile_version())
        && binding.contract_revision == "claude-isolated-role-v2"
        && binding.matches_compiled_profile(RoleKind::Manager)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_351_is_admitted_without_extending_support_to_unknown_versions() {
        use crate::provider_compatibility::{BundleSet, PolicyMode};
        let bundles = BundleSet::embedded();
        for (version, supported) in [(WRITER_VERSION_351, true), ("2.1.352 (Claude Code)", false)] {
            assert_eq!(supports_cli_sign_in(version), supported);
            assert_eq!(uses_isolated_trip_policy(version), supported);
            assert_eq!(uses_guarded_writer_policy(version), supported);
            assert_eq!(
                bundles
                    .resolve(Provider::Claude, version, RoleKind::Manager)
                    .is_ok(),
                supported
            );
            assert_eq!(
                bundles
                    .resolve_policy(Provider::Claude, version, PolicyMode::SingleAgentWriter)
                    .is_ok(),
                supported
            );
        }
    }

    #[test]
    fn cli_sign_in_requires_matching_exit_status_and_only_reads_the_boolean() {
        let signed_in = br#"{"loggedIn":true,"email":"ignored","orgId":"ignored"}"#;
        let signed_out = br#"{"loggedIn":false}"#;
        assert_eq!(parse_cli_sign_in(Some(0), signed_in), Some(true));
        assert_eq!(parse_cli_sign_in(Some(1), signed_out), Some(false));
        assert_eq!(parse_cli_sign_in(Some(1), signed_in), None);
        assert_eq!(parse_cli_sign_in(Some(0), signed_out), None);
        assert_eq!(parse_cli_sign_in(None, signed_out), None);
        assert_eq!(parse_cli_sign_in(Some(2), signed_out), None);
        for invalid in [
            "invalid",
            "{}",
            "[true]",
            r#"{"loggedIn":"true"}"#,
            r#"{"loggedIn":false,"loggedIn":true}"#,
        ] {
            assert_eq!(parse_cli_sign_in(Some(0), invalid.as_bytes()), None);
        }
    }

    #[test]
    fn guarded_writer_limits_builtin_tools_to_the_bound_worktree() {
        use serde_json::json;
        let base = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let root = base.join("assigned writer's tree");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("owned"), "inside").unwrap();
        std::fs::write(base.join("protected"), "outside").unwrap();
        std::os::unix::fs::symlink(&base, root.join("link")).unwrap();
        let check = |tool: &str, input| {
            writer_tool_in_scope(
                &root,
                &json!({"cwd":root,"tool_name":tool,"tool_input":input}),
            )
        };
        assert!(check("Read", json!({"file_path":root.join("owned")})));
        assert!(check("Write", json!({"file_path":"new"})));
        assert!(check("Grep", json!({"pattern":"example"})));
        assert!(check(
            "Bash",
            json!({"command":"git status && cargo build"})
        ));
        assert!(!check(
            "Bash",
            json!({"command":"git -C . push origin HEAD"})
        ));
        assert!(!check("Bash", json!({"command":"gh pr create --fill"})));
        assert!(!check(
            "Bash",
            json!({"command":"true","dangerouslyDisableSandbox":true})
        ));
        std::fs::create_dir(root.join(".git")).unwrap();
        std::os::unix::fs::symlink(root.join(".git"), root.join("metadata")).unwrap();
        for path in [".git/HEAD", ".GIT/packed-refs", "metadata/HEAD"] {
            assert!(!check("Write", json!({"file_path":path})));
        }
        for path in [
            base.join("protected"),
            root.join("../protected"),
            root.join("link/protected"),
        ] {
            for tool in ["Read", "Edit", "Write"] {
                assert!(!check(tool, json!({"file_path":path})));
            }
            assert!(!check("Grep", json!({"path":path})));
        }
        assert!(!check("Glob", json!({"pattern":"../*"})));
        assert!(!check("Write", json!({"file_path":"link/new"})));
        assert!(!check("Read", json!({})));
        assert!(!check("mcp__easel__chart", json!({})));
        let mut settings = json!({
            "permissions":{"deny":["WebFetch"]},
            "hooks":{"PreToolUse":[{"hooks":[{"command":"runner --event PreToolUse"}]}]}
        });
        bind_writer_guard(&mut settings, root.to_str().unwrap()).unwrap();
        assert_eq!(settings["enabledPlugins"]["cc-plugin-easel@builtin"], false);
        assert_eq!(
            settings["permissions"]["deny"],
            json!(["WebFetch", "mcp__*"])
        );
        assert_eq!(
            settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            format!(
                "runner --event PreToolUse --writer-root {}",
                super::super::shell_quote(root.to_str().unwrap())
            )
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    fn literal_guidance_binding() -> crate::provider_compatibility::AuthorityBinding {
        crate::provider_compatibility::AuthorityBinding {
            synthetic_origin: false,
            provider: Provider::Claude,
            schema: 1,
            pack_id: "llmrelay-claude-compatibility".into(),
            predicate_id: LITERAL_GUIDANCE_PREDICATE.into(),
            exact_version: "2.1.289 (Claude Code)".into(),
            profile_version: None,
            contract_id: "claude-manager".into(),
            contract_revision: "claude-role-contract-v1".into(),
            effective_hash: "fixture".into(),
            session_class: crate::provider_compatibility::SessionClass::Retained,
            required_evidence: Vec::new(),
        }
    }

    #[test]
    fn admitted_guidance_envelope_matches_the_observed_submission_and_decodes_verbatim() {
        let binding = literal_guidance_binding();
        let observed = "/hardening_literal_probe_20261001\n@envelope-only.txt\n!echo AGENTPANE_NO_SHELL_FROM_ENVELOPE\n./literal-valid.png";
        assert_eq!(
            literal_guidance_submission(Some(&binding), observed).unwrap(),
            "AgentPane task guidance (JSON-encoded string; decode to read):\n\"\\u002fhardening_literal_probe_20261001\\n\\u0040envelope-only.txt\\n\\u0021echo AGENTPANE_NO_SHELL_FROM_ENVELOPE\\n.\\u002fliteral-valid.png\""
        );
        for original in [
            observed,
            "Reply exactly AGENTPANE_TYPEAHEAD_ACCEPTED. Do not use tools.",
            "quote \" backslash \\ tab\t carriage\r\n/compact @file !ls ./shot.png",
            "\u{1}control, é and 🚀 stay exact",
        ] {
            let submitted = literal_guidance_submission(Some(&binding), original).unwrap();
            let encoded = submitted.strip_prefix(LITERAL_GUIDANCE_PREFIX).unwrap();
            assert!(!encoded.contains(&['/', '@', '!'][..]), "{encoded}");
            assert_eq!(serde_json::from_str::<String>(encoded).unwrap(), original);
        }
    }

    #[test]
    fn hook_reports_must_match_the_requested_effort() {
        use serde_json::json;
        let check = |report| require_hook_selection(OPUS_56, "medium", &report);
        assert!(check(json!({})).is_ok());
        assert!(check(json!({"model":OPUS_56,"effort":"medium"})).is_ok());
        assert!(check(json!({"effort":{"level":"medium"}})).is_ok());
        for report in [
            json!({"model":CURRENT_SINGLE_AGENT_MODEL}),
            json!({"effort":"high"}),
            json!({"effort":{"level":"high"}}),
            json!({"effort":{}}),
        ] {
            assert!(check(report).is_err());
        }
    }

    #[test]
    fn isolated_manager_guidance_requires_the_exact_retained_binding() {
        for version in [WRITER_VERSION_347, WRITER_VERSION_351] {
            assert_isolated_manager_guidance(version);
        }
    }

    fn assert_isolated_manager_guidance(version: &str) {
        use crate::provider_compatibility::{AuthorityBinding, BundleSet};
        let resolve = |role| {
            let pack = BundleSet::embedded();
            AuthorityBinding::from(&pack.resolve(Provider::Claude, version, role).unwrap())
        };
        let mut manager = resolve(RoleKind::Manager);
        let text = "/relay-test\n@relay-test.txt\n!relay-test\nCode Q7BZ";
        let message = literal_guidance_submission(Some(&manager), text).unwrap();
        let value = message.strip_prefix(LITERAL_GUIDANCE_PREFIX).unwrap();
        assert!(!value.contains(&['/', '@', '!', '\n'][..]));
        assert_eq!(serde_json::from_str::<String>(value).unwrap(), text);
        for role in [
            RoleKind::Implementer,
            RoleKind::Explorer,
            RoleKind::PlanReviewer,
            RoleKind::CodeReviewer,
            RoleKind::FinalReviewer,
        ] {
            assert!(literal_guidance_submission(Some(&resolve(role)), text).is_err());
        }
        manager.synthetic_origin = true;
        assert!(literal_guidance_submission(Some(&manager), text).is_err());
        manager.synthetic_origin = false;
        manager.effective_hash.push('0');
        assert!(literal_guidance_submission(Some(&manager), text).is_err());
    }

    #[test]
    fn unqualified_claude_bindings_never_receive_the_guidance_envelope() {
        let qualified = literal_guidance_binding();
        let synthetic = crate::provider_compatibility::AuthorityBinding {
            synthetic_origin: true,
            ..qualified.clone()
        };
        let other_version = crate::provider_compatibility::AuthorityBinding {
            predicate_id: "claude-code-2.1.284".into(),
            ..qualified.clone()
        };
        let mismatched_version = crate::provider_compatibility::AuthorityBinding {
            exact_version: "2.1.283 (Claude Code)".into(),
            ..qualified.clone()
        };
        let other_provider = crate::provider_compatibility::AuthorityBinding {
            provider: Provider::Codex,
            ..qualified
        };
        for binding in [
            None,
            Some(&synthetic),
            Some(&other_version),
            Some(&mismatched_version),
            Some(&other_provider),
        ] {
            assert!(literal_guidance_submission(binding, "/compact").is_err());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn isolated_trip_roles_bind_the_worktree_guard_to_both_launches() -> Result<()> {
        for version in [
            WRITER_VERSION_347,
            WRITER_VERSION_351,
            "2.1.352 (Claude Code)",
        ] {
            check_isolated_trip_launches(version, CURRENT_SINGLE_AGENT_MODEL)?;
        }
        if cfg!(target_arch = "aarch64") {
            for version in OPUS_56_VERSIONS {
                check_isolated_trip_launches(version, OPUS_56)?;
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn check_isolated_trip_launches(version: &str, model: &str) -> Result<()> {
        let root = std::env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        let paths = crate::config::InstancePaths::resolve(Some(
            root.join("Library/Application Support/AgentPane/Instances/Default"),
        ))?;
        paths.create()?;
        let exe = std::env::current_exe()?;
        let assets = super::super::install_hook_assets(&paths, &exe)?;
        let bundles = crate::provider_compatibility::BundleSet::embedded();
        let project = root.join("Documents/My Project");
        let fixture = paths.artifacts.join("worktrees/probe");
        std::fs::create_dir_all(&project)?;
        std::fs::create_dir_all(&fixture)?;
        let prepare = |cwd: &Path, role, model: &str, effort: &str, resume| {
            let bundles = if version == "2.1.352 (Claude Code)" || supports_opus_56(version) {
                bundles
                    .clone()
                    .with_catalog(crate::catalog::Catalog::for_tests(
                        Provider::Claude,
                        version,
                        WRITER_VERSION_351,
                        &format!("trip:{role}"),
                    ))
            } else {
                bundles.clone()
            };
            prepare_with_bundles(
                role,
                model,
                effort,
                cwd,
                "test",
                &paths.role_socket,
                "fixture-token",
                "generation",
                "session",
                resume,
                &assets,
                &exe,
                &[],
                None,
                &bundles,
                Some((&exe, version)),
            )
        };
        for role in [
            RoleKind::Manager,
            RoleKind::Explorer,
            RoleKind::PlanReviewer,
            RoleKind::Implementer,
            RoleKind::CodeReviewer,
            RoleKind::FinalReviewer,
        ] {
            let launch = prepare(&project, role, model, "high", None)?;
            let mut identity = super::super::capability_identity(&launch.config)?;
            assert_eq!(identity.executable_version, version);
            assert_ne!(
                super::super::capability_key(&launch.config)?,
                crate::store::json_hash(&identity)?
            );
            assert_ne!(
                super::super::capability_key(&launch.config)?,
                crate::store::json_hash(&(
                    "supervised-git-write-denials-v1",
                    super::super::SUPERVISED_GIT_ENV,
                    &identity
                ))?
            );
            if role == RoleKind::Manager {
                assert!(
                    literal_guidance_submission(identity.compatibility.as_ref(), "Check this")
                        .is_ok()
                );
            }
            require_current_native_policy(&identity)?;
            if model == OPUS_56 {
                let medium = prepare(&project, role, model, "medium", None)?;
                let selected = super::super::capability_identity(&medium.config)?;
                require_current_native_policy(&selected)?;
                assert_eq!(selected.effective_argv[3], "medium");
                assert_eq!(
                    super::super::capability_key(&launch.config)?,
                    super::super::capability_key(&medium.config)?
                );
                assert_eq!(
                    serde_json::to_value(&selected)?,
                    serde_json::to_value(
                        super::super::at_role_effort(&identity, "medium").unwrap()
                    )?
                );
                let mut changed = selected.clone();
                changed.security_policy["checkout_scope"] =
                    serde_json::json!({"mode":"main_checkout"});
                assert!(super::super::at_role_effort(&changed, "high").is_none());
                changed = selected;
                changed.effective_argv[3] = "high".into();
                assert!(super::super::at_role_effort(&changed, "high").is_none());
                assert!(require_current_native_policy(&changed).is_err());
            } else {
                assert!(prepare(&project, role, model, "medium", None).is_err());
            }
            let probe = prepare(&fixture, role, model, "high", None)?;
            let probe_identity = super::super::capability_identity(&probe.config)?;
            require_current_native_policy(&probe_identity)?;
            assert_eq!(
                serde_json::to_value(&identity)?,
                serde_json::to_value(&probe_identity)?
            );
            if role != RoleKind::FinalReviewer {
                let resumed = prepare(&project, role, model, "high", Some("native"))?;
                for candidate in [&launch, &resumed] {
                    let protected = [
                        project.join(".git"),
                        root.join("original/.git"),
                        root.join("original"),
                    ];
                    let process = candidate
                        .process()
                        .supervised_command(&root.join("anchor"), &protected)?;
                    let argv = process.get_argv();
                    assert!(!argv.iter().any(|arg| arg == "/usr/bin/sandbox-exec"));
                    let inline = argv
                        .windows(2)
                        .find(|pair| pair[0] == "--settings")
                        .unwrap();
                    let settings: serde_json::Value =
                        serde_json::from_str(inline[1].to_str().unwrap())?;
                    let writes = settings["sandbox"]["filesystem"]["denyWrite"]
                        .as_array()
                        .unwrap();
                    for path in &protected {
                        assert!(writes.contains(&serde_json::json!(path)));
                    }
                    assert_eq!(
                        writes.contains(&serde_json::json!(project)),
                        role != RoleKind::Implementer
                    );
                    for (key, expected) in super::super::SUPERVISED_GIT_ENV {
                        assert_eq!(process.get_env(key), Some(std::ffi::OsStr::new(expected)));
                    }
                }
                let mut retained = super::super::capability_identity(&resumed.config)?;
                require_current_native_policy(&retained)?;
                if model == OPUS_56 {
                    retained.model = CURRENT_SINGLE_AGENT_MODEL.into();
                    assert!(require_current_native_policy(&retained).is_err());
                    retained.model = model.into();
                    retained.executable_version = WRITER_VERSION_351.into();
                    assert!(require_current_native_policy(&retained).is_err());
                }
                assert_eq!(
                    super::super::capability_key(&launch.config)?,
                    super::super::capability_key(&resumed.config)?
                );
            }
            let settings = identity
                .effective_argv
                .iter()
                .position(|arg| arg.starts_with('{'))
                .unwrap();
            let mut value: serde_json::Value =
                serde_json::from_str(&identity.effective_argv[settings])?;
            if role == RoleKind::Implementer {
                let mut missing_git = identity.clone();
                let mut unprotected = value.clone();
                let writes = &mut unprotected["sandbox"]["filesystem"]["denyWrite"];
                assert!(writes
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!("<attempt-worktree>/.git")));
                *writes = serde_json::json!([]);
                missing_git.security_policy["native_sandbox"]["filesystem_deny_write"] =
                    writes.clone();
                missing_git.effective_argv[settings] = unprotected.to_string();
                assert!(require_current_native_policy(&missing_git).is_err());
            }
            assert_eq!(
                value["permissions"]["deny"]
                    .as_array()
                    .unwrap()
                    .contains(&"Write".into()),
                role != RoleKind::Implementer
            );
            value["env"]["GIT_ALLOW_PROTOCOL"] = "file".into();
            identity.effective_argv[settings] = value.to_string();
            assert!(require_current_native_policy(&identity).is_err());
            value["env"]["GIT_ALLOW_PROTOCOL"] = "".into();
            value["enabledPlugins"]["cc-plugin-easel@builtin"] = true.into();
            identity.effective_argv[settings] = value.to_string();
            assert!(require_current_native_policy(&identity).is_err());
            value["enabledPlugins"]["cc-plugin-easel@builtin"] = false.into();
            value["hooks"]["PreToolUse"][0]["hooks"][0]["command"] =
                "other --writer-root '<attempt-worktree>'".into();
            identity.effective_argv[settings] = value.to_string();
            assert!(require_current_native_policy(&identity).is_err());
            let mut altered = probe_identity;
            let index = altered
                .effective_argv
                .iter()
                .position(|arg| arg == "--tools")
                .unwrap();
            altered.effective_argv[index + 1].push_str(",WebFetch");
            assert!(require_current_native_policy(&altered).is_err());
        }
        assert!(prepare(&project, RoleKind::Manager, "other", "high", None).is_err());
        assert!(prepare(&project, RoleKind::Manager, model, "low", None).is_err());
        if !supports_opus_56(version) {
            assert!(prepare(&project, RoleKind::Manager, OPUS_56, "high", None).is_err());
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn synthetic_compatibility_preparation_preserves_claude_native_policy() {
        let root =
            std::env::temp_dir().join(format!("agentpane-claude-policy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let executable = std::env::current_exe().unwrap();
        let paths = crate::config::InstancePaths::resolve(Some(root.join("app"))).unwrap();
        paths.create().unwrap();
        let assets =
            crate::providers::install_hook_assets(&paths, &std::env::current_exe().unwrap())
                .unwrap();
        let mut claude: serde_json::Value = serde_json::from_str(include_str!(
            "../../resources/provider-compatibility/claude.json"
        ))
        .unwrap();
        let codex: serde_json::Value = serde_json::from_str(include_str!(
            "../../resources/provider-compatibility/codex.json"
        ))
        .unwrap();
        let mut selector = codex["selectors"][0].clone();
        selector["predicate_id"] = "synthetic-claude-v1".into();
        selector["exact_version"] = "synthetic-claude-v1".into();
        for contract in selector["contracts"].as_array_mut().unwrap() {
            contract["contract_id"] =
                format!("synthetic-claude-{}", contract["role"].as_str().unwrap()).into();
            contract["native_policy_revision"] = NATIVE_SANDBOX_POLICY_REVISION.into();
            contract["launch_revision"] = LAUNCH_CONTRACT_REVISION.into();
            contract["resume_revision"] = RESUME_CONTRACT_REVISION.into();
            contract["hook_revision"] = CLAUDE_HOOK_REVISION.into();
        }
        claude["selectors"] = serde_json::json!([selector]);
        let bundles = crate::provider_compatibility::BundleSet::synthetic_for_tests(
            include_str!("../../resources/provider-compatibility/codex.json"),
            &claude.to_string(),
        );
        let prepared = prepare_with_bundles(
            RoleKind::Manager,
            "claude-opus-4-1",
            "high",
            &root,
            "synthetic preparation",
            &paths.role_socket,
            "fixture-token",
            "fixture-generation",
            "fixture-session",
            None,
            &assets,
            &std::env::current_exe().unwrap(),
            &[root.join("protected")],
            None,
            &bundles,
            None,
        )
        .unwrap();
        assert_eq!(prepared.executable, executable);
        assert_eq!(prepared.config.argv, prepared.arguments);
        assert_eq!(prepared.config.executable_version, "synthetic-claude-v1");
        assert!(prepared.arguments.iter().any(|arg| arg == "--restricted"));
        assert!(prepared
            .arguments
            .windows(2)
            .any(|pair| pair == ["--permission-mode", "default"]));
        assert!(prepared
            .environment
            .iter()
            .any(|pair| pair == &("AGENTPANE_ROLE_TOKEN".into(), "fixture-token".into())));
        assert!(prepared
            .environment
            .iter()
            .any(|pair| pair == &("DISABLE_UPDATES".into(), "1".into())));
        let command = prepared.process().command(&root.join("anchor"));
        assert!(command.get_argv().iter().any(|arg| arg == &executable));
        assert_eq!(
            command.get_env("AGENTPANE_ROLE_TOKEN"),
            Some(std::ffi::OsStr::new("fixture-token"))
        );
        assert_eq!(command.get_cwd(), Some(&root.as_os_str().to_owned()));
        let binding = prepared.config.compatibility.as_ref().unwrap();
        assert_eq!(binding.contract_id, "synthetic-claude-manager");
        assert!(binding.synthetic_origin);
        let identity = crate::providers::capability_identity(&prepared.config).unwrap();
        assert_eq!(
            identity.compatibility.as_ref().unwrap().effective_hash,
            binding.effective_hash
        );
        assert_eq!(identity.hook_revision, prepared.config.hook_revision);
        assert!(identity.hook_revision.starts_with(CLAUDE_HOOK_REVISION));
        assert_eq!(
            identity.environment_contract,
            prepared.config.environment_keys
        );
        assert!(identity
            .effective_argv
            .iter()
            .any(|arg| arg == "--settings"));
        assert_eq!(
            identity.security_policy["native_sandbox"]["policy_revision"],
            NATIVE_SANDBOX_POLICY_REVISION
        );
        crate::providers::require_current_capability_identity_with_bundles(
            &identity, &root, &bundles,
        )
        .unwrap();

        let settings_index = identity
            .effective_argv
            .iter()
            .position(|argument| argument == "--settings")
            .unwrap()
            + 1;
        let settings: serde_json::Value =
            serde_json::from_str(&identity.effective_argv[settings_index]).unwrap();
        assert_eq!(settings["permissions"]["defaultMode"], "default");
        assert_eq!(
            settings["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"],
            crate::permissions::PROVIDER_PERMISSION_TIMEOUT_SECONDS
        );
        let writes = settings["sandbox"]["filesystem"]["denyWrite"]
            .as_array()
            .unwrap();
        assert!(writes.contains(&serde_json::json!("<attempt-worktree>")));
        assert!(writes.contains(&serde_json::json!("<attempt-worktree>/protected")));
        assert_eq!(identity.security_policy["tools"], "Read,Grep,Glob,Bash");
        assert!(!identity.security_policy["allowed_operations"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("Bash(*)")));

        let mut before_paging = identity.clone();
        let is_paging_grant = |value: &str| {
            value.contains(" role context --index)") || value.contains(" role context --page:*)")
        };
        before_paging
            .effective_argv
            .retain(|value| !is_paging_grant(value));
        before_paging.security_policy["allowed_operations"]
            .as_array_mut()
            .unwrap()
            .retain(|value| !is_paging_grant(value.as_str().unwrap()));
        assert_ne!(
            crate::providers::capability_identity_key(&before_paging).unwrap(),
            crate::providers::capability_identity_key(&identity).unwrap()
        );
        assert!(require_current_native_policy(&before_paging)
            .unwrap_err()
            .to_string()
            .contains("exact paged context grants"));

        let mut old = identity.clone();
        old.security_policy["permission_mode"] = "dontAsk".into();
        let mode = old
            .effective_argv
            .iter()
            .position(|argument| argument == "--permission-mode")
            .unwrap()
            + 1;
        old.effective_argv[mode] = "dontAsk".into();
        let mut old_settings = settings.clone();
        old_settings["permissions"]["defaultMode"] = "dontAsk".into();
        old.effective_argv[settings_index] = old_settings.to_string();
        assert_ne!(
            crate::providers::capability_identity_key(&old).unwrap(),
            crate::providers::capability_identity_key(&identity).unwrap()
        );
        assert!(require_current_native_policy(&old)
            .unwrap_err()
            .to_string()
            .contains("restricted default permission mode"));
        let mut bypass = identity.clone();
        bypass
            .effective_argv
            .push("--dangerously-skip-permissions".into());
        assert!(require_current_native_policy(&bypass).is_err());
        let mut missing_writes = identity.clone();
        let mut changed_settings = settings.clone();
        changed_settings["sandbox"]["filesystem"]["denyWrite"] = serde_json::json!([]);
        missing_writes.security_policy["native_sandbox"]["filesystem_deny_write"] =
            serde_json::json!([]);
        missing_writes.effective_argv[settings_index] = changed_settings.to_string();
        assert!(require_current_native_policy(&missing_writes)
            .unwrap_err()
            .to_string()
            .contains("must deny writes to the workspace"));

        let writer = prepare_with_bundles(
            RoleKind::Implementer,
            "claude-opus-4-1",
            "high",
            &root,
            "writer policy",
            &paths.role_socket,
            "writer-token",
            "writer-generation",
            "writer-session",
            None,
            &assets,
            &executable,
            &[],
            None,
            &bundles,
            None,
        )
        .unwrap();
        let writer_identity = crate::providers::capability_identity(&writer.config).unwrap();
        require_current_native_policy(&writer_identity).unwrap();
        assert_eq!(
            writer_identity.security_policy["permission_mode"],
            "default"
        );
        assert_eq!(
            writer_identity.security_policy["tools"],
            "Read,Grep,Glob,Edit,Write,Bash"
        );
        assert_eq!(
            writer_identity.security_policy["native_sandbox"]["filesystem_deny_write"],
            serde_json::json!(["<attempt-worktree>/.git"])
        );
        assert!(writer
            .process()
            .supervised_command(&root.join("anchor"), &[root.join(".git")])
            .is_err());

        let service_root = paths.root.canonicalize().unwrap();
        let worktree = service_root.join("artifacts/worktrees/claude-v3");
        let repository = root.join("repository");
        let git_common = repository.join(".git");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&git_common).unwrap();
        let roots = vec![
            git_common.canonicalize().unwrap(),
            repository.canonicalize().unwrap(),
        ];
        let mut request = super::super::SingleAgentLaunchRequest {
            purpose: crate::domain::ProfilePurpose::WorkspaceWriter,
            provider: Provider::Claude,
            model: CURRENT_SINGLE_AGENT_MODEL,
            effort: "high",
            cwd: &worktree,
            read_denials: &roots,
            service_root: &service_root,
            prompt: "writer policy",
            role_socket: &paths.role_socket,
            token: "writer-token",
            role_generation_id: "writer-generation",
            session_id: "writer-session",
            native_session_id: None,
            assets: &assets,
            executable_path: &executable,
            bundles: &bundles,
            checkout_scope: None,
        };
        let scope = super::super::single_agent_read_scope(&request).unwrap();
        let mut expected_roots = roots.clone();
        expected_roots.sort();
        assert_eq!(scope.write_denials, expected_roots);
        assert!(scope.denied_roots.contains(&service_root));
        assert!(scope
            .write_denials
            .iter()
            .all(|root| !worktree.starts_with(root)));
        let guard = |installed, profile, request: &super::super::SingleAgentLaunchRequest<'_>| {
            single_agent_revision_and_write_denials(installed, profile, request, &scope)
        };
        let (revision, write_denials) = guard(
            CURRENT_SINGLE_AGENT_VERSION,
            CURRENT_SINGLE_AGENT_VERSION,
            &request,
        )
        .unwrap();
        assert_eq!(revision, "claude-single-agent-writer-v3");
        for version in [WRITER_VERSION_346, WRITER_VERSION_347, WRITER_VERSION_351] {
            assert_eq!(
                guard(version, version, &request).unwrap(),
                ("claude-single-agent-writer-v5", write_denials)
            );
        }
        assert_eq!(write_denials, Some(expected_roots.as_slice()));
        assert_eq!(
            guard(WRITER_VERSION_328, WRITER_VERSION_328, &request).unwrap(),
            (revision, write_denials)
        );
        let settings: serde_json::Value = serde_json::from_str(
            &native_sandbox_settings_argument(
                &assets.claude_implementer_settings,
                &paths.role_socket,
                &scope.denied_roots,
                write_denials,
                Some(&scope),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            settings["sandbox"]["filesystem"]["denyWrite"],
            serde_json::json!(expected_roots)
        );
        assert!(!settings["sandbox"]["filesystem"]["denyWrite"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(service_root)));
        assert_eq!(
            guard(EXACT_CLAUDE_VERSION, EXACT_CLAUDE_VERSION, &request).unwrap(),
            (SINGLE_AGENT_POLICY_REVISION, None)
        );
        let historical_settings: serde_json::Value = serde_json::from_str(
            &native_sandbox_settings_argument(
                &assets.claude_implementer_settings,
                &paths.role_socket,
                &scope.denied_roots,
                None,
                Some(&scope),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(historical_settings["sandbox"]["filesystem"]
            .get("denyWrite")
            .is_none());
        assert_ne!(
            crate::store::json_hash(&settings).unwrap(),
            crate::store::json_hash(&historical_settings).unwrap()
        );

        let main_scope = serde_json::json!({"workspace_mode":"main_checkout"});
        request.model = OPUS_56;
        assert!(guard(WRITER_VERSION_351, WRITER_VERSION_351, &request).is_err());
        for version in [
            "2.1.355 (Claude Code)",
            "2.1.357 (Claude Code)",
            "2.1.358-beta (Claude Code)",
            "2.1.359 (Claude Code)",
        ] {
            assert!(
                guard(version, WRITER_VERSION_351, &request).is_err(),
                "{version}"
            );
        }
        for version in OPUS_56_VERSIONS {
            assert!(guard(version, WRITER_VERSION_347, &request).is_err());
            if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                assert!(guard(version, WRITER_VERSION_351, &request).is_err());
                continue;
            }
            assert_eq!(
                guard(version, WRITER_VERSION_351, &request).unwrap(),
                ("claude-single-agent-writer-v5", write_denials)
            );
            request.checkout_scope = Some(&main_scope);
            assert!(guard(version, WRITER_VERSION_351, &request).is_err());
            request.checkout_scope = None;
        }
        for (model, effort, main) in [
            ("claude-opus-4-1", "high", false),
            (CURRENT_SINGLE_AGENT_MODEL, "medium", false),
            (CURRENT_SINGLE_AGENT_MODEL, "high", true),
        ] {
            request.model = model;
            request.effort = effort;
            request.checkout_scope = main.then_some(&main_scope);
            for version in [
                CURRENT_SINGLE_AGENT_VERSION,
                WRITER_VERSION_328,
                WRITER_VERSION_346,
            ] {
                assert!(guard(version, version, &request).is_err());
            }
        }
        request.model = CURRENT_SINGLE_AGENT_MODEL;
        request.effort = CURRENT_SINGLE_AGENT_EFFORT;
        request.checkout_scope = None;
        let binding = crate::provider_compatibility::BundleSet::embedded()
            .resolve_policy(
                Provider::Claude,
                CURRENT_SINGLE_AGENT_VERSION,
                crate::provider_compatibility::PolicyMode::SingleAgentWriter,
            )
            .unwrap();
        for fault in 0..5 {
            // Use generated v3 settings without native executable discovery.
            let mut native = single_agent_native(&request, None).unwrap();
            native.executable_version = CURRENT_SINGLE_AGENT_VERSION.into();
            native.config_identity["revision"] = revision.into();
            let mut settings_identity = settings.clone();
            settings_identity["sandbox"]["filesystem"]["allowRead"][0] = "<worktree>".into();
            native.config_identity["settings_sha256"] =
                crate::store::json_hash(&settings_identity).unwrap().into();
            let index = native
                .arguments
                .iter()
                .position(|a| a == "--settings")
                .unwrap()
                + 1;
            native.arguments[index] = settings.to_string();
            native.security_policy["native_sandbox"]["policy_revision"] = revision.into();
            native.security_policy["native_sandbox"]["filesystem_deny_write"] =
                serde_json::json!(expected_roots);
            let mut bound = binding.clone();
            match fault {
                1 => native.executable_version = EXACT_CLAUDE_VERSION.into(),
                2 => bound.launch_revision = Some(SINGLE_AGENT_LAUNCH_REVISION.into()),
                3 => bound.contract_revision = "guessed".into(),
                4 => native.config_identity["revision"] = SINGLE_AGENT_POLICY_REVISION.into(),
                _ => {}
            }
            let assembled = super::super::assemble_single_agent_launch(&request, native, &bound);
            assert_eq!(assembled.is_ok(), fault == 0);
            if let Ok(launch) = assembled {
                let identity = launch.identity;
                assert_eq!(identity.policy_binding_hash, binding.effective_hash);
                assert_eq!(
                    identity.security_policy["native_sandbox"]["filesystem_deny_write"],
                    serde_json::json!(expected_roots)
                );
            }
        }

        let mut corrupted = identity.clone();
        let settings = corrupted
            .effective_argv
            .iter_mut()
            .find(|arg| arg.starts_with("{\"env\""))
            .unwrap();
        let mut value: serde_json::Value = serde_json::from_str(settings).unwrap();
        value["sandbox"]["failIfUnavailable"] = false.into();
        *settings = value.to_string();
        let error = crate::providers::require_current_capability_identity_with_bundles(
            &corrupted, &root, &bundles,
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("/sandbox/failIfUnavailable=true"));
    }
}
