use crate::config::InstancePaths;
use crate::control::{self, ControlRequest};
use crate::database::InstanceLock;
use crate::store::Store;
use anyhow::{anyhow, bail, Context, Result};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::CStr;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod installation;
mod inventory;
mod launchctl;
pub(crate) mod ownership;
mod removal;
pub(crate) mod reset;
mod reset_state;
#[cfg(test)]
pub(crate) mod reset_tests;
pub(crate) mod shutdown;

pub(crate) use installation::inspect_installation;
use launchctl::{checked_launchctl, launchctl_before};

const RECORD_LIMIT: u64 = 64 * 1024;
const EXECUTABLE_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct OwnedFile {
    path: PathBuf,
    hash: String,
    mode: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u8,
    uid: u32,
    root: PathBuf,
    generation: String,
    revision: u64,
    desired_running: bool,
    login_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    login_pending: Option<LoginOperation>,
    files: Vec<OwnedFile>,
    login_file: OwnedFile,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingInstall {
    previous: Option<Manifest>,
    next: Manifest,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LoginOperation {
    Enable,
    Disable,
}

impl LoginOperation {
    fn enabled(self) -> bool {
        self == Self::Enable
    }

    fn command(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledStopBinding {
    generation: String,
    revision: u64,
    incarnation: Option<String>,
}

struct Layout {
    paths: InstancePaths,
    home: PathBuf,
    directory: PathBuf,
    lifecycle: PathBuf,
    manifest: PathBuf,
    pending: PathBuf,
    login: PathBuf,
    label: String,
    uid: u32,
}

#[derive(Debug, Serialize)]
pub struct ServiceStatus {
    pub instance_key: String,
    pub data_dir: PathBuf,
    pub diagnostics: PathBuf,
    pub installed: bool,
    pub has_workspace_data: bool,
    pub login_enabled: bool,
    pub login_pending: Option<LoginOperation>,
    pub desired_running: bool,
    pub generation: Option<String>,
    pub pending_installation: bool,
    pub observed: String,
    pub incarnation: Option<String>,
    pub installed_executable_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_state: Option<StartupState>,
    #[serde(skip)]
    revision: Option<u64>,
    #[serde(skip)]
    pid: Option<u32>,
}

enum LaunchJob {
    Inactive,
    Active(Option<u32>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupState {
    Starting,
    Exited,
    NotLoaded,
    Unavailable,
}

// Explicitly release the advisory lock even if a concurrent process launch
// briefly inherited another descriptor for the same open file.
struct AdvisoryLock(File);
impl Drop for AdvisoryLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

pub(crate) fn owner_identity() -> Result<(PathBuf, String, u32)> {
    let uid = unsafe { libc::geteuid() };
    if uid == 0 {
        bail!("Run AgentPane as the signed-in user, not root")
    }
    let mut buffer = vec![0_u8; 16 * 1024];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut found = std::ptr::null_mut();
    // getpwuid_r owns no pointers beyond buffer's lifetime; copy both fields.
    let code = unsafe {
        libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    };
    if code != 0 || found.is_null() {
        bail!("Cannot resolve the current user's home directory")
    }
    let entry = unsafe { entry.assume_init() };
    if entry.pw_dir.is_null() || entry.pw_name.is_null() {
        bail!("User identity is incomplete")
    }
    let home = PathBuf::from(unsafe { CStr::from_ptr(entry.pw_dir) }.to_str()?);
    let user = unsafe { CStr::from_ptr(entry.pw_name) }
        .to_str()?
        .to_owned();
    let home = fs::canonicalize(home)?;
    let metadata = fs::symlink_metadata(&home)?;
    if !metadata.is_dir() || metadata.uid() != uid {
        bail!("User home is not owned by the current user")
    }
    Ok((home, user, uid))
}

pub(crate) fn environment() -> Result<Vec<(String, String)>> {
    let (home, user, _) = owner_identity()?;
    Ok(vec![
        (
            "HOME".into(),
            home.to_str().context("home path is not UTF-8")?.into(),
        ),
        ("USER".into(), user.clone()),
        ("LOGNAME".into(), user),
        (
            "PATH".into(),
            format!(
                "/opt/homebrew/bin:/usr/local/bin:{}/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
                home.display()
            ),
        ),
        ("TMPDIR".into(), "/private/tmp".into()),
    ])
}

impl Layout {
    fn new(paths: &InstancePaths) -> Result<Self> {
        let (home, _, uid) = owner_identity()?;
        Ok(Self::in_home(paths, home, uid))
    }
    fn in_home(paths: &InstancePaths, home: PathBuf, uid: u32) -> Self {
        let key = paths.root_key();
        let base = home.join("Library/Application Support/AgentPane/Services");
        let directory = base.join(&key);
        let label = format!("com.agentpane.service.{key}");
        Self {
            paths: paths.clone(),
            uid,
            lifecycle: base.join(format!("{key}.lock")),
            manifest: directory.join("current.json"),
            pending: directory.join("pending.json"),
            login: home
                .join("Library/LaunchAgents")
                .join(format!("{label}.plist")),
            directory,
            label,
            home,
        }
    }

    // The lifecycle inode lives outside the removable installation. It is never
    // unlinked, so concurrent commands cannot acquire locks on different inodes.
    fn lock(&self) -> Result<AdvisoryLock> {
        self.lock_mode(false)
    }

    fn lock_mode(&self, wait: bool) -> Result<AdvisoryLock> {
        create_owned_directories(
            &self.home,
            self.lifecycle
                .parent()
                .context("lifecycle parent missing")?,
        )?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&self.lifecycle)?;
        verify_metadata(&file.metadata()?, false, true)?;
        if wait {
            file.lock_exclusive()?;
        } else {
            file.try_lock_exclusive().context(
                "Another service command is in progress; inspect status before retrying",
            )?;
        }
        Ok(AdvisoryLock(file))
    }

    fn generation_dir(&self, generation: &str) -> PathBuf {
        self.directory.join(generation)
    }
    fn executable(&self, manifest: &Manifest) -> PathBuf {
        self.generation_dir(&manifest.generation).join("agentpane")
    }
    fn start_plist(&self, manifest: &Manifest) -> PathBuf {
        self.generation_dir(&manifest.generation)
            .join("start.plist")
    }
    fn target(&self) -> String {
        format!("gui/{}/{}", self.uid, self.label)
    }

    fn dormant_manifest(&self, executable: &[u8]) -> Result<Manifest> {
        let mut manifest = Manifest {
            schema: 1,
            uid: self.uid,
            root: self.paths.root.clone(),
            generation: uuid::Uuid::new_v4().to_string(),
            revision: 1,
            desired_running: false,
            login_enabled: false,
            login_pending: None,
            files: Vec::new(),
            login_file: OwnedFile {
                path: self.login.clone(),
                hash: String::new(),
                mode: 0o600,
            },
        };
        manifest.login_file.hash = hash(&self.plist(&manifest, true)?);
        manifest.files = vec![
            OwnedFile {
                path: self.executable(&manifest),
                hash: hash(executable),
                mode: 0o700,
            },
            OwnedFile {
                path: self.start_plist(&manifest),
                hash: hash(&self.plist(&manifest, false)?),
                mode: 0o600,
            },
        ];
        Ok(manifest)
    }

    fn read_manifest(&self) -> Result<Option<Manifest>> {
        if self.directory.try_exists()? {
            verify_directory_chain(&self.home, &self.directory)?;
            verify_metadata(&fs::symlink_metadata(&self.directory)?, true, true)?;
        }
        let Some(bytes) = read_optional(&self.manifest, RECORD_LIMIT)? else {
            return Ok(None);
        };
        let manifest: Manifest =
            serde_json::from_slice(&bytes).context("Installed service manifest is malformed")?;
        self.validate_manifest(&manifest)?;
        Ok(Some(manifest))
    }

    fn validate_manifest(&self, manifest: &Manifest) -> Result<()> {
        uuid::Uuid::parse_str(&manifest.generation).context("Invalid installed generation")?;
        if manifest.schema != 1
            || manifest.uid != self.uid
            || manifest.root != self.paths.root
            || manifest.files.len() != 2
            || manifest.files[0].path != self.executable(manifest)
            || manifest.files[0].mode != 0o700
            || manifest.files[1].path != self.start_plist(manifest)
            || manifest.files[1].mode != 0o600
            || manifest.login_file.path != self.login
            || manifest.login_file.mode != 0o600
            || manifest.login_file.hash != hash(&self.plist(manifest, true)?)
        {
            bail!("Installed service ownership does not match this instance")
        }
        for file in &manifest.files {
            if file.hash.len() != 64 || !file.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                bail!("Installed service file identity is malformed")
            }
        }
        if hash(&self.plist(manifest, false)?) != manifest.files[1].hash {
            bail!("Installed service launch configuration has changed")
        }
        Ok(())
    }

    fn validate_files(&self, manifest: &Manifest, missing_ok: bool) -> Result<()> {
        verify_directory_chain(&self.home, &self.directory)?;
        let generation = self.generation_dir(&manifest.generation);
        match fs::symlink_metadata(&generation) {
            Ok(metadata) => verify_metadata(&metadata, true, true)?,
            Err(error) if missing_ok && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(())
            }
            Err(error) => return Err(error.into()),
        }
        for entry in fs::read_dir(&generation)? {
            let path = entry?.path();
            if let Some(file) = manifest
                .files
                .iter()
                .find(|file| publish_path(&file.path).as_ref().ok() == Some(&path))
            {
                if !missing_ok
                    || read_optional(&path, EXECUTABLE_LIMIT)?
                        .is_none_or(|bytes| hash(&bytes) != file.hash)
                    || fs::symlink_metadata(&path)?.mode() & 0o777 != file.mode
                {
                    bail!("Unrecognized interrupted generation publication")
                }
            } else if !manifest.files.iter().any(|file| file.path == path) {
                bail!("Unrecognized content in installed generation; no files were removed")
            }
        }
        for file in &manifest.files {
            let bytes = read_optional(&file.path, EXECUTABLE_LIMIT)?;
            match bytes {
                None if missing_ok => {}
                Some(bytes)
                    if hash(&bytes) == file.hash
                        && fs::symlink_metadata(&file.path)?.mode() & 0o777 == file.mode => {}
                _ => bail!(
                    "Installed file is missing or changed: {}",
                    file.path.display()
                ),
            }
        }
        Ok(())
    }

    fn plist(&self, manifest: &Manifest, login: bool) -> Result<Vec<u8>> {
        let strings = |values: Vec<String>| -> String {
            values
                .iter()
                .map(|value| format!("<string>{}</string>", xml(value)))
                .collect()
        };
        let args = strings(vec![
            self.executable(manifest).display().to_string(),
            "service-run".into(),
            "--data-dir".into(),
            self.paths.root.display().to_string(),
            "--generation".into(),
            manifest.generation.clone(),
        ]);
        let env = environment()?
            .iter()
            .map(|(key, value)| format!("<key>{}</key><string>{}</string>", xml(key), xml(value)))
            .collect::<String>();
        Ok(format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\"><plist version=\"1.0\"><dict><key>Label</key><string>{}</string><key>ProgramArguments</key><array>{args}</array><key>WorkingDirectory</key><string>{}</string><key>EnvironmentVariables</key><dict>{env}</dict><key>KeepAlive</key><false/><key>RunAtLoad</key><{}/><key>StandardOutPath</key><string>{}</string><key>StandardErrorPath</key><string>{}</string></dict></plist>", xml(&self.label), xml(&self.home.display().to_string()), if login {"true"} else {"false"}, xml(&self.paths.logs.join("service.log").display().to_string()), xml(&self.paths.logs.join("service-error.log").display().to_string())).into_bytes())
    }

    fn validate_login(&self, manifest: &Manifest) -> Result<()> {
        if let Some(operation) = self.login_state(manifest)?.1 {
            bail!(
                "Login change is unfinished; repeat service login {}",
                operation.command()
            )
        }
        Ok(())
    }

    // Older manifests can omit login_pending while publication is staged.
    fn login_publication_pending(&self) -> Result<bool> {
        match fs::symlink_metadata(publish_path(&self.login)?) {
            Ok(metadata) => {
                verify_metadata(&metadata, false, true)?;
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn login_state(&self, manifest: &Manifest) -> Result<(bool, Option<LoginOperation>)> {
        let bytes = self.read_login()?;
        if let Some(bytes) = &bytes {
            if *bytes != self.plist(manifest, true)? {
                bail!("Login file is not owned by this service generation")
            }
        }
        let enabled = bytes.is_some();
        // Older manifests committed their preference last. A disagreement in
        // that format identifies the interrupted operation by its file effect.
        let pending = manifest.login_pending.or_else(|| {
            (enabled != manifest.login_enabled).then_some(if enabled {
                LoginOperation::Enable
            } else {
                LoginOperation::Disable
            })
        });
        Ok((enabled, pending))
    }

    fn read_login(&self) -> Result<Option<Vec<u8>>> {
        let parent = self.login.parent().context("login parent missing")?;
        if parent.try_exists()? {
            verify_directory_chain(&self.home, parent)?;
        }
        let bytes = read_optional(&self.login, RECORD_LIMIT)?;
        if bytes.is_some() && fs::symlink_metadata(&self.login)?.mode() & 0o777 != 0o600 {
            bail!("Login file permissions differ from the owned installation")
        }
        Ok(bytes)
    }

    fn publish(&self, manifest: &Manifest) -> Result<()> {
        self.validate_manifest(manifest)?;
        synced_write(&self.manifest, &serde_json::to_vec(manifest)?, 0o600)
    }

    fn set_desired_running(&self, manifest: &mut Manifest, desired: bool) -> Result<()> {
        if let Some(bytes) = read_optional(&self.pending, RECORD_LIMIT)? {
            let pending: PendingInstall = serde_json::from_slice(&bytes)?;
            self.validate_manifest(&pending.next)?;
            if let Some(previous) = &pending.previous {
                self.validate_manifest(previous)?;
            }
            if desired
                || manifest.desired_running
                || (&*manifest != &pending.next && Some(&*manifest) != pending.previous.as_ref())
            {
                bail!("Reconcile the pending installation before changing service intent")
            }
        }
        // Stop must preserve the exact committed-next identity during install
        // recovery. Start still advances intent even when it was already true.
        if !desired && !manifest.desired_running {
            return Ok(());
        }
        manifest.desired_running = desired;
        manifest.revision = manifest
            .revision
            .checked_add(1)
            .context("Service intent revision exhausted")?;
        self.publish(manifest)
    }

    fn prepare_login(&self, manifest: &mut Manifest, operation: LoginOperation) -> Result<()> {
        if let Some(pending) = self.login_state(manifest)?.1 {
            if pending != operation {
                bail!(
                    "Login change is unfinished; repeat service login {} first",
                    pending.command()
                )
            }
        }
        if manifest.login_pending.is_none() {
            manifest.login_pending = Some(operation);
            manifest.revision = manifest
                .revision
                .checked_add(1)
                .context("Service intent revision exhausted")?;
            self.publish(manifest)?;
        }
        Ok(())
    }

    fn finish_login(&self, manifest: &mut Manifest, operation: LoginOperation) -> Result<()> {
        if manifest.login_pending != Some(operation) {
            bail!("Login operation changed before publication")
        }
        self.login_state(manifest)?;
        if operation.enabled() {
            create_owned_directories(
                &self.home,
                self.login.parent().context("login parent missing")?,
            )?;
            synced_write(&self.login, &self.plist(manifest, true)?, 0o600)?;
        } else {
            remove_if_present(&self.login)?;
        }
        manifest.login_enabled = operation.enabled();
        manifest.login_pending = None;
        manifest.revision = manifest
            .revision
            .checked_add(1)
            .context("Service intent revision exhausted")?;
        self.publish(manifest)
    }

    fn recorded_incarnation(&self) -> Result<Option<String>> {
        let Some(bytes) = read_owned_optional(&self.paths.instance_file, RECORD_LIMIT, false)?
        else {
            return Ok(None);
        };
        let record: crate::server::InstanceRecord = serde_json::from_slice(&bytes)?;
        if record.data_dir != self.paths.root || record.control_socket != self.paths.control_socket
        {
            bail!("Recorded host belongs to another instance")
        }
        uuid::Uuid::parse_str(&record.boot_id).context("Recorded host incarnation is invalid")?;
        Ok(Some(record.boot_id))
    }

    fn prepare_uninstall(&self) -> Result<InstalledStopBinding> {
        if read_optional(&self.pending, RECORD_LIMIT)?.is_some() {
            bail!("Reconcile pending installation before uninstalling")
        }
        let manifest = self
            .read_manifest()?
            .context("This instance is not installed")?;
        self.validate_removal(&manifest)?;
        Ok(InstalledStopBinding {
            generation: manifest.generation,
            revision: manifest.revision,
            incarnation: self.recorded_incarnation()?,
        })
    }

    fn bound_manifest(&self, binding: &InstalledStopBinding) -> Result<Manifest> {
        let manifest = self
            .read_manifest()?
            .context("Installation changed during uninstall")?;
        if manifest.generation != binding.generation
            || manifest.revision != binding.revision
            || self.recorded_incarnation()? != binding.incarnation
            || read_optional(&self.pending, RECORD_LIMIT)?.is_some()
        {
            bail!("Start, installation, or host changed during uninstall; inspect status before retrying")
        }
        Ok(manifest)
    }

    fn clear_bound_intent(
        &self,
        binding: &InstalledStopBinding,
        host: Option<&str>,
    ) -> Result<InstalledStopBinding> {
        if host.is_some() && binding.incarnation.as_deref() != host {
            bail!("The host changed during uninstall; no stop was requested")
        }
        let mut manifest = self.bound_manifest(binding)?;
        self.set_desired_running(&mut manifest, false)?;
        Ok(InstalledStopBinding {
            revision: manifest.revision,
            ..binding.clone()
        })
    }

    fn validate_removal(&self, manifest: &Manifest) -> Result<()> {
        self.validate_files(manifest, true)?;
        // Cleanup may already have removed the plist before the manifest.
        // Validate remaining bytes but require explicit login changes to finish first.
        self.login_state(manifest)?;
        if let Some(operation) = manifest.login_pending {
            bail!(
                "Login change is unfinished; repeat service login {} before uninstalling",
                operation.command()
            )
        }
        if self.login_publication_pending()? {
            bail!("Login publication is unfinished; repeat its original service login command before uninstalling")
        }
        self.validate_installation_entries(&[manifest], false)
    }

    fn loaded(&self, manifest: &Manifest) -> Result<bool> {
        Ok(self.loaded_job(manifest)?.is_some())
    }

    // A registered launchd job can remain loaded with no live process.
    fn loaded_job(&self, manifest: &Manifest) -> Result<Option<LaunchJob>> {
        self.loaded_job_before(manifest, None)
    }

    fn loaded_job_before(
        &self,
        manifest: &Manifest,
        until: Option<Instant>,
    ) -> Result<Option<LaunchJob>> {
        let (success, output) = launchctl_before(&["print", &self.target()], until)?;
        if !success {
            if output.contains("Could not find service") {
                return Ok(None);
            }
            bail!("Cannot inspect the current login session's service registration")
        }
        let field = |key: &str| {
            output
                .lines()
                .map(str::trim)
                .find_map(|line| line.strip_prefix(key))
        };
        let executable = self.executable(manifest).display().to_string();
        let start = self.start_plist(manifest).display().to_string();
        let login = self.login.display().to_string();
        let arguments = output
            .split("arguments = {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .map(|value| {
                value
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
            });
        let root = self.paths.root.display().to_string();
        if field("program = ") != Some(executable.as_str())
            || !matches!(field("path = "), Some(path) if path == start || path == login)
            || arguments
                != Some(vec![
                    executable.as_str(),
                    "service-run",
                    "--data-dir",
                    root.as_str(),
                    "--generation",
                    manifest.generation.as_str(),
                ])
        {
            bail!("The loaded service label has an unrecognized executable or arguments; refusing to control it")
        }
        let pid = field("pid = ");
        Ok(Some(
            if pid.is_some() || field("state = ") == Some("running") {
                LaunchJob::Active(pid.and_then(|value| value.parse().ok()))
            } else {
                LaunchJob::Inactive
            },
        ))
    }

    fn stopped_owner(&self) -> Result<InstanceLock> {
        acquire_install_owner(&self.paths)
    }

    fn remove_generation(&self, manifest: &Manifest) -> Result<()> {
        self.validate_files(manifest, true)?;
        for file in &manifest.files {
            remove_if_present(&file.path)?;
            remove_if_present(&publish_path(&file.path)?)?;
        }
        let directory = self.generation_dir(&manifest.generation);
        match fs::symlink_metadata(&directory) {
            Ok(metadata) => {
                verify_metadata(&metadata, true, true)?;
                fs::remove_dir(directory)?;
                sync_dir(&self.directory)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn validate_installation_entries(&self, manifests: &[&Manifest], pending: bool) -> Result<()> {
        for entry in fs::read_dir(&self.directory)? {
            let path = entry?.path();
            if path == self.manifest
                || (pending && path == self.pending)
                || manifests
                    .iter()
                    .any(|manifest| path == self.generation_dir(&manifest.generation))
            {
                continue;
            }
            if pending && path == publish_path(&self.manifest)? {
                let bytes = read_optional(&path, RECORD_LIMIT)?
                    .context("Interrupted manifest disappeared")?;
                if manifests.iter().any(|manifest| {
                    serde_json::to_vec(manifest).is_ok_and(|expected| expected == bytes)
                }) {
                    continue;
                }
            }
            bail!("Unrecognized or interrupted installation content was retained; reconcile its original command before installing")
        }
        Ok(())
    }

    fn reconcile_pending(&self, executable: &[u8]) -> Result<()> {
        let Some(bytes) = read_optional(&self.pending, RECORD_LIMIT)? else {
            return Ok(());
        };
        let pending: PendingInstall =
            serde_json::from_slice(&bytes).context("Pending installation is malformed")?;
        self.validate_manifest(&pending.next)?;
        if let Some(previous) = &pending.previous {
            self.validate_manifest(previous)?;
        }
        let current = self.read_manifest()?;
        if current.as_ref() != Some(&pending.next) && current != pending.previous {
            bail!("Pending installation does not match the committed generation")
        }
        let mut manifests = vec![&pending.next];
        manifests.extend(pending.previous.as_ref());
        self.validate_installation_entries(&manifests, true)?;
        if hash(executable) != pending.next.files[0].hash {
            bail!("Repeat install using the exact executable that staged the interrupted installation")
        }
        let _instance = acquire_install_owner(&self.paths)?;
        if let Some(previous) = &pending.previous {
            if previous.desired_running {
                bail!("Stop the installed service before replacing it")
            }
            self.validate_files(previous, current.as_ref() == Some(&pending.next))?;
            if let Some(bytes) = self.read_login()? {
                if bytes != self.plist(previous, true)? {
                    bail!("Login file belongs to another generation")
                }
            }
            if self.loaded(previous)? {
                checked_launchctl(&["bootout", &self.target()])?;
            }
        }
        self.validate_files(&pending.next, true)?;
        let directory = self.generation_dir(&pending.next.generation);
        create_owned_directories(&self.home, &directory)?;
        for (file, bytes) in pending
            .next
            .files
            .iter()
            .zip([executable.to_vec(), self.plist(&pending.next, false)?])
        {
            if read_optional(&file.path, EXECUTABLE_LIMIT)?.is_none() {
                synced_write(&file.path, &bytes, file.mode)?;
            }
        }
        self.validate_files(&pending.next, false)?;
        self.publish(&pending.next)?;
        if let Some(previous) = &pending.previous {
            if self.read_login()?.is_some() {
                remove_if_present(&self.login)?;
            }
            self.remove_generation(previous)?;
        }
        remove_if_present(&self.pending)
    }
}

pub(crate) fn acquire_install_owner(paths: &InstancePaths) -> Result<InstanceLock> {
    let lock = InstanceLock::acquire(paths)?;
    if paths.database.try_exists()? {
        crate::database::validate_live_database_family(paths)?;
        shutdown::preflight(paths)?;
        let store = Store::open_current_readonly(&paths.database)?;
        crate::recovery::verify_installed_root_quiescent(&store)?;
    }
    Ok(lock)
}

pub(crate) fn switch_workspace(
    current: &InstancePaths,
    request: reset::Switch<'_>,
    action: Option<reset::Action>,
    operation_id: Option<uuid::Uuid>,
    runtime: &tokio::runtime::Handle,
) -> Result<serde_json::Value> {
    require_macos()?;
    let (home, _, _) = owner_identity()?;
    request.execute(&home, current, action, operation_id, Some(runtime))
}

#[cfg(test)]
fn switch_workspace_in(
    home: &Path,
    current: &InstancePaths,
    destination: &Path,
    create: bool,
    confirm: Option<&str>,
) -> Result<serde_json::Value> {
    reset::Switch {
        destination,
        create,
        confirm,
        selection: reset::Selection::Default,
        journals: None,
    }
    .run(home, current)
}

fn installer_bytes() -> Result<Vec<u8>> {
    let executable = fs::canonicalize(std::env::current_exe()?)?;
    let metadata = fs::metadata(&executable)?;
    if !metadata.is_file() || metadata.len() > EXECUTABLE_LIMIT {
        bail!("Installer executable is not a bounded regular file")
    }
    Ok(fs::read(executable)?)
}

pub(crate) fn bundled_executable_sha256() -> Result<String> {
    Ok(hash(&installer_bytes()?))
}

pub(crate) fn install(paths: &InstancePaths) -> Result<()> {
    require_macos()?;
    shutdown::preflight(paths)?;
    let layout = Layout::new(paths)?;
    let _lifecycle = layout.lock()?;
    paths.create()?;
    create_owned_directories(&layout.home, &layout.directory)?;
    let bytes = installer_bytes()?;
    let staged_pending = publish_path(&layout.pending)?;
    if let Some(staged) = read_optional(&staged_pending, RECORD_LIMIT)? {
        let pending: PendingInstall = serde_json::from_slice(&staged)
            .context("Interrupted pending record is malformed; installation retained")?;
        layout.validate_manifest(&pending.next)?;
        if let Some(previous) = &pending.previous {
            layout.validate_manifest(previous)?;
        }
        if layout.read_manifest()? != pending.previous || hash(&bytes) != pending.next.files[0].hash
        {
            bail!("Interrupted installation belongs to another generation or executable")
        }
        if read_optional(&layout.pending, RECORD_LIMIT)?
            .is_some_and(|committed| committed != staged)
        {
            bail!("Pending installation records disagree; files were retained")
        }
        synced_write(&layout.pending, &staged, 0o600)?;
    }
    if layout.pending.try_exists()? {
        return layout.reconcile_pending(&bytes);
    }
    let previous = layout.read_manifest()?;
    layout.validate_installation_entries(&previous.iter().collect::<Vec<_>>(), false)?;
    if previous.is_none() && layout.read_login()?.is_some() {
        bail!("A login file exists without its owning installation; it was retained")
    }
    let _instance = acquire_install_owner(paths)?;
    if let Some(previous) = &previous {
        if previous.desired_running {
            bail!("Stop the installed service before replacing it")
        }
        layout.validate_files(previous, false)?;
        layout.validate_login(previous)?;
    }
    let next = layout.dormant_manifest(&bytes)?;
    synced_write(
        &layout.pending,
        &serde_json::to_vec(&PendingInstall { previous, next })?,
        0o600,
    )?;
    drop(_instance);
    layout.reconcile_pending(&bytes)
}

fn start_manifest(layout: &Layout, expected: Option<(String, String)>) -> Result<Manifest> {
    if layout.pending.try_exists()? {
        bail!("Installation is pending; repeat service install before Start")
    }
    let manifest = layout
        .read_manifest()?
        .context("Install this instance before Start")?;
    if let Some((generation, digest)) = expected {
        if manifest.generation != generation || manifest.files[0].hash != digest {
            bail!("The reviewed installation changed before startup. Inspect recovery again.")
        }
    }
    layout.validate_files(&manifest, false)?;
    Ok(manifest)
}

#[derive(Clone, Copy)]
pub(crate) struct ReviewedStart {
    pub login_enabled: bool,
    pub has_workspace_data: bool,
}

fn publish_start_intent(
    layout: &Layout,
    manifest: &mut Manifest,
    review: Option<ReviewedStart>,
) -> Result<()> {
    if let Some(review) = review {
        if manifest.desired_running {
            bail!("A start was already requested. Refresh service status before retrying.")
        }
        layout.validate_login(manifest)?;
        if layout.login_publication_pending()? {
            bail!("Login publication is unfinished. Finish the login change before starting.")
        }
        if manifest.login_enabled != review.login_enabled {
            bail!("Start at login changed. Refresh service status before starting.")
        }
        let database = reset_state::stamp(&layout.paths.database)
            .context("Cannot verify workspace data. Refresh service status before starting.")?;
        if database.is_some() != review.has_workspace_data {
            bail!("Workspace data changed. Refresh service status before starting.")
        }
    }
    // Preflight before publishing intent, including when starting an older installation.
    crate::config::create_private_socket_directory(&layout.paths.socket_dir)?;
    layout.set_desired_running(manifest, true)
}

fn request_start(
    paths: &InstancePaths,
    expected: Option<(String, String)>,
    review: Option<ReviewedStart>,
) -> Result<(String, u64)> {
    require_macos()?;
    shutdown::preflight(paths)?;
    let layout = Layout::new(paths)?;
    let _lifecycle = layout.lock()?;
    let mut manifest = start_manifest(&layout, expected)?;
    // Also refuse a foreground owner: Start never replaces an active instance.
    let _instance = InstanceLock::acquire(paths)?;
    shutdown::preflight(paths)?;
    let loaded = layout.loaded(&manifest)?;
    publish_start_intent(&layout, &mut manifest, review)?;
    if !loaded {
        checked_launchctl(&[
            "bootstrap",
            &format!("gui/{}", layout.uid),
            &layout.start_plist(&manifest).display().to_string(),
        ])?;
    }
    // service-run must acquire these same locks after kickstart returns.
    checked_launchctl(&["kickstart", &layout.target()])?;
    Ok((manifest.generation, manifest.revision))
}

fn confirm_start(paths: &InstancePaths, current: ServiceStatus) -> Result<ServiceStatus> {
    let layout = Layout::new(paths)?;
    let _lifecycle = layout.lock()?;
    let manifest = layout
        .read_manifest()?
        .context("Service was removed during startup")?;
    if current.generation.as_ref() != Some(&manifest.generation)
        || current.revision != Some(manifest.revision)
        || !manifest.desired_running
        || layout.pending.try_exists()?
    {
        bail!("Service settings changed during startup. Refresh the service status.")
    }
    // A foreground server could have taken the instance lock before launchd.
    if !matches!(layout.loaded_job(&manifest)?, Some(LaunchJob::Active(Some(pid))) if Some(pid) == current.pid)
    {
        bail!("The responding host could not be confirmed as the installed service. Refresh the service status.")
    }
    Ok(current)
}

pub(crate) async fn start(paths: &InstancePaths) -> Result<ServiceStatus> {
    start_bound(paths, None).await
}

pub(crate) async fn start_bound(
    paths: &InstancePaths,
    expected: Option<(String, String)>,
) -> Result<ServiceStatus> {
    start_checked(paths, expected, None).await
}

pub(crate) async fn start_reviewed(
    paths: &InstancePaths,
    installation: (String, String),
    review: ReviewedStart,
) -> Result<ServiceStatus> {
    start_checked(paths, Some(installation), Some(review)).await
}

async fn start_checked(
    paths: &InstancePaths,
    expected: Option<(String, String)>,
    review: Option<ReviewedStart>,
) -> Result<ServiceStatus> {
    let owned = paths.clone();
    let (generation, revision) =
        tokio::task::spawn_blocking(move || request_start(&owned, expected, review)).await??;
    // The child needs both locks held by request_start. Observe it only after they drop.
    let wait = async {
        let requested = Instant::now();
        loop {
            let current = status(paths).await?;
            if current.generation.as_deref() != Some(&generation)
                || current.revision != Some(revision)
                || !current.desired_running
                || current.pending_installation
            {
                bail!("Service settings changed during startup. Refresh the service status.")
            }
            match current.observed.as_str() {
                "running" if current.incarnation.is_some() => {
                    let owned = paths.clone();
                    return tokio::task::spawn_blocking(move || confirm_start(&owned, current))
                        .await?;
                }
                "draining" => {
                    bail!("The service is draining. Wait for it to stop before restarting.")
                }
                _ => {}
            }
            // launchd may briefly report a queued job without a PID after kickstart.
            if requested.elapsed() >= Duration::from_secs(2) {
                match current.startup_state {
                    Some(StartupState::Exited) => bail!(
                        "The service exited before it was ready. Check {} for the startup error.",
                        current.diagnostics.join("service-error.log").display()
                    ),
                    Some(StartupState::NotLoaded) => bail!(
                        "macOS did not register the service. Check service status before retrying."
                    ),
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(350)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .context("The service did not confirm startup within 20 seconds. Refresh status before retrying. Check service-error.log in the diagnostics folder.")?
}

pub(crate) fn login(paths: &InstancePaths, enabled: bool) -> Result<()> {
    require_macos()?;
    let layout = Layout::new(paths)?;
    let _lifecycle = layout.lock()?;
    if layout.pending.try_exists()? {
        bail!("Installation is pending; repeat service install")
    }
    let mut manifest = layout
        .read_manifest()?
        .context("Install this instance before changing login behavior")?;
    layout.validate_files(&manifest, false)?;
    let operation = if enabled {
        LoginOperation::Enable
    } else {
        LoginOperation::Disable
    };
    layout.prepare_login(&mut manifest, operation)?;
    layout.finish_login(&mut manifest, operation)
}

pub(crate) fn request_bound_drain(
    app: &crate::operations::Application,
    binding: &InstalledStopBinding,
) -> Result<InstalledStopBinding> {
    let layout = Layout::new(&app.paths)?;
    let _lifecycle = layout.lock()?;
    let stopped = layout.clear_bound_intent(binding, Some(app.service_boot_id()))?;
    // The host continuously owns InstanceLock. Close dispatch under the same
    // lifecycle ownership as the bound intent write; Start cannot intervene.
    app.request_drain();
    Ok(stopped)
}

pub(crate) fn clear_desired_running(paths: &InstancePaths) -> Result<()> {
    let layout = Layout::new(paths)?;
    // Foreground-only instances never create service records or locks.
    if !layout.directory.try_exists()? {
        return Ok(());
    }
    let _lifecycle = layout.lock()?;
    if let Some(mut manifest) = layout.read_manifest()? {
        layout.set_desired_running(&mut manifest, false)?;
    }
    Ok(())
}

pub(crate) async fn stop(paths: &InstancePaths) -> Result<serde_json::Value> {
    let owned = paths.clone();
    tokio::task::spawn_blocking(move || clear_desired_running(&owned)).await??;
    // Never send IPC while owning the lifecycle lock: Stop publishes intent too.
    match control::request(&paths.control_socket, &ControlRequest::Stop { drain: true }).await {
        Ok(response) if response.ok => Ok(response.result),
        Ok(response) => bail!("Stop was refused: {}", response.error.unwrap_or_default()),
        Err(error) => {
            let owned = paths.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                let layout = Layout::new(&owned)?;
                let _lifecycle = layout.lock()?;
                if let Some(mut manifest) = layout.read_manifest()? {
                    layout.set_desired_running(&mut manifest, false)?;
                }
                let _instance = layout.stopped_owner()?;
                Ok(())
            })
            .await??;
            Ok(
                serde_json::json!({"draining":false,"quiescent":true,"observed":"offline","message":format!("No host is listening: {error}")}),
            )
        }
    }
}

/// A drain acknowledgement alone does not mean the host has exited.
pub(crate) async fn quit(paths: &InstancePaths) -> Result<()> {
    quit_with_budget(paths, Duration::from_secs(30)).await
}

async fn quit_with_budget(paths: &InstancePaths, budget: Duration) -> Result<()> {
    let start = tokio::time::Instant::now();
    let deadline = start + budget;
    let result = tokio::time::timeout_at(deadline, async {
        let (initial, client) =
            tokio::time::timeout_at(start + budget / 3, observe_service(paths, true))
                .await
                .context("Status timed out. Shutdown is unconfirmed. Refresh service status.")??;
        quit_observed(paths, initial, client, deadline - budget / 2, deadline).await
    })
    .await;
    result.context(
        "The service has not confirmed exit. Refresh service status before trying again.",
    )?
}

fn quit_revision(
    manifest: &Manifest,
    generation: Option<&str>,
    revision: Option<u64>,
) -> Result<()> {
    if Some(manifest.generation.as_str()) != generation || Some(manifest.revision) != revision {
        bail!("The service intent changed during quit. Refresh service status.")
    }
    Ok(())
}

async fn quit_observed(
    paths: &InstancePaths,
    initial: ServiceStatus,
    client: Option<control::ControlConnection>,
    reply_deadline: tokio::time::Instant,
    deadline: tokio::time::Instant,
) -> Result<()> {
    if initial.observed == "offline_or_unavailable" {
        control::check_desktop_offline(&paths.control_socket).await?;
        let owned = paths.clone();
        let unused = tokio::task::spawn_blocking(move || -> Result<bool> {
            Ok(!owned.lock_file.try_exists()? && !owned.database.try_exists()?)
        })
        .await??;
        if !initial.desired_running && unused && !initial.installed {
            return Ok(());
        }
    }
    let observed_revision = initial.revision;
    let stopped_revision = if initial.desired_running {
        Some(
            observed_revision
                .and_then(|r| r.checked_add(1))
                .context("Service intent revision exhausted")?,
        )
    } else {
        observed_revision
    };
    let binding = match (&initial.generation, observed_revision) {
        (Some(generation), Some(revision)) => Some(InstalledStopBinding {
            generation: generation.clone(),
            revision,
            incarnation: initial.incarnation.clone(),
        }),
        (None, None) => None,
        _ => bail!("Cannot verify the installed service revision."),
    };
    // A live installed owner compares generation, revision and boot under
    // its lifecycle lock before changing intent and requesting drain.
    if initial.desired_running && initial.observed != "running" {
        let owned = paths.clone();
        let generation = initial.generation.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let layout = Layout::new(&owned)?;
            let _lifecycle = layout.lock()?;
            let mut manifest = layout
                .read_manifest()?
                .context("The service installation changed.")?;
            quit_revision(&manifest, generation.as_deref(), observed_revision)?;
            if Instant::now() >= reply_deadline.into_std() {
                bail!("The service changed or quit timed out. Refresh service status.")
            }
            layout.set_desired_running(&mut manifest, false)
        })
        .await??;
    }
    // Send once on the same connection that identified the running owner.
    let stop_error = match client {
        Some(mut client)
            if initial.observed == "running" && tokio::time::Instant::now() < reply_deadline =>
        {
            client.stop_before(reply_deadline, binding).await.err()
        }
        _ => None,
    };
    loop {
        let owned = paths.clone();
        let generation = initial.generation.clone();
        let stopped = tokio::task::spawn_blocking(move || -> Result<bool> {
            let layout = Layout::new(&owned)?;
            let _lifecycle = if layout.directory.try_exists()? {
                Some(layout.lock()?)
            } else {
                None
            };
            let Some(_lock) = InstanceLock::try_acquire(&owned)? else {
                return Ok(false);
            };
            let current = layout.read_manifest()?;
            if current.as_ref().is_some_and(|m| m.desired_running)
                || current.as_ref().map(|m| &m.generation) != generation.as_ref()
                || current.as_ref().map(|m| m.revision) != stopped_revision
            {
                bail!("The service was restarted or replaced during quit. Check its status.")
            }
            if let Some(manifest) = current {
                if matches!(
                    layout.loaded_job_before(&manifest, Some(deadline.into_std()))?,
                    Some(LaunchJob::Active(_))
                ) {
                    return Ok(false);
                }
            }
            if owned.database.try_exists()? {
                shutdown::preflight(&owned)?;
                let store = Store::open_current_readonly(&owned.database)?;
                crate::chat::require_closed(&*store.lock()?)?;
            }
            Ok(true)
        })
        .await??;
        if stopped {
            return control::check_desktop_offline(&paths.control_socket).await;
        }
        if tokio::time::Instant::now() + Duration::from_millis(20) >= deadline {
            if let Some(error) = stop_error {
                return Err(error).context("Could not confirm that the service stopped");
            }
            bail!("The service is still stopping. Check its status before quitting again.")
        }
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + Duration::from_millis(400))
                .min(deadline - Duration::from_millis(20)),
        )
        .await;
    }
}

pub(crate) async fn uninstall(paths: &InstancePaths) -> Result<()> {
    let initial = paths.clone();
    let before = tokio::task::spawn_blocking(move || -> Result<InstalledStopBinding> {
        let layout = Layout::new(&initial)?;
        let _lifecycle = layout.lock()?;
        layout.prepare_uninstall()
    })
    .await??;
    // No IPC while lifecycle is held. A newly appearing host receives the
    // original incarnation binding and must refuse before touching its intent.
    let request = ControlRequest::StopInstalled {
        binding: before.clone(),
    };
    let stopped = match control::request(&paths.control_socket, &request).await {
        Ok(response) if response.ok => {
            serde_json::from_value::<InstalledStopBinding>(response.result["binding"].clone())?
        }
        Ok(response) => bail!(
            "Uninstall stop was refused: {}",
            response.error.unwrap_or_default()
        ),
        Err(_) => {
            let owned = paths.clone();
            let binding = before.clone();
            tokio::task::spawn_blocking(move || -> Result<InstalledStopBinding> {
                let layout = Layout::new(&owned)?;
                let _lifecycle = layout.lock()?;
                let _instance = layout.stopped_owner()?;
                layout.clear_bound_intent(&binding, None)
            })
            .await??
        }
    };
    if stopped.generation != before.generation
        || stopped.incarnation != before.incarnation
        || !(stopped.revision == before.revision
            || Some(stopped.revision) == before.revision.checked_add(1))
    {
        bail!("Uninstall stop returned a different installation binding")
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let waiting = paths.clone();
        match tokio::task::spawn_blocking(move || InstanceLock::acquire(&waiting).map(drop)).await?
        {
            Ok(()) => break,
            Err(error) if tokio::time::Instant::now() >= deadline => {
                return Err(error).context(
                    "Drain has not released instance ownership; the installation was retained",
                )
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
    let owned = paths.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let layout = Layout::new(&owned)?;
        let _lifecycle = layout.lock()?;
        let _instance = layout.stopped_owner().context(
            "Drain is unfinished or prior process ownership is unknown; keep the installation and retry after recovery",
        )?;
        let manifest = layout.bound_manifest(&stopped)?;
        if manifest.desired_running {
            bail!("Start changed during uninstall; the installation was retained")
        }
        layout.validate_removal(&manifest)?;
        if layout.loaded(&manifest)? {
            checked_launchctl(&["bootout", &layout.target()])?;
        }
        layout.remove_generation(&manifest)?;
        remove_if_present(&layout.login)?;
        remove_if_present(&layout.manifest)?;
        // No recursive deletion: state, logs, history, recovery and repositories stay.
        fs::remove_dir(&layout.directory).context("Unrecognized installation files were retained")?;
        sync_dir(layout.directory.parent().context("installation parent missing")?)
    })
    .await?
}

pub(crate) async fn status(paths: &InstancePaths) -> Result<ServiceStatus> {
    Ok(observe_service(paths, false).await?.0)
}

async fn observe_service(
    paths: &InstancePaths,
    quitting: bool,
) -> Result<(ServiceStatus, Option<control::ControlConnection>)> {
    let owned = paths.clone();
    let (mut status, layout, manifest) = tokio::task::spawn_blocking(move || -> Result<_> {
        let layout = Layout::new(&owned)?;
        let (status, manifest) = layout.local_status()?;
        Ok((status, layout, manifest))
    })
    .await??;
    if let Ok(mut client) = control::ControlConnection::connect(&paths.control_socket).await {
        match client.request(&ControlRequest::Status).await {
            Ok(response) => {
                let (boot, draining) = validated_observation(&paths.root, &response.result)?;
                status.observed = if draining { "draining" } else { "running" }.into();
                status.incarnation = Some(boot);
                status.pid = response.result["instance"]["pid"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&pid| pid > 0);
                return Ok((status, Some(client)));
            }
            Err(error) if quitting => {
                return Err(error)
                    .context("Cannot confirm service status. Refresh before quitting.")
            }
            Err(_) => {}
        }
    }
    if let Some(manifest) = manifest.filter(|_| !quitting && status.startup_requested()) {
        status.startup_state =
            Some(tokio::task::spawn_blocking(move || layout.startup_state(&manifest)).await?);
    }
    Ok((status, None))
}

fn validated_observation(root: &Path, result: &serde_json::Value) -> Result<(String, bool)> {
    let instance = &result["instance"];
    if instance["data_dir"].as_str() != Some(root.to_str().context("Invalid instance path")?) {
        bail!("The service answered for a different data folder. Refresh before retrying.")
    }
    let boot = instance["boot_id"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .context("The service did not return a valid startup identity.")?;
    let draining = result["coordinator"]["draining"]
        .as_bool()
        .context("The service did not report whether it is stopping.")?;
    Ok((boot.to_owned(), draining))
}

pub(crate) fn acquire_startup(
    paths: &InstancePaths,
    generation: &str,
) -> Result<Arc<InstanceLock>> {
    require_macos()?;
    let layout = Layout::new(paths)?;
    // A kickstarted child may arrive before Start releases its lifecycle lock.
    // Wait for that publication, then acquire InstanceLock without waiting.
    let _lifecycle = layout.lock_mode(true)?;
    let lock = Arc::new(InstanceLock::acquire(paths)?);
    // Check after instance ownership; Stop/Start cannot change intent between
    // this check and acquiring the continuously retained server lock.
    let manifest = layout
        .read_manifest()?
        .context("Service installation is missing")?;
    if layout.pending.try_exists()?
        || manifest.generation != generation
        || !manifest.desired_running
    {
        bail!("Service generation is pending, replaced, or deliberately stopped")
    }
    layout.validate_files(&manifest, false)?;
    if fs::canonicalize(std::env::current_exe()?)? != layout.executable(&manifest) {
        bail!("service-run requires the exact installed executable")
    }
    Ok(lock)
}

/// The observed file behind a running image. Any later write, replacement or
/// permission change alters these fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImageFile {
    path: PathBuf,
    device: u64,
    inode: u64,
    size: u64,
    mode: u32,
    owner: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl ImageFile {
    fn from_metadata(path: &Path, metadata: &fs::Metadata) -> Result<Self> {
        if !metadata.is_file() || metadata.mode() & 0o111 == 0 || metadata.len() > EXECUTABLE_LIMIT
        {
            bail!("Installed program is not a bounded executable file")
        }
        Ok(Self {
            path: path.to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mode: metadata.mode(),
            owner: metadata.uid(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    fn observe(path: &Path) -> Result<Self> {
        Self::from_metadata(path, &fs::symlink_metadata(path)?)
    }

    fn digest(&self) -> Result<String> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&self.path)?;
        let mut digest = Sha256::new();
        let same_file = Self::from_metadata(&self.path, &file.metadata()?)? == *self;
        std::io::copy(&mut (&file).take(EXECUTABLE_LIMIT + 1), &mut digest)?;
        if !same_file
            || Self::from_metadata(&self.path, &file.metadata()?)? != *self
            || Self::observe(&self.path)? != *self
        {
            bail!("Installed program changed while it was checked")
        }
        Ok(hex::encode(digest.finalize()))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// A file changed after launch may no longer be the image that is running.
    pub(crate) fn predates(&self, started: (i64, i64)) -> bool {
        self.changed <= started
    }
}

/// Ties one installed app bundle to this running service generation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ApplicationBinding {
    pub(crate) app: ImageFile,
    pub(crate) helper: ImageFile,
    service: ImageFile,
    generation: String,
}

impl ApplicationBinding {
    pub(crate) fn establish(paths: &InstancePaths, image: &Path) -> Result<Self> {
        require_macos()?;
        let bundle = crate::supervisor::agentpane_bundles()?
            .into_iter()
            .find(|bundle| image.starts_with(bundle))
            .context("Shared reads require AgentPane in an Applications folder")?;
        let app = bundle.join("Contents/MacOS/AgentPane");
        let helper = bundle.join("Contents/Helpers/agentpane");
        for path in [&app, &helper] {
            crate::supervisor::validate_agentpane_image(path)?;
        }
        let layout = Layout::new(paths)?;
        let manifest = layout
            .read_manifest()?
            .context("Shared reads require the installed background service")?;
        let executable = layout.executable(&manifest);
        let until = Instant::now() + Duration::from_secs(3);
        if fs::canonicalize(std::env::current_exe()?)? != executable
            || !matches!(
                layout.loaded_job_before(&manifest, Some(until))?,
                Some(LaunchJob::Active(Some(pid))) if pid == std::process::id()
            )
        {
            bail!("Shared reads require the installed background service")
        }
        let binding = Self {
            app: ImageFile::observe(&app)?,
            helper: ImageFile::observe(&helper)?,
            service: ImageFile::observe(&executable)?,
            generation: manifest.generation.clone(),
        };
        let installed = &manifest.files[0].hash;
        if binding.helper.digest()? != *installed || binding.service.digest()? != *installed {
            bail!("The app and background service versions differ")
        }
        binding.revalidate(paths)?;
        Ok(binding)
    }

    pub(crate) fn revalidate(&self, paths: &InstancePaths) -> Result<()> {
        for file in [&self.app, &self.helper] {
            crate::supervisor::validate_agentpane_image(&file.path)?;
        }
        for file in [&self.app, &self.helper, &self.service] {
            if ImageFile::observe(&file.path)? != *file {
                bail!("The installed app or service changed")
            }
        }
        let layout = Layout::new(paths)?;
        let manifest = layout
            .read_manifest()?
            .context("The background service was removed")?;
        if layout.pending.try_exists()?
            || manifest.generation != self.generation
            || !manifest.desired_running
            || layout.executable(&manifest) != self.service.path
        {
            bail!("The background service is stopping or was replaced")
        }
        Ok(())
    }
}

fn system_text_encoding(value: &str, uid: u32) -> bool {
    let mut parts = value.split(':');
    let mut number = || {
        let digits = parts.next()?.strip_prefix("0x")?;
        if digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok()
    };
    number() == Some(uid) && number().is_some() && number().is_some() && parts.next().is_none()
}

pub(crate) fn enter_clean_environment(
    paths: &InstancePaths,
    generation: &str,
    reexecuted: bool,
) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let expected = environment()?
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>();
    let current = std::env::vars_os()
        .map(|(key, value)| {
            Ok((
                key.into_string()
                    .map_err(|_| anyhow!("Invalid environment key"))?,
                value
                    .into_string()
                    .map_err(|_| anyhow!("Invalid environment value"))?,
            ))
        })
        .collect::<Result<std::collections::BTreeMap<_, _>>>();
    if current.is_ok_and(|mut current| {
        // Core Foundation sets this again at process startup, even after env_clear().
        if cfg!(target_os = "macos")
            && current
                .get("__CF_USER_TEXT_ENCODING")
                .is_some_and(|v| system_text_encoding(v, unsafe { libc::geteuid() }))
        {
            current.remove("__CF_USER_TEXT_ENCODING");
        }
        current == expected
    }) {
        return Ok(());
    }
    if reexecuted {
        bail!("The background service environment still differs after a clean restart. Check the service error log.")
    }
    // launchd may inherit variables beyond EnvironmentVariables. Re-exec before
    // acquiring ownership or opening the store, with only the owned allowlist.
    let error = Command::new(std::env::current_exe()?)
        .args(["service-run", "--data-dir"])
        .arg(&paths.root)
        .args(["--generation", generation])
        .arg("--clean-environment")
        .env_clear()
        .envs(expected)
        .exec();
    Err(error).context("Cannot enter the deterministic background environment")
}

fn require_macos() -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("Per-user service installation is supported on macOS only")
    }
    Ok(())
}
fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn verify_metadata(metadata: &fs::Metadata, directory: bool, private: bool) -> Result<()> {
    if metadata.file_type().is_symlink()
        || metadata.uid() != unsafe { libc::geteuid() }
        || (if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        })
        || metadata.mode() & (if private { 0o077 } else { 0o022 }) != 0
    {
        bail!(
            "Service path must be an owned, regular, non-symlink {}",
            if directory { "directory" } else { "file" }
        )
    }
    Ok(())
}
fn verify_directory_chain(home: &Path, directory: &Path) -> Result<()> {
    let mut current = home.to_path_buf();
    for component in directory.strip_prefix(home)?.components() {
        current.push(component);
        verify_metadata(&fs::symlink_metadata(&current)?, true, false)?;
    }
    Ok(())
}
fn create_owned_directories(home: &Path, directory: &Path) -> Result<()> {
    let mut current = home.to_path_buf();
    for component in directory.strip_prefix(home)?.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => verify_metadata(&metadata, true, false)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&current)?;
                fs::set_permissions(&current, fs::Permissions::from_mode(0o700))?;
                sync_dir(current.parent().context("directory parent missing")?)?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
fn read_optional(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    read_owned_optional(path, limit, true)
}
fn read_owned_optional(path: &Path, limit: u64, private: bool) -> Result<Option<Vec<u8>>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    verify_metadata(&file.metadata()?, false, private)?;
    if file.metadata()?.len() > limit {
        bail!("Service file exceeds its size bound")
    }
    let mut bytes = Vec::new();
    (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bail!("Service file grew beyond its size bound")
    }
    Ok(Some(bytes))
}
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all().map_err(Into::into)
}
fn publish_path(path: &Path) -> Result<PathBuf> {
    Ok(path
        .parent()
        .context("service file parent missing")?
        .join(format!(
            ".publish-{}",
            path.file_name()
                .context("service file name missing")?
                .to_string_lossy()
        )))
}
fn synced_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        verify_metadata(&metadata, false, true)?;
    }
    let parent = path.parent().context("service file parent missing")?;
    let temporary = publish_path(path)?;
    if let Some(pending) = read_optional(&temporary, EXECUTABLE_LIMIT)? {
        if pending != bytes {
            bail!("An interrupted publication has different bytes; repeat its original service command before changing intent")
        }
        if fs::symlink_metadata(&temporary)?.mode() & 0o777 != mode {
            bail!("Interrupted publication permissions changed")
        }
        File::open(&temporary)?.sync_all()?;
        fs::rename(&temporary, path)?;
        return sync_dir(parent);
    }
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        sync_dir(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
fn remove_if_present(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            verify_metadata(&metadata, false, true)?;
            fs::remove_file(path)?;
            sync_dir(path.parent().context("file parent missing")?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_observation_requires_matching_instance_boot_and_drain_state() -> Result<()> {
        let root = Path::new("/instance");
        let boot = uuid::Uuid::new_v4().to_string();
        let mut result = serde_json::json!({
            "instance":{"data_dir":root, "boot_id":boot},
            "coordinator":{"draining":false}
        });
        assert_eq!(validated_observation(root, &result)?, (boot.clone(), false));
        assert!(validated_observation(Path::new("/other"), &result).is_err());
        result["coordinator"]["draining"] = true.into();
        assert_eq!(validated_observation(root, &result)?, (boot, true));
        result["coordinator"]["draining"] = serde_json::Value::Null;
        assert!(validated_observation(root, &result).is_err());
        result["coordinator"]["draining"] = false.into();
        result["instance"]["boot_id"] = "invalid".into();
        assert!(validated_observation(root, &result).is_err());
        Ok(())
    }

    #[test]
    fn core_foundation_encoding_is_bound_to_the_service_user() {
        assert!(system_text_encoding("0x1F5:0x0:0x0", 501));
        for value in [
            "0x1F6:0x0:0x0",
            "0x1F5:0x0",
            "0x1F5:0x0:0x0:0x0",
            "0x1F5:bad:0x0",
        ] {
            assert!(!system_text_encoding(value, 501));
        }
    }

    #[test]
    fn workspace_switch_keeps_both_journals_and_returns_to_the_original() -> Result<()> {
        let home = std::env::temp_dir().join(format!("agentpane-switch-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&home)?;
        let home = fs::canonicalize(home)?;
        let instances = crate::config::instances_directory(&home);
        let original = home.join("Library/Application Support/AgentPane/Instances/Default");
        assert_eq!(crate::config::default_root(&home)?, original);
        create_owned_directories(&home, &original)?;
        let paths = InstancePaths::resolve(Some(original.clone()))?;
        let journal = |p: &InstancePaths| {
            home.join("Library/Application Support/AgentPane/Menu")
                .join(p.root_key())
        };
        let old = journal(&paths);
        create_owned_directories(&home, &old)?;
        let write = |p: &Path, data: &[u8]| crate::config::atomic_write_mode(p, data, Some(0o600));
        write(&old.join("pending.json"), b"request A")?;
        write(&old.join("forms.json"), b"draft A")?;
        write(&original.join("sentinel"), b"original")?;
        let next = instances.join(uuid::Uuid::new_v4().to_string());
        let choose = |token: Option<&str>| switch_workspace_in(&home, &paths, &next, true, token);
        let preview = choose(None)?;
        assert_eq!(preview["pending"], true);
        assert_eq!(preview["selected"], false);
        assert!(!next.exists());
        let token = preview["confirmation"].as_str().unwrap();
        write(&old.join("forms.json"), b"draft B")?;
        assert!(choose(Some(token)).is_err());
        write(&old.join("forms.json"), b"draft A")?;
        fs::hard_link(old.join("pending.json"), old.join("duplicate"))?;
        assert!(choose(Some(token)).is_err());
        fs::remove_file(old.join("duplicate"))?;
        write(&old.join("pending.json"), b"request B")?;
        assert!(choose(Some(token)).is_err());
        write(&old.join("pending.json"), b"request A")?;
        let concurrent = InstanceLock::acquire(&paths)?;
        assert!(choose(Some(token)).is_err());
        drop(concurrent);
        let journal_lock = File::open(old.join("requests.lock"))?;
        journal_lock.try_lock_exclusive()?;
        let journal_lock = AdvisoryLock(journal_lock);
        let conflict = choose(Some(token)).unwrap_err();
        assert!(conflict
            .to_string()
            .contains("Another window is saving a request"));
        drop(journal_lock);
        assert_eq!(crate::config::default_root(&home)?, original);
        let committed = choose(Some(token))?;
        assert_eq!(committed["selected"], true);
        assert_eq!(crate::config::default_root(&home)?, next);
        assert!(choose(Some(token)).is_err());
        let fresh = InstancePaths::resolve(Some(next.clone()))?;
        assert!(!fresh.database.exists());
        assert!(!journal(&fresh).join("pending.json").exists());
        write(&journal(&fresh).join("pending.json"), b"request C")?;
        let back =
            |token: Option<&str>| switch_workspace_in(&home, &fresh, &original, false, token);
        let preview = back(None)?;
        assert_eq!(preview["destination_pending"], true);
        let token = preview["confirmation"].as_str().unwrap();
        write(&old.join("pending.json"), b"request D")?;
        assert!(back(Some(token)).is_err());
        write(&old.join("pending.json"), b"request A")?;
        back(Some(token))?;
        assert_eq!(crate::config::default_root(&home)?, original);
        assert_eq!(fs::read(original.join("sentinel"))?, b"original");
        assert_eq!(fs::read(old.join("pending.json"))?, b"request A");
        assert_eq!(fs::read(old.join("forms.json"))?, b"draft A");
        assert_eq!(
            fs::read(journal(&fresh).join("pending.json"))?,
            b"request C"
        );
        assert_eq!(
            switch_workspace_in(&home, &paths, &next, false, None)?["destination_pending"],
            true
        );
        fs::remove_dir_all(home)?;
        Ok(())
    }

    #[test]
    fn workspace_switch_rejects_changed_task_inventory() -> Result<()> {
        let home = std::env::temp_dir().join(format!("agentpane-switch-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&home)?;
        let home = fs::canonicalize(home)?;
        let instances = crate::config::instances_directory(&home);
        let paths = InstancePaths::resolve(Some(instances.join("Default")))?;
        create_owned_directories(&home, &paths.state)?;
        Store::open(&paths.database)?.lock()?.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
             VALUES('p','Project','/tmp/agentpane-switch-fixture','fixture','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        )?;
        let next = instances.join(uuid::Uuid::new_v4().to_string());
        let choose = |token: Option<&str>| switch_workspace_in(&home, &paths, &next, true, token);
        let preview = choose(None)?;
        let token = preview["confirmation"].as_str().unwrap();

        Store::open_current_writable(&paths.database)?
            .lock()?
            .execute_batch(
                "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
             VALUES('t','p','New draft','draft','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
            )?;
        let confirmation = choose(Some(token));
        let published = instances.join("current").try_exists()?;
        let created = next.try_exists()?;
        fs::remove_dir_all(home)?;

        let error = confirmation.expect_err("a new draft must invalidate the workspace preview");
        assert!(error.to_string().contains("saved work changed"), "{error}");
        assert!(!published);
        assert!(!created);
        Ok(())
    }

    #[test]
    fn workspace_switch_refuses_explicit_roots_and_unfinished_lifecycle_changes() -> Result<()> {
        let home = std::env::temp_dir().join(format!("agentpane-switch-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&home)?;
        let home = fs::canonicalize(home)?;
        let instances = crate::config::instances_directory(&home);
        let original = instances.join("Default");
        create_owned_directories(&home, &original)?;
        let paths = InstancePaths::resolve(Some(original.clone()))?;
        let explicit = InstancePaths::resolve(Some(home.join("explicit")))?;
        let next = instances.join(uuid::Uuid::new_v4().to_string());
        let choose = || switch_workspace_in(&home, &paths, &next, true, None);
        assert!(switch_workspace_in(&home, &explicit, &next, true, None).is_err());
        assert!(switch_workspace_in(&home, &paths, &explicit.root, false, None).is_err());
        let layout = Layout::in_home(&paths, home.clone(), fs::metadata(&home)?.uid());
        let lock = layout.lock()?;
        assert!(choose().is_err());
        drop(lock);
        create_owned_directories(&home, &layout.directory)?;
        crate::config::atomic_write_mode(&layout.pending, b"pending", Some(0o600))?;
        assert!(choose().is_err());
        fs::remove_file(&layout.pending)?;
        create_owned_directories(&home, layout.login.parent().unwrap())?;
        crate::config::atomic_write_mode(&layout.login, b"login", Some(0o600))?;
        assert!(choose().is_err());
        fs::remove_file(&layout.login)?;
        let preview = choose()?;
        // An interruption after creating the folder but before publication
        // leaves the old default selected. Retrying cannot adopt new content.
        create_owned_directories(&home, &next)?;
        assert!(
            switch_workspace_in(&home, &paths, &next, true, preview["confirmation"].as_str())
                .is_err()
        );
        assert_eq!(crate::config::default_root(&home)?, original);
        fs::remove_dir(&next)?;
        std::os::unix::fs::symlink(&original, &next)?;
        assert!(switch_workspace_in(&home, &paths, &next, false, None).is_err());
        fs::remove_file(next)?;
        crate::config::atomic_write_mode(&instances.join("current"), b"../outside", Some(0o600))?;
        assert!(crate::config::default_root(&home).is_err());
        fs::remove_dir_all(home)?;
        Ok(())
    }

    #[tokio::test]
    async fn quit_bounds_status_and_stop_with_one_deadline() -> Result<()> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        for delay in ["hello", "status", "stop", "exit", "draining"] {
            let root = std::env::temp_dir().join(format!("quit-budget-{}", uuid::Uuid::new_v4()));
            let paths = InstancePaths::resolve(Some(root))?;
            paths.create()?;
            let lock = InstanceLock::acquire(&paths)?;
            let listener = tokio::net::UnixListener::bind(&paths.control_socket)?;
            let data_dir = paths.root.clone();
            let (release, released) = tokio::sync::oneshot::channel::<()>();
            let owner = tokio::spawn(async move {
                let boot_id = uuid::Uuid::new_v4().to_string();
                let (socket, _) = listener.accept().await?;
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                lines.next_line().await?.context("Missing negotiation")?;
                let mut stops = 0;
                if delay != "hello" {
                    let descriptor = crate::protocol::Descriptor::new(
                        "fixture".into(),
                        crate::protocol::ClientKind::HumanCli,
                    );
                    let reply = serde_json::json!({"ok":true,"descriptor":descriptor});
                    write.write_all(format!("{reply}\n").as_bytes()).await?;
                    let status = lines.next_line().await?.context("Missing Status")?;
                    assert_eq!(status, serde_json::to_string(&ControlRequest::Status)?);
                    if delay != "status" {
                        let reply = serde_json::json!({"ok":true,"error":null,"result":{
                            "instance":{"data_dir":data_dir,"boot_id":boot_id},
                            "coordinator":{"draining":false}
                        }});
                        write.write_all(format!("{reply}\n").as_bytes()).await?;
                        let stop = lines.next_line().await?.context("Missing Stop")?;
                        assert_eq!(
                            stop,
                            serde_json::to_string(&ControlRequest::Stop { drain: true })?
                        );
                        stops += 1;
                    }
                }
                if delay == "draining" {
                    let (second, _) = listener.accept().await?;
                    let (read, mut response) = second.into_split();
                    let mut refresh = BufReader::new(read).lines();
                    refresh
                        .next_line()
                        .await?
                        .context("Missing refresh negotiation")?;
                    let descriptor = crate::protocol::Descriptor::new(
                        "fixture".into(),
                        crate::protocol::ClientKind::HumanCli,
                    );
                    let hello = serde_json::json!({"ok":true,"descriptor":descriptor});
                    response.write_all(format!("{hello}\n").as_bytes()).await?;
                    assert_eq!(
                        refresh.next_line().await?.unwrap(),
                        serde_json::to_string(&ControlRequest::Status)?
                    );
                    let reply = serde_json::json!({"ok":true,"error":null,"result":{
                        "instance":{"data_dir":data_dir,"boot_id":boot_id},
                        "coordinator":{"draining":true}
                    }});
                    response.write_all(format!("{reply}\n").as_bytes()).await?;
                }
                if delay == "exit" {
                    drop(listener);
                    drop(lock);
                }
                let _ = released.await;
                Ok::<_, anyhow::Error>(stops)
            });
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                quit_with_budget(&paths, Duration::from_millis(600)),
            )
            .await?;
            if delay == "draining" {
                let refreshed =
                    tokio::time::timeout(Duration::from_secs(2), status(&paths)).await??;
                assert_eq!(refreshed.observed, "draining");
            }
            let _ = release.send(());
            assert_eq!(
                owner.await??,
                i32::from(matches!(delay, "stop" | "exit" | "draining"))
            );
            assert_eq!(result.is_ok(), delay == "exit", "{delay}: {result:?}");
            assert_eq!(status(&paths).await?.observed, "offline_or_unavailable");
            if delay == "draining" {
                let layout =
                    Layout::in_home(&paths, paths.root.clone(), unsafe { libc::geteuid() });
                create_owned_directories(&paths.root, &layout.directory)?;
                let mut manifest = layout.dormant_manifest(b"fixture executable")?;
                layout.set_desired_running(&mut manifest, true)?;
                let observed = manifest.clone();
                quit_revision(
                    &manifest,
                    Some(&observed.generation),
                    Some(observed.revision),
                )?;
                layout.set_desired_running(&mut manifest, true)?;
                let current = layout.read_manifest()?.unwrap();
                assert_eq!(observed.generation, current.generation);
                assert!(quit_revision(
                    &current,
                    Some(&observed.generation),
                    Some(observed.revision)
                )
                .is_err());
                assert!(current.desired_running);
            }
            fs::remove_file(&paths.control_socket)?;
            fs::remove_dir_all(&paths.root)?;
            fs::remove_dir(&paths.socket_dir)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn quit_waits_for_owner_release_without_creating_a_service() -> Result<()> {
        let root = std::env::temp_dir().join(format!("agentpane-quit-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root))?;
        quit(&paths).await?;
        assert!(!paths.root.exists());
        paths.create()?;
        let lock = InstanceLock::acquire(&paths)?;
        let request = quit(&paths);
        tokio::pin!(request);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut request)
                .await
                .is_err()
        );
        drop(lock);
        tokio::time::timeout(Duration::from_secs(5), request).await??;
        assert!(!paths.database.exists());
        fs::remove_dir_all(&paths.root)?;
        fs::remove_dir(&paths.socket_dir)?;
        Ok(())
    }

    fn uninstalled_layout() -> Result<Layout> {
        let home = std::env::temp_dir().join(format!("agentpane-service-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&home)?;
        let home = fs::canonicalize(home)?;
        let paths = InstancePaths::resolve(Some(home.join("instance")))?;
        let uid = fs::metadata(&home)?.uid();
        Ok(Layout::in_home(&paths, home, uid))
    }

    fn publish_fixture(layout: &Layout) -> Result<Manifest> {
        let manifest = layout.dormant_manifest(b"fixture executable")?;
        create_owned_directories(&layout.home, &layout.generation_dir(&manifest.generation))?;
        synced_write(&layout.executable(&manifest), b"fixture executable", 0o700)?;
        synced_write(
            &layout.start_plist(&manifest),
            &layout.plist(&manifest, false)?,
            0o600,
        )?;
        layout.publish(&manifest)?;
        Ok(manifest)
    }

    #[test]
    fn local_installation_tracks_files_without_claiming_liveness() -> Result<()> {
        use serde_json::json;

        let layout = uninstalled_layout()?;
        assert_eq!(
            serde_json::to_value(layout.installation(true)?)?,
            json!({
                "instance_key": layout.paths.root_key(), "data_dir": layout.paths.root,
                "installed": false, "has_workspace_data": false, "login_enabled": false,
                "login_pending": null, "desired_running": false, "generation": null,
                "pending_installation": false, "installed_executable_sha256": null,
                "paths": {
                    "database": layout.paths.database,
                    "directories": [layout.directory, layout.login.parent().unwrap()],
                    "files": [layout.manifest, layout.pending, layout.login],
                },
            })
        );
        assert!(!layout.paths.root.exists() && !layout.lifecycle.exists());

        let mut manifest = publish_fixture(&layout)?;
        create_owned_directories(&layout.home, &layout.paths.state)?;
        fs::write(&layout.paths.database, b"fixture")?;
        layout.set_desired_running(&mut manifest, true)?;
        let installed = serde_json::to_value(layout.installation(false)?)?;
        assert_eq!(installed["generation"], manifest.generation);
        assert_eq!(
            installed["installed_executable_sha256"],
            manifest.files[0].hash
        );
        assert_eq!(installed["has_workspace_data"], true);
        assert_eq!(installed["desired_running"], true);
        assert!(installed.get("startup_state").is_none());
        assert_eq!(
            installed["paths"]["directories"][2],
            json!(layout.generation_dir(&manifest.generation))
        );
        assert_eq!(
            installed["paths"]["files"][3],
            json!(layout.executable(&manifest))
        );
        assert_eq!(
            installed["paths"]["files"][4],
            json!(layout.start_plist(&manifest))
        );
        synced_write(&layout.pending, b"interrupted", 0o600)?;
        let interrupted = serde_json::to_value(layout.installation(true)?)?;
        assert_eq!(interrupted["pending_installation"], true);
        assert!(interrupted.get("startup_state").is_none());
        assert_eq!(fs::read(&layout.pending)?, b"interrupted");
        fs::remove_dir_all(layout.home)?;
        Ok(())
    }

    #[test]
    fn local_installation_distinguishes_interrupted_login_from_changed_files() -> Result<()> {
        let layout = uninstalled_layout()?;
        let mut manifest = publish_fixture(&layout)?;
        layout.prepare_login(&mut manifest, LoginOperation::Enable)?;
        let pending = serde_json::to_value(layout.installation(false)?)?;
        assert_eq!(pending["login_pending"], "enable");
        assert_eq!(pending["login_enabled"], false);
        layout.finish_login(&mut manifest, LoginOperation::Enable)?;
        let enabled = serde_json::to_value(layout.installation(false)?)?;
        assert_eq!(enabled["login_enabled"], true);
        assert_eq!(enabled["login_pending"], serde_json::Value::Null);
        synced_write(&layout.login, b"foreign", 0o600)?;
        let error = layout.installation(false).unwrap_err();
        assert!(error.to_string().contains("Login file is not owned"));
        assert_eq!(fs::read(&layout.login)?, b"foreign");
        fs::remove_file(&layout.login)?;
        let missing = serde_json::to_value(layout.installation(false)?)?;
        assert_eq!(missing["login_pending"], "disable");
        assert_eq!(missing["login_enabled"], false);
        synced_write(&layout.manifest, b"malformed", 0o600)?;
        let error = layout.installation(false).unwrap_err();
        assert!(error.to_string().contains("manifest is malformed"));
        fs::remove_dir_all(layout.home)?;
        Ok(())
    }

    #[test]
    fn bound_start_refuses_changed_generation_digest_or_file_before_intent() -> Result<()> {
        let layout = uninstalled_layout()?;
        let _lifecycle = layout.lock()?;
        let manifest = publish_fixture(&layout)?;
        let generation = manifest.generation.clone();
        let digest = manifest.files[0].hash.clone();
        let expected = (generation.clone(), digest.clone());
        assert_eq!(start_manifest(&layout, Some(expected.clone()))?, manifest);
        for stale in [
            (uuid::Uuid::new_v4().to_string(), digest),
            (generation, hash(b"other")),
        ] {
            let error = start_manifest(&layout, Some(stale)).unwrap_err();
            assert!(error.to_string().contains("reviewed installation changed"));
        }
        synced_write(&layout.executable(&manifest), b"changed", 0o700)?;
        for error in [
            layout.installation(false).unwrap_err(),
            start_manifest(&layout, Some(expected)).unwrap_err(),
        ] {
            assert!(error.to_string().contains("missing or changed"));
        }
        assert_eq!(layout.read_manifest()?, Some(manifest));
        assert!(!layout.paths.root.exists() && !layout.paths.socket_dir.exists());
        fs::remove_dir_all(layout.home)?;
        Ok(())
    }

    #[test]
    fn reviewed_start_binds_login_workspace_and_stopped_intent() -> Result<()> {
        let mut layout = uninstalled_layout()?;
        layout.paths.socket_dir = layout.home.join("sockets");
        let _lifecycle = layout.lock()?;
        let installed = publish_fixture(&layout)?;
        let expected = (installed.generation, installed.files[0].hash.clone());
        layout.paths.create()?;
        let _instance = InstanceLock::acquire(&layout.paths)?;
        let publish = |review| -> Result<Manifest> {
            let mut current = start_manifest(&layout, Some(expected.clone()))?;
            publish_start_intent(&layout, &mut current, review)?;
            Ok(current)
        };
        let refused = |review, reason: &str| -> Result<()> {
            let before = layout.read_manifest()?;
            let error = publish(Some(review)).unwrap_err();
            assert!(error.to_string().contains(reason), "{error:#}");
            assert_eq!(layout.read_manifest()?, before);
            Ok(())
        };
        let setup = ReviewedStart {
            login_enabled: false,
            has_workspace_data: false,
        };
        let enabled = ReviewedStart {
            login_enabled: true,
            ..setup
        };
        let retained = ReviewedStart {
            has_workspace_data: true,
            ..enabled
        };

        let mut manifest = publish(Some(setup))?;
        assert!(manifest.desired_running);
        refused(setup, "already requested")?;
        layout.set_desired_running(&mut manifest, false)?;
        let stage = publish_path(&layout.login)?;
        create_owned_directories(&layout.home, layout.login.parent().unwrap())?;
        let plist = layout.plist(&manifest, true)?;
        synced_write(&stage, &plist, 0o600)?;
        refused(setup, "Login publication is unfinished")?;
        assert_eq!(fs::read(&stage)?, plist);
        layout.prepare_login(&mut manifest, LoginOperation::Enable)?;
        refused(setup, "Login change is unfinished")?;
        layout.finish_login(&mut manifest, LoginOperation::Enable)?;
        refused(setup, "Start at login changed")?;
        fs::remove_file(&layout.login)?;
        refused(enabled, "Login change is unfinished")?;
        synced_write(&layout.login, b"foreign", 0o600)?;
        refused(enabled, "Login file is not owned")?;
        synced_write(&layout.login, &plist, 0o600)?;

        refused(retained, "Workspace data changed")?;
        std::os::unix::fs::symlink("missing", &layout.paths.database)?;
        refused(enabled, "Cannot verify workspace data")?;
        fs::remove_file(&layout.paths.database)?;
        synced_write(&layout.paths.database, b"fixture", 0o600)?;
        refused(enabled, "Workspace data changed")?;
        let started = publish(Some(retained))?;
        assert!(started.desired_running && started.login_enabled);
        assert_eq!(publish(None)?.revision, started.revision + 1);
        fs::remove_dir_all(layout.home)?;
        Ok(())
    }

    #[test]
    fn service_lifecycle_intent_and_prior_boot_unknown_refuse_cleanup() {
        let root = std::env::temp_dir().join(format!("agentpane-service-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let paths = InstancePaths::resolve(Some(root.join("instance"))).unwrap();
        paths.create().unwrap();
        let directory = root.join("installed");
        let layout = Layout {
            paths: paths.clone(),
            home: root.clone(),
            uid: unsafe { libc::geteuid() },
            lifecycle: root.join("instance-service.lock"),
            manifest: directory.join("current.json"),
            pending: directory.join("pending.json"),
            login: root.join("login.plist"),
            label: "com.agentpane.fixture".into(),
            directory,
        };
        let lifecycle = layout.lock().unwrap();
        assert!(layout.lock().is_err());
        let instance = InstanceLock::acquire(&paths).unwrap();
        assert!(layout.stopped_owner().is_err());
        drop(instance);
        let mut manifest = publish_fixture(&layout).unwrap();
        assert!(!layout.read_manifest().unwrap().unwrap().desired_running);
        layout.set_desired_running(&mut manifest, true).unwrap();
        assert!(layout.read_manifest().unwrap().unwrap().desired_running);
        layout.set_desired_running(&mut manifest, false).unwrap();
        assert_eq!(layout.read_manifest().unwrap(), Some(manifest.clone()));
        assert!(!layout.login.exists());
        let pending = serde_json::to_vec(&PendingInstall {
            previous: None,
            next: manifest.clone(),
        })
        .unwrap();
        synced_write(&layout.pending, &pending, 0o600).unwrap();
        let stopped_revision = manifest.revision;
        for _ in 0..2 {
            layout.set_desired_running(&mut manifest, false).unwrap();
        }
        assert_eq!(manifest.revision, stopped_revision);
        assert_eq!(fs::read(&layout.pending).unwrap(), pending);
        let mut mismatched = manifest.clone();
        mismatched.revision += 1;
        assert!(layout.set_desired_running(&mut mismatched, false).is_err());
        layout.reconcile_pending(b"fixture executable").unwrap();
        assert_eq!(layout.read_manifest().unwrap(), Some(manifest.clone()));
        assert!(!layout.pending.exists());

        let assert_refused = |binding: &InstalledStopBinding, host: Option<&str>| {
            let before = fs::read(&layout.manifest).unwrap();
            let error = layout.clear_bound_intent(binding, host).unwrap_err();
            assert!(error.to_string().contains("changed"), "{error:#}");
            assert_eq!(fs::read(&layout.manifest).unwrap(), before);
        };
        layout.set_desired_running(&mut manifest, true).unwrap();
        let stale = layout.prepare_uninstall().unwrap();
        layout.set_desired_running(&mut manifest, true).unwrap();
        assert_refused(&stale, None);
        let current = layout.prepare_uninstall().unwrap();
        let instance = layout.stopped_owner().unwrap();
        let stopped = layout.clear_bound_intent(&current, None).unwrap();
        assert_eq!(stopped.revision, current.revision + 1);
        drop(instance);
        manifest = layout.read_manifest().unwrap().unwrap();
        assert!(!manifest.desired_running);
        assert!(layout.bound_manifest(&stale).is_err());
        let stale = layout.prepare_uninstall().unwrap();
        let replacement = layout.dormant_manifest(b"replacement").unwrap();
        layout.publish(&replacement).unwrap();
        assert_refused(&stale, None);
        layout.publish(&manifest).unwrap();

        let record_host = |boot: &str| {
            let record = crate::server::InstanceRecord {
                instance_id: uuid::Uuid::new_v4().to_string(),
                boot_id: boot.into(),
                pid: 1,
                address: format!("unix://{}", paths.control_socket.display()),
                data_dir: paths.root.clone(),
                control_socket: paths.control_socket.clone(),
                role_socket: paths.role_socket.clone(),
                started_at: "fixture".into(),
                status: "stopped".into(),
            };
            let bytes = serde_json::to_vec(&record).unwrap();
            crate::config::atomic_write(&paths.instance_file, &bytes).unwrap();
        };
        let first = uuid::Uuid::new_v4().to_string();
        record_host(&first);
        assert_refused(&stale, Some(&first));
        assert_refused(&stale, None);
        let stale = layout.prepare_uninstall().unwrap();
        let second = uuid::Uuid::new_v4().to_string();
        assert_refused(&stale, Some(&second));
        record_host(&second);
        assert_refused(&stale, None);
        let current = layout.prepare_uninstall().unwrap();
        let instance = layout.stopped_owner().unwrap();
        let stopped = layout.clear_bound_intent(&current, None).unwrap();
        assert_eq!(stopped.revision, current.revision);
        assert!(!layout.bound_manifest(&stopped).unwrap().desired_running);
        drop(instance);

        let stage = publish_path(&layout.login).unwrap();
        for operation in [LoginOperation::Enable, LoginOperation::Disable] {
            layout.prepare_login(&mut manifest, operation).unwrap();
            assert_eq!(
                layout.login_state(&manifest).unwrap(),
                (!operation.enabled(), Some(operation))
            );
            let error = layout.validate_login(&manifest).unwrap_err();
            assert!(error.to_string().contains(operation.command()));
            let error = layout.validate_removal(&manifest).unwrap_err();
            assert!(error.to_string().contains(operation.command()));
            if operation.enabled() {
                let plist = layout.plist(&manifest, true).unwrap();
                synced_write(&layout.login, &plist, 0o600).unwrap();
                synced_write(&stage, &plist, 0o600).unwrap();
                let mut legacy = manifest.clone();
                legacy.login_pending = None;
                layout.publish(&legacy).unwrap();
                let before = fs::read(&layout.manifest).unwrap();
                assert!(layout.prepare_uninstall().is_err());
                assert_eq!(fs::read(&stage).unwrap(), plist);
                assert_eq!(fs::read(&layout.manifest).unwrap(), before);
                layout.publish(&manifest).unwrap();
            } else {
                remove_if_present(&layout.login).unwrap();
            }
            manifest = layout.read_manifest().unwrap().unwrap();
            assert_eq!(
                layout.login_state(&manifest).unwrap(),
                (operation.enabled(), Some(operation))
            );
            let opposite = if operation.enabled() {
                LoginOperation::Disable
            } else {
                LoginOperation::Enable
            };
            assert!(layout.prepare_login(&mut manifest, opposite).is_err());
            let mut legacy = manifest.clone();
            legacy.login_pending = None;
            assert_eq!(layout.login_state(&legacy).unwrap().1, Some(operation));
            layout.prepare_login(&mut manifest, operation).unwrap();
            layout.finish_login(&mut manifest, operation).unwrap();
            assert!(!stage.exists());
            assert_eq!(
                layout.login_state(&manifest).unwrap(),
                (operation.enabled(), None)
            );
            assert!(!manifest.desired_running);
        }
        layout
            .prepare_login(&mut manifest, LoginOperation::Enable)
            .unwrap();
        layout
            .finish_login(&mut manifest, LoginOperation::Enable)
            .unwrap();
        let generation = layout.generation_dir(&manifest.generation);
        let saved_generation = root.join("retained-generation");
        fs::rename(&generation, &saved_generation).unwrap();
        std::os::unix::fs::symlink(root.join("absent-generation"), &generation).unwrap();
        let records = || {
            (
                fs::read(&layout.manifest).unwrap(),
                fs::read(&layout.login).unwrap(),
            )
        };
        let before = records();
        let error = layout.validate_removal(&manifest).unwrap_err();
        assert!(error.to_string().contains("non-symlink"));
        assert!(layout.remove_generation(&manifest).is_err());
        assert_eq!(records(), before);
        fs::remove_file(&generation).unwrap();
        fs::rename(&saved_generation, &generation).unwrap();
        let store = crate::store::Store::open(&paths.database).unwrap();
        store.lock().unwrap().execute_batch(
            "INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,selection_json,
               max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
               VALUES('prior-batch','prior-operation','h','p','[]',1,1,'running',
                 '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,evidence_key,
               state,created_at,updated_at)
               VALUES('prior-invocation','prior-batch',0,'codex','inert-local','none','prior-key',
                 'delivery_unknown','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO sessions(id,provider_validation_invocation_id,provider,status,launch_state,
               launch_config_json,executable_version,transcript_epoch,launch_boot_identity,created_at,updated_at)
               VALUES('prior-unknown','prior-invocation','codex','recovery_required','spawning',
                 '{}','fixture','prior-epoch','unversioned-unknown',
                 '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        ).unwrap();
        let refusal = format!("{:#}", layout.stopped_owner().err().unwrap());
        assert!(refusal.contains("quiescence is unknown"), "{refusal}");
        let refusal = format!("{:#}", acquire_install_owner(&paths).err().unwrap());
        assert!(refusal.contains("quiescence is unknown"), "{refusal}");
        assert!(layout.executable(&manifest).exists());
        let readonly = crate::store::Store::open_current_readonly(&paths.database).unwrap();
        assert!(readonly
            .lock()
            .unwrap()
            .execute("DELETE FROM sessions", [])
            .is_err());
        drop(readonly);
        synced_write(&layout.executable(&manifest), b"changed executable", 0o700).unwrap();
        assert!(layout.validate_files(&manifest, false).is_err());
        assert!(layout.executable(&manifest).exists());
        synced_write(&layout.executable(&manifest), b"fixture executable", 0o700).unwrap();
        // Retire only the synthetic unknown row after asserting its refusal.
        let retire_unknown = "DELETE FROM sessions WHERE id='prior-unknown'";
        store.lock().unwrap().execute(retire_unknown, []).unwrap();
        let version = crate::store::CURRENT_SCHEMA_VERSION;
        store
            .lock()
            .unwrap()
            .pragma_update(None, "user_version", version + 1)
            .unwrap();
        let refusal = acquire_install_owner(&paths).err().unwrap();
        assert!(refusal.to_string().contains(&format!(
            "unsupported database schema version {}",
            version + 1
        )));
        store
            .lock()
            .unwrap()
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(store);
        let instance = layout.stopped_owner().unwrap();
        assert!(manifest.login_enabled && manifest.login_pending.is_none());
        layout.remove_generation(&manifest).unwrap();
        remove_if_present(&layout.login).unwrap();
        assert_eq!(layout.read_manifest().unwrap(), Some(manifest.clone()));
        let binding = layout.prepare_uninstall().unwrap();
        let stopped = layout.clear_bound_intent(&binding, None).unwrap();
        assert_eq!(layout.bound_manifest(&stopped).unwrap(), manifest);
        layout.validate_removal(&manifest).unwrap();
        assert!(!generation.exists() && !layout.login.exists());
        layout.remove_generation(&manifest).unwrap();
        remove_if_present(&layout.login).unwrap();
        remove_if_present(&layout.manifest).unwrap();
        fs::remove_dir(&layout.directory).unwrap();
        sync_dir(layout.directory.parent().unwrap()).unwrap();
        drop((instance, lifecycle));
        fs::remove_dir_all(root).unwrap();
    }
}
