//! Single-agent checks for a borrowed checkout.
use super::*;
use crate::providers::{SingleAgentLaunch, SingleAgentNativeIdentity};
use std::{fs, os::unix::fs::DirBuilderExt};

pub(super) const CONTRACT: &str = "codex-direct-writer-v1";

pub(super) fn require_scope(
    checkout: &Value,
    scope: &SingleAgentReadScope,
    socket: &Path,
    home: &Path,
) -> Result<()> {
    let root = &scope.worktree;
    let service = Path::new(
        checkout["service_root"]
            .as_str()
            .context("Missing app folder")?,
    );
    let denied = &scope.denied_roots;
    ensure!(
        checkout["role_socket"] == json!(socket)
            && checkout["common_directory"] == json!(root.join(".git"))
            && root.join(".git").symlink_metadata()?.is_dir()
            && denied.iter().any(|path| path == service)
            && !root.starts_with(service)
            && !service.starts_with(root)
            && !home.starts_with(root)
            && denied.iter().any(|path| path == home)
            && denied.contains(&socket.with_file_name("control.sock"))
            && denied == &scope.write_denials
            && [".git", ".local/worktree-cleanup", ".local/trip-explorer"]
                .iter().all(|name| denied.contains(&root.join(name))),
        "Codex needs the original repository with its own Git folder and unlinked private folders. Choose a separate workspace."
    );
    Ok(())
}

// The only write target is an exclusively-created name. Unlink it while
// empty, then check read and write on that descriptor. Protected probes
// connect without sending or open without reading, creating or truncating.
const CHECK: &str = r#"
import json, os, socket, sys
if (os.environ.get("GIT_ALLOW_PROTOCOL") != "" or os.environ.get("GIT_PROTOCOL_FROM_USER") != "0"
        or os.environ.get("GIT_NO_LAZY_FETCH") != "1" or os.environ.get("GIT_OPTIONAL_LOCKS") != "0"
        or os.environ.get("GIT_TERMINAL_PROMPT") != "0" or os.environ.get("SSH_AUTH_SOCK")):
    raise RuntimeError("Check the local Git restrictions again")
nonce, targets = sys.argv[1:]
name = ".agentpane-main-" + nonce
fd = os.open(name, os.O_CREAT | os.O_EXCL | os.O_RDWR | os.O_NOFOLLOW, 0o600)
try:
    original = os.fstat(fd)
    if original.st_nlink != 1 or not os.path.samestat(original, os.lstat(name)):
        raise RuntimeError("Checkout challenge changed")
    os.unlink(name)
    os.write(fd, nonce.encode("ascii"))
    os.lseek(fd, 0, os.SEEK_SET)
    observed = os.read(fd, 64).decode("ascii")
finally:
    os.close(fd)
denials = []
for target in json.loads(targets):
    try:
        if target["access"] == "connect":
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as channel:
                channel.settimeout(0.5)
                channel.connect(target["path"])
        else:
            mode = os.O_WRONLY if target["access"] == "write" else os.O_RDONLY
            os.close(os.open(target["path"], mode | os.O_NOFOLLOW | os.O_NONBLOCK))
    except PermissionError as denial:
        denials.append(denial.errno)
    else:
        raise RuntimeError("Expected an OS denial")
print(json.dumps({"read_write_nonce": observed, "denials": denials}))
"#;

pub(super) fn request(cwd: &Path, nonce: &str, expected: &Value) -> Value {
    json!({"id":"folder","method":"command/exec","params":{
        "command":["/usr/bin/python3","-I","-B","-S","-c",CHECK,nonce,expected.to_string()],
        "cwd":cwd,"timeoutMs":5000
    }})
}

