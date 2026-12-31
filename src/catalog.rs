//! A signed catalog may select an existing adapter. It never defines one.
use crate::domain::Provider;
use crate::provider_compatibility::{
    release_number, reusable_profile, validate_profile, BundleSet, TRIP_ROLES,
};
use crate::providers::{self, ProviderInstallation};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, RwLock};

const KEYS: &str = include_str!("../resources/provider-compatibility/trusted-keys.txt");
const TYPE: &str = "application/vnd.llmrelay.compatibility.v1+json";
const URL: &str = "https://github.com/ch4ndu/LLMRelay-Compatibility/releases/latest/download/compatibility.signed.json";
const LIMIT: usize = 512 * 1024;
const UNAVAILABLE: &str =
    "Compatibility updates are unavailable. Check your connection or import a signed update.";
const INVALID: &str =
    "This update could not be verified. Download a current signed update from AgentPane.";
const INVALID_CACHE: &str = "Saved compatibility information is damaged. Restore the last signed catalog before starting provider work.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    #[serde(rename = "payloadType")]
    kind: String,
    payload: String,
    signatures: Vec<Signer>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signer {
    keyid: String,
    sig: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    provider: Provider,
    version: String,
    profile: String,
    scope: String,
    os: String,
    arch: String,
    sha256: String,
    #[serde(default)]
    helpers: BTreeMap<String, String>,
}

impl Entry {
    // This signed v1 scope still pins its build, but cannot select an adapter.
    fn retired(&self) -> bool {
        self.provider == Provider::Codex
            && self.scope == "conversation"
            && self.profile == "codex-cli 0.170.0"
            && release_number(self.provider, &self.version).is_ok_and(|v| v > [0, 170, 0])
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Revocation {
    provider: Provider,
    version: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    schema: u32,
    sequence: u64,
    issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    entries: Vec<Entry>,
    revoked_versions: Vec<Revocation>,
    revoked_digests: Vec<String>,
}

fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Payload {
    fn revoked(&self, provider: Provider, version: &str) -> bool {
        self.revoked_versions
            .iter()
            .any(|r| r.provider == provider && r.version == version)
    }

    fn check(&self) -> Result<()> {
        ensure!(
            self.schema == 1 && self.sequence > 0 && self.sequence <= 9_007_199_254_740_991,
            "Unsupported catalog schema or sequence. Check for an app update."
        );
        ensure!(
            self.issued_at < self.expires_at
                && self.expires_at - self.issued_at <= chrono::Duration::days(180),
            "Invalid catalog validity period."
        );
        ensure!(
            self.revoked_digests.iter().all(|d| valid_digest(d)),
            "Invalid revoked digest."
        );
        for r in &self.revoked_versions {
            ensure!(
                !r.version.trim().is_empty()
                    && r.version.len() <= 100
                    && !r.version.chars().any(char::is_control),
                "Invalid withdrawn version."
            );
        }
        let mut seen = HashSet::new();
        let mut builds = BTreeMap::new();
        for e in &self.entries {
            ensure!(
                e.os == "macos" && matches!(e.arch.as_str(), "aarch64" | "x86_64"),
                "Unsupported target platform."
            );
            ensure!(
                valid_digest(&e.sha256) && !self.revoked_digests.contains(&e.sha256),
                "Invalid or withdrawn executable."
            );
            ensure!(
                !self.revoked(e.provider, &e.version) && !self.revoked(e.provider, &e.profile),
                "A withdrawn version cannot enable a feature."
            );
            ensure!(
                seen.insert((e.provider.to_string(), &e.version, &e.scope, &e.os, &e.arch)),
                "Duplicate compatibility entry."
            );
            let id = (e.provider.to_string(), &e.version, &e.os, &e.arch);
            if let Some(previous) = builds.insert(id, &e.sha256) {
                ensure!(previous == &e.sha256, "Conflicting executable digests.");
            }
            ensure!(
                e.version.len() <= 100 && e.profile.len() <= 100 && e.scope.len() <= 64,
                "Invalid profile identifier."
            );
            let structured = e.provider == Provider::Codex
                && (e.scope == "writer" || e.scope.starts_with("trip:"));
            if structured {
                ensure!(
                    e.helpers.len() == 2
                        && ["codex-code-mode-host", "codex-exec-server"]
                            .iter()
                            .all(|k| e.helpers.contains_key(*k)),
                    "Missing Codex helpers."
                );
            } else {
                ensure!(e.helpers.is_empty(), "Unexpected helper requirements.");
            }
            ensure!(
                e.helpers
                    .values()
                    .all(|h| valid_digest(h) && !self.revoked_digests.contains(h)),
                "Invalid or withdrawn helper."
            );
        }
        Ok(())
    }

    // Unsupported signed scopes still pin their builds across local checks.
    fn separate_unsupported(&mut self) -> Vec<Entry> {
        let (applicable, unsupported) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|e| validate_profile(e.provider, &e.version, &e.profile, &e.scope).is_ok());
        self.entries = applicable;
        unsupported
    }

    fn check_profiles(&self, signed: bool) -> Result<()> {
        for e in &self.entries {
            if signed && e.retired() {
                continue;
            }
            validate_profile(e.provider, &e.version, &e.profile, &e.scope).context(
                "This catalog requires a different AgentPane version. Check for an app update.",
            )?;
        }
        Ok(())
    }

    fn check_time(&self, now: DateTime<Utc>) -> Result<()> {
        ensure!(
            now >= self.issued_at,
            "This update is dated in the future. Check your Mac’s clock."
        );
        ensure!(
            now < self.expires_at,
            "This update expired. Download a newer signed update."
        );
        Ok(())
    }
}

#[derive(Debug)]
struct Verified {
    payload: Payload,
    hash: String,
}
fn parse_payload(bytes: &[u8]) -> Result<Payload> {
    let payload: Payload =
        serde_json::from_slice(bytes).context("Invalid compatibility catalog.")?;
    payload.check()?;
    Ok(payload)
}

fn verify(bytes: &[u8], keys: &str) -> Result<Verified> {
    ensure!(bytes.len() <= LIMIT, INVALID);
    let env: Envelope = serde_json::from_slice(bytes).context(INVALID)?;
    ensure!(
        env.kind == TYPE && (1..=8).contains(&env.signatures.len()),
        INVALID
    );
    let body = STANDARD.decode(env.payload).context(INVALID)?;
    let mut message = format!("DSSEv1 {} {} {} ", TYPE.len(), TYPE, body.len()).into_bytes();
    message.extend_from_slice(&body);
    for pinned in keys.lines().filter(|s| !s.is_empty()) {
        let mut raw = [0; 32];
        hex::decode_to_slice(pinned, &mut raw).context("Invalid built-in verification key.")?;
        let key = VerifyingKey::from_bytes(&raw)
            .map_err(|_| anyhow!("Invalid built-in verification key."))?;
        let id = hex::encode(Sha256::digest(raw));
        for signer in env.signatures.iter().filter(|s| s.keyid == id) {
            let Ok(sig) = STANDARD.decode(&signer.sig) else {
                continue;
            };
            let Ok(signature) = Signature::from_slice(&sig) else {
                continue;
            };
            if key.verify_strict(&message, &signature).is_ok() {
                return Ok(Verified {
                    payload: parse_payload(&body)?,
                    hash: hex::encode(Sha256::digest(&body)),
                });
            }
        }
    }
    bail!(INVALID)
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Select a regular catalog file.");
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "The catalog exceeds 512 KiB.");
    Ok(bytes)
}

