use super::bounded_inspection;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) const INTERACTIVE_VERSION: &str = "1.5.25";

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Installation {
    Unavailable,
    InspectionFailed,
    Installed {
        version: String,
        runtime: Runtime,
        sign_in: SignIn,
    },
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Runtime {
    ManagedSignInBlockedInQualification,
    InteractiveRoleToolsObserved,
    Unqualified,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SignIn {
    Unchecked,
    CliAvailable,
    AuthenticationRequired,
    Undetermined,
}

pub(crate) fn inspect() -> Installation {
    let mut installation = inspect_command(Command::new("agy"));
    if let Installation::Installed {
        runtime:
            Runtime::ManagedSignInBlockedInQualification | Runtime::InteractiveRoleToolsObserved,
        sign_in,
        version,
    } = &mut installation
    {
        *sign_in = check_sign_in(version).unwrap_or(SignIn::Undetermined);
    }
    installation
}

fn inspect_command(mut command: Command) -> Installation {
    let result = bounded_inspection(
        command.current_dir("/").arg("--version"),
        "inspect AGY version",
        Duration::from_secs(4),
    );
    let bytes = match result {
        Ok((status, bytes)) if status.success() => bytes,
        Err(error)
            if error.downcast_ref::<io::Error>().map(io::Error::kind)
                == Some(io::ErrorKind::NotFound) =>
        {
            return Installation::Unavailable;
        }
        _ => return Installation::InspectionFailed,
    };
    let Ok(output) = std::str::from_utf8(&bytes) else {
        return Installation::InspectionFailed;
    };
    let version = output.trim();
    if version.len() > 96
        || !version.starts_with(|c: char| c.is_ascii_digit())
        || !version
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
    {
        return Installation::InspectionFailed;
    }
    let runtime = match (cfg!(target_os = "macos"), version) {
        (true, "1.5.20") => Runtime::ManagedSignInBlockedInQualification,
        (true, INTERACTIVE_VERSION) => Runtime::InteractiveRoleToolsObserved,
        _ => Runtime::Unqualified,
    };
    Installation::Installed {
        version: version.to_owned(),
        runtime,
        sign_in: SignIn::Unchecked,
    }
}

// AGY resolves --gemini-dir relative to HOME. Keep its credential lookup intact,
// but give this inspection its own empty workspace, logs and session storage.
fn check_sign_in(version: &str) -> anyhow::Result<SignIn> {
    let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("missing home"))?;
    let home = Path::new(&home);
    anyhow::ensure!(home.is_absolute(), "relative home");
    let relative =
        Path::new("Library/Caches").join(format!("llmrelay-agy-{}", uuid::Uuid::new_v4()));
    let root = home.join(&relative);
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let result = (|| {
        let workspace = root.join("workspace");
        fs::create_dir(&workspace)?;
        let state = relative.join("state");
        let config = home.join(&state).join("antigravity-cli");
        fs::create_dir_all(&config)?;
        fs::write(
            config.join("settings.json"),
            br#"{"enableTerminalSandbox":true,"toolPermission":"request-review"}"#,
        )?;
        let path = std::env::var_os("PATH").ok_or_else(|| anyhow::anyhow!("missing PATH"))?;
        let path = std::env::join_paths(std::env::split_paths(&path).filter(|p| p.is_absolute()))?;
        let mut command = Command::new("agy");
        command
            .env_clear()
            .env("HOME", home)
            .env("PATH", path)
            .env("TMPDIR", &root)
            .env("LANG", "en_US.UTF-8")
            .current_dir(&workspace)
            .args([
                "acp",
                "--stdio",
                "--process-per-session",
                "--sandbox",
                "--include-default-customizations=false",
                "--disable-telemetry",
                "--gemini-dir",
            ])
            .arg(state)
            .args(["--app-data-dir", "antigravity-cli", "--log-file"])
            .arg(root.join("acp.log"));
        inspect_account(&mut command, &workspace, version)
    })();
    fs::remove_dir_all(root)?;
    result
}

fn inspect_account(
    command: &mut Command,
    workspace: &Path,
    version: &str,
) -> anyhow::Result<SignIn> {
    let workspace = workspace.to_owned();
    let version = version.to_owned();
    Ok(acp_exchange(command, move |input, output| {
        Some(inspect_exchange(input, output, &workspace, &version))
    })?
    .unwrap_or(SignIn::Undetermined))
}

fn acp_exchange<T: Send + 'static>(
    command: &mut Command,
    exchange: impl FnOnce(std::process::ChildStdin, std::process::ChildStdout) -> Option<T>
        + Send
        + 'static,
) -> anyhow::Result<Option<T>> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let pgid = child.id() as libc::pid_t;
    let deadline = Instant::now() + Duration::from_secs(10);
    let input = child.stdin.take();
    let output = child.stdout.take();
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = match (input, output) {
            (Some(input), Some(output)) => exchange(input, output),
            _ => None,
        };
        let _ = send.send(result);
    });
    let result = recv.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                // ACP can spawn a worker in this process group.
                if unsafe { libc::killpg(pgid, 0) } == -1
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    return Ok(if status.success() {
                        result.ok().flatten()
                    } else {
                        None
                    });
                }
            }
            Err(_) => break,
            Ok(None) => {}
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    unsafe { libc::killpg(pgid, libc::SIGKILL) };
    child.wait()?;
    Ok(None)
}