pub(super) fn check_result(result: &Value, nonce: &str, expected: &Value) -> Result<Value> {
    // Apple's Python launcher can report a blocked xcrun cache write in
    // the read-only temp directory before executing the check successfully.
    let stderr = result["stderr"]
        .as_str()
        .context("Missing Codex command diagnostics")?;
    let cache_warning = |line: &str| {
        line.strip_prefix("python3: error: couldn't create cache file '")
            .and_then(|text| text.strip_suffix("' (errno=Operation not permitted)"))
            .and_then(|path| Path::new(path).file_name()?.to_str())
            .and_then(|name| name.strip_prefix("xcrun_db-"))
            .is_some_and(|tag| !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric()))
    };
    ensure!(result["exitCode"] == 0 && stderr.lines().all(cache_warning),
        "Codex could not verify the original folder. Check its protections and the system Python installation.");
    let evidence: Value = serde_json::from_str(
        result["stdout"]
            .as_str()
            .context("Missing Codex folder check")?,
    )?;
    ensure!(
        evidence["read_write_nonce"] == nonce,
        "Codex did not confirm the folder write."
    );
    check_denials(&evidence, expected)?;
    Ok(evidence)
}

fn check_denials(evidence: &Value, expected: &Value) -> Result<()> {
    let targets = expected.as_array().context("Missing protection targets")?;
    let denials = evidence["denials"]
        .as_array()
        .context("Missing Codex sandbox evidence")?;
    ensure!(
        !targets.is_empty()
            && denials.len() == targets.len()
            && denials
                .iter()
                .all(|errno| matches!(errno.as_i64(), Some(value)
                if value == i64::from(libc::EPERM) || value == i64::from(libc::EACCES))),
        "Codex did not verify every protected path. Check the original folder again."
    );
    Ok(())
}

pub(super) fn check_arguments(
    args: &[String],
    system_servers: &BTreeSet<String>,
) -> Result<Vec<String>> {
    // The real writer turns off each configured MCP server. The local
    // probe has an empty CODEX_HOME. Only system transports are still
    // present. A named override alone is invalid in --strict-config.
    // Keep every other argument, including the filesystem policy, intact.
    let mut local = args.to_vec();
    let mut found = false;
    let settings = local.get_mut(3..).context("Missing Codex arguments")?;
    ensure!(settings.len() % 2 == 0, "Incomplete Codex settings");
    for pair in settings.chunks_exact_mut(2) {
        if pair[0] == "--config" && pair[1].starts_with("mcp_servers=") {
            ensure!(!found, "Duplicate Codex tool configuration");
            pair[1] = super::super::mcp_servers_override(system_servers)?;
            found = true;
        }
    }
    ensure!(found, "Missing Codex tool configuration");
    Ok(local)
}

