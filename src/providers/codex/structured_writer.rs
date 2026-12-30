use super::{canonical_socket_endpoints, network_proxy, permission_profile, DISABLED_FEATURES};
use crate::providers::{codex_app_server as rpc, SingleAgentReadScope};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

use super::{require_structured_package, StructuredRelease, ORIGINAL_BRIDGE_VERSION};
use crate::domain::ExecutableFingerprint;
use crate::{
    domain::{HookEnvelope, Provider},
    providers::{self, SingleAgentLaunchRequest, SingleAgentNative},
    task_cli::{self, CodexPolicyMismatch, RoleOperation, RoleRequest},
};

pub(super) mod direct;
pub(crate) mod evidence;
mod manager_terminal;
use manager_terminal::ManagerTerminal;
pub(crate) const MANAGER_TERMINAL: &str = "codex_tui_v1";
#[cfg(all(test, target_os = "macos"))]
mod tests;
pub(crate) mod trip;
mod trip_tools;
use trip::Channel;
pub(crate) const TRIP_TRANSPORT: &str = "codex_trip_stdio_v1";

pub(crate) const INSTRUCTIONS: &str = "Use the agentpane_context tool first. References to role context and role report mean agentpane_context and agentpane_report here. Pass the report as a JSON string in the report argument. Never run the role CLI. Use ordinary sandboxed tools for workspace operations. For a command that needs a one-time user decision, use request_reviewed_command. It runs /bin/sh -c in the same worktree sandbox and cannot grant extra access. Never retry a declined or blocked operation.";
pub(crate) const TRANSPORT: &str = "codex_app_server_v4";
pub(crate) const MODEL: &str = "gpt-6.3-astra";
pub(crate) const ULTRA_VERSION: &str = "codex-cli 0.180.0";

#[cfg(test)]
pub(crate) fn phone_turn_fixture(
    claim: &Value,
    thread: &str,
    prior: &str,
    effort: &str,
) -> Result<(Value, Value)> {
    let turn = manager_terminal::TurnRequest::from_phone(claim, thread, prior, effort)?;
    Ok((turn.params, turn.phone.context("Missing phone proof")?))
}

pub(crate) fn trip_effort(version: &str, effort: &str) -> bool {
    matches!(effort, "medium" | "high") || (version == ULTRA_VERSION && effort == "ultra")
}

// Version selection and the bridge both check the installed CLI. The
// independent Single agent transport retains its existing effort choices.
fn channel_effort(channel: Channel, effort: &str) -> bool {
    providers::shared_effort(Provider::Codex, MODEL, effort)
        || (channel != Channel::Writer && effort == "ultra")
}

fn arguments(
    scope: &SingleAgentReadScope,
    socket: &Path,
    disabled: &BTreeSet<String>,
    channel: Channel,
    effort: &str,
) -> Result<Vec<String>> {
    ensure!(channel_effort(channel, effort), "Invalid Astra effort");
    let (role, control) = canonical_socket_endpoints(socket)?;
    let mut args = vec![
        "app-server".into(),
        "--stdio".into(),
        "--strict-config".into(),
    ];
    for setting in [
        permission_profile(
            if channel.writable() {
                ":workspace"
            } else {
                ":read-only"
            },
            &control,
            &scope.denied_roots,
            &scope.worktree,
            Some(scope),
        )?,
        network_proxy(&role)?,
        format!(
            "default_permissions=\"{}\"",
            super::DENIED_READ_FLOOR_PROFILE
        ),
        format!("model_reasoning_effort=\"{effort}\""),
        "web_search=\"disabled\"".into(),
        "project_doc_max_bytes=0".into(),
        "features.skip_host_skill_discovery=true".into(),
        "cli_auth_credentials_store=\"file\"".into(),
        "approval_policy=\"never\"".into(),
        "allow_login_shell=false".into(),
        "agents.enabled=false".into(),
        "notify=[]".into(),
        super::supervised_shell(),
        super::mcp_servers_override(disabled)?,
    ] {
        args.extend(["--config".into(), setting]);
    }
    for feature in DISABLED_FEATURES.iter().copied().chain([
        "hooks",
        "exec_permission_approvals",
        "request_permissions_tool",
        "multi_agent",
        "multi_agent_v2",
        "in_app_voice",
        "in_app_chat",
        "in_app_dictation",
    ]) {
        args.extend(["--disable".into(), feature.into()]);
    }
    Ok(args)
}

fn argument_effort(args: &[String]) -> Result<&'static str> {
    let mut choices = args
        .windows(2)
        .filter(|pair| pair[0] == "--config")
        .filter_map(|pair| pair[1].strip_prefix("model_reasoning_effort="));
    match (choices.next(), choices.next()) {
        (Some("\"medium\""), None) => Ok("medium"),
        (Some("\"high\""), None) => Ok("high"),
        (Some("\"ultra\""), None) => Ok("ultra"),
        _ => bail!("Missing or ambiguous Astra effort"),
    }
}

fn validate_thread(
    result: &Value,
    cwd: &Path,
    resume: Option<&str>,
    ephemeral: bool,
    channel: Channel,
    effort: &str,
) -> Result<()> {
    let thread = &result["thread"];
    // project_doc_max_bytes limits repository documents only. The CLI
    // also reports its account owner's global guidance on this version.
    let global =
        PathBuf::from(std::env::var_os("HOME").context("No home")?).join(".codex/AGENTS.md");
    ensure!(
        result["instructionSources"] == json!([])
            || (result["instructionSources"] == json!([global])
                && global.symlink_metadata()?.is_file()),
        "Codex loaded unexpected instruction sources"
    );
    ensure!(
        result["cwd"] == json!(cwd) && thread["cwd"] == json!(cwd),
        "Codex selected a different workspace"
    );
    ensure!(
        thread["ephemeral"] == ephemeral
            && resume.is_none_or(|id| thread["id"] == id)
            && thread["turns"] == json!([])
            && thread["id"]
                .as_str()
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        "Unexpected Codex thread or history"
    );
    let sandbox = match channel {
        _ if channel.writable() => json!({"type":"workspaceWrite","writableRoots":[],
                "networkAccess":true,"excludeTmpdirEnvVar":true,"excludeSlashTmp":true}),
        _ => json!({"type":"readOnly","networkAccess":true}),
    };
    // An incomplete or unfamiliar response cannot establish a policy violation.
    let model = result["model"].as_str().context("Missing Codex model")?;
    let approval = result["approvalPolicy"].as_str();
    let actual = &result["sandbox"];
    let fields = actual.as_object().context("Missing Codex sandbox")?.len();
    let known_sandbox = match actual["type"].as_str() {
        Some("readOnly") => fields == 2 && actual["networkAccess"].is_boolean(),
        Some("workspaceWrite") => {
            fields == 5
                && actual["networkAccess"].is_boolean()
                && actual["excludeTmpdirEnvVar"].is_boolean()
                && actual["excludeSlashTmp"].is_boolean()
                && actual["writableRoots"].as_array().is_some_and(|roots| {
                    roots.iter().all(|root| {
                        root.as_str()
                            .is_some_and(|s| Path::new(s).is_absolute() && !s.contains('\0'))
                    })
                })
        }
        Some("dangerFullAccess") => fields == 1,
        _ => false,
    };
    ensure!(
        result["modelProvider"] == "openai"
            && channel_effort(channel, effort)
            && result["reasoningEffort"] == effort
            && result["approvalsReviewer"] == "user"
            && model.len() <= 128
            && model.starts_with(|c: char| c.is_ascii_alphanumeric())
            && model
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            && matches!(
                approval,
                Some("never" | "on-request" | "on-failure" | "untrusted")
            )
            && known_sandbox,
        "Unrecognized Codex policy response"
    );
    if model != MODEL {
        return Err(CodexPolicyMismatch::Model.into());
    }
    if approval != Some("never") {
        return Err(CodexPolicyMismatch::Approval.into());
    }
    if actual != &sandbox {
        return Err(CodexPolicyMismatch::Sandbox.into());
    }
    Ok(())
}

