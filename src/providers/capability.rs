use super::{
    agy_launch, at_role_effort, claude, codex, inspect_pinned_installation, provider_fingerprint,
    require_unchanged_artifact, shell_quote, supervised_key, ProviderInstallation,
    RuntimeProbeCommandPolicy, CODEX_TRIP_BRIDGE,
};
use crate::domain::{CapabilityIdentity, LaunchConfig, Provider, RoleKind};
use anyhow::{bail, Context, Result};
use std::path::Path;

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

pub(super) fn require_current_role_binding(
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

pub(super) fn normalized_provider_argv(config: &LaunchConfig) -> Vec<String> {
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

pub(super) fn normalize_path_ending(value: &mut String, suffix: &str, replacement: &str) {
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