pub(crate) fn inspect(path: &Path, signed: bool, allow_expired: bool) -> Result<()> {
    let bytes = read_bounded(path)?;
    let payload = if signed {
        verify(&bytes, KEYS)?.payload
    } else {
        parse_payload(&bytes)?
    };
    if !allow_expired {
        payload.check_profiles(signed)?;
    }
    if !allow_expired || payload.issued_at > Utc::now() {
        payload.check_time(Utc::now())?;
    }
    let mut hashes = Vec::new();
    for e in &payload.entries {
        hashes.push(if !allow_expired && e.scope == "writer" {
            Some(BundleSet::candidate_writer_hash(
                e.provider, &e.version, &e.profile,
            )?)
        } else {
            None
        });
    }
    println!(
        "{}",
        serde_json::json!({
            "signature_verified":signed,
            "sequence":payload.sequence,
            "entries":payload.entries.len(),
            "writer_hashes":hashes,
            "sha256":hex::encode(Sha256::digest(bytes))
        })
    );
    Ok(())
}

// Preserve withdrawals independently of the downloadable file. This record
// can only restrict eligibility, never authorize a version or supply a key.
#[derive(Debug, Serialize, Deserialize, Clone)]
struct Checkpoint {
    sequence: u64,
    hash: String,
    revoked_versions: Vec<Revocation>,
    revoked_digests: Vec<String>,
}

impl From<&Verified> for Checkpoint {
    fn from(v: &Verified) -> Self {
        Self {
            sequence: v.payload.sequence,
            hash: v.hash.clone(),
            revoked_versions: v.payload.revoked_versions.clone(),
            revoked_digests: v.payload.revoked_digests.clone(),
        }
    }
}

impl Checkpoint {
    fn permits(&self, next: &Verified) -> Result<()> {
        let new = &next.payload;
        let same = new.sequence == self.sequence && next.hash == self.hash;
        ensure!(new.sequence > self.sequence || same,
            "The update is older than your saved catalog or conflicts with it. Download the latest update.");
        ensure!(
            self.revoked_versions
                .iter()
                .all(|r| new.revoked_versions.contains(r))
                && self
                    .revoked_digests
                    .iter()
                    .all(|d| new.revoked_digests.contains(d)),
            "This update would restore withdrawn software. Keep your current catalog."
        );
        Ok(())
    }
}

#[derive(Default, Debug, Serialize, Deserialize, Clone)]
struct Settings {
    checkpoint: Option<Checkpoint>,
    automatic: bool,
    #[serde(default)]
    local_checks_disabled: bool,
    // Hints for repeating free checks on restart. No local grant is loaded from disk.
    #[serde(default, deserialize_with = "read_installation_hints")]
    previously_checked: Vec<ProviderInstallation>,
    last_checked_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
    #[serde(skip)]
    problem: Option<String>,
}

// A stale hint is disposable. It must not invalidate user preferences or
// the saved rollback checkpoint.
fn read_installation_hints<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ProviderInstallation>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let serde_json::Value::Array(hints) = value else {
        return Ok(Vec::new());
    };
    Ok(hints
        .into_iter()
        .take(12)
        .filter_map(|hint| serde_json::from_value(hint).ok())
        .collect())
}

#[derive(Debug)]
struct Snapshot {
    local: Vec<Entry>,
    skipped: Vec<Entry>,
    verified: Option<Verified>,
    damaged: bool,
    settings: Settings,
}