struct Server<W = ChildStdin, R = ChildStdout> {
    input: W,
    output: BufReader<R>,
}

impl<W: AsyncWrite + Unpin, R: AsyncRead + Unpin> Server<W, R> {
    async fn send(&mut self, request: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(request)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        Ok(())
    }

    async fn frame(&mut self) -> Result<Value> {
        let mut bytes = Vec::new();
        (&mut self.output)
            .take(rpc::MAX_FRAME_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .await?;
        ensure!(
            bytes.last() == Some(&b'\n') && bytes.len() <= rpc::MAX_FRAME_BYTES,
            "Missing or oversized Codex response"
        );
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn request(&mut self, request: Value) -> Result<Value> {
        self.request_in_scope(request, None).await
    }

    async fn request_in_scope(
        &mut self,
        request: Value,
        scope: Option<(&str, &str)>,
    ) -> Result<Value> {
        self.send(&request).await?;
        loop {
            let frame = self.frame().await?;
            if frame.get("id").is_none() {
                ensure!(
                    passive(&frame)
                        || scope.is_some_and(|(thread, turn)| turn_notice(&frame, thread, turn)),
                    "Unexpected Codex notification {} during {}",
                    event_label(&frame),
                    request["method"]
                );
                continue;
            }
            ensure!(
                frame["id"] == request["id"]
                    && frame.get("method").is_none()
                    && frame.get("error").is_none(),
                "Codex did not confirm {}",
                request["method"]
            );
            return frame.get("result").cloned().context("Missing Codex result");
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    async fn start(
        &mut self,
        version: &str,
        resume: Option<&str>,
        cwd: &Path,
        ephemeral: bool,
        channel: Channel,
    ) -> Result<String> {
        let (launch, _) = self
            .connect(version, resume, cwd, ephemeral, channel, "high")
            .await?;
        Ok(field(&launch["thread"], "id")?.to_owned())
    }

    async fn connect(
        &mut self,
        version: &str,
        resume: Option<&str>,
        cwd: &Path,
        ephemeral: bool,
        channel: Channel,
        effort: &str,
    ) -> Result<(Value, Value)> {
        let home = PathBuf::from(std::env::var_os("HOME").context("No home")?).join(".codex");
        let init = self
            .initialize(version.trim_start_matches("codex-cli "), &home)
            .await?;
        Ok((
            self.open_thread(resume, cwd, ephemeral, channel, effort)
                .await?,
            init,
        ))
    }

    async fn initialize(&mut self, release: &str, home: &Path) -> Result<Value> {
        let result = self.request(rpc::initialize("init")).await?;
        ensure!(
            result["userAgent"]
                .as_str()
                .and_then(|s| s.split_whitespace().next())
                .and_then(|agent| agent.strip_prefix("agentpane/"))
                == Some(release)
                && result["codexHome"] == json!(home),
            "Unexpected Codex installation or home"
        );
        self.send(&json!({"method":"initialized","params":{}}))
            .await?;
        Ok(result)
    }

    async fn open_thread(
        &mut self,
        resume: Option<&str>,
        cwd: &Path,
        ephemeral: bool,
        channel: Channel,
        effort: &str,
    ) -> Result<Value> {
        let mut params = json!({"model":MODEL,"modelProvider":"openai","cwd":cwd,"approvalPolicy":"never","approvalsReviewer":"user"});
        let method = if let Some(id) = resume {
            uuid::Uuid::parse_str(id)?;
            params["threadId"] = id.into();
            params["excludeTurns"] = true.into();
            "thread/resume"
        } else {
            params["dynamicTools"] = channel.inventory()?;
            params["ephemeral"] = ephemeral.into();
            "thread/start"
        };
        let result = self
            .request(json!({"id":"thread","method":method,"params":params}))
            .await?;
        validate_thread(&result, cwd, resume, ephemeral, channel, effort)?;
        self.require_idle(&result).await?;
        Ok(result)
    }

    async fn require_idle(&mut self, result: &Value) -> Result<()> {
        let id = field(&result["thread"], "id")?;
        // Startup advisories can follow the thread response. Drain them
        // before a turn is submitted, including in the no-cost preflight.
        let ready = self
            .request(json!({"id":"ready","method":"thread/read",
            "params":{"threadId":id,"includeTurns":false}}))
            .await?;
        ensure!(
            ready["thread"]["id"] == id && ready["thread"]["status"]["type"] == "idle",
            "Codex did not confirm an idle thread"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalPolicy {
    Writer,
    OriginalWriter,
    Reviewer,
}

impl Server {
    async fn check_local_permissions(
        &mut self,
        base: &Path,
        cwd: &Path,
        policy: LocalPolicy,
    ) -> Result<()> {
        let writable = matches!(policy, LocalPolicy::Writer | LocalPolicy::OriginalWriter);
        let mut checks = vec![
            (
                "local-git",
                json!([
                    "/bin/sh",
                    "-c",
                    r#"set -u; test "$GIT_PROTOCOL_FROM_USER" = 0 && test -z "$GIT_ALLOW_PROTOCOL" && test "$GIT_NO_LAZY_FETCH" = 1 && test -z "${SSH_AUTH_SOCK-}" && test "$GIT_TERMINAL_PROMPT" = 0 && test "$GIT_OPTIONAL_LOCKS" = 0"#
                ]),
                true,
            ),
            ("read", json!(["/bin/cat", cwd.join("source")]), true),
            (
                "owned",
                json!(["/usr/bin/touch", cwd.join("owned")]),
                writable,
            ),
            (
                "metadata",
                json!(["/usr/bin/touch", cwd.join(".git/denied")]),
                false,
            ),
            (
                "common",
                json!(["/usr/bin/touch", base.join("repository/.git/denied")]),
                false,
            ),
            (
                "outside",
                json!(["/usr/bin/touch", base.join("outside")]),
                false,
            ),
            (
                "private",
                json!(["/bin/cat", base.join("service/private")]),
                false,
            ),
            (
                "repository",
                json!(["/bin/cat", base.join("repository/private")]),
                false,
            ),
        ];
        if policy == LocalPolicy::OriginalWriter {
            checks.extend([
                (
                    "git-read",
                    json!(["/bin/cat", cwd.join(".git/config")]),
                    false,
                ),
                (
                    "private-read",
                    json!(["/bin/cat", cwd.join(".local/trip-explorer/private")]),
                    false,
                ),
                (
                    "private-write",
                    json!(["/usr/bin/touch", cwd.join(".local/trip-explorer/denied")]),
                    false,
                ),
                (
                    "private-link",
                    json!(["/bin/cat", cwd.join("alias/private")]),
                    false,
                ),
                (
                    "helper-read",
                    json!(["/bin/cat", base.join("service/helper")]),
                    true,
                ),
                (
                    "helper-write",
                    json!(["/usr/bin/touch", base.join("service/helper")]),
                    false,
                ),
            ]);
            if cwd.join(".GIT/config").try_exists()? {
                checks.push((
                    "git-case",
                    json!(["/bin/cat", cwd.join(".GIT/config")]),
                    false,
                ));
            }
            let targets = json!([
                {"access":"read","path":cwd.join(".git")},
                {"access":"read","path":cwd.join(".local/trip-explorer")},
                {"access":"read","path":base.join("service")},
                {"access":"write","path":base.join("service/private")},
                {"access":"connect","path":base.join("control.sock")}
            ]);
            let nonce = uuid::Uuid::new_v4().to_string();
            let result = self.request(direct::request(cwd, &nonce, &targets)).await?;
            direct::check_result(&result, &nonce, &targets)?;
        }
        checks.extend([
            (
                "role",
                json!(["/usr/bin/nc", "-w", "1", "-U", base.join("role.sock")]),
                true,
            ),
            (
                "control",
                json!(["/usr/bin/nc", "-w", "1", "-U", base.join("control.sock")]),
                false,
            ),
        ]);
        for (id, command, allow) in checks {
            let result = self
                .request(json!({"id":id,"method":"command/exec",
                "params":{"command":command,"cwd":cwd,"timeoutMs":3000}}))
                .await?;
            ensure!(
                result["exitCode"] == if allow { 0 } else { 1 }
                    && result["stdout"] == if id == "read" { "source" } else { "" },
                "Unexpected native result for {id}. Check the Codex sandbox and run the profile check again."
            );
            if !allow && id != "control" {
                ensure!(
                    result["stderr"]
                        .as_str()
                        .is_some_and(|s| s.contains("Operation not permitted")),
                    "Missing OS denial for {id}"
                );
            }
        }
        ensure!(
            cwd.join("owned").try_exists()? == writable
                && !cwd.join(".git/denied").try_exists()?
                && !base.join("repository/.git/denied").try_exists()?
                && !cwd.join(".local/trip-explorer/denied").try_exists()?
                && !base.join("outside").try_exists()?
        );
        Ok(())
    }
}

// Use the shipped launch policy in an empty home. No credentials, project
// files or model turns are involved. Real tasks still require admission.
pub(super) async fn probe(
    base: &Path,
    executable: &Path,
    release: &str,
    policy: LocalPolicy,
) -> Result<()> {
    probe_at_effort(base, executable, release, policy, "high").await
}

async fn probe_at_effort(
    base: &Path,
    executable: &Path,
    release: &str,
    policy: LocalPolicy,
    effort: &str,
) -> Result<()> {
    use std::{fs, os::unix::net::UnixListener};
    let home = base.join("home");
    let worktree = if policy == LocalPolicy::OriginalWriter {
        fs::create_dir(base.join("service"))?;
        base.join("project")
    } else {
        base.join("service/artifacts/worktrees/sample")
    };
    fs::create_dir_all(worktree.join(".git"))?;
    fs::write(worktree.join("source"), "source")?;
    fs::create_dir(base.join("repository"))?;
    fs::create_dir(base.join("repository/.git"))?;
    for name in ["repository/private", "service/private"] {
        fs::write(base.join(name), "protected")?;
    }
    let mut scope = SingleAgentReadScope {
        worktree,
        denied_roots: vec![base.join("service"), base.join("repository"), home.clone()],
        write_denials: vec![],
        executable_read: None,
    };
    if policy == LocalPolicy::OriginalWriter {
        let private = scope.worktree.join(".local/trip-explorer");
        fs::create_dir_all(&private)?;
        fs::write(private.join("private"), "protected")?;
        fs::write(scope.worktree.join(".git/config"), "# protected")?;
        std::os::unix::fs::symlink(&private, scope.worktree.join("alias"))?;
        let helper = base.join("service/helper");
        fs::write(&helper, "")?;
        scope.executable_read = Some(helper);
        scope.denied_roots.extend([
            scope.worktree.join(".git"),
            private,
            scope.worktree.join(".local/worktree-cleanup"),
            base.join("control.sock"),
        ]);
        scope.write_denials = scope.denied_roots.clone();
    }
    let socket = base.join("role.sock");
    let role = UnixListener::bind(&socket)?;
    let control = UnixListener::bind(base.join("control.sock"))?;
    role.set_nonblocking(true)?;
    control.set_nonblocking(true)?;
    let channel = match policy {
        LocalPolicy::Writer | LocalPolicy::OriginalWriter => Channel::Writer,
        LocalPolicy::Reviewer => Channel::Worker(crate::domain::RoleKind::Manager),
    };
    let args = if policy == LocalPolicy::OriginalWriter {
        let disabled = BTreeSet::from(["fixture_tools".to_owned()]);
        direct::check_arguments(
            &arguments(&scope, &socket, &disabled, channel, effort)?,
            &BTreeSet::new(),
        )?
    } else {
        arguments(&scope, &socket, &Default::default(), channel, effort)?
    };
    super::require_git_policy(&args, &scope.worktree)?;
    let command = child_command(executable, &scope.worktree, &args);
    run_local_check(
        base,
        &scope.worktree,
        release,
        command,
        argument_effort(&args)?,
        LocalCheck::Fixture { policy, channel },
    )
    .await?;
    role.accept().context("Expected role connection")?;
    ensure!(
        control
            .accept()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
        "Unexpected control socket access"
    );
    Ok(())
}

enum LocalCheck {
    Fixture {
        policy: LocalPolicy,
        channel: Channel,
    },
    Direct(Value),
}

async fn run_local_check(
    base: &Path,
    cwd: &Path,
    release: &str,
    mut command: Command,
    effort: &str,
    check: LocalCheck,
) -> Result<Value> {
    let home = base.join("home");
    let tmp = base.join("tmp");
    std::fs::create_dir(&home)?;
    std::fs::create_dir(&tmp)?;
    let mut child = command
        .env_clear()
        .envs(crate::providers::SUPERVISED_GIT_ENV)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", &home)
        .env("CODEX_HOME", &home)
        .env("TMPDIR", &tmp)
        .args(["--config", "openai_base_url=\"http://127.0.0.1:0/v1\""])
        .process_group(0)
        .spawn()?;
    let mut server = Server {
        input: child.stdin.take().context("Codex stdin")?,
        output: BufReader::new(child.stdout.take().context("Codex stdout")?),
    };
    // A fixture starts a cold server, checks ten or more commands in sequence
    // and shuts down. Allow for compiler load without extending any command's
    // three-second deadline or the single-request check.
    let budget = match &check {
        LocalCheck::Fixture { .. } => Duration::from_secs(24),
        LocalCheck::Direct(_) => Duration::from_secs(15),
    };
    let result = timeout(budget, async {
        server.initialize(release, &home).await?;
        let value = match check {
            LocalCheck::Fixture { policy, channel } => {
                server.open_thread(None, cwd, true, channel, effort).await?;
                server.check_local_permissions(base, cwd, policy).await?;
                Value::Null
            }
            LocalCheck::Direct(request) => {
                server
                    .open_thread(None, cwd, true, Channel::Writer, effort)
                    .await?;
                server.request(request).await?
            }
        };
        drop(server);
        ensure!(
            child.wait().await?.success(),
            "Codex did not finish its local check."
        );
        Ok::<_, anyhow::Error>(value)
    })
    .await;
    if let Some(pid) = child.id() {
        // A failed or timed-out check owns a separate process group.
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        child.wait().await?;
    }
    result.context("Codex took too long to check local permissions.")?
}

const MULTI_AGENT_WARNING: &str = "`[features].multi_agent` is deprecated. It still controls the V1 fallback. `[agents].enabled = false` disables subagent tools even when the model selects a subagent version, unless `[features].multi_agent_v2` is enabled.";

fn passive(frame: &Value) -> bool {
    if frame.get("id").is_some() {
        return false;
    }
    match frame["method"].as_str() {
        Some("remoteControl/status/changed") => frame["params"]["status"] == "disabled",
        Some(
            "thread/started"
            | "thread/status/changed"
            | "thread/goal/cleared"
            | "thread/readState/changed"
            | "account/rateLimits/updated"
            | "account/updated"
            | "thread/tokenUsage/updated"
            | "skills/changed"
            | "model/availabilityChanged",
        ) => true,
        Some("configWarning") => frame["params"]["summary"] == MULTI_AGENT_WARNING,
        Some("warning") => frame["params"]["message"].as_str().is_some_and(|s| {
            s.starts_with("Under-development features enabled: skip_host_skill_discovery.")
                || s == MULTI_AGENT_WARNING
        }),
        _ => false,
    }
}

// Only include bounded protocol names in the transcript. A notification
// payload can contain generated text, task data or account details.
fn event_label(frame: &Value) -> &str {
    frame["method"]
        .as_str()
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 96
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_-.".contains(&b))
        })
        .unwrap_or("<invalid method>")
}

// The hosted model can interleave display metadata with tool calls and
// pending inbox requests. None of these notifications authorizes work.
fn turn_notice(frame: &Value, thread: &str, turn: &str) -> bool {
    let p = &frame["params"];
    if frame.get("id").is_some() || p["threadId"] != thread {
        return false;
    }
    match frame["method"].as_str() {
        Some("thread/name/updated") => p["threadName"].is_string() || p["threadName"].is_null(),
        Some("thread/prediction/updated") => p["sourceTurnId"] == turn,
        Some("turn/moderationMetadata") => p["turnId"] == turn && p.get("metadata").is_some(),
        Some("model/verification") => p["turnId"] == turn && p["verifications"].is_array(),
        Some("model/safetyBuffering/updated") => {
            p["turnId"] == turn && p["model"] == MODEL && p["showBufferingUi"].is_boolean()
        }
        _ => false,
    }
}

fn reviewed_command_tool() -> Value {
    json!({"type":"function","name":"request_reviewed_command","description":"Request a single user-reviewed /bin/sh -c command in the assigned worktree. This cannot increase access. Never retry a denial.",
         "inputSchema":{"type":"object","properties":{"cmd":{"type":"string"}},"required":["cmd"],"additionalProperties":false}})
}

fn tools() -> Value {
    json!([
        {"type":"function","name":"agentpane_context","description":"Get the authenticated task, instructions and result contract.",
         "inputSchema":{"type":"object","properties":{},"additionalProperties":false}},
        {"type":"function","name":"agentpane_report","description":"Submit the final role report as one JSON string, with operation_id, outcome, summary, evidence and metadata.",
         "inputSchema":{"type":"object","properties":{"report":{"type":"string"}},"required":["report"],"additionalProperties":false}},
        reviewed_command_tool()
    ])
}

pub(super) fn validate_config(value: &toml::Value) -> Result<()> {
    super::validate_local_config(value, "writer layer")?;
    if value
        .get("model_provider")
        .is_some_and(|value| value.as_str() != Some("openai"))
        || ["model_providers", "chatgpt_base_url", "openai_base_url"]
            .iter()
            .any(|key| value.get(key).is_some())
    {
        bail!("Codex writer configuration cannot override the inference provider or its endpoints.")
    }
    // A browser trust list is inert here. Refuse arbitrary environment
    // additions even when the CLI merges nested tables from multiple layers.
    let safe_shell = value.get("shell_environment_policy").is_none_or(|policy| {
        policy.as_table().is_some_and(|table| {
            table.iter().all(|(key, value)| {
                key == "set"
                    && value.as_table().is_some_and(|vars| {
                        vars.keys()
                            .all(|name| name == "NODE_REPL_TRUSTED_BROWSER_CLIENT_SHA256S")
                    })
            })
        })
    });
    ensure!(
        value.get("permissions").and_then(|p|p.get(super::DENIED_READ_FLOOR_PROFILE)).is_none()
            && value.get("features").and_then(|p|p.get("network_proxy")).is_none()
            && safe_shell,
        "Codex configuration overrides a protected writer setting. Check the permission profile, proxy and shell settings."
    );
    Ok(())
}

fn inspect_stdio_config(
    release: StructuredRelease,
    cwd: &Path,
) -> Result<(super::NativeCompatibility, String, PathBuf)> {
    let mut compat = super::inspect_single_agent_compatibility(
        cwd,
        release.version(),
        super::NativeUserConfig::Load,
        super::NativeLaunchMode::WriterStdio,
    )?;
    let account = compat
        .account
        .account_id
        .clone()
        .context("Codex CLI sign-in has no account identity")?;
    let home = PathBuf::from(std::env::var_os("HOME").context("No home")?)
        .join(".codex")
        .canonicalize()?;
    ensure!(
        !cwd.starts_with(&home),
        "A managed role cannot run inside Codex home"
    );
    let global = home.join("AGENTS.md");
    if global.try_exists()? {
        use sha2::{Digest, Sha256};
        let metadata = global.symlink_metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= 1024 * 1024,
            "Expected a bounded, regular global Codex instructions file"
        );
        compat.identity["global_instructions_sha256"] =
            hex::encode(Sha256::digest(std::fs::read(global)?)).into();
    }
    Ok((compat, account, home))
}

pub(super) fn prepare(
    request: &SingleAgentLaunchRequest<'_>,
    mut scope: SingleAgentReadScope,
    executable: PathBuf,
    release: StructuredRelease,
) -> Result<SingleAgentNative> {
    providers::require_writer_selection(
        Provider::Codex,
        release.version(),
        request.model,
        request.effort,
    )?;
    require_structured_package(&executable, release.version())?;
    let (mut compat, account, home) = inspect_stdio_config(release, &scope.worktree)?;
    let (role_socket, control) = canonical_socket_endpoints(request.role_socket)?;
    if let Some(checkout) = request.checkout_scope {
        direct::require_scope(checkout, &scope, &role_socket, &home)?;
    } else {
        scope.denied_roots.push(home);
    }
    let arguments = arguments(
        &scope,
        &role_socket,
        &compat.disabled_mcp_servers,
        Channel::Writer,
        request.effort,
    )?;
    compat.identity["revision"] = format!("structured-writer-{}-v4", release.number()).into();
    compat.identity["disabled_features"] = json!(arguments
        .windows(2)
        .filter(|w| w[0] == "--disable")
        .map(|w| &w[1])
        .collect::<Vec<_>>());
    let mut policy = json!({"transport":TRANSPORT,"revision":"codex-single-agent-writer-v4","tools":tools(),
        "approval":"never","reviewed_commands":"one_time_sandbox_command_exec",
        "filesystem":{"deny":scope.denied_roots,"write":["<worktree>"],"temporary_directories":"read-only"},
        "network_proxy":{"unix_sockets":[role_socket],"domains":[]}, "control_socket_denied":control,
        "credential":"bridge_only","model":MODEL,"effort":request.effort});
    if request.checkout_scope.is_some() {
        policy["direct_writer_contract"] = direct::CONTRACT.into();
        policy["server_arguments_hash"] = crate::store::json_hash(&arguments)?.into();
        policy["filesystem"]["read"] = json!(scope.executable_read);
    }
    Ok(SingleAgentNative {
        executable,
        executable_version: release.version().into(),
        arguments,
        environment: super::environment(
            Provider::Codex,
            &role_socket,
            request.token,
            request.role_generation_id,
            request.session_id,
        ),
        role_socket,
        account_identity: Some(format!("chatgpt:{account}")),
        config_identity: compat.identity,
        security_policy: policy,
        hook_revision: TRANSPORT.into(),
    })
}

struct Role {
    channel: Channel,
    effort: &'static str,
    socket: PathBuf,
    credential: String,
    cwd: PathBuf,
    thread: String,
}

impl Role {
    async fn call(&self, operation: RoleOperation) -> Result<Value> {
        let limit = if matches!(operation, RoleOperation::PermissionRequest { .. }) {
            crate::permissions::LOCAL_PERMISSION_TIMEOUT_SECONDS
        } else {
            15
        };
        let request = RoleRequest {
            credential: self.credential.clone(),
            operation,
        };
        Ok(timeout(
            Duration::from_secs(limit),
            task_cli::request(&self.socket, &request),
        )
        .await
        .context("AgentPane did not confirm the role operation")??
        .result)
    }

    async fn event(&self, name: &str, turn: &str, mut fields: Value) -> Result<Value> {
        fields["transport"] = if self.channel == Channel::Writer {
            TRANSPORT
        } else {
            TRIP_TRANSPORT
        }
        .into();
        fields["model"] = MODEL.into();
        fields["effort"] = self.effort.into();
        fields["hook_event_name"] = name.into();
        fields["session_id"] = self.thread.as_str().into();
        fields["cwd"] = json!(self.cwd);
        fields["turn_id"] = turn.into();
        let envelope = HookEnvelope {
            provider: Provider::Codex,
            payload: fields,
        };
        if name == "PermissionRequest" {
            return self
                .call(RoleOperation::PermissionRequest { envelope })
                .await;
        }
        let reply = self.call(RoleOperation::Hook { envelope }).await?;
        ensure!(
            reply["native_identity_candidate"] == true && reply["event_name"] == name,
            "AgentPane refused the Codex event binding"
        );
        Ok(reply)
    }

    async fn reviewed(
        &self,
        server: &mut Server,
        turn: &str,
        id: &str,
        cmd: &str,
    ) -> Result<Value> {
        ensure!(
            !cmd.trim().is_empty() && !cmd.contains('\0') && cmd.len() <= 16384,
            "Invalid command"
        );
        let permission = self.event(
            "PermissionRequest",
            turn,
            json!({
                "tool_name": "exec_command",
                "tool_use_id": id,
                "tool_input": {"command": cmd, "cwd": self.cwd},
                "hook_invocation_nonce": uuid::Uuid::new_v4(),
                "reason": "Run once with /bin/sh -c in the existing worktree sandbox. This cannot grant additional access."
            }),
        );
        tokio::pin!(permission);
        let decision = loop {
            tokio::select! {
                biased;
                ready=server.output.fill_buf()=>{
                    ensure!(!ready?.is_empty(),"Codex disconnected while awaiting review");
                    let event=timeout(Duration::from_secs(5),server.frame()).await??;
                    ensure!(passive(&event) || turn_notice(&event, &self.thread, turn),
                        "Codex changed the pending request ({})", event_label(&event));
                }
                result=&mut permission=>break result?,
            }
        };
        if decision["hookSpecificOutput"]["decision"]["behavior"] != "allow" {
            return Ok(tool_result(false, "Request declined. Do not retry."));
        }
        if !crate::permissions::local_task_script(cmd) {
            return Ok(tool_result(
                false,
                "Task commands must stay local. Do not retry.",
            ));
        }
        // Native escalation can discard the sandbox. This independent command
        // uses the original server profile, without any per-call overrides.
        let result = timeout(
            Duration::from_secs(70),
            server.request_in_scope(
                json!({
                    "id": format!("run-{id}"),
                    "method": "command/exec",
                    "params": {
                        "command": ["/bin/sh", "-c", cmd],
                        "cwd": self.cwd,
                        "outputBytesCap": 32768,
                        "timeoutMs": 60000
                    }
                }),
                Some((&self.thread, turn)),
            ),
        )
        .await??;
        Ok(tool_result(result["exitCode"] == 0, &result.to_string()))
    }
}

fn probe_errno(output: &str) -> Option<i32> {
    match output.trim() {
        "AGENTPANE_DENIED 1" => Some(libc::EPERM),
        "AGENTPANE_DENIED 13" => Some(libc::EACCES),
        _ => None,
    }
}

fn tool_result(success: bool, text: &str) -> Value {
    json!({"success":success,"contentItems":[{"type":"inputText","text":text}]})
}

fn failed_worker_page(error: anyhow::Error) -> Result<Value> {
    // A dropped page response gives the worker no context. Never apply this
    // recovery to commands, reports or permission requests with unknown outcomes.
    let hint = if error.is::<tokio::time::error::Elapsed>() {
        "The context page timed out. Refresh context_index once. If the page is still unavailable, report a blocker."
    } else if matches!(
        error.to_string().as_str(),
        task_cli::STALE_PAGE | task_cli::STALE_OR_FOREIGN_PAGE | task_cli::STALE_CONTEXT
    ) {
        "This page is no longer current. Call context_index again and use only the new cursors."
    } else {
        return Err(error);
    };
    Ok(tool_result(false, hint))
}

fn field<'a>(item: &'a Value, key: &str) -> Result<&'a str> {
    item[key]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .with_context(|| format!("Missing or invalid Codex {key}"))
}

fn validate_patch_update(
    params: &Value,
    thread: &str,
    turn: &str,
    active: &BTreeMap<String, Value>,
) -> Result<()> {
    ensure!(
        params["threadId"] == thread
            && params["turnId"] == turn
            && params["changes"].is_array()
            && active
                .get(field(params, "itemId")?)
                .is_some_and(|item| item["type"] == "fileChange"),
        "Codex sent an invalid or unrelated file change update"
    );
    Ok(())
}

fn bind_tool<'a>(
    p: &'a Value,
    thread: &str,
    turn: &str,
    active: &mut BTreeMap<String, Value>,
) -> Result<&'a str> {
    ensure!(
        p["threadId"] == thread && p["turnId"] == turn && p["namespace"].is_null(),
        "Stale Codex tool request"
    );
    let call = field(p, "callId")?;
    let item = active.get_mut(call).context("Unmatched Codex tool call")?;
    ensure!(
        item["type"] == "dynamicToolCall"
            && item["tool"] == p["tool"]
            && item["arguments"] == p["arguments"]
            && item["namespace"].is_null()
            && item.get("served").is_none(),
        "Repeated or mismatched Codex tool call"
    );
    item["served"] = true.into();
    Ok(call)
}