fn with_acp<T>(
    mut input: impl Write,
    output: impl Read,
    version: &str,
    operation: impl FnOnce(&mut dyn FnMut(u8, &str, Value) -> Option<Value>) -> Option<T>,
) -> Option<T> {
    // Bound the entire exchange, including notifications and an unterminated frame.
    let mut reader = BufReader::new(output.take(super::INSPECTION_OUTPUT_LIMIT as u64));
    let mut request = |id: u8, method: &str, params: Value| -> Option<Value> {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .ok()?;
        input.flush().ok()?;
        let mut frame = Vec::new();
        loop {
            frame.clear();
            reader.read_until(b'\n', &mut frame).ok()?;
            if !frame.ends_with(b"\n") {
                return None;
            }
            let message: Value = serde_json::from_slice(&frame).ok()?;
            if message["jsonrpc"] != "2.0" {
                return None;
            }
            if message.get("id").is_some() {
                return (message["id"] == id
                    && message.get("method").is_none()
                    && (message.get("result").is_some() != message.get("error").is_some()))
                .then_some(message);
            }
            message["method"].as_str()?;
        }
    };
    let init = request(
        1,
        "initialize",
        json!({"protocolVersion":1, "clientInfo":{"name":"llmrelay","version":env!("CARGO_PKG_VERSION")}, "clientCapabilities":{}}),
    );
    let init = init?;
    if init["result"]["protocolVersion"] != 1
        || init["result"]["agentInfo"]["version"] != version
        || init["result"]["agentInfo"]["name"] != "Antigravity ACP Server"
    {
        return None;
    }
    operation(&mut request)
}

fn inspect_exchange(
    input: impl Write,
    output: impl Read,
    workspace: &Path,
    version: &str,
) -> SignIn {
    let reply = with_acp(input, output, version, |request| {
        request(2, "session/list", json!({"cwd":workspace}))
    });
    let Some(reply) = reply else {
        return SignIn::Undetermined;
    };
    if reply["result"]["sessions"].is_array() {
        SignIn::CliAvailable
    } else if reply["error"]["code"] == -32000
        && reply["error"]["message"] == "Authentication required"
    {
        SignIn::AuthenticationRequired
    } else {
        SignIn::Undetermined
    }
}

pub(crate) fn reserve_conversation(
    executable: &Path,
    workspace: &Path,
    scratch: &Path,
) -> anyhow::Result<String> {
    use anyhow::Context;
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env(
            "HOME",
            std::env::var_os("HOME").context("Missing CLI home")?,
        )
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("TMPDIR", scratch)
        .env("LANG", "en_US.UTF-8")
        .current_dir(workspace)
        .args([
            "acp",
            "--stdio",
            "--process-per-session",
            "--sandbox",
            "--include-default-customizations=false",
            "--disable-telemetry",
            "--log-file",
        ])
        .arg(scratch.join("reserve.log"));
    let workspace = workspace.to_owned();
    acp_exchange(&mut command,move |input,output| {
        with_acp(input,output,INTERACTIVE_VERSION,|request| {
            let reply=request(2,"session/new",json!({"cwd":workspace,"mcpServers":[]}))?;
            let id=uuid::Uuid::parse_str(reply["result"]["sessionId"].as_str()?).ok()?.to_string();
            request(3,"session/close",json!({"sessionId":id}))?.get("result")?;
            Some(id)
        })
    })?.context("AGY could not reserve and close an empty conversation using the normal CLI account. Check AGY status and sign-in.")
}

