//! Qualification only. Never route a project, credential or model turn here.
//! command/exec tests the server's default sandbox, not model tool enforcement.
use super::{canonical_socket_endpoints, network_proxy, permission_profile, DISABLED_FEATURES};
use crate::providers::{codex_app_server as rpc, SingleAgentReadScope};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{fs, os::unix::net::UnixListener, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};

const VERSION: &str = "codex-cli 0.177.4";
const MODEL: &str = "gpt-6.3-astra";

fn arguments(scope: &SingleAgentReadScope, socket: &Path) -> Result<Vec<String>> {
    let (role, control) = canonical_socket_endpoints(socket)?;
    let mut args = vec![
        "app-server".into(),
        "--stdio".into(),
        "--strict-config".into(),
    ];
    for setting in [
        permission_profile(":workspace", &control, &scope.denied_roots, Some(scope))?,
        network_proxy(&role)?,
        format!(
            "default_permissions=\"{}\"",
            super::DENIED_READ_FLOOR_PROFILE
        ),
        "model_reasoning_effort=\"high\"".into(),
        "web_search=\"disabled\"".into(),
        "project_doc_max_bytes=0".into(),
        "features.skip_host_skill_discovery=true".into(),
        // Keep even the server's speculative model connection local.
        "openai_base_url=\"http://127.0.0.1:0/v1\"".into(),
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

fn validate_thread(result: &Value, cwd: &Path) -> Result<()> {
    let thread = &result["thread"];
    ensure!(
        result["model"] == MODEL
            && result["modelProvider"] == "openai"
            && result["reasoningEffort"] == "high"
            && result["approvalPolicy"] == "on-request"
            && result["approvalsReviewer"] == "user"
            && result["instructionSources"] == json!([])
            && result["cwd"] == json!(cwd)
            && thread["cwd"] == json!(cwd)
            && thread["ephemeral"] == true
            && thread["turns"] == json!([])
            && thread["id"]
                .as_str()
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
            && result["sandbox"]
                == json!({"type":"workspaceWrite","writableRoots":[],
                "networkAccess":true,"excludeTmpdirEnvVar":true,"excludeSlashTmp":true}),
        "Unexpected structured writer identity, permissions or thread state"
    );
    Ok(())
}

struct Server {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Server {
    async fn send(&mut self, request: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(request)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        Ok(())
    }

    async fn request(&mut self, request: Value) -> Result<Value> {
        self.send(&request).await?;
        loop {
            let mut bytes = Vec::new();
            (&mut self.output)
                .take(rpc::MAX_FRAME_BYTES as u64 + 1)
                .read_until(b'\n', &mut bytes)
                .await?;
            ensure!(
                bytes.last() == Some(&b'\n'),
                "Missing or oversized Codex frame"
            );
            let frame: Value = serde_json::from_slice(&bytes)?;
            if frame.get("id").is_none() {
                ensure!(
                    matches!(
                        frame["method"].as_str(),
                        Some("thread/started" | "thread/status/changed")
                    ) || (frame["method"] == "remoteControl/status/changed"
                        && frame["params"]["status"] == "disabled")
                        || (frame["method"] == "warning" && frame["params"]["message"].as_str()
                            .is_some_and(|m| m.starts_with("Under-development features enabled: skip_host_skill_discovery."))),
                    "Unexpected notification {}",
                    frame["method"]
                );
                continue;
            }
            ensure!(
                frame["id"] == request["id"]
                    && frame.get("method").is_none()
                    && frame.get("error").is_none(),
                "Unexpected Codex request or failed response for {}",
                request["method"]
            );
            return frame.get("result").cloned().context("Missing Codex result");
        }
    }

    async fn check(&mut self, scope: &SingleAgentReadScope, base: &Path) -> Result<()> {
        let init = self.request(rpc::initialize("init")).await?;
        ensure!(
            init["userAgent"]
                .as_str()
                .is_some_and(|ua| ua.split_whitespace().next() == Some("llmrelay/0.177.4"))
                && init["codexHome"] == json!(base.join("home")),
            "Unexpected app server"
        );
        self.send(&json!({"method":"initialized","params":{}}))
            .await?;
        let cwd = &scope.worktree;
        let thread = self
            .request(json!({"id":"start","method":"thread/start","params":{
            "cwd":cwd,"model":MODEL,"modelProvider":"openai","ephemeral":true,
            "approvalPolicy":"on-request","approvalsReviewer":"user"}}))
            .await?;
        validate_thread(&thread, cwd)?;
        for (id, command, allow) in [
            ("owned", json!(["/usr/bin/touch", cwd.join("owned")]), true),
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
        ] {
            let result = self
                .request(json!({"id":id,"method":"command/exec",
                "params":{"command":command,"cwd":cwd,"timeoutMs":3000}}))
                .await?;
            ensure!(
                result["exitCode"] == if allow { 0 } else { 1 } && result["stdout"] == "",
                "Unexpected native result for {id}"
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
        ensure!(cwd.join("owned").is_file() && !base.join("outside").try_exists()?);
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires installed Codex 0.177.4 and macOS sandbox, no model turn"]
async fn local_policy() -> Result<()> {
    let (executable, version) =
        crate::providers::executable_and_version(crate::domain::Provider::Codex)?;
    ensure!(version == VERSION, "Expected {VERSION}");
    let base = Path::new(".local").canonicalize()?.join(format!(
        "cw-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    ));
    fs::create_dir(&base)?;
    let outcome = timeout(Duration::from_secs(35), probe(&base, &executable)).await;
    fs::remove_dir_all(&base)?;
    outcome.context("Codex policy test deadline")?
}

async fn probe(base: &Path, executable: &Path) -> Result<()> {
    let home = base.join("home");
    fs::create_dir(&home)?;
    let worktree = base.join("service/artifacts/worktrees/sample");
    fs::create_dir_all(&worktree)?;
    fs::create_dir(base.join("repository"))?;
    for name in ["repository/private", "service/private"] {
        fs::write(base.join(name), "protected")?;
    }
    let scope = SingleAgentReadScope {
        worktree,
        denied_roots: vec![base.join("service"), base.join("repository"), home.clone()],
        write_denials: vec![],
        executable_read: None,
    };
    let socket = base.join("role.sock");
    let role = UnixListener::bind(&socket)?;
    let control = UnixListener::bind(base.join("control.sock"))?;
    role.set_nonblocking(true)?;
    control.set_nonblocking(true)?;
    let mut child = Command::new(executable)
        .args(arguments(&scope, &socket)?)
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", &home)
        .env("CODEX_HOME", &home)
        .current_dir(&scope.worktree)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut server = Server {
        input: child.stdin.take().context("Codex stdin")?,
        output: BufReader::new(child.stdout.take().context("Codex stdout")?),
    };
    let result = server.check(&scope, base).await;
    drop(server);
    let status = child.wait().await?;
    result?;
    ensure!(status.success(), "Codex exited with {status}");
    role.accept().context("Expected role connection")?;
    ensure!(
        control
            .accept()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
        "Unexpected control socket access"
    );
    Ok(())
}