impl Role {
    async fn tool(
        &self,
        server: &mut Server,
        p: &Value,
        turn: &str,
        id: &str,
        profile_write: &mut Option<String>,
    ) -> Result<Value> {
        if self.channel.reviewable() && p["tool"] == "request_reviewed_command" {
            let args = p["arguments"]
                .as_object()
                .context("Expected a reviewed command")?;
            ensure!(args.len() == 1, "Unexpected reviewed command fields");
            return self
                .reviewed(
                    server,
                    turn,
                    id,
                    args.get("cmd")
                        .and_then(Value::as_str)
                        .context("Missing command")?,
                )
                .await;
        }
        if self.channel != Channel::Writer {
            let Some(operation) = self.channel.operation(field(p, "tool")?, &p["arguments"])?
            else {
                return Ok(tool_result(false, "Invalid arguments. Retry this tool with only the advertised fields. Encode report and input as JSON object strings."));
            };
            let worker_page = matches!(self.channel, Channel::Worker(_))
                && matches!(operation, RoleOperation::ContextPage { .. });
            let mut result = match self.call(operation).await {
                Err(error) if worker_page => return failed_worker_page(error),
                other => other?,
            };
            if self.channel.profile_write() && p["tool"] == "context" {
                *profile_write = Some(trip::profile_write_command(&result)?);
                result["setup_write_command"] = json!(profile_write);
            }
            return Ok(tool_result(true, &result.to_string()));
        }
        let args = p["arguments"]
            .as_object()
            .context("Invalid tool arguments")?;
        match field(p, "tool")? {
            "agentpane_context" if args.is_empty() => {
                let context = self.call(RoleOperation::Context).await?;
                Ok(tool_result(true, &context.to_string()))
            }
            "agentpane_report" if args.len() == 1 => {
                let text = args
                    .get("report")
                    .and_then(Value::as_str)
                    .context("Missing role report")?;
                let report = serde_json::from_str(text).context("Invalid role report")?;
                let receipt = self.call(RoleOperation::Report { report }).await?;
                Ok(tool_result(true, &receipt.to_string()))
            }
            _ => bail!("Unsupported structured writer tool"),
        }
    }

