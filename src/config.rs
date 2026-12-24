use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstancePaths {
    pub root: PathBuf,
    pub state: PathBuf,
    pub logs: PathBuf,
    pub transcripts: PathBuf,
    pub artifacts: PathBuf,
    pub runtime: PathBuf,
    pub socket_dir: PathBuf,
    pub hooks: PathBuf,
    pub database: PathBuf,
    pub instance_file: PathBuf,
    pub lock_file: PathBuf,
    pub control_socket: PathBuf,
    pub role_socket: PathBuf,
}

impl InstancePaths {
    pub fn root_key(&self) -> String {
        hex::encode(Sha256::digest(self.root.as_os_str().as_encoded_bytes()))
    }

    pub fn resolve(override_path: Option<PathBuf>) -> Result<Self> {
        let root = match override_path {
            Some(path) => {
                if !path.is_absolute() {
                    bail!("--data-dir must be an absolute path: {}", path.display());
                }
                canonical_identity(&path)?
            }
            None => {
                let home = env::var_os("HOME").context("HOME is not set; pass --data-dir")?;
                canonical_identity(&default_root(Path::new(&home))?)?
            }
        };
        let previous_database = root.join("state/agenticjira.sqlite3");
        match fs::symlink_metadata(&previous_database) {
            Ok(_) => bail!(
                "This folder contains an earlier database at {}. AgentPane cannot migrate it. Choose a new folder with --data-dir to keep the existing data intact.",
                previous_database.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", previous_database.display()))
            }
        }
        Ok(Self::from_root(root))
    }

    // Preview can report an unsupported folder without authorizing startup.
    pub(crate) fn for_workspace_review(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            bail!("The workspace folder must be an absolute path.");
        }
        Ok(Self::from_root(canonical_identity(path)?))
    }

    fn from_root(root: PathBuf) -> Self {
        let state = root.join("state");
        let runtime = root.join("run");
        let socket_dir = short_socket_directory(&root);
        Self {
            database: state.join("agentpane.sqlite3"),
            instance_file: runtime.join("instance.json"),
            lock_file: runtime.join("instance.lock"),
            control_socket: socket_dir.join("control.sock"),
            role_socket: socket_dir.join("role.sock"),
            logs: root.join("logs"),
            transcripts: root.join("transcripts"),
            artifacts: root.join("artifacts"),
            hooks: root.join("hooks").join("v1"),
            socket_dir,
            root,
            state,
            runtime,
        }
    }

    pub fn create(&self) -> Result<()> {
        for path in [
            &self.root,
            &self.state,
            &self.logs,
            &self.transcripts,
            &self.artifacts,
            &self.runtime,
            &self.hooks,
        ] {
            fs::create_dir_all(path)
                .with_context(|| format!("create instance directory {}", path.display()))?;
            let metadata = fs::symlink_metadata(path)?;
            if metadata.file_type().is_symlink()
                || !metadata.is_dir()
                || metadata.uid() != unsafe { libc::geteuid() }
            {
                bail!(
                    "instance directory must be owned and must not be a symlink: {}",
                    path.display()
                )
            }
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            validate_private_directory(path)?;
        }
        create_private_socket_directory(&self.socket_dir)?;
        Ok(())
    }
}

pub(crate) fn instances_directory(home: &Path) -> PathBuf {
    home.join("Library/Application Support/AgentPane/Instances")
}

pub(crate) fn default_root(home: &Path) -> Result<PathBuf> {
    use std::io::Read;
    let instances = instances_directory(home);
    let selection = instances.join("current");
    match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&selection)
    {
        Ok(file) => {
            let metadata = file.metadata()?;
            if !metadata.is_file()
                || metadata.uid() != unsafe { libc::geteuid() }
                || metadata.mode() & 0o077 != 0
                || metadata.len() != 36
            {
                bail!("Invalid AgentPane instance selection. Use --data-dir to select a folder.")
            }
            let mut name = String::new();
            file.take(37).read_to_string(&mut name)?;
            let id =
                uuid::Uuid::parse_str(&name).context("Invalid AgentPane instance identifier")?;
            let path = instances.join(id.to_string());
            validate_private_directory(&path)
                .context("Selected AgentPane instance is unavailable")?;
            Ok(path)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(instances.join("Default")),
        Err(error) => Err(error).context("Read AgentPane instance selection"),
    }
}

fn validate_private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        bail!(
            "instance directory must not be a symlink: {}",
            path.display()
        )
    }
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "instance directory must be owned by the current user: {}",
            path.display()
        )
    }
    if metadata.mode() & 0o077 != 0 {
        bail!(
            "instance directory must have owner-only permissions: {}",
            path.display()
        )
    }
    Ok(())
}