pub(crate) fn single_agent_native(
    request: &super::SingleAgentLaunchRequest<'_>,
    installation: &super::ProviderInstallation,
) -> anyhow::Result<super::SingleAgentNative> {
    anyhow::ensure!(
        cfg!(target_os = "macos") && installation.executable_version == INTERACTIVE_VERSION,
        "AGY writer qualification requires the exact supported macOS CLI"
    );
    anyhow::ensure!(request.checkout_scope.is_none(), "AGY Single agent writers require an isolated worktree. Choose Isolated worktree for this task.");
    anyhow::ensure!(
        request.model == "gemini-4-neon-high" && request.effort == "high",
        "The AGY 1.5.25 Single agent writer requires gemini-4-neon-high with high effort."
    );
    let scope = super::single_agent_read_scope(request)?;
    let mut arguments = vec![
        "--sandbox".into(),
        "--model".into(),
        request.model.into(),
        "--effort".into(),
        request.effort.into(),
    ];
    if let Some(id) = request.native_session_id {
        arguments.extend([
            "--conversation".into(),
            uuid::Uuid::parse_str(id)?.to_string(),
        ]);
    }
    let socket = request.role_socket.canonicalize()?;
    let security_policy = json!({"policy_revision":"agy-single-agent-writer-v1",
        "execution_actor":"single_agent","workspace_write":true,"worktree":"<worktree>",
        "protected_roots":scope.denied_roots,"role_tools":["context","report"],
        "native_task_delivery":"conversation_bound_pre_invocation","native_storage":"one_reserved_database"});
    let environment = vec![
        (
            "AGENTICJIRA_ROLE_SOCKET".into(),
            socket.to_string_lossy().into_owned(),
        ),
        ("AGENTICJIRA_ROLE_TOKEN".into(), request.token.into()),
        ("LLMRELAY_AGY_MODEL".into(), request.model.into()),
        ("LLMRELAY_AGY_EFFORT".into(), request.effort.into()),
        (
            "LLMRELAY_AGY_DENIALS".into(),
            serde_json::to_string(&scope.denied_roots)?,
        ),
        (
            "LLMRELAY_AGY_PROMPT".into(),
            format!(
                "{}\n\nUse the LLMRelay MCP context and report tools for this Single agent task. Use absolute paths for native file tools. The assigned checkout is {}.",
                request.prompt, scope.worktree.display()
            ),
        ),
    ];
    Ok(super::SingleAgentNative {
        executable: installation.executable.canonical_path.clone(),
        executable_version: installation.executable_version.clone(),
        arguments,
        environment,
        role_socket: socket,
        account_identity: None,
        config_identity: json!({"revision":"agy-single-agent-writer-v1","policy_hash":crate::store::json_hash(&security_policy)?}),
        security_policy,
        hook_revision: "llmrelay-agy-hook-v1".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_account_feedback_requires_a_correlated_response_to_session_list() {
        let init = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{
            "name":"Antigravity ACP Server","version":"1.5.25"}}});
        let mut sent = Vec::new();
        assert_eq!(
            inspect_exchange(
                &mut sent,
                format!("{init}\n").as_bytes(),
                Path::new("/fixture"),
                "1.5.20"
            ),
            SignIn::Undetermined
        );
        assert_eq!(sent.iter().filter(|&&b| b == b'\n').count(), 1);
        let required = json!({"code":-32000,"message":"Authentication required"});
        for (reply, expected) in [
            (
                json!({"id":2,"result":{"sessions":[]}}),
                SignIn::CliAvailable,
            ),
            (
                json!({"id":2,"error":required}),
                SignIn::AuthenticationRequired,
            ),
            (json!({"id":1,"error":required}), SignIn::Undetermined),
            (
                json!({"id":2,"result":{},"error":required}),
                SignIn::Undetermined,
            ),
            (
                json!({"id":2,"error":{"code":-32000,"message":"Unavailable"}}),
                SignIn::Undetermined,
            ),
            (
                json!({"id":2,"method":"session/request_permission"}),
                SignIn::Undetermined,
            ),
        ] {
            let mut reply = reply;
            reply["jsonrpc"] = json!("2.0");
            let replies = format!("{init}\n{reply}\n");
            let mut sent = Vec::new();
            assert_eq!(
                inspect_exchange(
                    &mut sent,
                    replies.as_bytes(),
                    Path::new("/fixture"),
                    "1.5.25"
                ),
                expected
            );
            let calls: Vec<Value> = serde_json::Deserializer::from_slice(&sent)
                .into_iter()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0]["method"], "initialize");
            assert_eq!(calls[1]["method"], "session/list");
            assert_eq!(calls[1]["params"], json!({"cwd":"/fixture"}));
        }
    }

    #[test]
    fn agy_inspection_distinguishes_absence_failure_and_release_evidence() {
        fn fixture(script: &str) -> Installation {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script, "fixture"]);
            inspect_command(command)
        }
        assert_eq!(
            inspect_command(Command::new("/dev/null/no-agy")),
            Installation::InspectionFailed
        );
        assert_eq!(
            inspect_command(Command::new("/nonexistent-llmrelay-agy")),
            Installation::Unavailable
        );
        assert_eq!(fixture("exit 1"), Installation::InspectionFailed);
        assert_eq!(
            fixture("echo 'unexpected output'"),
            Installation::InspectionFailed
        );
        assert_eq!(
            fixture("test \"$#\" = 1 && test \"$1\" = --version && echo 1.5.21"),
            Installation::Installed {
                version: "1.5.21".into(),
                runtime: Runtime::Unqualified,
                sign_in: SignIn::Unchecked
            }
        );
        #[cfg(target_os = "macos")]
        for (version, runtime) in [
            ("1.5.20", Runtime::ManagedSignInBlockedInQualification),
            ("1.5.25", Runtime::InteractiveRoleToolsObserved),
        ] {
            assert_eq!(
                fixture(&format!("echo {version}")),
                Installation::Installed {
                    version: version.into(),
                    runtime,
                    sign_in: SignIn::Unchecked
                }
            );
        }
    }
}