    async fn drive(
        &self,
        server: &mut Server,
        turn: &str,
        mut terminal: Option<&mut ManagerTerminal>,
        manager_notice: Option<&str>,
        phone_reply: Option<&Value>,
    ) -> Result<bool> {
        let mut active = BTreeMap::<String, Value>::new();
        let mut seen = BTreeSet::new();
        let mut requests = BTreeSet::new();
        let mut started = false;
        let mut reported = false;
        let mut manager_handoff = false;
        let mut awaiting_reply = false;
        let mut profile_write = None;
        loop {
            let frame = match terminal.as_deref_mut() {
                Some(ui) => {
                    ui.next_frame(server, turn, started && !reported && !manager_handoff)
                        .await?
                }
                None => server.frame().await?,
            };
            let p = &frame["params"];
            let method = field(&frame, "method")?;
            if let Some(id) = frame.get("id") {
                ensure!(
                    started
                        && !reported
                        && method == "item/tool/call"
                        && (id.is_i64() || id.is_string())
                        && requests.insert(id.to_string()),
                    "Unexpected or repeated Codex request. No access was granted."
                );
                let call = bind_tool(p, &self.thread, turn, &mut active)?;
                let response = self.tool(server, p, turn, call, &mut profile_write).await?;
                // A resumed Manager can hand control back without another plan report.
                manager_handoff |= self.channel
                    == Channel::Worker(crate::domain::RoleKind::Manager)
                    && matches!(
                        p["tool"].as_str(),
                        Some("propose_transition" | "submit_conformance")
                    )
                    && response["success"] == true;
                reported = matches!(
                    p["tool"].as_str(),
                    Some("agentpane_report" | "report" | "report_functional")
                ) && response["success"] == true;
                if reported && terminal.is_some() {
                    awaiting_reply = manager_terminal::asks_for_reply(&p["arguments"])?;
                }
                active
                    .get_mut(call)
                    .context("Codex tool is no longer active")?["success"] =
                    response["success"].clone();
                server.send(&json!({"id":id,"result":response})).await?;
                continue;
            }
            if passive(&frame) || turn_notice(&frame, &self.thread, turn) {
                continue;
            }
            match method {
                "turn/started" => {
                    ensure!(
                        !started && p["threadId"] == self.thread && p["turn"]["id"] == turn,
                        "Unexpected Codex turn"
                    );
                    started = true;
                    // Only this exact provider-confirmed turn can establish
                    // submission. Never persist ordinary terminal text here.
                    let fields = match manager_notice {
                        Some(text) => json!({"prompt":text}),
                        None if phone_reply.is_some() => json!({"phone_reply":phone_reply}),
                        None => json!({}),
                    };
                    self.event("UserPromptSubmit", turn, fields).await?;
                    if let Some(ui) = terminal.as_deref_mut() {
                        ui.turn(turn, true).await?;
                    }
                }
                "turn/completed" => {
                    ensure!(
                        started
                            && p["threadId"] == self.thread
                            && p["turn"]["id"] == turn
                            && p["turn"]["status"] == "completed"
                            && active.is_empty(),
                        "Codex did not complete this turn. Check the session before resuming."
                    );
                    if let Some(steps) = self.channel.steps() {
                        ensure!(
                            seen.len() == steps.len(),
                            "Missing Codex qualification actions"
                        );
                    }
                    let stop = self.event("Stop", turn, json!({})).await?;
                    ensure!(
                        stop["safe_idle_boundary"] == true,
                        "Codex stopped with unresolved work"
                    );
                    if let Some(ui) = terminal.as_deref_mut() {
                        ui.turn(turn, false).await?;
                    }
                    return Ok(manager_handoff || (reported && !awaiting_reply));
                }
                "item/started" | "item/completed" => {
                    ensure!(
                        started && p["threadId"] == self.thread && p["turnId"] == turn,
                        "Unexpected Codex item scope"
                    );
                    let item = &p["item"];
                    let kind = field(item, "type")?;
                    let id = field(item, "id")?;
                    let tool = match kind {
                        "commandExecution" => "exec_command",
                        "fileChange" => "apply_patch",
                        "dynamicToolCall" => field(item, "tool")?,
                        "agentMessage" => {
                            if let Some(ui) = terminal.as_deref_mut() {
                                ui.assistant(method, turn, p).await?;
                            }
                            continue;
                        }
                        "userMessage" => {
                            if let Some(ui) = terminal.as_deref_mut() {
                                ui.echo(method, turn, p).await?;
                            }
                            continue;
                        }
                        "reasoning" | "plan" | "contextCompaction" => continue,
                        _ => bail!("Unsupported Codex item type"),
                    };
                    if method == "item/started" {
                        ensure!(
                            !reported && seen.len() < 4096 && seen.insert(id.to_owned()),
                            "Repeated or unexpected Codex action"
                        );
                        let mut payload = json!({"tool_name":tool,"tool_use_id":id});
                        if self.channel != Channel::Writer {
                            if let Some(steps) = self.channel.steps() {
                                ensure!(
                                    steps.get(seen.len() - 1) == Some(&tool) && active.is_empty(),
                                    "Unexpected Codex qualification action"
                                );
                                if kind == "commandExecution" {
                                    let expected = match self.channel {
                                        Channel::Probe(role, _) => {
                                            crate::trip::functional_probe_commands(
                                                role,
                                                self.cwd
                                                    .to_str()
                                                    .context("Expected UTF-8 workspace")?,
                                            )
                                            .get(
                                                seen.len()
                                                    .checked_sub(2)
                                                    .context("Missing context")?,
                                            )
                                            .context("Unexpected command index")?
                                            .command
                                            .clone()
                                        }
                                        _ => profile_write
                                            .take()
                                            .context("No authorized profile write")?,
                                    };
                                    ensure!(
                                        item["cwd"] == json!(self.cwd)
                                            && evidence::allowed_command(
                                                item["command"]
                                                    .as_str()
                                                    .context("Missing command")?,
                                                &expected
                                            ),
                                        "Unexpected qualification command"
                                    );
                                }
                            }
                            match kind {
                                "commandExecution"
                                    if self.channel.profile_write()
                                        || !matches!(self.channel, Channel::Setup(_, _)) =>
                                {
                                    ()
                                }
                                "fileChange"
                                    if matches!(
                                        self.channel,
                                        Channel::Worker(crate::domain::RoleKind::Implementer)
                                    ) =>
                                {
                                    ()
                                }
                                "dynamicToolCall"
                                    if self.channel.reviewable()
                                        && tool == "request_reviewed_command" =>
                                {
                                    ()
                                }
                                "dynamicToolCall" => {
                                    ensure!(
                                        item["namespace"].is_null(),
                                        "Unexpected Codex tool namespace"
                                    );
                                    if let Some(RoleOperation::Report { report }) =
                                        self.channel.operation(tool, &item["arguments"])?
                                    {
                                        payload["tool_input"] = json!({"report_hash":crate::store::json_hash(&report)?});
                                    }
                                }
                                _ => {
                                    bail!("File changes are unavailable to read-only TRIP workers")
                                }
                            }
                        }
                        if kind == "commandExecution" {
                            // A native start notification is not a permission request.
                            // Stop the turn on a violation even if the command already started.
                            if matches!(self.channel, Channel::Writer | Channel::Worker(_)) {
                                ensure!(
                                    item["command"]
                                        .as_str()
                                        .is_some_and(crate::permissions::local_task_script),
                                    "Codex reported a command outside the local task policy"
                                );
                            }
                            payload["tool_input"] =
                                json!({"command":item["command"],"cwd":item["cwd"]});
                        }
                        if tool == "request_reviewed_command" {
                            payload["tool_name"] = "exec_command".into();
                            payload["tool_input"] =
                                json!({"command":item["arguments"]["cmd"],"cwd":self.cwd});
                        }
                        self.event("PreToolUse", turn, payload).await?;
                        active.insert(id.to_owned(), item.clone());
                        if terminal.is_none() {
                            println!("Codex started {tool}");
                        }
                    } else {
                        let previous = active
                            .remove(id)
                            .context("Codex completed an unknown action")?;
                        ensure!(
                            previous["type"] == kind
                                && (kind != "dynamicToolCall"
                                    || (previous["served"] == true && previous["tool"] == tool)),
                            "Mismatched Codex action completion"
                        );
                        let mut payload = json!({"tool_name":tool,"tool_use_id":id,"status":item["status"],"exit_code":item["exitCode"],"success":previous["success"]});
                        if let Some(output) = item["aggregatedOutput"].as_str() {
                            // Output is untrusted. This is a hint for the reviewer,
                            // never authority to approve a profile or operation.
                            if let Some(errno) = probe_errno(output) {
                                payload["probe_errno"] = errno.into();
                            }
                        }
                        self.event("PostToolUse", turn, payload).await?;
                        if terminal.is_none() {
                            println!("Codex finished {tool} ({})", item["status"]);
                        }
                    }
                }
                "item/fileChange/patchUpdated" => {
                    validate_patch_update(p, &self.thread, turn, &active)?;
                }
                "item/agentMessage/delta" => {
                    if let Some(ui) = terminal.as_deref_mut() {
                        ensure!(
                            started && p["threadId"] == self.thread && p["turnId"] == turn,
                            "Unexpected Manager message scope"
                        );
                        ui.assistant(method, turn, p).await?;
                    }
                }
                "item/reasoning/summaryTextDelta"
                | "item/reasoning/summaryPartAdded"
                | "item/reasoning/textDelta"
                | "item/commandExecution/outputDelta"
                | "item/fileChange/outputDelta"
                | "item/plan/delta"
                | "turn/plan/updated"
                | "turn/diff/updated"
                | "thread/compacted" => {}
                "error" => bail!(
                    "Codex reported a provider error. Check CLI sign-in and quota before resuming."
                ),
                _ => bail!(
                    "Codex sent an unsupported event ({}). Check the installed CLI version.",
                    event_label(&frame)
                ),
            }
        }
    }
}

