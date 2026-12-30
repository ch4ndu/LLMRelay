use super::{
    digest, invalid_manifest, safe_version, validate_compiled, validate_pack, validate_policy_pack,
    validate_profile, withdrawn, BundleSet, CanonicalAuthority, CanonicalPolicyAuthority,
    CompatibilityError, CompatibilityExplanation, CompatibilityStatus, Pack, PolicyBinding,
    PolicyMode, PolicyPack, PolicyQualification, PolicySelector, ProviderCompatibilityBinding,
    SafeAction, SessionClass, TRIP_ROLES,
};
use crate::domain::{Provider, RoleKind};
use std::collections::BTreeSet;

impl BundleSet {
    /// Release guidance only. The installed CLI still needs exact resolution and project proof.
    pub(crate) fn trip_supported_versions(&self, provider: Provider) -> Vec<String> {
        let Ok(pack) = serde_json::from_str::<Pack>(self.bytes(provider)) else {
            return Vec::new();
        };
        // Validation checks all six roles for every selector.
        if self.synthetic || validate_pack(&pack, provider).is_err() {
            return Vec::new();
        }
        let mut versions: Vec<_> = pack
            .selectors
            .iter()
            .map(|selector| selector.exact_version.clone())
            .collect();
        if let Some(catalog) = self.catalog() {
            versions.extend(catalog.versions(provider, "trip:manager"));
            versions.retain(|version| {
                TRIP_ROLES.iter().all(|role| {
                    self.profile_version(provider, version, &format!("trip:{role}"))
                        .is_some_and(|profile| {
                            pack.selectors
                                .iter()
                                .any(|selector| selector.exact_version == profile)
                        })
                })
            });
        }
        versions
    }

    pub(crate) fn writer_supported_versions(&self, provider: Provider) -> Vec<String> {
        let Ok(pack) = serde_json::from_str::<PolicyPack>(self.policy_bytes(provider)) else {
            return Vec::new();
        };
        if self.synthetic || validate_policy_pack(&pack, provider).is_err() {
            return Vec::new();
        }
        let mut versions: Vec<_> = pack
            .selectors
            .iter()
            .filter(|selector| selector.qualified_for(PolicyMode::SingleAgentWriter))
            .map(|selector| selector.exact_version.clone())
            .collect();
        if let Some(catalog) = self.catalog() {
            versions.extend(catalog.versions(provider, "writer"));
            versions.retain(|version| {
                self.profile_version(provider, version, "writer")
                    .is_some_and(|profile| {
                        pack.selectors.iter().any(|selector| {
                            selector.exact_version == profile
                                && selector.qualified_for(PolicyMode::SingleAgentWriter)
                        })
                    })
            });
        }
        versions
    }

    // Catalog artifact checks still need the complete compiled writer map.
    pub(crate) fn task_writer_versions(&self, provider: Provider) -> Vec<String> {
        use crate::{domain::ExecutionActor, providers::codex};
        let mut versions = self.writer_supported_versions(provider);
        if provider == Provider::Codex {
            versions.retain(|version| {
                self.profile_version(provider, version, "writer")
                    .is_some_and(|profile| {
                        codex::task_writer_blocker(&profile, ExecutionActor::SingleAgent).is_none()
                    })
            });
        }
        versions
    }

    pub fn resolve_policy(
        &self,
        provider: Provider,
        version: &str,
        mode: PolicyMode,
    ) -> Result<PolicyBinding, CompatibilityError> {
        let profile = self
            .profile_version(provider, version, mode.catalog_scope())
            .ok_or_else(|| withdrawn(version))?;
        self.policy_for_profile(provider, version, mode, profile)
    }

    // An offline reviewer can compare the candidate evidence hash. Only the
    // instance resolver above may return a binding that can be used at runtime.
    pub(crate) fn candidate_writer_hash(
        provider: Provider,
        version: &str,
        profile: &str,
    ) -> anyhow::Result<String> {
        validate_profile(provider, version, profile, "writer")?;
        Ok(Self::embedded()
            .policy_for_profile(
                provider,
                version,
                PolicyMode::SingleAgentWriter,
                profile.to_owned(),
            )?
            .effective_hash)
    }

