use super::{
    codex, InspectionStream, ProviderFilesChanged, ProviderInstallation, INSPECTION_OUTPUT_LIMIT,
    INSPECTION_TIMEOUT,
};
use crate::domain::{ExecutableFingerprint, Provider};
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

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

pub(crate) fn provider_fingerprint(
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

/// Inspect only the CLI's command surface, without project or account settings.
pub(super) fn local_cli_help(
    installation: &ProviderInstallation,
    subcommands: &[&str],
) -> Result<String> {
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
pub(super) fn require_help_entries(help: &str, section: &str, required: &[&str]) -> Result<()> {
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