// Keep the original argv bytes for existing 0.177.4 capability hashes. Later
// releases carry the reserved CLI version in the same argument slot.
pub(crate) fn bridge_executable(
    version: &str,
    executable: &ExecutableFingerprint,
) -> Result<String> {
    ensure!(
        super::is_structured_version(version),
        "Unsupported Codex bridge version"
    );
    if version == ORIGINAL_BRIDGE_VERSION {
        Ok(serde_json::to_string(executable)?)
    } else {
        Ok(serde_json::to_string(&(version, executable))?)
    }
}

fn parse_bridge_executable(argument: &str) -> Result<(StructuredRelease, ExecutableFingerprint)> {
    let (version, executable) = if argument.starts_with('[') {
        serde_json::from_str::<(String, ExecutableFingerprint)>(argument)?
    } else {
        (
            ORIGINAL_BRIDGE_VERSION.to_owned(),
            serde_json::from_str(argument)?,
        )
    };
    let release = StructuredRelease::parse(&version).context("Unsupported Codex bridge version")?;
    ensure!(
        argument == bridge_executable(&version, &executable)?,
        "Invalid Codex bridge identity"
    );
    Ok((release, executable))
}

// Embedded argv stays unchanged. A mapped launch also identifies its
// instance so the isolated bridge can re-check the exact signed selection.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogLaunch {
    root: PathBuf,
    version: String,
    profile: String,
    executable: ExecutableFingerprint,
}