fn canonical_identity(path: &Path) -> Result<PathBuf> {
    let mut existing = path;
    let mut missing = Vec::<OsString>::new();
    while !existing.exists() {
        let name = existing
            .file_name()
            .context("data directory has no existing ancestor")?;
        missing.push(name.to_owned());
        existing = existing
            .parent()
            .context("data directory has no existing ancestor")?;
    }
    let mut resolved = fs::canonicalize(existing).with_context(|| {
        format!(
            "canonicalize data directory ancestor {}",
            existing.display()
        )
    })?;
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

pub(crate) fn create_private_socket_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => validate_socket_directory(path, &metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .with_context(|| format!("create private socket directory {}", path.display()))?;
            let metadata = fs::symlink_metadata(path)?;
            validate_socket_directory(path, &metadata)
        }
        Err(error) => {
            Err(error).with_context(|| format!("inspect socket directory {}", path.display()))
        }
    }
}

fn validate_socket_directory(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    if metadata.file_type().is_symlink() {
        bail!("socket directory must not be a symlink: {}", path.display())
    }
    if !metadata.is_dir() {
        bail!("socket path is not a directory: {}", path.display())
    }
    let effective_uid = unsafe { libc::geteuid() };
    if metadata.uid() != effective_uid {
        bail!(
            "socket directory {} is owned by uid {}, expected {}",
            path.display(),
            metadata.uid(),
            effective_uid
        )
    }
    if metadata.mode() & 0o077 != 0 {
        bail!(
            "socket directory {} has group/world permissions {:03o}; remove it or set mode 0700",
            path.display(),
            metadata.mode() & 0o777
        )
    }
    Ok(())
}

fn short_socket_directory(root: &Path) -> PathBuf {
    let digest = hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()));
    #[cfg(target_os = "macos")]
    let base = PathBuf::from("/private/tmp");
    #[cfg(not(target_os = "macos"))]
    let base = std::env::temp_dir();
    base.join(format!("agentpane-{}", &digest[..20]))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_mode(path, bytes, None)
}

pub fn atomic_write_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    let parent = path.parent().context("file has no parent directory")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let mut file = options
        .open(&temporary)
        .with_context(|| format!("create {}", temporary.display()))?;
    let staged = (|| -> Result<()> {
        if let Some(mode) = mode {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    let published = staged
        .with_context(|| format!("write and sync {}", temporary.display()))
        .and_then(|()| {
            fs::rename(&temporary, path).with_context(|| format!("publish {}", path.display()))
        });
    if let Err(error) = published {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    fs::File::open(parent).and_then(|dir| dir.sync_all()).with_context(|| {
        format!("{} was published, but syncing its parent directory failed; durability is uncertain", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_resolution_refuses_an_earlier_database_without_modifying_it() -> Result<()> {
        let root = env::temp_dir().join(format!("agentpane-state-{}", uuid::Uuid::new_v4()));
        let state = root.join("state");
        fs::create_dir_all(&state)?;
        let previous = state.join("agenticjira.sqlite3");
        fs::write(&previous, b"original")?;
        let error = InstancePaths::resolve(Some(root.clone())).unwrap_err();
        assert!(error.to_string().contains("cannot migrate"));
        assert_eq!(fs::read(previous)?, b"original");
        assert!(!state.join("agentpane.sqlite3").exists());
        assert!(!root.join("run").exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn atomic_write_preserves_mode_and_replaces_by_rename() -> Result<()> {
        let root = env::temp_dir().join(format!("agentpane-atomic-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let path = root.join("state");
        atomic_write_mode(&path, b"old", Some(0o600))?;
        let mut old = fs::File::open(&path)?;
        assert_eq!(old.metadata()?.mode() & 0o777, 0o600);
        atomic_write_mode(&path, b"current", Some(0o555))?;
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o555);
        assert_eq!(fs::read(&path)?, b"current");
        let mut previous = Vec::new();
        std::io::Read::read_to_end(&mut old, &mut previous)?;
        assert_eq!(previous, b"old");
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn atomic_write_cleans_temporary_file_when_rename_fails() -> Result<()> {
        let root = env::temp_dir().join(format!("agentpane-atomic-{}", uuid::Uuid::new_v4()));
        let path = root.join("existing-directory");
        fs::create_dir_all(&path)?;
        let error = atomic_write(&path, b"unpublished").unwrap_err();
        assert!(error.to_string().contains("publish"));
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(&root)?.count(), 1);
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