    fn policy_for_profile(
        &self,
        provider: Provider,
        version: &str,
        mode: PolicyMode,
        profile: String,
    ) -> Result<PolicyBinding, CompatibilityError> {
        let bytes = self.policy_bytes(provider);
        let pack: PolicyPack = serde_json::from_str(bytes).map_err(|_| invalid_manifest())?;
        validate_policy_pack(&pack, provider).map_err(|_| invalid_manifest())?;
        let Some((selector, contract)) = pack
            .selectors
            .iter()
            .filter(|selector| selector.exact_version == profile)
            .find_map(|selector| {
                selector
                    .contracts
                    .iter()
                    .find(|contract| contract.mode == mode)
                    .map(|contract| (selector, contract))
            })
        else {
            let reviewed = if mode == PolicyMode::SingleAgentWriter {
                self.task_writer_versions(provider)
            } else {
                pack.selectors
                    .iter()
                    .filter(|selector| selector.qualified_for(mode))
                    .map(|selector| selector.exact_version.clone())
                    .collect()
            };
            let guidance = if reviewed.is_empty() {
                "Check for compatibility updates in Providers.".to_owned()
            } else {
                format!(
                    "Check for compatibility updates in Providers or use a reviewed version ({}).",
                    reviewed.join(", ")
                )
            };
            let blocker = match (provider, mode) {
                (Provider::Codex, PolicyMode::SingleAgentWriter) => {
                    crate::providers::codex::interactive_blocker(version)
                }
                _ => None,
            };
            return Err(CompatibilityError::Unsupported {
                explanation: CompatibilityExplanation {
                    status: CompatibilityStatus::UnknownVersion,
                    observed_version: safe_version(version),
                    pack_id: Some(pack.pack_id.clone()),
                    pack_revision: Some(pack.pack_revision.clone()),
                    contract_id: None,
                    contract_revision: None,
                    short_hash: None,
                    predicate_id: None,
                    missing_evidence: vec!["reviewed_exact_version_predicate".into()],
                    action: SafeAction::InstallSupportedProviderVersion,
                    message: blocker.unwrap_or_else(|| {
                        format!(
                        "Provider version {} has no reviewed contract for this feature. {guidance}",
                        safe_version(version).as_deref().unwrap_or("(unrecognized)")
                    )
                    }),
                },
            });
        };
        let canonical = CanonicalPolicyAuthority {
            provider,
            schema: pack.schema,
            pack_id: &pack.pack_id,
            predicate_id: &selector.predicate_id,
            exact_version: version,
            profile_version: (version != profile).then_some(&profile),
            mode,
            contract_id: &contract.contract_id,
            contract_revision: &contract.contract_revision,
            authority: contract.authority,
            session_contract: contract.session_contract,
            launch_revision: &contract.launch_revision,
            native_policy_revision: &contract.native_policy_revision,
            credential_revision: &contract.credential_revision,
            evidence_revision: &contract.evidence_revision,
            required_evidence: &contract.required_evidence,
        };
        Ok(PolicyBinding {
            synthetic_origin: self.synthetic,
            provider,
            effective_hash: digest(
                &serde_json::to_vec(&canonical).map_err(|_| invalid_manifest())?,
            ),
            bundle_hash: digest(bytes.as_bytes()),
            pack_id: pack.pack_id.clone(),
            pack_revision: pack.pack_revision.clone(),
            predicate_id: selector.predicate_id.clone(),
            exact_version: version.to_owned(),
            profile_version: (version != profile).then_some(profile),
            mode,
            contract_id: contract.contract_id.clone(),
            contract_revision: contract.contract_revision.clone(),
            authority: contract.authority,
            session_contract: contract.session_contract,
            launch_revision: Some(contract.launch_revision.clone()),
            native_policy_revision: Some(contract.native_policy_revision.clone()),
            qualification: match &contract.qualification {
                PolicyQualification::Qualified { .. } if version != selector.exact_version => {
                    PolicyQualification::Qualified {
                        evidence_reference: format!("signed-catalog/{provider}/{version}/writer"),
                    }
                }
                qualification => qualification.clone(),
            },
        })
    }

    /// Admission preparation does not run a provider. Prefer a release's
    /// qualified exact selector for this purpose; launch still resolves and
    /// binds the actual installed version independently.
    pub(crate) fn admission_policy(
        &self,
        provider: Provider,
        mode: PolicyMode,
    ) -> Result<PolicyBinding, CompatibilityError> {
        let pack: PolicyPack =
            serde_json::from_str(self.policy_bytes(provider)).map_err(|_| invalid_manifest())?;
        validate_policy_pack(&pack, provider).map_err(|_| invalid_manifest())?;
        let available = |selector: &PolicySelector| {
            self.profile_version(provider, &selector.exact_version, mode.catalog_scope())
                .is_some()
        };
        let selector = pack
            .selectors
            .iter()
            .rev()
            .find(|selector| selector.qualified_for(mode) && available(selector))
            .or_else(|| {
                pack.selectors.iter().rev().find(|selector| {
                    selector
                        .contracts
                        .iter()
                        .any(|contract| contract.mode == mode)
                })
            })
            .ok_or_else(invalid_manifest)?;
        self.resolve_policy(provider, &selector.exact_version, mode)
    }

    pub fn resolve(
        &self,
        provider: Provider,
        version: &str,
        role: RoleKind,
    ) -> Result<ProviderCompatibilityBinding, CompatibilityError> {
        let profile = self
            .profile_version(provider, version, &format!("trip:{role}"))
            .ok_or_else(|| withdrawn(version))?;
        self.resolve_role(provider, version, &profile, role)
    }