impl Snapshot {
    fn current(&self) -> Option<&Payload> {
        self.verified.as_ref().map(|v| &v.payload)
    }
    fn entries<'a>(
        &'a self,
        provider: Provider,
        scope: &'a str,
    ) -> impl Iterator<Item = &'a Entry> {
        self.current()
            .filter(|p| p.check_time(Utc::now()).is_ok())
            .into_iter()
            .flat_map(|p| p.entries.iter())
            .chain(self.local.iter().filter(|e| self.permits_local(e)))
            .filter(move |e| {
                e.provider == provider
                    && e.scope == scope
                    && e.os == std::env::consts::OS
                    && e.arch == std::env::consts::ARCH
            })
    }

    // A local check cannot override a signed decision, even if its catalog expires.
    fn permits_local(&self, entry: &Entry) -> bool {
        !self.settings.local_checks_disabled
            && self.allows(entry.provider, &entry.version)
            && self.allows(entry.provider, &entry.profile)
            && !self.revoked_digest(&entry.sha256)
            && entry
                .helpers
                .values()
                .all(|hash| !self.revoked_digest(hash))
            && !self.current().is_some_and(|catalog| {
                catalog.entries.iter().chain(&self.skipped).any(|signed| {
                    signed.provider == entry.provider
                        && signed.version == entry.version
                        && signed.os == entry.os
                        && signed.arch == entry.arch
                        && (signed.scope == entry.scope
                            || signed.sha256 != entry.sha256
                            || (!signed.helpers.is_empty() && signed.helpers != entry.helpers))
                })
            })
    }

    fn allows(&self, provider: Provider, version: &str) -> bool {
        !self.damaged && !self.current().is_some_and(|p| p.revoked(provider, version))
    }
    fn revoked_digest(&self, digest: &str) -> bool {
        self.damaged
            || self
                .current()
                .is_some_and(|p| p.revoked_digests.iter().any(|d| d == digest))
    }

    fn check_next(&self, next: &Verified) -> Result<()> {
        ensure!(
            !self.damaged || self.settings.checkpoint.is_some(),
            INVALID_CACHE
        );
        next.payload.check_time(Utc::now())?;
        if let Some(prior) = &self.settings.checkpoint {
            prior.permits(next)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Catalog {
    directory: PathBuf,
    snapshot: Arc<RwLock<Snapshot>>,
    // Do not hold the snapshot lock while fetching over the network.
    updating: Arc<Mutex<()>>,
    checking: Arc<Mutex<()>>,
    #[cfg(test)]
    fixture: bool,
}

#[derive(Serialize)]
pub(crate) struct Status {
    sequence: Option<u64>,
    expires_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
    last_checked_at: Option<DateTime<Utc>>,
    automatic: bool,
    local_checks: bool,
    expired: bool,
    problem: Option<String>,
}

const CACHE: &str = "compatibility.signed.json";
const PREFERENCES: &str = "compatibility.settings.json";

// Both instances are stopped and locked. The signature covers the original
// bytes, including profiles this build cannot interpret.
pub(crate) fn carry_settings(source: &Path, destination: &Path) -> Result<()> {
    carry_verified(source, destination, KEYS)
}

pub(crate) fn settings_seal(root: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let mut hash = Sha256::new();
    for name in [CACHE, PREFERENCES] {
        let path = root.join("state").join(name);
        hash.update(name);
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            result => {
                let file = result?;
                ensure!(
                    file.is_file()
                        && file.nlink() == 1
                        && file.uid() == unsafe { libc::geteuid() }
                        && file.mode() & 0o077 == 0,
                    "Untrusted compatibility files. Keep this folder."
                );
                hash.update(file.dev().to_be_bytes());
                hash.update(file.ino().to_be_bytes());
                hash.update(Sha256::digest(read_bounded(&path)?));
            }
        }
    }
    Ok(hex::encode(hash.finalize()))
}

fn carry_verified(source: &Path, destination: &Path, keys: &str) -> Result<()> {
    let source_seal = settings_seal(source)?;
    let destination_seal = settings_seal(destination)?;
    let from = Catalog::load(source, keys)?;
    let to = Catalog::load(destination, keys)?;
    let old = from.snapshot.read().map_err(|_| anyhow!(INVALID_CACHE))?;
    let current = to.snapshot.read().map_err(|_| anyhow!(INVALID_CACHE))?;
    ensure!(
        !old.damaged
            && !current.damaged
            && old.settings.problem.is_none()
            && current.settings.problem.is_none(),
        INVALID_CACHE
    );
    let mut settings = current.settings.clone();
    settings.automatic = old.settings.automatic;
    settings.local_checks_disabled = old.settings.local_checks_disabled;
    settings.previously_checked.clear();
    let mut transfer = None;
    if let Some(candidate) = &old.verified {
        if let Some(newer) = current
            .verified
            .as_ref()
            .filter(|v| v.payload.sequence >= candidate.payload.sequence)
        {
            Checkpoint::from(candidate).permits(newer)?;
        } else {
            if let Some(saved) = &settings.checkpoint {
                saved.permits(candidate)?;
            }
            let bytes = read_bounded(&from.directory.join(CACHE))?;
            ensure!(verify(&bytes, keys)?.hash == candidate.hash, INVALID_CACHE);
            transfer = Some(bytes);
            settings.checkpoint = Some(Checkpoint::from(candidate));
            settings.updated_at = old.settings.updated_at;
        }
    }
    ensure!(
        source_seal == settings_seal(source)? && destination_seal == settings_seal(destination)?,
        "Compatibility settings changed while switching workspaces."
    );
    if let Some(bytes) = transfer {
        crate::config::atomic_write_mode(&to.directory.join(CACHE), &bytes, Some(0o600))?;
    }
    to.persist_settings(&settings)
}

impl Catalog {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        Self::load(root, KEYS)
    }

    fn load(root: &Path, keys: &str) -> Result<Self> {
        let directory = root.join("state");
        let cache = directory.join(CACHE);
        let preferences = directory.join(PREFERENCES);
        let mut settings = match std::fs::symlink_metadata(&preferences) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            _ => read_bounded(&preferences)
                .ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_else(|| Settings {
                    local_checks_disabled: true,
                    problem: Some("Couldn’t read compatibility settings. Local CLI checks are off. Review your settings in Providers.".into()),
                    ..Settings::default()
                }),
        };
        let (mut verified, damaged) = match std::fs::symlink_metadata(&cache) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && settings.checkpoint.is_none() => {
                (None, false)
            }
            _ => match read_bounded(&cache).and_then(|bytes| verify(&bytes, keys)) {
                Ok(v)
                    if settings
                        .checkpoint
                        .as_ref()
                        .is_none_or(|c| c.permits(&v).is_ok()) =>
                {
                    settings.checkpoint = Some(Checkpoint::from(&v));
                    (Some(v), false)
                }
                _ => {
                    settings.problem = Some(INVALID_CACHE.into());
                    (None, true)
                }
            },
        };
        let skipped = verified
            .as_mut()
            .map(|v| v.payload.separate_unsupported())
            .unwrap_or_default();
        Ok(Self {
            directory,
            snapshot: Arc::new(RwLock::new(Snapshot {
                local: Vec::new(),
                skipped,
                verified,
                damaged,
                settings,
            })),
            updating: Arc::new(Mutex::new(())),
            checking: Arc::new(Mutex::new(())),
            #[cfg(test)]
            fixture: false,
        })
    }

    pub(crate) fn versions(&self, provider: Provider, scope: &str) -> Vec<String> {
        let Ok(current) = self.snapshot.read() else {
            return vec![];
        };
        current
            .entries(provider, scope)
            .map(|e| e.version.clone())
            .collect()
    }

    pub(crate) fn profile_version(
        &self,
        provider: Provider,
        version: &str,
        scope: &str,
    ) -> Option<String> {
        let current = self.snapshot.read().ok()?;
        if !current.allows(provider, version) {
            return None;
        }
        let selected = current
            .entries(provider, scope)
            .find(|e| e.version == version);
        Some(selected.map_or_else(|| version.into(), |e| e.profile.clone()))
    }

    // A local version inference can inform diagnostics but cannot authorize real work.
    pub(crate) fn require_first_use_mapping(
        &self,
        provider: Provider,
        version: &str,
        profile: &str,
        scope: &str,
        digest: &str,
        helpers: &BTreeMap<String, String>,
    ) -> Result<()> {
        let current = self.snapshot.read().map_err(|_| anyhow!(INVALID_CACHE))?;
        ensure!(
            current.allows(provider, version)
                && current.allows(provider, profile)
                && !current.revoked_digest(digest)
                && helpers.values().all(|hash| !current.revoked_digest(hash)),
            "The provider or its permission profile was withdrawn."
        );
        if version != profile {
            let signed = current
                .current()
                .filter(|p| p.check_time(Utc::now()).is_ok());
            ensure!(signed.is_some_and(|p| p.entries.iter().any(|e|
                e.provider == provider && e.version == version && e.profile == profile
                    && e.scope == scope && e.os == std::env::consts::OS && e.arch == std::env::consts::ARCH
                    && e.sha256 == digest && (e.helpers.is_empty() || &e.helpers == helpers)
            )), "This version needs a reviewed provider mapping. Ask the maintainer for a compatible release.");
        }
        Ok(())
    }

    pub(crate) fn check_artifact(
        &self,
        provider: Provider,
        version: &str,
        scope: &str,
        sha256: &str,
        helpers: &BTreeMap<String, String>,
    ) -> Result<String> {
        let current = self.snapshot.read().map_err(|_| anyhow!(INVALID_CACHE))?;
        ensure!(
            current.allows(provider, version) && !current.revoked_digest(sha256),
            "This provider installation was withdrawn. Check for a provider update."
        );
        ensure!(
            helpers.values().all(|sha| !current.revoked_digest(sha)),
            "A provider helper was withdrawn. Check for a provider update."
        );
        #[cfg(test)]
        if self.fixture {
            return Ok(current
                .entries(provider, scope)
                .find(|e| e.version == version)
                .map_or_else(|| version.to_owned(), |e| e.profile.clone()));
        }
        if let Some(e) = current
            .entries(provider, scope)
            .find(|e| e.version == version)
        {
            ensure!(e.sha256==sha256, "This provider build differs from the verified release. Check for compatibility updates.");
            ensure!(e.helpers.is_empty() || &e.helpers==helpers,"The installed provider helpers differ from the verified release. Reinstall the complete package.");
            return Ok(e.profile.clone());
        } else {
            // A previously resolved mapping may have expired or been removed
            // while the executable and its helpers were being fingerprinted.
            let embedded = BundleSet::embedded();
            let available = match scope {
                "diagnostics" => true, // unknown versions get version-only feedback
                "writer" => embedded
                    .writer_supported_versions(provider)
                    .iter()
                    .any(|v| v == version),
                _ => scope
                    .strip_prefix("trip:")
                    .and_then(|r| r.parse().ok())
                    .is_some_and(|role| embedded.resolve(provider, version, role).is_ok()),
            };
            ensure!(
                available,
                "Compatibility has changed. Check for updates before starting this provider."
            );
        }
        Ok(version.to_owned())
    }

    fn persist_settings(&self, settings: &Settings) -> Result<()> {
        crate::config::atomic_write_mode(
            &self.directory.join(PREFERENCES),
            &serde_json::to_vec(settings)?,
            Some(0o600),
        )
        .context("Could not save update settings. Check the space available on this Mac.")
    }

    fn set_preferences(&self, automatic: bool, local_checks: Option<bool>) -> Result<()> {
        let mut current = self.snapshot.write().map_err(|_| anyhow!(INVALID_CACHE))?;
        let settings = Settings {
            automatic,
            local_checks_disabled: local_checks
                .map_or(current.settings.local_checks_disabled, |enabled| !enabled),
            ..current.settings.clone()
        };
        self.persist_settings(&settings)?;
        current.settings = settings;
        Ok(())
    }

    fn install(&self, bytes: &[u8], keys: &str) -> Result<()> {
        let mut verified = verify(bytes, keys)?;
        let skipped = verified.payload.separate_unsupported();
        let mut current = self.snapshot.write().map_err(|_| anyhow!(INVALID_CACHE))?;
        current.check_next(&verified)?;
        if !current
            .verified
            .as_ref()
            .is_some_and(|old| old.hash == verified.hash)
        {
            let path = self.directory.join(CACHE);
            if let Err(error) = crate::config::atomic_write_mode(&path, bytes, Some(0o600)) {
                // rename may have succeeded before the directory sync failed.
                if read_bounded(&path).is_ok_and(|saved| saved == bytes) {
                    current.settings.checkpoint = Some(Checkpoint::from(&verified));
                    current.skipped = skipped;
                    current.verified = Some(verified);
                }
                return Err(error.context(
                    "Could not save the compatibility update. Check available space and try again.",
                ));
            }
            current.settings.checkpoint = Some(Checkpoint::from(&verified));
            current.damaged = false;
            current.skipped = skipped;
            current.verified = Some(verified);
            current.settings.updated_at = Some(Utc::now());
        }
        Ok(())
    }

    fn update(&self, offline: Option<&str>) -> Result<()> {
        let _owner = self
            .updating
            .try_lock()
            .map_err(|_| anyhow!("Another update is in progress. Check again shortly."))?;
        let result = match offline {
            Some(text) => self.install(text.as_bytes(), KEYS),
            None => download().and_then(|bytes| self.install(&bytes, KEYS)),
        };
        let mut current = self.snapshot.write().map_err(|_| anyhow!(INVALID_CACHE))?;
        if offline.is_none() {
            current.settings.last_checked_at = Some(Utc::now());
        }
        current.settings.problem = result.as_ref().err().map(|e| e.to_string());
        self.persist_settings(&current.settings)?;
        result
    }

    fn due(&self) -> bool {
        self.snapshot.read().is_ok_and(|s| {
            s.settings.automatic
                && !s.damaged
                && s.settings
                    .last_checked_at
                    .is_none_or(|last| Utc::now() - last >= chrono::Duration::days(1))
        })
    }

    #[cfg(test)]
    pub(crate) fn for_tests(provider: Provider, version: &str, profile: &str, scope: &str) -> Self {
        Self::for_test_scopes(provider, version, profile, [scope.to_owned()])
    }

    #[cfg(test)]
    pub(crate) fn for_test_scopes(
        provider: Provider,
        version: &str,
        profile: &str,
        scopes: impl IntoIterator<Item = String>,
    ) -> Self {
        let now = Utc::now();
        let payload = Payload {
            schema: 1,
            sequence: 1,
            issued_at: now - chrono::Duration::minutes(1),
            expires_at: now + chrono::Duration::days(1),
            entries: scopes
                .into_iter()
                .map(|scope| Entry {
                    provider,
                    version: version.into(),
                    profile: profile.into(),
                    scope,
                    os: std::env::consts::OS.into(),
                    arch: std::env::consts::ARCH.into(),
                    sha256: "0".repeat(64),
                    helpers: BTreeMap::new(),
                })
                .collect(),
            revoked_versions: vec![],
            revoked_digests: vec![],
        };
        Self {
            directory: PathBuf::new(),
            snapshot: Arc::new(RwLock::new(Snapshot {
                local: Vec::new(),
                skipped: Vec::new(),
                verified: Some(Verified {
                    payload,
                    hash: String::new(),
                }),
                damaged: false,
                settings: Settings::default(),
            })),
            updating: Arc::new(Mutex::new(())),
            checking: Arc::new(Mutex::new(())),
            fixture: true,
        }
    }
}