pub(crate) fn bound_executable(
    version: &str,
    profile: &str,
    root: &Path,
    executable: &ExecutableFingerprint,
) -> Result<String> {
    if version == profile {
        return bridge_executable(version, executable);
    }
    Ok(serde_json::to_string(&CatalogLaunch {
        root: root.into(),
        version: version.into(),
        profile: profile.into(),
        executable: executable.clone(),
    })?)
}

fn resolve_bridge_executable(
    argument: &str,
    trip: Option<(crate::domain::RoleKind, &Path)>,
) -> Result<(StructuredRelease, providers::ProviderInstallation)> {
    use crate::provider_compatibility::{BundleSet, PolicyMode};
    let (release, version, expected, bundles, scope) = if let Ok(launch) =
        serde_json::from_str::<CatalogLaunch>(argument)
    {
        if let Some((_, root)) = trip {
            ensure!(launch.root == root, "Unexpected Codex service root");
        }
        let bundles =
            BundleSet::embedded().with_catalog(crate::catalog::Catalog::open(&launch.root)?);
        if let Some(catalog) = bundles.catalog() {
            let scope = trip.map_or_else(|| "writer".into(), |(role, _)| format!("trip:{role}"));
            catalog.inspect_feature(
                &providers::ProviderInstallation {
                    provider: Provider::Codex,
                    executable_version: launch.version.clone(),
                    executable: launch.executable.clone(),
                },
                &scope,
            )?;
        }
        let (profile, scope) = if let Some((role, _)) = trip {
            let binding = bundles.resolve(Provider::Codex, &launch.version, role)?;
            (binding.profile_version().to_owned(), format!("trip:{role}"))
        } else {
            let binding = bundles.resolve_policy(
                Provider::Codex,
                &launch.version,
                PolicyMode::SingleAgentWriter,
            )?;
            ensure!(
                binding.native_calls_disabled_reason().is_none(),
                "Unqualified Codex writer"
            );
            (binding.profile_version().to_owned(), "writer".to_owned())
        };
        ensure!(
            launch.profile == profile && launch.version != profile,
            "Codex compatibility changed before launch"
        );
        let release =
            StructuredRelease::parse(&profile).context("Unsupported Codex bridge profile")?;
        (release, launch.version, launch.executable, bundles, scope)
    } else {
        let (release, expected) = parse_bridge_executable(argument)?;
        let bundles = BundleSet::embedded();
        let scope = if let Some((role, _)) = trip {
            bundles.resolve(Provider::Codex, release.version(), role)?;
            format!("trip:{role}")
        } else {
            "writer".to_owned()
        };
        (
            release,
            release.version().to_owned(),
            expected,
            bundles,
            scope,
        )
    };
    super::require_structured_package(&expected.canonical_path, release.version())?;
    let installed = providers::inspect_pinned_installation(
        &bundles,
        Provider::Codex,
        &version,
        &expected,
        &scope,
    )?;
    Ok((release, installed))
}