    pub(super) fn resolve_role(
        &self,
        provider: Provider,
        version: &str,
        profile: &str,
        role: RoleKind,
    ) -> Result<ProviderCompatibilityBinding, CompatibilityError> {
        let bytes = self.bytes(provider);
        let pack: Pack = serde_json::from_str(bytes).map_err(|_| invalid_manifest())?;
        let mut exact_versions = BTreeSet::new();
        if pack
            .selectors
            .iter()
            .any(|selector| !exact_versions.insert(&selector.exact_version))
        {
            let mut error = invalid_manifest();
            if let CompatibilityError::InvalidManifest { explanation } = &mut error {
                explanation.status = CompatibilityStatus::AmbiguousManifest;
                explanation.message =
                    "The embedded compatibility selectors overlap; update AgentPane.".into();
            }
            return Err(error);
        }
        validate_pack(&pack, provider).map_err(|_| invalid_manifest())?;
        let mut matches = pack
            .selectors
            .iter()
            .filter(|selector| selector.exact_version == profile);
        let Some(selector) = matches.next() else {
            let blocker = match provider {
                Provider::Codex => crate::providers::codex::interactive_blocker(version),
                Provider::Claude if crate::providers::claude::uses_isolated_writer_policy(version) => {
                    Some(format!(
                        "{version} supports Single agent writing in an isolated worktree. This version has no verified tool restrictions for TRIP roles."
                    ))
                }
                _ => None,
            };
            // The installation check shares this failure across the team. Only
            // the caller knows which role the user assigned to this provider.
            let message = blocker.unwrap_or_else(|| {
                let version = safe_version(version).unwrap_or_else(|| "(unrecognized)".into());
                let installed = match provider {
                    Provider::Codex => format!("Codex {}", version.trim_start_matches("codex-cli ")),
                    Provider::Claude => format!("Claude Code {}", version.trim_end_matches(" (Claude Code)")),
                    Provider::Agy => format!("AGY {version}"),
                };
                format!("{installed} isn’t supported for TRIP yet. Choose another provider for this task or check Providers for updates.")
            });
            return Err(CompatibilityError::Unsupported {
                explanation: CompatibilityExplanation {
                    status: CompatibilityStatus::UnknownVersion,
                    observed_version: safe_version(version),
                    pack_id: Some(pack.pack_id),
                    pack_revision: Some(pack.pack_revision),
                    contract_id: None,
                    contract_revision: None,
                    short_hash: None,
                    predicate_id: None,
                    missing_evidence: vec!["reviewed_exact_version_predicate".into()],
                    action: if pack.selectors.is_empty() {
                        SafeAction::UpdateAgentPaneRelease
                    } else {
                        SafeAction::InstallSupportedProviderVersion
                    },
                    message,
                },
            });
        };
        if matches.next().is_some() {
            return Err(invalid_manifest());
        }
        let contract = selector
            .contracts
            .iter()
            .find(|entry| entry.role == role)
            .ok_or_else(invalid_manifest)?;
        validate_compiled(provider, selector, contract).map_err(|_| invalid_manifest())?;
        let session_class = if role == RoleKind::FinalReviewer {
            SessionClass::FreshFinal
        } else {
            SessionClass::Retained
        };
        let canonical = CanonicalAuthority {
            provider,
            schema: pack.schema,
            pack_id: &pack.pack_id,
            predicate_id: &selector.predicate_id,
            exact_version: version,
            profile_version: (version != profile).then_some(profile),
            role,
            session_class,
            contract_id: &contract.contract_id,
            contract_revision: &contract.contract_revision,
            launch_revision: &contract.launch_revision,
            resume_revision: if session_class == SessionClass::Retained {
                Some(&contract.resume_revision)
            } else {
                None
            },
            native_policy_revision: &contract.native_policy_revision,
            hook_revision: &contract.hook_revision,
            credential_revision: &contract.credential_revision,
            evidence_revision: &contract.evidence_revision,
            required_evidence: &contract.required_evidence,
        };
        let effective_hash =
            digest(&serde_json::to_vec(&canonical).map_err(|_| invalid_manifest())?);
        Ok(ProviderCompatibilityBinding {
            synthetic_origin: self.synthetic,
            provider,
            schema: pack.schema,
            pack_id: pack.pack_id,
            predicate_id: selector.predicate_id.clone(),
            exact_version: version.to_owned(),
            profile_version: (version != profile).then(|| profile.to_owned()),
            contract_id: contract.contract_id.clone(),
            contract_revision: contract.contract_revision.clone(),
            effective_hash,
            session_class,
            required_evidence: contract.required_evidence.clone(),
            pack_revision: pack.pack_revision,
            bundle_hash: digest(bytes.as_bytes()),
        })
    }
}