// The worker probe exercises both writer and reviewer policies. A failed
// worker check must not suppress an independent writer check.
fn check_codex_scopes(
    candidates: &mut Vec<Entry>,
    check: impl Fn(&str) -> Result<()>,
) -> Option<anyhow::Error> {
    let mut failed = None;
    let manager = candidates.iter().any(|e| e.scope == "trip:manager");
    let workers = candidates
        .iter()
        .any(|e| e.scope.starts_with("trip:") && e.scope != "trip:manager");
    let mut trip = if manager {
        Some(check("trip:manager"))
    } else if workers {
        Some(check("trip:explorer"))
    } else {
        None
    };
    // Only the Manager needs an interactive terminal. When that
    // interface is missing, test the worker policies independently.
    let missing_terminal =
        matches!(&trip, Some(Err(e)) if e.is::<providers::codex::MissingManagerTerminal>());
    if missing_terminal && workers {
        trip = Some(check("trip:explorer"));
    }
    candidates.retain(|e| {
        if e.scope.starts_with("trip:") {
            return !(missing_terminal && e.scope == "trip:manager")
                && trip.as_ref().is_some_and(Result::is_ok);
        }
        if e.scope == "writer" && trip.as_ref().is_some_and(Result::is_ok) {
            return true;
        }
        if let Err(error) = check(&e.scope) {
            failed = Some(error);
            return false;
        }
        true
    });
    if let Some(Err(error)) = trip {
        failed = Some(error);
    }
    failed
}

fn verify_publisher(cli: &ProviderInstallation) -> Result<()> {
    let (team, identifier) = match cli.provider {
        Provider::Codex => ("2DC432GLL2", "codex"),
        Provider::Claude => ("Q6L2SF6YDW", "com.anthropic.claude-code"),
        Provider::Agy => ("EQHXZ8M8AV", "cli"),
    };
    let verify = |path: &Path, name: &str| -> Result<()> {
        let requirement = format!(
            r#"-R=identifier "{name}" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "{team}""#
        );
        let (status, _) = providers::bounded_inspection(
            Command::new("/usr/bin/codesign")
                .env_clear()
                .current_dir("/")
                .args(["--verify", "--strict", &requirement])
                .arg(path),
            "Verify provider publisher",
            std::time::Duration::from_secs(8),
        )?;
        ensure!(status.success(), "Couldn’t verify the publisher. Install the provider’s official Mac release and check again.");
        Ok(())
    };
    let path = &cli.executable.canonical_path;
    ensure!(
        path.is_absolute()
            && providers::provider_fingerprint(cli.provider, path)? == cli.executable,
        providers::ProviderFilesChanged
    );
    verify(path, identifier)?;
    if cli.provider == Provider::Codex {
        for name in providers::codex::PACKAGE_HELPERS {
            ensure!(
                cli.executable.helper_sha256.contains_key(name),
                "Install the complete Codex package, including both helpers."
            );
            verify(&path.with_file_name(name), name)?;
        }
    }
    ensure!(
        providers::provider_executable_version(cli.provider, path)? == cli.executable_version,
        providers::ProviderFilesChanged
    );
    Ok(())
}

impl Catalog {
    pub(crate) fn local_checks_enabled(&self) -> bool {
        self.snapshot
            .read()
            .is_ok_and(|s| !s.settings.local_checks_disabled)
    }

    pub(crate) fn inspect_local(&self, cli: &ProviderInstallation) -> Result<()> {
        self.inspect_scopes(cli, None)
    }

    // A new profile or separately launched bridge may have no prior desktop preview.
    pub(crate) fn inspect_feature(&self, cli: &ProviderInstallation, scope: &str) -> Result<()> {
        self.inspect_scopes(cli, Some(scope))
    }