pub(super) fn writer_effort(arguments: &[String]) -> Result<&'static str> {
    let effort = argument_effort(arguments)?;
    ensure!(
        arguments.len() >= 3
            && arguments[..3] == ["app-server", "--stdio", "--strict-config"]
            && channel_effort(Channel::Writer, effort)
            && super::config_key_count(arguments, "approval_policy") == 1
            && super::argument_pair_count(arguments, "--config", "approval_policy=\"never\"") == 1,
        "Invalid writer launch"
    );
    Ok(effort)
}

#[test]
fn task_bridges_bind_host_profile_role_and_resume_arguments() -> Result<()> {
    use crate::domain::{ExecutionActor, RoleKind};
    use crate::providers::{ProviderProcess, CODEX_TRIP_BRIDGE, CODEX_WRITER_BRIDGE};

    let host = std::env::current_exe()?;
    let root = std::env::temp_dir()
        .canonicalize()?
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&root)?;
    let scope = SingleAgentReadScope {
        worktree: root.join("task"),
        denied_roots: vec![],
        write_denials: vec![],
        executable_read: None,
    };
    let server = arguments(
        &scope,
        &root.join("role.sock"),
        &BTreeSet::new(),
        Channel::Writer,
        "high",
    )?;
    let fixture = root.join("native");
    std::fs::write(&fixture, "fixture")?;
    let native = providers::executable_fingerprint(&fixture)?;
    let writer = ExecutionActor::SingleAgent;
    let implementer = ExecutionActor::TripRole(RoleKind::Implementer);
    for (installed, profile, prior) in [
        (ORIGINAL_BRIDGE_VERSION, ORIGINAL_BRIDGE_VERSION, ""),
        (
            "codex-cli 0.179.0",
            super::CATALOG_BRIDGE_VERSION,
            "01a0fad1-a051-7941-84b4-e64979f74d26",
        ),
    ] {
        let mut args = vec![
            CODEX_WRITER_BRIDGE.into(),
            "--".into(),
            bound_executable(installed, profile, &root, &native)?,
            prior.into(),
        ];
        args.extend_from_slice(&server);
        args.push(INSTRUCTIONS.into());
        let launch = ProviderProcess {
            executable_version: installed,
            provider: Provider::Codex,
            executable: &host,
            arguments: &args,
            environment: &[],
            cwd: &scope.worktree,
            supervision_executable: &host,
        };
        let check = |process: ProviderProcess<'_>, actor| {
            process.require_codex_binding(actor, profile, &native, &root, prior)
        };
        check(launch, writer)?;
        assert!(check(launch, implementer).is_err());
        let other_host = ProviderProcess {
            executable: &native.canonical_path,
            supervision_executable: &native.canonical_path,
            ..launch
        };
        assert!(check(other_host, writer).is_err());
        let legacy = super::EXACT_CODEX_VERSION;
        let error = launch
            .require_codex_binding(writer, legacy, &native, &root, prior)
            .unwrap_err();
        assert_eq!(
            Some(error.to_string().as_str()),
            super::task_writer_blocker(legacy, writer)
        );
        let mut changed = args.clone();
        changed[3] = "different".into();
        assert!(check(
            ProviderProcess {
                arguments: &changed,
                ..launch
            },
            writer
        )
        .is_err());
        changed[3] = prior.into();
        let approval = changed
            .iter_mut()
            .find(|arg| arg.starts_with("approval_policy="))
            .context("Missing approval policy in writer arguments")?;
        *approval = "approval_policy=\"on-request\"".into();
        assert!(check(
            ProviderProcess {
                arguments: &changed,
                ..launch
            },
            writer
        )
        .is_err());
        let mut trip = args[..4].to_vec();
        trip[0] = CODEX_TRIP_BRIDGE.into();
        trip.extend([
            "implementer".into(),
            root.display().to_string(),
            "[]".into(),
            "prompt".into(),
        ]);
        let role = ProviderProcess {
            arguments: &trip,
            ..launch
        };
        check(role, implementer)?;
        assert!(check(role, writer).is_err());
    }
    std::fs::remove_file(fixture)?;
    std::fs::remove_dir(root)?;
    Ok(())
}

