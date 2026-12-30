use super::ProviderLocalInspection;
use crate::domain::{Provider, ProviderTripRolePreviewDto, ProviderValidationSelection, RoleKind};
use crate::provider_compatibility::{BundleSet, TRIP_ROLES};
use crate::providers::{self, claude, codex, ProviderInstallation};
use std::collections::BTreeMap;

pub(super) struct InspectedRole {
    pub(super) role: RoleKind,
    profile: Result<String, String>,
    artifact_issue: Option<String>,
    local_issue: Option<String>,
}

pub(super) fn inspect(
    bundles: &BundleSet,
    inspection: &ProviderLocalInspection,
    diagnostics: &str,
) -> [InspectedRole; 6] {
    let mut packages = BTreeMap::new();
    TRIP_ROLES.map(|role| {
        let profile = inspection
            .installation
            .as_ref()
            .map_err(|_| "Check the CLI installation in AI tools, then try again.".to_owned())
            .and_then(|cli| {
                bundles
                    .resolve(inspection.provider, &cli.executable_version, role)
                    .map(|binding| binding.profile_version().to_owned())
                    .map_err(|error| {
                        inspection
                            .local_issue
                            .clone()
                            .unwrap_or_else(|| error.explanation().message.clone())
                    })
            });
        let mut result = InspectedRole {
            role,
            profile,
            artifact_issue: None,
            local_issue: None,
        };
        let (Ok(cli), Ok(profile)) = (&inspection.installation, &result.profile) else {
            return result;
        };
        let scope = format!("trip:{role}");
        result.artifact_issue = match providers::checked_profile(bundles, cli, &scope) {
            Ok(current) if &current == profile => None,
            Ok(_) => Some("Compatibility changed. Inspect the CLI again.".into()),
            Err(error) => Some(error.to_string()),
        };
        if bundles.is_synthetic() {
            result.local_issue =
                Some("Use the bundled provider profiles to check this role.".into());
        } else if result.artifact_issue.is_none() {
            result.local_issue = platform_issue(cli, profile)
                .or_else(|| package_issue(cli, profile, &mut packages))
                .or_else(|| sign_in_issue(inspection, profile, diagnostics).map(str::to_owned));
        }
        result
    })
}

pub(super) fn platform_issue(cli: &ProviderInstallation, profile: &str) -> Option<String> {
    if cfg!(target_os = "macos") {
        return None;
    }
    match cli.provider {
        Provider::Codex if codex::is_structured_version(profile) => Some(format!(
            "Codex CLI {} TRIP roles require macOS.",
            cli.executable_version.trim_start_matches("codex-cli ")
        )),
        Provider::Claude if claude::uses_isolated_trip_policy(profile) => {
            Some("These Claude Code TRIP roles require macOS.".into())
        }
        Provider::Agy => Some("AGY TRIP roles require macOS.".into()),
        _ => None,
    }
}

// The writer inspection may have no mapping for this TRIP package.
fn package_issue(
    cli: &ProviderInstallation,
    profile: &str,
    packages: &mut BTreeMap<String, Option<String>>,
) -> Option<String> {
    if cli.provider != Provider::Codex || !codex::is_structured_version(profile) {
        return None;
    }
    packages
        .entry(profile.to_owned())
        .or_insert_with(|| {
            codex::require_structured_package(&cli.executable.canonical_path, profile)
                .err()
                .map(|error| error.to_string())
        })
        .clone()
}

fn sign_in_issue(
    inspection: &ProviderLocalInspection,
    profile: &str,
    diagnostics: &str,
) -> Option<&'static str> {
    let account = inspection.account.as_ref().ok();
    match inspection.provider {
        // AGY reports sign-in through its separate installation status call.
        Provider::Agy => None,
        Provider::Claude => {
            let allowed = account.is_some_and(|value| {
                value.authentication == "cli_available"
                    || (!value.authentication_inspected()
                        && !claude::supports_cli_sign_in(profile)
                        && !diagnostics.is_empty()
                        && !claude::supports_cli_sign_in(diagnostics))
            });
            (!allowed).then_some("Check Claude Code sign-in, then inspect again in AI tools.")
        }
        Provider::Codex => {
            let signed_in = account.is_some_and(|value| {
                value.authentication_inspected() && !value.authentication.trim().is_empty()
            });
            (!signed_in).then_some("Check Codex sign-in, then inspect again in AI tools.")
        }
    }
}

impl InspectedRole {
    pub(super) fn compatibility_issue(&self) -> Option<&String> {
        self.profile.as_ref().err().or(self.artifact_issue.as_ref())
    }

    pub(super) fn compatible_profile(&self) -> Option<&str> {
        self.profile
            .as_deref()
            .ok()
            .filter(|_| self.artifact_issue.is_none())
    }

    pub(super) fn selection(
        &self,
        selection: &ProviderValidationSelection,
        version: Option<&str>,
    ) -> ProviderTripRolePreviewDto {
        let mut row = ProviderTripRolePreviewDto {
            role: self.role,
            executable_version: version.map(str::to_owned),
            profile_version: self.profile.as_ref().ok().cloned(),
            issue: self
                .compatibility_issue()
                .or(self.local_issue.as_ref())
                .cloned(),
            requires_worktree: true,
            task_access: false,
            manager_terminal_supported: false,
        };
        let (Some(version), Ok(profile)) = (version, &self.profile) else {
            return row;
        };
        let provider = selection.provider;
        row.requires_worktree =
            !providers::supports_direct_checkout(provider, version, profile, false);
        if row.issue.is_some() {
            return row;
        }
        if provider == Provider::Codex {
            if let Some(reason) = codex::task_writer_blocker(
                profile,
                crate::domain::ExecutionActor::TripRole(self.role),
            ) {
                row.issue = Some(reason.into());
                return row;
            }
        }
        if let Err(error) = providers::require_installed_trip_selection(
            provider,
            version,
            profile,
            &selection.model,
            &selection.effort,
        ) {
            row.issue = Some(error.to_string());
            return row;
        }
        if self.role == RoleKind::Manager {
            if provider == Provider::Codex && !codex::supports_manager_terminal(profile) {
                row.issue = Some(
                    "This Codex version cannot open an interactive Manager. Check for updates in AI tools."
                        .into(),
                );
                return row;
            }
            row.manager_terminal_supported = true;
        }
        row.task_access = crate::permissions::supports_task_access(provider, profile, false);
        row
    }
}