    fn inspect_scopes(&self, cli: &ProviderInstallation, only: Option<&str>) -> Result<()> {
        if !cfg!(target_os = "macos") {
            return Ok(());
        }
        let _one_check = self.checking.lock().map_err(|_| anyhow!(INVALID_CACHE))?;
        let provider = cli.provider;
        let version = &cli.executable_version;
        let scopes = if let Some(scope) = only {
            vec![scope.to_owned()]
        } else {
            let mut scopes = vec!["diagnostics".to_owned(), "writer".to_owned()];
            scopes.extend(TRIP_ROLES.map(|role| format!("trip:{role}")));
            scopes
        };
        let mut candidates = Vec::new();
        let profile = reusable_profile(provider)?;
        for scope in scopes {
            if validate_profile(provider, version, profile, &scope).is_err() {
                continue;
            }
            let entry = Entry {
                provider,
                version: version.clone(),
                profile: profile.into(),
                scope,
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                sha256: cli
                    .executable
                    .sha256
                    .clone()
                    .context("Missing provider fingerprint")?,
                helpers: cli.executable.helper_sha256.clone(),
            };
            let current = self.snapshot.read().map_err(|_| anyhow!(INVALID_CACHE))?;
            if current.permits_local(&entry)
                && !current.local.iter().any(|old| {
                    old.provider == provider
                        && old.version == *version
                        && old.scope == entry.scope
                        && old.sha256 == entry.sha256
                        && old.helpers == entry.helpers
                })
            {
                candidates.push(entry);
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        verify_publisher(cli)?;
        let mut failed = None;
        match provider {
            Provider::Claude | Provider::Agy => {
                // Account inspection and task execution use different commands.
                // A change to one must not revoke the other.
                for diagnostics in [true, false] {
                    let matches = |e: &Entry| (e.scope == "diagnostics") == diagnostics;
                    if candidates.iter().any(matches) {
                        let result = if provider == Provider::Claude {
                            providers::claude::check_local_compatibility(cli, diagnostics)
                        } else {
                            providers::agy::check_local_compatibility(cli, diagnostics)
                        };
                        if let Err(error) = result {
                            candidates.retain(|e| !matches(e));
                            failed = Some(error);
                        }
                    }
                }
            }
            Provider::Codex => {
                failed = check_codex_scopes(&mut candidates, |scope| {
                    providers::codex::check_local_compatibility(cli, scope)
                });
            }
        }
        ensure!(
            providers::provider_fingerprint(provider, &cli.executable.canonical_path)?
                == cli.executable,
            providers::ProviderFilesChanged
        );
        let mut current = self.snapshot.write().map_err(|_| anyhow!(INVALID_CACHE))?;
        candidates.retain(|e| current.permits_local(e));
        if !candidates.is_empty() {
            for entry in candidates {
                current.local.retain(|e| {
                    e.provider != provider || e.version != *version || e.scope != entry.scope
                });
                current.local.push(entry);
            }
            if only.is_none() {
                let hints = &mut current.settings.previously_checked;
                hints.retain(|old| old.provider != provider || old.executable_version != *version);
                hints.insert(0, cli.clone());
                hints.truncate(12);
                self.persist_settings(&current.settings)?;
            }
        }
        if let Some(error) = failed {
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn recheck_previous(&self, cancelled: impl Fn() -> bool) {
        let Ok(current) = self.snapshot.read() else {
            return;
        };
        if current.damaged || current.settings.local_checks_disabled {
            return;
        }
        let hints = current.settings.previously_checked.clone();
        drop(current);
        for cli in hints {
            if cancelled() {
                break;
            }
            if !cli.executable.canonical_path.is_file() {
                continue;
            }
            if self.inspect_local(&cli).is_err() {
                tracing::info!(provider = %cli.provider, "Check the provider again before starting affected tasks");
            }
        }
    }

    pub(crate) fn local_scopes(&self, cli: &ProviderInstallation) -> Vec<String> {
        let Ok(current) = self.snapshot.read() else {
            return vec![];
        };
        current
            .local
            .iter()
            .filter(|e| {
                e.provider == cli.provider
                    && e.version == cli.executable_version
                    && cli.executable.sha256.as_ref() == Some(&e.sha256)
                    && cli.executable.helper_sha256 == e.helpers
                    && current.permits_local(e)
            })
            .map(|e| e.scope.clone())
            .collect()
    }
}

fn download() -> Result<Vec<u8>> {
    // No login, project identifiers, shell configuration, cookies or inherited proxy secrets.
    let mut child = Command::new("/usr/bin/curl")
        .env_clear()
        .args([
            "-q",
            "--fail",
            "--silent",
            "--location",
            "--max-redirs",
            "4",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "5",
            "--max-time",
            "15",
            "--max-filesize",
            &LIMIT.to_string(),
            URL,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .context(UNAVAILABLE)?;
    let mut bytes = Vec::new();
    let result = child
        .stdout
        .take()
        .context(UNAVAILABLE)?
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes);
    let status = child.wait().context(UNAVAILABLE)?;
    ensure!(
        result.is_ok() && status.success() && bytes.len() <= LIMIT,
        UNAVAILABLE
    );
    Ok(bytes)
}

pub(crate) async fn automatic(catalog: Catalog, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut timer = tokio::time::interval(std::time::Duration::from_secs(3600));
    loop {
        tokio::select! {
            _=timer.tick()=>{
                if catalog.due() {
                    let worker=catalog.clone();
                    let _=tokio::task::spawn_blocking(move || worker.update(None)).await;
                }
            }
            _=shutdown.changed()=>break,
        }
    }
}

pub(crate) fn request(
    bundles: &BundleSet,
    action: &str,
    body: serde_json::Value,
) -> Result<Status> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Import {
        envelope: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Preferences {
        automatic: bool,
        local_checks: Option<bool>,
    }
    let catalog = bundles
        .catalog()
        .context("Compatibility updates are unavailable in this service.")?;
    match action {
        "status" => (),
        "refresh" if body == serde_json::json!({}) => catalog.update(None)?,
        "import" => catalog.update(Some(
            &serde_json::from_value::<Import>(body)
                .context("Choose a signed catalog.")?
                .envelope,
        ))?,
        "settings" => {
            let preferences = serde_json::from_value::<Preferences>(body)
                .context("Select an update preference.")?;
            catalog.set_preferences(preferences.automatic, preferences.local_checks)?
        }
        _ => bail!("Unknown compatibility request."),
    }
    let state = catalog
        .snapshot
        .read()
        .map_err(|_| anyhow!(INVALID_CACHE))?;
    let current = state.current();
    Ok(Status {
        sequence: current.map(|p| p.sequence),
        updated_at: state.settings.updated_at,
        last_checked_at: state.settings.last_checked_at,
        automatic: state.settings.automatic,
        local_checks: !state.settings.local_checks_disabled,
        expired: current.is_some_and(|p| p.check_time(Utc::now()).is_err()),
        expires_at: current.map(|p| p.expires_at),
        problem: state.settings.problem.clone().or_else(|| {
            state.skipped.iter().any(|e| !e.retired()).then(|| {
                "Some entries require a newer version of AgentPane. Check for an app update.".into()
            })
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_compatibility::PolicyMode;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::{json, Value};

    const INSTALLED: &str = "2.1.352 (Claude Code)";
    const PROFILE: &str = "2.1.351 (Claude Code)";

    fn example(sequence: u64) -> Value {
        let now = Utc::now();
        json!({"schema":1,"sequence":sequence,"issued_at":now-chrono::Duration::minutes(2),
            "expires_at":now+chrono::Duration::days(1),
            "entries":[{"provider":"claude","version":INSTALLED,"profile":PROFILE,"scope":"writer",
                "os":"macos","arch":"aarch64","sha256":"c".repeat(64)}],
            "revoked_versions":[],"revoked_digests":[]})
    }

    fn signed(data: &Value) -> (Vec<u8>, String) {
        let key = SigningKey::from_bytes(&[31u8; 32]);
        let public = key.verifying_key().to_bytes();
        let body = serde_json::to_vec(data).unwrap();
        let mut message = format!("DSSEv1 {} {} {} ", TYPE.len(), TYPE, body.len()).into_bytes();
        message.extend_from_slice(&body);
        let signature = key.sign(&message);
        let bytes=serde_json::to_vec(&json!({"payloadType":TYPE,"payload":STANDARD.encode(body),
            "signatures":[{"keyid":hex::encode(Sha256::digest(public)),"sig":STANDARD.encode(signature.to_bytes())}]})).unwrap();
        (bytes, hex::encode(public))
    }

    #[test]
    fn workspace_switch_preserves_stronger_signed_withdrawals_on_return_and_clear() -> Result<()> {
        let home = std::env::temp_dir().join(format!("agentpane-carry-{}", uuid::Uuid::new_v4()));
        let original = home.join("old");
        let fresh = home.join("new");
        let (first, keys) = signed(&example(1));
        let mut next = example(2);
        next["entries"] = json!([]);
        next["revoked_versions"] = json!([{"provider":"claude","version":PROFILE}]);
        next["revoked_digests"] = json!(["a".repeat(64)]);
        let second = signed(&next).0;
        Catalog::load(&original, &keys)?.install(&first, &keys)?;
        carry_verified(&original, &fresh, &keys)?;
        assert_eq!(std::fs::read(fresh.join("state").join(CACHE))?, first);
        Catalog::load(&fresh, &keys)?.install(&second, &keys)?;
        carry_verified(&fresh, &original, &keys)?;
        carry_verified(&original, &original, &keys)?;
        carry_verified(&original, &fresh, &keys)?;
        for path in [&original, &fresh] {
            let loaded = Catalog::load(path, &keys)?;
            assert!(loaded.install(&first, &keys).is_err());
            assert!(loaded.install(&signed(&example(3)).0, &keys).is_err());
            assert!(loaded
                .profile_version(Provider::Claude, PROFILE, "writer")
                .is_none());
            assert_eq!(std::fs::read(path.join("state").join(CACHE))?, second);
        }
        std::fs::write(fresh.join("state").join(CACHE), b"damaged")?;
        assert!(carry_verified(&fresh, &original, &keys).is_err());
        assert_eq!(std::fs::read(original.join("state").join(CACHE))?, second);
        std::fs::remove_dir_all(home)?;
        Ok(())
    }

    #[test]
    fn retired_signed_scope_keeps_pins_and_withdrawals_without_granting_access() -> Result<()> {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut data = example(1);
        let version = "codex-cli 0.179.0";
        let retired = json!({
            "provider":"codex", "version":version, "profile":"codex-cli 0.170.0",
            "scope":"conversation", "os":"macos", "arch":"aarch64", "sha256":"a".repeat(64)
        });
        data["entries"]
            .as_array_mut()
            .unwrap()
            .push(retired.clone());
        data["revoked_versions"] = json!([{"provider":"codex", "version":"codex-cli 0.177.4"}]);
        let (bytes, key) = signed(&data);
        let verified = verify(&bytes, &key)?;
        verified.payload.check_profiles(true)?;
        assert!(verified.payload.check_profiles(false).is_err());
        Catalog::load(&root, &key)?.install(&bytes, &key)?;
        let catalog = Catalog::load(&root, &key)?;
        let bundles = BundleSet::embedded().with_catalog(catalog.clone());
        let status = request(&bundles, "status", Value::Null)?;
        assert_eq!(status.sequence, Some(1));
        assert!(status.problem.is_none());
        assert_eq!(std::fs::read(root.join("state").join(CACHE))?, bytes);
        assert!(catalog.versions(Provider::Codex, "conversation").is_empty());
        assert!(catalog
            .check_artifact(
                Provider::Codex,
                version,
                "conversation",
                &"a".repeat(64),
                &BTreeMap::new(),
            )
            .is_err());
        assert!(catalog
            .profile_version(Provider::Codex, "codex-cli 0.177.4", "writer")
            .is_none());
        let mut local: Entry = serde_json::from_value(retired)?;
        local.scope = "diagnostics".into();
        local.profile = "codex-cli 0.178.0".into();
        assert!(catalog.snapshot.read().unwrap().permits_local(&local));
        local.sha256 = "b".repeat(64);
        assert!(!catalog.snapshot.read().unwrap().permits_local(&local));
        for (field, value) in [
            ("version", "codex-cli 0.179.0-beta"),
            ("profile", "codex-cli 0.178.0"),
        ] {
            let mut invalid = data.clone();
            invalid["entries"][1][field] = json!(value);
            assert!(verify(&signed(&invalid).0, &key)?
                .payload
                .check_profiles(true)
                .is_err());
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn losing_the_manager_terminal_only_removes_that_role() -> Result<()> {
        let mut candidates = Vec::new();
        for scope in ["trip:manager", "trip:explorer", "writer"] {
            let mut entry: Entry = serde_json::from_value(example(1)["entries"][0].clone())?;
            entry.provider = Provider::Codex;
            entry.scope = scope.to_owned();
            candidates.push(entry);
        }
        assert!(check_codex_scopes(&mut candidates, |scope| match scope {
            "trip:manager" => bail!(providers::codex::MissingManagerTerminal),
            "trip:explorer" => Ok(()),
            _ => panic!("The worker check already covered writing"),
        })
        .is_none());
        let scopes =
            |entries: &[Entry]| entries.iter().map(|e| e.scope.clone()).collect::<Vec<_>>();
        assert_eq!(scopes(&candidates), ["trip:explorer", "writer"]);
        assert!(check_codex_scopes(&mut candidates, |scope| match scope {
            "writer" => Ok(()),
            _ => bail!("unavailable"),
        })
        .is_some());
        assert_eq!(scopes(&candidates), ["writer"]);
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn local_checks_respect_settings_signed_builds_and_withdrawals() -> Result<()> {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(root.join("state"))?;
        let mut data = example(1);
        let entry: Entry = serde_json::from_value(data["entries"][0].clone())?;
        let (_, key) = signed(&data);
        let catalog = Catalog::load(&root, &key)?;
        catalog.snapshot.write().unwrap().local.push(entry.clone());
        let writer = |digest: &str| {
            catalog.check_artifact(
                Provider::Claude,
                INSTALLED,
                "writer",
                digest,
                &BTreeMap::new(),
            )
        };
        assert_eq!(writer(&entry.sha256)?, PROFILE);
        assert!(catalog
            .require_first_use_mapping(
                Provider::Claude,
                INSTALLED,
                PROFILE,
                "writer",
                &entry.sha256,
                &entry.helpers,
            )
            .is_err());
        assert!(writer(&"a".repeat(64)).is_err());
        assert!(catalog
            .versions(Provider::Claude, "trip:manager")
            .is_empty());
        catalog.set_preferences(false, Some(false))?;
        assert!(writer(&entry.sha256).is_err());
        catalog.set_preferences(false, Some(true))?;
        assert_eq!(writer(&entry.sha256)?, PROFILE);
        // A future signed adapter pins its scope even though we cannot use it.
        data["entries"][0]["profile"] = json!("future");
        catalog.install(&signed(&data).0, &key)?;
        assert!(writer(&entry.sha256).is_err());
        data["sequence"] = json!(2);
        data["entries"][0]["scope"] = json!("diagnostics");
        data["entries"][0]["sha256"] = json!("d".repeat(64));
        catalog.install(&signed(&data).0, &key)?;
        assert!(writer(&entry.sha256).is_err());
        data["sequence"] = json!(3);
        data["entries"] = json!([]);
        data["revoked_digests"] = json!([entry.sha256]);
        catalog.install(&signed(&data).0, &key)?;
        assert!(writer(&entry.sha256).is_err());
        catalog.set_preferences(false, Some(false))?;
        let settings = root.join("state").join(PREFERENCES);
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&settings)?)?;
        saved["previously_checked"] = json!([{"stale": true}]);
        std::fs::write(&settings, serde_json::to_vec(&saved)?)?;
        std::fs::remove_file(root.join("state").join(CACHE))?;
        let restored = Catalog::load(&root, &key)?;
        assert!(!restored.local_checks_enabled());
        assert!(restored.install(&signed(&example(1)).0, &key).is_err());
        restored.install(&signed(&data).0, &key)?;
        assert!(restored.versions(Provider::Claude, "writer").is_empty());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn reserved_permissions_require_the_current_mapping_and_unchanged_files() -> Result<()> {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&root)?;
        let exe = root.join("claude");
        std::fs::write(&exe, "abc")?;
        let image = crate::providers::executable_fingerprint(&exe)?;
        let mut first = example(1);
        first["entries"][0]["sha256"] = json!(image.sha256);
        let (bytes, key) = signed(&first);
        let catalog = Catalog::load(&root, &key)?;
        catalog.install(&bytes, &key)?;
        let bundles = BundleSet::embedded().with_catalog(catalog.clone());
        let writer =
            bundles.resolve_policy(Provider::Claude, INSTALLED, PolicyMode::SingleAgentWriter)?;
        let frozen = crate::providers::SingleAgentNativeIdentity {
            provider: Provider::Claude,
            executable: image.clone(),
            executable_version: INSTALLED.into(),
            account_identity: None,
            config_identity: json!({}),
            security_policy: json!({}),
            hook_revision: "fixture".into(),
            policy_binding_hash: writer.effective_hash,
        };
        let db = rusqlite::Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE sessions(id TEXT,role_generation_id TEXT,transcript_epoch TEXT,
            provider TEXT,executable_version TEXT,capability_identity_json TEXT,
            capability_key TEXT,validation_cell TEXT,setup_permit_id TEXT,first_use_id TEXT,
            launch_config_json TEXT NOT NULL);
            CREATE TABLE capabilities(config_hash TEXT,provider TEXT,executable_version TEXT,
                role TEXT,mode TEXT,status TEXT);
            CREATE TABLE role_generations(id TEXT,provider TEXT,role TEXT);
            INSERT INTO role_generations VALUES ('g','claude','single_agent');",
        )?;
        let launch = json!({"supervised_git": crate::providers::supervised_key(&())?}).to_string();
        db.execute(
            "INSERT INTO sessions VALUES ('s','g','epoch','claude',?1,NULL,'writer',NULL,NULL,NULL,?2)",
            rusqlite::params![INSTALLED, launch],
        )?;
        let current = || {
            crate::providers::require_session_profile(&db, &bundles, "s", "epoch", Provider::Claude)
        };
        assert!(current().is_err());
        let prior =
            bundles.resolve_policy(Provider::Claude, PROFILE, PolicyMode::SingleAgentWriter)?;
        let stale = crate::providers::SingleAgentNativeIdentity {
            executable_version: PROFILE.into(),
            policy_binding_hash: prior.effective_hash,
            ..frozen.clone()
        };
        let profile = crate::workflow::SingleAgentProfileIdentity {
            provider: Provider::Claude,
            policy_hash: "policy",
            adapter_hash: "adapter",
            profile_hash: "project",
            prepared_scope_hash: "scope",
        };
        assert_ne!(
            crate::workflow::single_agent_capability_key(&profile, &stale)?,
            crate::workflow::single_agent_capability_key(&profile, &frozen)?,
        );
        db.execute(
            "UPDATE sessions SET capability_identity_json=?1",
            [serde_json::to_string(&stale)?],
        )?;
        // Even the correct installed bytes cannot reuse a proof issued for
        // the original release of the same compiled writer policy.
        assert!(current()
            .unwrap_err()
            .to_string()
            .contains("support changed"));
        db.execute(
            "UPDATE sessions SET capability_identity_json=?1",
            [serde_json::to_string(&frozen)?],
        )?;
        for invalid in [json!({}), json!({"supervised_git":"stale"})] {
            db.execute(
                "UPDATE sessions SET launch_config_json=?1",
                [invalid.to_string()],
            )?;
            assert!(current().is_err());
        }
        db.execute("UPDATE sessions SET launch_config_json=?1", [launch])?;
        assert_eq!(current()?, PROFILE);
        let recorded = serde_json::to_value(&frozen)?;
        crate::providers::require_recorded_profile(&bundles, &recorded)?;
        let mut second = example(2);
        second["entries"] = json!([]);
        second["revoked_digests"] = json!([image.sha256]);
        catalog.install(&signed(&second).0, &key)?;
        assert!(current().is_err());
        assert!(crate::providers::require_recorded_profile(&bundles, &recorded).is_err());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn task_grants_use_the_owner_current_policy_through_withdrawal() -> Result<()> {
        use crate::store::Store;
        use crate::workflow::task_access::signed::{
            queue, queued_current, request_start, running_current, start_running,
        };

        let owner = |name: &str| -> Result<_> {
            let (root, cleanup) = crate::checks::temp_root(name);
            std::fs::create_dir_all(root.join("state"))?;
            let (bytes, key) = signed(&example(1));
            let catalog = Catalog::load(&root, &key)?;
            catalog.install(&bytes, &key)?;
            let path = root.join("state/state.sqlite3");
            let mut store = Store::open(&path)?;
            store.compatibility_bundles =
                Arc::new(BundleSet::embedded().with_catalog(catalog.clone()));
            let reader = store.independent_reader()?;
            assert!(Arc::ptr_eq(
                &store.compatibility_bundles,
                &reader.compatibility_bundles
            ));
            let mut unmapped = Store::open_current_readonly(&path)?;
            let empty = Catalog::load(&root.join("unmapped"), &key)?;
            unmapped.compatibility_bundles = Arc::new(BundleSet::embedded().with_catalog(empty));
            Ok((store, reader, unmapped, catalog, cleanup))
        };
        let withdraw = |catalog: &Catalog, version: &str| -> Result<()> {
            let mut data = example(2);
            data["entries"] = json!([]);
            data["revoked_versions"] = json!([{"provider":"claude","version":version}]);
            let (bytes, key) = signed(&data);
            catalog.install(&bytes, &key)
        };
        let none = || Ok(());

        for (version, when_eligible, stage) in [
            (INSTALLED, false, "queued"),
            (INSTALLED, false, "hash"),
            (INSTALLED, false, "bind"),
            (INSTALLED, false, "running"),
            (INSTALLED, true, "queued"),
            (INSTALLED, true, "bind"),
            (INSTALLED, true, "running"),
            (PROFILE, false, "running"),
            (PROFILE, true, "running"),
        ] {
            let (store, reader, unmapped, catalog, _cleanup) = owner("signed-task-grant")?;
            let compiled = version == PROFILE;
            assert!(queue(&store, Some("2.1.325 (Claude Code)"), when_eligible).is_err());
            queue(&store, Some(version), when_eligible)?;
            assert!(queued_current(&store)? && queued_current(&reader)?);
            assert_eq!(queued_current(&unmapped)?, compiled);
            if stage == "queued" {
                withdraw(&catalog, version)?;
                assert!(!queued_current(&store)? && !queued_current(&reader)?);
                assert!(request_start(&store, none).is_err());
                continue;
            }
            if when_eligible {
                // This grant starts itself, so a separate Start stays refused.
                assert!(request_start(&store, none).is_err());
            } else {
                let requested = request_start(&store, || match stage {
                    "hash" => withdraw(&catalog, version),
                    _ => Ok(()),
                });
                if stage == "hash" {
                    assert!(requested.is_err());
                    continue;
                }
                requested?;
                assert!(queued_current(&store)? && queued_current(&reader)?);
            }
            let started = start_running(&store, || match stage {
                "bind" => withdraw(&catalog, version),
                _ => Ok(()),
            });
            if stage == "bind" {
                assert!(started.is_err());
                assert!(!queued_current(&store)? && !queued_current(&reader)?);
                continue;
            }
            started?;
            assert!(running_current(&store)? && running_current(&reader)?);
            assert_eq!(running_current(&unmapped)?, compiled);
            withdraw(&catalog, version)?;
            assert!(!running_current(&store)? && !running_current(&reader)?);
            assert_eq!(running_current(&unmapped)?, compiled);
        }

        // TRIP grants require six roles. Each launch checks its own signed role scope.
        let (store, reader, _, catalog, _cleanup) = owner("signed-trip-grant")?;
        queue(&store, None, false)?;
        withdraw(&catalog, INSTALLED)?;
        assert!(store
            .compatibility_bundles
            .resolve(
                Provider::Claude,
                INSTALLED,
                crate::domain::RoleKind::Manager
            )
            .is_err());
        request_start(&store, none)?;
        start_running(&store, none)?;
        assert!(running_current(&store)? && running_current(&reader)?);
        Ok(())
    }

    #[test]
    fn trust_comes_from_app_and_covers_the_exact_bytes() {
        let mut data = example(1);
        let (bytes, key) = signed(&data);
        assert!(verify(&bytes, &key).is_ok());
        assert!(verify(&bytes, KEYS).is_err());
        let mut env: Value = serde_json::from_slice(&bytes).unwrap();
        for (field, value) in [
            ("payloadType", json!("application/json")),
            (
                "payload",
                json!(STANDARD.encode(serde_json::to_string_pretty(&data).unwrap())),
            ),
            ("public_key", json!(key)),
        ] {
            let mut changed = env.clone();
            changed[field] = value;
            assert!(verify(&serde_json::to_vec(&changed).unwrap(), &key).is_err());
        }
        env["signatures"][0]["sig"] = json!(STANDARD.encode([0u8; 64]));
        assert!(verify(&serde_json::to_vec(&env).unwrap(), &key).is_err());
        data["entries"][0]["arguments"] = json!(["--unsafe"]);
        assert!(verify(&signed(&data).0, &key).is_err());
        assert!(verify(&vec![0; LIMIT + 1], &key).is_err());
    }

    #[test]
    fn cached_updates_are_instance_scoped_and_cannot_undo_withdrawals() -> Result<()> {
        let root = std::env::temp_dir().join(format!("agentpane-catalog-{}", uuid::Uuid::new_v4()));
        let (first, key) = signed(&example(1));
        let catalog = Catalog::load(&root, &key)?;
        let bundles = BundleSet::embedded().with_catalog(catalog.clone());
        let status = |b: &BundleSet| request(b, "status", Value::Null);
        assert!(!catalog.due());
        assert_eq!(status(&bundles)?.sequence, None);
        assert!(request(
            &bundles,
            "import",
            json!({"envelope":std::str::from_utf8(&first)?})
        )
        .is_err());
        assert!(request(&bundles, "settings", json!({"automatic":true}))?.automatic);
        assert!(catalog.due());
        catalog.install(&first, &key)?;
        assert_eq!(status(&bundles)?.sequence, Some(1));
        assert!(Catalog::load(&root.join("another"), &key)?
            .versions(Provider::Claude, "writer")
            .is_empty());
        let mode = PolicyMode::SingleAgentWriter;
        let baseline = BundleSet::embedded().resolve_policy(Provider::Claude, PROFILE, mode)?;
        assert_eq!(
            bundles
                .resolve_policy(Provider::Claude, PROFILE, mode)?
                .effective_hash,
            baseline.effective_hash
        );
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            let installed = bundles.resolve_policy(Provider::Claude, INSTALLED, mode)?;
            assert_ne!(installed.effective_hash, baseline.effective_hash);
            assert!(bundles
                .resolve(
                    Provider::Claude,
                    INSTALLED,
                    crate::domain::RoleKind::Manager
                )
                .is_err());
            catalog.check_artifact(
                Provider::Claude,
                INSTALLED,
                "writer",
                &"c".repeat(64),
                &BTreeMap::new(),
            )?;
            assert!(catalog
                .check_artifact(
                    Provider::Claude,
                    INSTALLED,
                    "writer",
                    &"b".repeat(64),
                    &BTreeMap::new()
                )
                .is_err());
        }
        let mut second = example(2);
        // A future adapter cannot grant access here or prevent unrelated revocations.
        second["entries"][0]["profile"] = json!("2.1.353 (Claude Code)");
        second["entries"][0]["version"] = json!("2.1.354 (Claude Code)");
        second["revoked_versions"] = json!([{"provider":"claude","version":PROFILE}]);
        second["revoked_digests"] = json!(["a".repeat(64)]);
        let next = signed(&second).0;
        assert!(verify(&next, &key)?.payload.check_profiles(true).is_err());
        catalog.install(&next, &key)?;
        assert!(catalog.versions(Provider::Claude, "writer").is_empty());
        assert!(status(&bundles)?.problem.is_some());
        catalog.set_preferences(false, None)?;
        let loaded = Catalog::load(&root, &key)?;
        loaded.install(&next, &key)?;
        assert!(loaded.install(&first, &key).is_err());
        assert!(loaded.install(&signed(&example(2)).0, &key).is_err());
        assert!(loaded.install(&signed(&example(3)).0, &key).is_err());
        assert!(loaded
            .profile_version(Provider::Claude, PROFILE, "writer")
            .is_none());
        assert!(loaded
            .check_artifact(
                Provider::Claude,
                INSTALLED,
                "writer",
                &"c".repeat(64),
                &BTreeMap::new()
            )
            .is_err());
        assert!(loaded
            .check_artifact(
                Provider::Codex,
                "codex-cli 0.178.0",
                "writer",
                &"b".repeat(64),
                &BTreeMap::from([("helper".into(), "a".repeat(64))])
            )
            .is_err());
        std::fs::remove_file(root.join("state").join(CACHE))?;
        let damaged = Catalog::load(&root, &key)?;
        assert!(damaged
            .profile_version(Provider::Claude, PROFILE, "writer")
            .is_none());
        assert!(damaged.install(&first, &key).is_err());
        damaged.install(&next, &key)?;
        assert!(damaged
            .profile_version(Provider::Codex, "codex-cli 0.178.0", "writer")
            .is_some());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn expired_catalog_blocks_new_access_and_honors_revocations() -> Result<()> {
        let root = std::env::temp_dir().join(format!("agentpane-expiry-{}", uuid::Uuid::new_v4()));
        let mut expired = example(1);
        expired["expires_at"] = json!(Utc::now() - chrono::Duration::seconds(30));
        expired["revoked_versions"] = json!([{"provider":"agy","version":"1.6.0"}]);
        expired["revoked_digests"] = json!(["a".repeat(64)]);
        let (bytes, key) = signed(&expired);
        crate::config::atomic_write_mode(&root.join("state").join(CACHE), &bytes, Some(0o600))?;
        let catalog = Catalog::load(&root, &key)?;
        assert!(catalog.install(&bytes, &key).is_err());
        assert!(catalog.versions(Provider::Claude, "writer").is_empty());
        let check = |digest: &str, helpers: &BTreeMap<String, String>| {
            catalog.check_artifact(Provider::Claude, PROFILE, "writer", digest, helpers)
        };
        let allowed = "b".repeat(64);
        let removed = "a".repeat(64);
        check(&allowed, &BTreeMap::new())?;
        assert!(check(&removed, &BTreeMap::new()).is_err());
        assert!(check(&allowed, &BTreeMap::from([("helper".into(), removed)])).is_err());
        assert!(catalog
            .profile_version(Provider::Agy, "1.6.0", "writer")
            .is_none());
        let mut future = example(2);
        future["issued_at"] = json!(Utc::now() + chrono::Duration::minutes(1));
        assert!(verify(&signed(&future).0, &key)?
            .payload
            .check_time(Utc::now())
            .is_err());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