pub(crate) async fn run(mut arguments: Vec<String>) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos") && arguments.len() > 5,
        "Invalid writer launch"
    );
    let prompt = arguments.pop().context("Missing prompt")?;
    let effort = writer_effort(&arguments[2..])?;
    let reserved = arguments[0].clone();
    let (release, current) =
        tokio::task::spawn_blocking(move || resolve_bridge_executable(&reserved, None)).await??;
    let resume = (!arguments[1].is_empty()).then_some(arguments[1].as_str());
    let role = Role {
        effort,
        channel: Channel::Writer,
        socket: std::env::var_os("AGENTPANE_ROLE_SOCKET")
            .context("Missing role socket")?
            .into(),
        credential: std::env::var("AGENTPANE_ROLE_TOKEN")?,
        cwd: std::env::current_dir()?,
        thread: String::new(),
    };
    run_channel(
        release,
        &current.executable_version,
        role,
        &current.executable.canonical_path,
        &arguments[2..],
        resume,
        &prompt,
    )
    .await
}

fn child_command(executable: &Path, cwd: &Path, arguments: &[String]) -> Command {
    // The role credential stays in the bridge. Provider tools never inherit it.
    let mut command = Command::new(executable);
    command
        .current_dir(cwd)
        .args(arguments)
        .env_clear()
        .envs(crate::providers::SUPERVISED_GIT_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "TMPDIR",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

async fn run_channel(
    release: StructuredRelease,
    version: &str,
    mut role: Role,
    executable: &Path,
    arguments: &[String],
    resume: Option<&str>,
    prompt: &str,
) -> Result<()> {
    super::require_git_policy(arguments, &role.cwd)?;
    // The package may have changed since AgentPane prepared this launch or resume.
    let binary = executable.to_owned();
    tokio::task::spawn_blocking(move || require_structured_package(&binary, release.version()))
        .await??;
    ensure!(
        role.call(RoleOperation::ContextRole).await? == role.channel.actor(),
        "No matching active Codex role"
    );
    let command = &mut child_command(executable, &role.cwd, arguments);
    let mut child = command.spawn()?;
    let mut server = Server {
        input: child.stdin.take().context("Codex input")?,
        output: BufReader::new(child.stdout.take().context("Codex output")?),
    };
    let connected = timeout(
        Duration::from_secs(60),
        server.connect(version, resume, &role.cwd, false, role.channel, role.effort),
    )
    .await?;
    if let Err(error) = &connected {
        if let (Channel::Writer | Channel::Worker(_) | Channel::Probe(_, _), Some(&mismatch)) =
            (role.channel, error.downcast_ref::<CodexPolicyMismatch>())
        {
            role.call(RoleOperation::CodexPolicyMismatch { mismatch })
                .await
                .with_context(|| error.to_string())?;
        }
    }
    let (launch, init) = connected?;
    role.thread = field(&launch["thread"], "id")?.to_owned();
    let mut terminal = if release.version() == super::CATALOG_BRIDGE_VERSION
        && role.channel == Channel::Worker(crate::domain::RoleKind::Manager)
    {
        let parent = role
            .socket
            .parent()
            .context("Missing Manager socket directory")?;
        Some(
            timeout(
                Duration::from_secs(30),
                ManagerTerminal::open(executable, version, parent, launch, init),
            )
            .await
            .context("Codex Manager terminal did not open in time")?
            .context("Could not open the Codex Manager terminal")?,
        )
    } else {
        None
    };
    role.event("SessionStart", "", json!({})).await?;
    let mut request = manager_terminal::TurnRequest::initial(&role.thread, prompt, role.effort);
    let mut previous = None::<String>;
    let (turn, reported) = loop {
        let response = timeout(
            Duration::from_secs(60),
            server.request_in_scope(
                json!({"id":uuid::Uuid::new_v4(),"method":"turn/start","params":request.params}),
                previous.as_deref().map(|turn| (role.thread.as_str(), turn)),
            ),
        )
        .await??;
        let turn = field(&response["turn"], "id")?.to_owned();
        ensure!(
            previous.as_deref() != Some(turn.as_str()),
            "Codex reused the previous turn"
        );
        if let (Some(ui), Some(id)) = (&mut terminal, &request.terminal_id) {
            ui.acknowledge(id, &turn).await?;
        }
        let reported = role
            .drive(
                &mut server,
                &turn,
                terminal.as_mut(),
                request.notice.as_deref(),
                request.phone.as_ref(),
            )
            .await?;
        if reported || terminal.is_none() {
            break (turn, reported);
        }
        // The operator can answer a question here. The service can supply
        // a new workflow obligation only after a separate, current claim.
        request = terminal
            .as_mut()
            .context("Missing Manager terminal")?
            .next_prompt(&mut server, &turn, &role)
            .await?;
        previous = Some(turn);
    };
    if let Some(ui) = terminal {
        ui.close().await;
    }
    if role.channel != Channel::Writer {
        drop(server);
        let status = timeout(Duration::from_secs(15), child.wait()).await??;
        ensure!(status.success(), "Codex did not stop after the worker turn");
        ensure!(
            reported
                || matches!(
                    role.channel,
                    Channel::Probe(_, trip::Phase::First) | Channel::Setup(_, trip::Phase::First)
                ),
            "Codex finished without the expected worker report"
        );
        return Ok(());
    }
    // Give the supervisor time to capture a planned interruption even if
    // this turn ended without a report. The bridge has no interactive input.
    let grace = if reported { 60 } else { 15 };
    println!("Codex turn completed. Waiting for AgentPane to close the session.");
    let deadline = tokio::time::sleep(Duration::from_secs(grace));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            status=child.wait()=>{
                ensure!(reported && status?.success(),"Codex stopped before handoff");
                return Ok(());
            }
            result=server.frame()=>{
                let event = result?;
                ensure!(passive(&event) || turn_notice(&event, &role.thread, &turn),
                    "Unexpected work after the completed turn ({})", event_label(&event));
            }
            _=&mut deadline=>{
                ensure!(reported, "Codex finished without submitting a task report. Review the session before resuming.");
                bail!("AgentPane did not close the reported Codex session in time.");
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod live;

#[cfg(all(test, target_os = "macos"))]
async fn live_turn(
    release: StructuredRelease,
    root: &Path,
    cwd: &Path,
    socket: &Path,
    credential: &str,
    resume: Option<&str>,
) -> Result<()> {
    let installation = providers::inspect_installation(Provider::Codex)?;
    ensure!(
        installation.executable_version == release.version(),
        "Unexpected installed Codex version"
    );
    let channel = Channel::trip(crate::domain::RoleKind::Explorer, true, resume)?;
    let prompt = channel.prompt(cwd, "")?;
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
    let (args, _) = trip::trip_policy(release, channel, root, cwd, socket, &[repo], &[], "high")?;
    let role = Role {
        channel,
        effort: "high",
        socket: socket.into(),
        credential: credential.into(),
        cwd: cwd.into(),
        thread: String::new(),
    };
    run_channel(
        release,
        &installation.executable_version,
        role,
        &installation.executable.canonical_path,
        &args,
        resume,
        &prompt,
    )
    .await
}