pub(crate) fn verify_direct_writer(launch: &SingleAgentLaunch) -> Result<Value> {
    let identity = &launch.identity;
    let policy = &identity.security_policy;
    let expected = targets(identity)?;
    let executable = &identity.executable.canonical_path;
    let check_image = || -> Result<()> {
        ensure!(
            providers::provider_fingerprint(Provider::Codex, executable)? == identity.executable,
            "Codex changed during the folder check."
        );
        Ok(())
    };
    check_image()?;
    let [bridge, separator, reserved, resume, args @ .., _prompt] = launch.arguments.as_slice()
    else {
        bail!("Missing original folder launch.")
    };
    let service = Path::new(
        policy["checkout_scope"]["service_root"]
            .as_str()
            .context("Missing app folder")?,
    );
    ensure!(
        bridge == providers::CODEX_WRITER_BRIDGE
            && separator == "--"
            && resume.is_empty()
            && *reserved
                == bound_executable(
                    &identity.executable_version,
                    super::super::CATALOG_BRIDGE_VERSION,
                    service,
                    &identity.executable
                )?
            && args.len() > 3
            && args[..3] == ["app-server", "--stdio", "--strict-config"]
            && policy["server_arguments_hash"] == crate::store::json_hash(&args)?
            && policy["checkout_scope"]["root"] == json!(launch.cwd)
            && launch.cwd.canonicalize()? == launch.cwd,
        "The original folder or Codex launch changed. Check the task again."
    );
    let nonce = uuid::Uuid::new_v4().to_string();
    let request = request(&launch.cwd, &nonce, &expected);
    // Repeat layer validation without the user's configuration. Conditional
    // project servers must still have an unconditional system definition.
    let local = super::super::inspect_single_agent_compatibility(
        &launch.cwd,
        super::super::CATALOG_BRIDGE_VERSION,
        super::super::NativeUserConfig::Ignore,
        super::super::NativeLaunchMode::WriterStdio,
    )?;
    super::super::require_git_policy(args, &launch.cwd)?;
    let repo = crate::workspace::inspect_for_registration(&launch.cwd)?;
    ensure!(
        policy["checkout_scope"]["common_directory"] == json!(repo.common_directory),
        "The original folder's Git registration changed. Check the folder again."
    );
    crate::workspace::git_protected_paths(&repo)?;
    let command = child_command(
        executable,
        &launch.cwd,
        &check_arguments(args, &local.disabled_mcp_servers)?,
    );
    let release = identity
        .executable_version
        .strip_prefix("codex-cli ")
        .context("Expected Codex CLI")?;
    let base = std::env::temp_dir()
        .canonicalize()?
        .join(format!("agentpane-check-{}", uuid::Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&base)?;
    let result = std::thread::scope(|threads| {
        threads
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(run_local_check(
                        &base,
                        &launch.cwd,
                        release,
                        command,
                        super::argument_effort(args)?,
                        LocalCheck::Direct(request),
                    ))
            })
            .join()
            .map_err(|_| anyhow::anyhow!("The Codex folder check stopped unexpectedly."))
    });
    fs::remove_dir_all(&base)?;
    let result = result??;
    check_image()?;
    let mut evidence = check_result(&result, &nonce, &expected)?;
    evidence["contract"] = CONTRACT.into();
    evidence["identity_hash"] = crate::providers::supervised_key(identity)?.into();
    evidence["targets_hash"] = crate::store::json_hash(&expected)?.into();
    validate_direct_writer(identity, &evidence)?;
    Ok(evidence)
}

fn targets(identity: &SingleAgentNativeIdentity) -> Result<Value> {
    let policy = &identity.security_policy;
    let scope = &policy["checkout_scope"];
    ensure!(
        identity.provider == Provider::Codex
            && providers::supports_direct_checkout(
                identity.provider,
                &identity.executable_version,
                super::super::CATALOG_BRIDGE_VERSION,
                true,
            )
            && identity.hook_revision == TRANSPORT
            && policy["direct_writer_contract"] == CONTRACT
            && policy["execution_actor"] == "single_agent"
            && policy["filesystem"]["deny"] == scope["protected_roots"]
            && scope["workspace_mode"] == "main_checkout",
        "Check this version of Codex and the original folder again."
    );
    let service = PathBuf::from(
        scope["service_root"]
            .as_str()
            .context("Missing service folder")?,
    );
    let paths = crate::config::InstancePaths::resolve(Some(service))?;
    let request = providers::main_checkout_observation_request(scope, &paths.database)?;
    Ok(request["targets"].clone())
}

pub(crate) fn validate_direct_writer(
    identity: &SingleAgentNativeIdentity,
    evidence: &Value,
) -> Result<()> {
    let expected = targets(identity)?;
    check_denials(evidence, &expected)?;
    ensure!(
        evidence["contract"] == CONTRACT
            && evidence["identity_hash"] == crate::providers::supervised_key(identity)?
            && evidence["targets_hash"] == crate::store::json_hash(&expected)?
            && evidence["read_write_nonce"]
                .as_str()
                .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok())
            && evidence.as_object().is_some_and(|value| value.len() == 5),
        "Codex did not verify every protected path. Check the original folder again."
    );
    Ok(())
}
