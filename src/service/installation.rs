use super::*;

#[derive(Debug, Serialize)]
pub(crate) struct Installation {
    instance_key: String,
    data_dir: PathBuf,
    installed: bool,
    has_workspace_data: bool,
    login_enabled: bool,
    login_pending: Option<LoginOperation>,
    desired_running: bool,
    generation: Option<String>,
    pending_installation: bool,
    installed_executable_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    startup_state: Option<StartupState>,
    paths: VerificationPaths,
}

#[derive(Debug, Serialize)]
struct VerificationPaths {
    database: PathBuf,
    directories: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

pub(crate) fn inspect_installation(
    paths: &InstancePaths,
    missing_endpoint: bool,
) -> Result<Installation> {
    Layout::new(paths)?.installation(missing_endpoint)
}

impl ServiceStatus {
    pub(super) fn startup_requested(&self) -> bool {
        self.desired_running && !self.pending_installation
    }
}

impl Layout {
    pub(super) fn local_status(&self) -> Result<(ServiceStatus, Option<Manifest>)> {
        let manifest = self.read_manifest()?;
        let pending = self.pending.try_exists()?;
        let (login_enabled, login_pending) = match &manifest {
            Some(manifest) => {
                self.validate_files(manifest, false)?;
                self.login_state(manifest)?
            }
            None => (false, None),
        };
        let status = ServiceStatus {
            instance_key: self.paths.root_key(),
            data_dir: self.paths.root.clone(),
            diagnostics: self.paths.logs.clone(),
            installed: manifest.is_some(),
            has_workspace_data: self.paths.database.try_exists().unwrap_or(true),
            login_enabled,
            login_pending,
            desired_running: manifest.as_ref().is_some_and(|m| m.desired_running),
            generation: manifest.as_ref().map(|m| m.generation.clone()),
            pending_installation: pending,
            observed: "offline_or_unavailable".into(),
            incarnation: None,
            installed_executable_sha256: manifest.as_ref().map(|m| m.files[0].hash.clone()),
            startup_state: None,
            revision: manifest.as_ref().map(|m| m.revision),
            pid: None,
        };
        Ok((status, manifest))
    }

    pub(super) fn startup_state(&self, manifest: &Manifest) -> StartupState {
        match self.loaded_job(manifest) {
            Ok(Some(LaunchJob::Active(_))) => StartupState::Starting,
            Ok(Some(LaunchJob::Inactive)) => StartupState::Exited,
            Ok(None) => StartupState::NotLoaded,
            Err(_) => StartupState::Unavailable,
        }
    }

    fn verification_paths(&self, manifest: Option<&Manifest>) -> Result<VerificationPaths> {
        let login_dir = self.login.parent().context("login parent missing")?;
        let mut directories = vec![self.directory.clone(), login_dir.to_owned()];
        let mut files = vec![
            self.manifest.clone(),
            self.pending.clone(),
            self.login.clone(),
        ];
        if let Some(manifest) = manifest {
            directories.push(self.generation_dir(&manifest.generation));
            files.push(self.executable(manifest));
            files.push(self.start_plist(manifest));
        }
        Ok(VerificationPaths {
            database: self.paths.database.clone(),
            directories,
            files,
        })
    }

    pub(super) fn installation(&self, missing_endpoint: bool) -> Result<Installation> {
        let (status, manifest) = self.local_status()?;
        let startup_state = manifest
            .as_ref()
            .filter(|_| missing_endpoint && status.startup_requested())
            .map(|manifest| self.startup_state(manifest));
        Ok(Installation {
            instance_key: status.instance_key,
            data_dir: status.data_dir,
            installed: status.installed,
            has_workspace_data: status.has_workspace_data,
            login_enabled: status.login_enabled,
            login_pending: status.login_pending,
            desired_running: status.desired_running,
            generation: status.generation,
            pending_installation: status.pending_installation,
            installed_executable_sha256: status.installed_executable_sha256,
            startup_state,
            paths: self.verification_paths(manifest.as_ref())?,
        })
    }
}
